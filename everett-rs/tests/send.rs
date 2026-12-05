mod common;

use common::{fixture, lib_home};
use everett::adapters::{hermes, pi};
use everett::registry;
use everett::execution::{child_env, spawn_command, ChildEnv};
use everett::inbox::MAX_HOPS;
use everett::send::{command_for, hop_env, is_busy, refuse_self, spawn};
use everett::session::{now, Session};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

type SessionRow<'a> = (&'a str, &'a str, f64, &'a str, &'a str, Option<&'a str>, Option<&'a str>, i64, f64);
type MessageRow<'a> = (&'a str, &'a str, &'a str, f64);

const NATIVE_SESSION: &str = "1f57ab77-c669-4bb6-9ac8-f9a9073de8ea";

#[test]
fn qualified_local_send_selects_only_the_exact_harness_and_id_in_the_window() {
    use std::fs::{File, FileTimes};
    use std::time::{Duration, SystemTime};

    let f = fixture();
    let older = f.write(".claude/projects/app/older.jsonl", &common::jsonl(&[
        json!({"sessionId":"older","type":"ai-title","aiTitle":"Original session"}),
    ]));
    f.write(".claude/projects/app/recent.jsonl", &common::jsonl(&[
        json!({"sessionId":"recent","type":"ai-title","aiTitle":"older"}),
    ]));
    File::options()
        .write(true)
        .open(older)
        .unwrap()
        .set_times(FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(96 * 3600)))
        .unwrap();

    let legacy = f.run(&["send", "test", "--to", "older", "--mode", "inbox", "--dry-run", "--json"]);
    assert!(legacy.status.success(), "{legacy:?}");
    let receipt: Value = serde_json::from_slice(&legacy.stdout).unwrap();
    assert_eq!(receipt["session"]["id"], "recent");

    f.write(".claude/projects/app/qualified-title.jsonl", &common::jsonl(&[
        json!({"sessionId":"another","type":"ai-title","aiTitle":"local:claude/older"}),
    ]));
    let expired = f.run(&["send", "test", "--to", "local:claude/older", "--mode", "inbox", "--dry-run"]);
    assert_eq!(expired.status.code(), Some(2), "{expired:?}");
    assert!(String::from_utf8_lossy(&expired.stderr).contains("look-back window"));

    let widened = f.run(&[
        "send", "test", "--to", "local:claude/older", "--hours", "120", "--mode", "inbox", "--dry-run", "--json",
    ]);
    assert!(widened.status.success(), "{widened:?}");
    let receipt: Value = serde_json::from_slice(&widened.stdout).unwrap();
    assert_eq!(receipt["session"]["id"], "older");
    assert_eq!(receipt["session"]["harness"], "claude");

    f.write(".claude/projects/app/duplicate.jsonl", &common::jsonl(&[
        json!({"sessionId":"older","type":"ai-title","aiTitle":"Duplicate session"}),
    ]));
    let ambiguous = f.run(&["send", "test", "--to", "local:claude/older", "--hours", "120", "--mode", "inbox", "--dry-run"]);
    assert_eq!(ambiguous.status.code(), Some(2), "{ambiguous:?}");
    assert!(String::from_utf8_lossy(&ambiguous.stderr).contains("multiple sessions"));
}

#[test]
fn qualified_local_send_rejects_a_shared_inbox_id() {
    let f = fixture();
    f.write(".claude/projects/app/shared.jsonl", &common::jsonl(&[
        json!({"sessionId":"shared","type":"ai-title","aiTitle":"Native session"}),
    ]));
    let registered = f.run(&["external", "add", "--id", "shared", "--harness", "openai-dot"]);
    assert!(registered.status.success(), "{registered:?}");

    for target in ["local:openai-dot/shared", "local:claude/shared"] {
        let output = f.run(&["send", "test", "--to", target, "--mode", "inbox"]);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("multiple sessions"));
    }
    assert!(!f.home().join(".everett/inbox/shared.jsonl").exists());
}

#[test]
fn qualified_local_send_rejects_an_inbox_owner_outside_the_send_window() {
    use std::fs::{File, FileTimes};
    use std::time::{Duration, SystemTime};

    let f = fixture();
    let transcript = f.write(".claude/projects/app/old.jsonl", &common::jsonl(&[
        json!({"sessionId":"shared","type":"ai-title","aiTitle":"Old Claude session"}),
    ]));
    File::open(transcript).unwrap()
        .set_times(FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(96 * 3600)))
        .unwrap();
    let registered = f.run(&["external", "add", "--id", "shared", "--harness", "openai-dot"]);
    assert!(registered.status.success(), "{registered:?}");
    assert_eq!(f.ls_json().len(), 1, "Claude must be outside the default scan");

    let args = ["send", "test", "--to", "local:openai-dot/shared", "--mode", "inbox"];
    for output in [f.run(&[args.as_slice(), &["--dry-run"]].concat()), f.run(&args)] {
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("share a local inbox"));
    }
    assert!(!f.home().join(".everett/inbox/shared.jsonl").exists());
}

#[test]
fn qualified_local_send_rejects_an_inbox_owner_hidden_from_the_registry() {
    let f = fixture();
    let hermes = f.home().join(".hermes/state.db");
    make_db(&hermes, &[("shared", "cli", now(), "", "", None, None, 1, now())], &[]);
    let registered = f.run(&["external", "add", "--id", "shared", "--harness", "openai-dot"]);
    assert!(registered.status.success(), "{registered:?}");
    assert_eq!(f.ls_json().len(), 1, "the Hermes session is hidden");

    let output = f.run(&["send", "test", "--to", "local:openai-dot/shared", "--mode", "inbox"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("share a local inbox"));
    assert!(!f.home().join(".everett/inbox/shared.jsonl").exists());
}

#[test]
fn qualified_local_send_rejects_an_archived_codex_inbox_owner() {
    for profile in [".codex", "custom-codex"] {
        let f = fixture();
        common::plant(&f, "codex.jsonl", &format!("{profile}/archived_sessions/rollout-x.jsonl"));
        let registered = f.run(&["external", "add", "--id", "x-1", "--harness", "openai-dot"]);
        assert!(registered.status.success(), "{registered:?}");
        assert_eq!(f.ls_json().len(), 1, "archived Codex stays out of the registry");

        for extra in [&[][..], &["--dry-run"][..]] {
            let args = ["send", "test", "--to", "local:openai-dot/x-1", "--mode", "inbox"];
            let mut command = common::fixture_command(&f.home());
            if profile != ".codex" {
                command.env("CODEX_HOME", profile);
            }
            let output = command.args(args).args(extra).output().unwrap();
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains("share a local inbox"));
        }
        assert!(!f.home().join(".everett/inbox/x-1.jsonl").exists());
    }
}

#[test]
fn qualified_local_send_reserves_inbox_names_across_ascii_case_variants() {
    let f = fixture();
    f.write(".claude/projects/app/shared.jsonl", &common::jsonl(&[
        json!({"sessionId":"Shared-Id","type":"ai-title","aiTitle":"Native session"}),
    ]));
    let registered = f.run(&["external", "add", "--id", "shared-id", "--harness", "openai-dot"]);
    assert!(registered.status.success(), "{registered:?}");
    for target in ["local:openai-dot/shared-id", "local:claude/Shared-Id"] {
        let output = f.run(&["send", "test", "--to", target, "--mode", "inbox"]);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("share a local inbox"));
    }
    assert!(!f.home().join(".everett/inbox").exists());
}

fn native_ping_fixture(outcome: &str) -> common::Fixture {
    let f = fixture();
    f.write(".claude/projects/native/session.jsonl", &common::jsonl(&[json!({
        "type":"user", "sessionId":NATIVE_SESSION, "cwd":f.home(),
        "timestamp":chrono::Utc::now().to_rfc3339(),
        "message":{"role":"user","content":"native ping test"}
    })]));
    f.write(&format!(".everett/inbox/live/{NATIVE_SESSION}.json"), &json!({
        "pid":std::process::id(), "harness":"claude", "ts":now()
    }).to_string());
    f.write("claude-agents.json", &json!([{
        "sessionId":NATIVE_SESSION, "kind":"background", "state":"done", "status":"busy",
        "pid":std::process::id(), "cwd":f.home()
    }]).to_string());
    f.write("wake-outcome", outcome);
    let binary = f.write("bin/claude", r#"#!/bin/sh
printf '%s\n' "$1" >> "$HOME/claude-calls"
case "$1" in
  --version)
    if [ -f "$HOME/version-flip" ]; then
      n=$(cat "$HOME/version-count" 2>/dev/null || echo 0); n=$((n+1)); echo "$n" > "$HOME/version-count"
      if [ "$n" -eq 1 ]; then echo '2.1.285 (Claude Code)'; else echo '2.0.0 (Claude Code)'; fi
    elif [ "$(cat "$HOME/wake-outcome")" = prepare-failure ]; then echo '2.0.0 (Claude Code)';
    else echo '2.1.285 (Claude Code)'; fi ;;
  agents)
    cat "$HOME/claude-agents.json"
    if [ -f "$HOME/agents-flip" ]; then rm "$HOME/agents-flip"; printf '%s\n' '[]' > "$HOME/claude-agents.json"; fi ;;
  --resume)
    printf '%s\n' "$@" > "$HOME/attach-args"
    if [ "$(cat "$HOME/wake-outcome")" = attach-failure ]; then
      echo 'Your prompt was not sent'; exit 1
    fi
    echo 'Sent your prompt to the background session (1f57ab77)' ;;
  *) exit 99 ;;
esac
"#);
    std::fs::set_permissions(binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    f
}

fn native_ping_call(f: &common::Fixture, mcp: bool) -> (bool, Value) {
    let path = format!("{}:{}", f.home().join("bin").display(), common::HERMETIC_PATH);
    if mcp {
        let results = common::mcp_calls(f, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "native-caller")],
            &[("everett_send", json!({"to":NATIVE_SESSION,"text":"private native request"}))]);
        let value = results[0].get("structuredContent").cloned().unwrap_or_else(|| common::tool_json(&results[0]));
        (results[0]["isError"] != true, value)
    } else {
        let out = f.run_stdin(&["send", "private native request", "--to", NATIVE_SESSION, "--json"], "", &[("PATH", &path)]);
        if !out.status.success() {
            assert_eq!(out.status.code(), Some(4));
        }
        let value = if out.stdout.is_empty() {
            json!(String::from_utf8_lossy(&out.stderr))
        } else {
            serde_json::from_slice(&out.stdout).unwrap()
        };
        (out.status.success(), value)
    }
}

fn native_ping_inbox(f: &common::Fixture) -> Vec<Value> {
    let messages: Vec<Value> = std::fs::read_to_string(f.home().join(format!(".everett/inbox/{NATIVE_SESSION}.jsonl")))
        .unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert!(messages.iter().all(|message| message["text"] == "private native request"));
    messages
}

#[test]
fn native_ping_cli_and_mcp_prompt_sent_without_interactive_stdin() {
    for mcp in [false, true] {
        let f = native_ping_fixture("success");
        let (ok, result) = native_ping_call(&f, mcp);
        assert!(ok, "{result}");
        assert_eq!(result["wake"]["state"], "prompt_sent");
        assert_eq!(result["wake"]["target_pid"], std::process::id());
        assert_eq!(result["mode"], "ping");
        assert_eq!(result["pinged"], true);
        let inbox = native_ping_inbox(&f);
        assert_eq!(inbox.len(), 1);
        assert_eq!(result["message_id"], inbox[0]["id"]);
        let argv = std::fs::read_to_string(f.home().join("attach-args")).unwrap();
        assert!(argv.starts_with(&format!("--resume\n{NATIVE_SESSION}\n")));
        assert!(!argv.contains("private native request"));
        assert!(argv.contains(inbox[0]["id"].as_str().unwrap()));
    }
}

#[test]
fn native_ping_cli_and_mcp_prepare_failure_queues_nothing() {
    for mcp in [false, true] {
        let f = native_ping_fixture("prepare-failure");
        let (ok, result) = native_ping_call(&f, mcp);
        assert!(!ok, "{result}");
        assert!(!f.home().join(format!(".everett/inbox/{NATIVE_SESSION}.jsonl")).exists(), "{result}");
        assert!(result.to_string().contains("Nothing was queued"), "{result}");
        assert!(!f.home().join("attach-args").exists());
    }
}

#[test]
fn native_ping_without_background_agent_does_not_create_wake_lock() {
    let f = native_ping_fixture("success");
    f.write("claude-agents.json", "[]");
    let path = format!("{}:{}", f.home().join("bin").display(), common::HERMETIC_PATH);
    let result = common::mcp_calls(&f, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "native-caller")],
        &[("everett_control", json!({"action":"send","session":NATIVE_SESSION,"text":"private native request","timeout":5}))]).remove(0);
    assert_eq!(result["isError"], true, "{result}");
    assert!(!f.home().join(format!(".everett/wake-locks/{NATIVE_SESSION}.lock")).exists(), "ineligible wake created a lock file");
}

#[test]
fn case_variant_inbox_owner_conflict_fails_in_authorize_before_log() {
    let f = native_ping_fixture("success");
    let upper = NATIVE_SESSION.to_ascii_uppercase();
    f.write(".claude/projects/native/case-variant.jsonl", &common::jsonl(&[json!({
        "type":"user", "sessionId":upper, "cwd":f.home(),
        "timestamp":chrono::Utc::now().to_rfc3339(),
        "message":{"role":"user","content":"case variant"}
    })]));
    let path = format!("{}:{}", f.home().join("bin").display(), common::HERMETIC_PATH);
    let result = common::mcp_calls(&f, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "native-caller")],
        &[("everett_control", json!({"action":"send","session":NATIVE_SESSION,"text":"private native request","timeout":5}))]).remove(0);
    assert_eq!(result["isError"], true, "{result}");
    assert!(result["content"][0]["text"].as_str().unwrap().contains("matches multiple sessions"), "{result}");
    let log = std::fs::read_to_string(f.home().join(".everett/mcp.log")).unwrap_or_default();
    assert!(!log.contains("\"event\":\"call\""), "refusal logged a call: {log}");
}

#[test]
fn native_ping_cli_and_mcp_attach_failure_retains_inbox() {
    for mcp in [false, true] {
        let f = native_ping_fixture("attach-failure");
        let (ok, result) = native_ping_call(&f, mcp);
        assert!(!ok, "{result}");
        let inbox = native_ping_inbox(&f);
        assert_eq!(inbox.len(), 1);
        assert_eq!(result["message_id"], inbox[0]["id"], "{result}");
        assert_eq!(result["state"], "queued", "{result}");
        assert_eq!(result["dispatch_state"], "dispatch_unconfirmed", "{result}");
        assert!(result.to_string().contains("remains recorded"));
        assert!(f.home().join("attach-args").exists());
    }
}

#[test]
fn unsupported_claude_version_is_refused_before_wake_lock_and_second_valid_wake_succeeds() {
    let f = native_ping_fixture("prepare-failure");
    f.write("version-flip", "1");
    let path = format!("{}:{}", f.home().join("bin").display(), common::HERMETIC_PATH);
    let call = || common::mcp_calls(&f, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "native-caller")],
        &[("everett_control", json!({"action":"send","session":NATIVE_SESSION,"text":"private native request","timeout":5}))]).remove(0);
    let refused = call();
    assert_eq!(refused["isError"], true, "{refused}");
    let lock = f.home().join(format!(".everett/wake-locks/{NATIVE_SESSION}.lock"));
    assert!(!lock.exists(), "unsupported-version refusal created a wake lock");
    std::fs::remove_file(f.home().join("version-flip")).unwrap();
    f.write("wake-outcome", "success");
    let accepted = call();
    assert_ne!(accepted["isError"], true, "{accepted}");
}

#[test]
fn background_agent_loss_after_precheck_retains_but_releases_wake_lock() {
    let f = native_ping_fixture("success");
    f.write("agents-flip", "1");
    let path = format!("{}:{}", f.home().join("bin").display(), common::HERMETIC_PATH);
    let call = || common::mcp_calls(&f, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "native-caller")],
        &[("everett_control", json!({"action":"send","session":NATIVE_SESSION,"text":"private native request","timeout":5}))]).remove(0);
    let refused = call();
    assert_eq!(refused["isError"], true, "{refused}");
    let lock = f.home().join(format!(".everett/wake-locks/{NATIVE_SESSION}.lock"));
    assert!(lock.exists(), "post-lock refusal must not unlink the shared wake lock");
    let file = std::fs::OpenOptions::new().write(true).open(&lock).unwrap();
    assert!(fs2::FileExt::try_lock_exclusive(&file).is_ok(), "refusal left the wake lock held");
    drop(file);
    f.write("claude-agents.json", &json!([{
        "sessionId":NATIVE_SESSION, "kind":"background", "state":"done", "status":"busy",
        "pid":std::process::id(), "cwd":f.home()
    }]).to_string());
    assert_ne!(call()["isError"], true, "valid wake should succeed after the failed attempt");
}

#[test]
fn native_ping_does_not_relax_legacy_wake_terminal_requirement() {
    let f = native_ping_fixture("success");
    let out = f.run_stdin(&["send", "request", "--to", NATIVE_SESSION, "--wake"], "", &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("local interactive terminal"));
    assert!(!f.home().join("claude-calls").exists());
    assert!(!f.home().join(format!(".everett/inbox/{NATIVE_SESSION}.jsonl")).exists());
}

fn make_db(path: &Path, rows: &[SessionRow<'_>], messages: &[MessageRow<'_>]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let con = rusqlite::Connection::open(path).unwrap();
    con.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT NOT NULL, started_at REAL NOT NULL, ended_at REAL,
           cwd TEXT, title TEXT, profile_name TEXT, parent_session_id TEXT, hidden INTEGER DEFAULT 0,
           archived INTEGER DEFAULT 0, last_activity_at REAL);
         CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL,
           content TEXT, timestamp REAL NOT NULL);",
    )
    .unwrap();
    con.execute_batch("CREATE TABLE state_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)").unwrap();
    con.execute("INSERT INTO state_meta VALUES ('db_file_generation', ?)", [uuid::Uuid::new_v4().simple().to_string()]).unwrap();
    for r in rows {
        con.execute("INSERT INTO sessions (id, source, started_at, cwd, title, profile_name, parent_session_id, hidden, last_activity_at)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)", rusqlite::params![r.0, r.1, r.2, r.3, r.4, r.5, r.6, r.7, r.8]).unwrap();
    }
    for m in messages {
        con.execute("INSERT INTO messages (session_id, role, content, timestamp) VALUES (?1,?2,?3,?4)",
            rusqlite::params![m.0, m.1, m.2, m.3]).unwrap();
    }
}

fn hermes_home(home: &Path) -> std::path::PathBuf {
    let t = now();
    let db = home.join(".hermes/profiles/max/state.db");
    make_db(&db, &[
        ("h-cli", "cli", t - 600.0, "/work/api", "API retries", Some("max"), None, 0, t - 60.0),
        ("h-tg", "telegram", t - 900.0, "", "", Some("max"), None, 0, t - 120.0),
        ("h-cron", "cron", t - 900.0, "", "nightly", Some("max"), None, 0, t - 30.0),
        ("h-hidden", "cli", t - 900.0, "", "x", Some("max"), None, 1, t - 30.0),
        ("h-child", "cli", t - 900.0, "", "x", Some("max"), Some("h-cli"), 0, t - 30.0),
        ("h-old", "cli", t - 864000.0, "", "old", Some("max"), None, 0, t - 864000.0),
    ], &[
        ("h-cli", "user", "add retries to the upload client", t - 590.0),
        ("h-cli", "assistant", "ok", t - 580.0),
        ("h-cli", "user", "cap them at five", t - 70.0),
        ("h-tg", "user", "what is on my calendar", t - 130.0),
    ]);
    make_db(&home.join(".hermes/state.db"), &[("root-1", "cli", t - 60.0, "/w", "Root", None, None, 0, t - 50.0)],
        &[("root-1", "user", "hello root", t - 55.0)]);
    db
}

fn hermes_profile_home(home: &Path, rows: &[SessionRow<'_>]) {
    hermes_profile_home_at(home, "max", rows);
}

fn hermes_profile_home_at(home: &Path, profile_dir: &str, rows: &[SessionRow<'_>]) {
    make_db(
        &home.join(format!(".hermes/profiles/{profile_dir}/state.db")),
        rows,
        &[],
    );
}

fn by_id(sessions: Vec<Session>) -> HashMap<String, Session> {
    sessions.into_iter().map(|s| (s.id.clone(), s)).collect()
}

#[test]
fn hermes_reads_sessions_read_only_and_skips_broken_dbs() {
    let h = lib_home();
    let db = hermes_home(&h.path());
    std::fs::create_dir_all(h.path().join(".hermes/profiles/bad")).unwrap();
    std::fs::write(h.path().join(".hermes/profiles/bad/state.db"), "not sqlite").unwrap();
    let before = std::fs::read(&db).unwrap();
    let found = by_id(hermes::scan(72.0));
    let mut ids: Vec<_> = found.keys().cloned().collect();
    ids.sort();
    assert_eq!(ids, ["h-cli", "h-cron", "h-tg", "root-1"]);
    let s = &found["h-cli"];
    assert_eq!((s.harness.as_str(), s.profile.as_str(), s.cwd.as_str(), s.title.as_str()), ("hermes", "max", "/work/api", "API retries"));
    assert_eq!((s.first_user.as_str(), s.last_user.as_str()), ("add retries to the upload client", "cap them at five"));
    assert!(found["h-cron"].auto && !found["h-tg"].auto);
    assert_eq!(found["root-1"].profile, "default");
    assert_eq!(std::fs::read(&db).unwrap(), before);
}

#[test]
fn hermes_headless_send_ignores_broken_siblings_but_inbox_checks_them() {
    let f = fixture();
    let home = f.home();
    let cwd = home.to_str().unwrap();
    let at = now() - 600.0;
    for (profile, id, database) in [
        ("default", "root-session", ".hermes/state.db"),
        ("healthy", "named-session", ".hermes/profiles/healthy/state.db"),
    ] {
        make_db(&home.join(database), &[(id, "cli", at, cwd, profile, None, None, 0, at)], &[]);
    }
    f.write(".hermes/profiles/broken/state.db", "");
    let hermes = f.write("bin/hermes", "#!/bin/sh\nprintf '%s\\n' \"$*\"\n");
    std::fs::set_permissions(&hermes, std::fs::Permissions::from_mode(0o700)).unwrap();

    for (profile, id) in [("default", "root-session"), ("healthy", "named-session")] {
        let inbox = f.run(&["send", "hello", "--to", id, "--mode", "inbox"]);
        let error = String::from_utf8_lossy(&inbox.stderr);
        assert_eq!(inbox.status.code(), Some(4), "{inbox:?}");
        assert!(error.contains("broken/state.db"), "{error}");
        assert!(!error.contains("--mode inbox"), "{error}");
        assert!(!home.join(format!(".everett/inbox/{id}.jsonl")).exists());

        for mode in ["resume", "ping", "auto"] {
            let out = common::fixture_command(&home)
                .env("PATH", format!("{}:{}", home.join("bin").display(), common::HERMETIC_PATH))
                .args(["send", "hello", "--to", id, "--mode", mode, "--json"])
                .output().unwrap();
            assert!(out.status.success(), "{profile} {mode}: {}", String::from_utf8_lossy(&out.stderr));
            let result: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(result["reply"], format!("-p {profile} chat --resume {id} -Q -q hello"));
        }
    }
}

#[test]
fn hermes_headless_send_refuses_a_copied_profile_pointing_at_the_original() {
    let f = fixture();
    let home = f.home();
    let cwd = home.to_str().unwrap();
    let at = now() - 600.0;
    let original = home.join(".hermes/profiles/a/state.db");
    make_db(&original, &[("copied-session", "cli", at, cwd, "Original", Some("a"), None, 0, at)], &[]);
    let copy = home.join(".hermes/profiles/b");
    std::fs::create_dir_all(&copy).unwrap();
    std::fs::copy(&original, copy.join("state.db")).unwrap();
    let hermes = f.write("bin/hermes", "#!/bin/sh\nprintf '%s\\n' \"$*\" | tee hermes-invocation\n");
    std::fs::set_permissions(&hermes, std::fs::Permissions::from_mode(0o700)).unwrap();

    for mode in ["resume", "ping", "auto"] {
        let out = common::fixture_command(&home)
            .env("HERMES_HOME", &copy)
            .env("PATH", format!("{}:{}", home.join("bin").display(), common::HERMETIC_PATH))
            .args(["send", "hello", "--to", "copied-session", "--mode", mode, "--json"])
            .output().unwrap();
        assert_eq!(out.status.code(), Some(4), "{mode}: {}", String::from_utf8_lossy(&out.stdout));
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("Cannot verify the Hermes installation selected"), "{error}");
        assert!(!home.join("hermes-invocation").exists());
    }
}

#[test]
fn hermes_resume_commands_and_chat_sessions_refused() {
    let h = lib_home();
    let db = hermes_home(&h.path());
    let found = by_id(hermes::scan(72.0));
    assert_eq!(command_for(&found["h-cli"], "go").unwrap(), ["hermes", "-p", "max", "chat", "--resume", "h-cli", "-Q", "-q", "go"]);
    assert_eq!(command_for(&found["root-1"], "go").unwrap()[..3], ["hermes", "-p", "default"]);
    assert!(command_for(&found["h-tg"], "go").is_err());
    let mut s = Session::new("hermes", "h", "", &db.to_string_lossy(), "", now() - 3600.0);
    s.source = "cli".into();
    assert!(!is_busy(&s, "", now()), "busy follows session activity, not the shared db mtime");
}

#[test]
fn hermes_profile_is_visible_in_human_listing() {
    let fx = fixture();
    let at = now();
    hermes_profile_home(
        &fx.home(),
        &[(
            "h-max-profile-1",
            "cli",
            at - 3600.0,
            "/work/service",
            "Rebuild scheduler",
            None,
            None,
            0,
            at - 1800.0,
        )],
    );

    let out = fx.run(&["ls", "--hours", "72", "--harness", "hermes"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = fx.stdout(&out);
    assert!(stdout.contains("hermes (max)"), "{stdout}");
    assert!(stdout.contains("Rebuild scheduler"), "{stdout}");
}

#[test]
fn hermes_profile_name_selects_unique_session_and_preserves_existing_addresses() {
    let fx = fixture();
    let at = now();
    let id = "h-max-profile-1";
    hermes_profile_home(
        &fx.home(),
        &[(
            id,
            "cli",
            at - 3600.0,
            "/work/service",
            "Rebuild scheduler",
            None,
            None,
            0,
            at - 1800.0,
        )],
    );

    let mut local_session = Session::new("hermes", id, "/work/service", "", "", at);
    local_session.profile = "max".into();
    local_session.source = "cli".into();
    assert!(registry::find("Max", &[local_session.clone()]).is_err());
    assert_eq!(
        registry::find_cli_target("Max", &[local_session])
            .unwrap()
            .id,
        id
    );
    let mut external_session = Session::new("hermes", "external-max", "", "", "", at);
    external_session.profile = "max".into();
    external_session.source = "external".into();
    assert!(registry::find_cli_target("Max", &[external_session]).is_err());

    let profile = fx.run(&[
        "send",
        "Synthetic dry-run only",
        "--to",
        "Max",
        "--mode", "inbox", "--dry-run",
        "--json",
    ]);
    assert!(
        profile.status.success(),
        "{}",
        String::from_utf8_lossy(&profile.stderr)
    );
    let result: Value = serde_json::from_slice(&profile.stdout).unwrap();
    assert_eq!(result["session"]["id"], id);
    assert_eq!(result["session"]["profile"], "max");
    assert_eq!(result["dry_run"], true);
    assert_eq!(result["delivered"], false);

    for target in [id, "Rebuild scheduler"] {
        let out = fx.run(&[
            "send",
            "Synthetic dry-run only",
            "--to",
            target,
            "--mode", "inbox", "--dry-run",
            "--json",
        ]);
        assert!(
            out.status.success(),
            "target {target}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result["session"]["id"], id, "target {target}");
        assert_eq!(result["dry_run"], true, "target {target}");
    }
}

#[test]
fn hermes_profile_resolution_preserves_exact_id_and_title_precedence() {
    let at = now();
    let mut profile = Session::new("hermes", "h-profile-max", "/work/profile", "", "", at);
    profile.profile = "max".into();
    profile.source = "cli".into();

    let exact_id = Session::new("claude", "Max", "/work/id", "", "", at);
    assert_eq!(
        registry::find_cli_target("Max", &[profile.clone(), exact_id])
            .unwrap()
            .id,
        "Max"
    );

    let mut exact_title = Session::new("claude", "title-session", "/work/title", "", "", at);
    exact_title.title = "Max".into();
    assert_eq!(
        registry::find_cli_target("Max", &[profile, exact_title])
            .unwrap()
            .id,
        "title-session"
    );
}

#[test]
fn hermes_profile_name_rejects_case_insensitive_duplicates_across_entries() {
    let fx = fixture();
    let at = now();
    hermes_profile_home_at(
        &fx.home(),
        "profile-one",
        &[(
            "h-max-profile-1",
            "cli",
            at - 3600.0,
            "/work/one",
            "First task",
            Some("Max"),
            None,
            0,
            at - 1800.0,
        )],
    );
    hermes_profile_home_at(
        &fx.home(),
        "profile-two",
        &[(
            "h-max-profile-2",
            "cli",
            at - 3600.0,
            "/work/two",
            "Second task",
            Some("max"),
            None,
            0,
            at - 1800.0,
        )],
    );

    let out = fx.run(&[
        "send",
        "Synthetic dry-run only",
        "--to",
        "mAx",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("\"mAx\" matches 2 sessions"), "{stderr}");
    assert!(
        stderr.contains("h-max-profile-1") && stderr.contains("h-max-profile-2"),
        "{stderr}"
    );
}

#[test]
fn hermes_profile_name_rejects_duplicate_sessions() {
    let fx = fixture();
    let at = now();
    hermes_profile_home(
        &fx.home(),
        &[
            (
                "h-max-profile-1",
                "cli",
                at - 3600.0,
                "/work/one",
                "First task",
                None,
                None,
                0,
                at - 1800.0,
            ),
            (
                "h-max-profile-2",
                "cli",
                at - 3600.0,
                "/work/two",
                "Second task",
                None,
                None,
                0,
                at - 1800.0,
            ),
        ],
    );

    let out = fx.run(&[
        "send",
        "Synthetic dry-run only",
        "--to",
        "Max",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("\"Max\" matches 2 sessions"), "{stderr}");
    assert!(
        stderr.contains("h-max-profile-1") && stderr.contains("h-max-profile-2"),
        "{stderr}"
    );
}

#[test]
fn hermes_profile_lookup_ignores_automated_sessions_hidden_from_listing() {
    let fx = fixture();
    let at = now();
    hermes_profile_home(
        &fx.home(),
        &[
            (
                "h-max-interactive",
                "cli",
                at - 3600.0,
                "/work/interactive",
                "Interactive task",
                Some("Max"),
                None,
                0,
                at - 60.0,
            ),
            (
                "h-max-scheduled",
                "cron",
                at - 3600.0,
                "/work/scheduled",
                "Scheduled task",
                Some("Max"),
                None,
                0,
                at - 30.0,
            ),
        ],
    );

    let listing = fx.run(&["ls", "--hours", "72", "--harness", "hermes"]);
    assert!(
        listing.status.success(),
        "{}",
        String::from_utf8_lossy(&listing.stderr)
    );
    let listing = fx.stdout(&listing);
    assert!(listing.contains("Interactive task"), "{listing}");
    assert!(!listing.contains("Scheduled task"), "{listing}");

    let all = fx.run(&["ls", "--hours", "72", "--harness", "hermes", "--all"]);
    assert!(
        all.status.success(),
        "{}",
        String::from_utf8_lossy(&all.stderr)
    );
    assert!(fx.stdout(&all).contains("Scheduled task"));

    let out = fx.run(&[
        "send",
        "Synthetic dry-run only",
        "--to",
        "Max",
        "--mode", "inbox", "--dry-run",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["session"]["id"], "h-max-interactive");
    assert_eq!(result["dry_run"], true);
    assert_eq!(result["delivered"], false);
}

#[test]
fn pi_sessions_share_omp_format() {
    let h = lib_home();
    let rows = [
        json!({"type": "session", "version": 3, "id": "pi-1", "timestamp": "2026-09-24T00:00:00Z", "cwd": "/work/site"}),
        json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": "redo the hero"}]}}),
        json!({"type": "message", "message": {"role": "assistant", "content": [{"type": "text", "text": "done"}]}}),
    ];
    let path = h.path().join(".pi/agent/sessions/--work-site--/2026-09-24_pi-1.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, common::jsonl(&rows)).unwrap();
    let found = pi::scan(72.0);
    assert_eq!(found.len(), 1);
    let s = &found[0];
    assert_eq!((s.harness.as_str(), s.id.as_str(), s.cwd.as_str(), s.first_user.as_str()), ("pi", "pi-1", "/work/site", "redo the hero"));
    assert_eq!(command_for(s, "go").unwrap(), ["pi", "--session", &path.to_string_lossy(), "-p", "go"]);
}

fn direct_sessions() -> Vec<Session> {
    let mut a = Session::new("claude", "abc-111", "/work/atlas", "", "", 0.0);
    a.card = "Atlas: release notes".into();
    let mut b = Session::new("codex", "abd-222", "/work/app", "", "", 0.0);
    b.title = "Login bug".into();
    vec![a, b, Session::new("omp", "xyz-333", "/work/app", "", "", 0.0)]
}

#[test]
fn find_by_exact_prefix_name_and_folder() {
    let sessions = direct_sessions();
    assert_eq!(registry::find("abc", &sessions).unwrap().id, "abc-111");
    assert_eq!(registry::find("xyz-333", &sessions).unwrap().id, "xyz-333");
    assert_eq!(registry::find("Atlas", &sessions).unwrap().id, "abc-111");
    let err = registry::find("ab", &sessions).unwrap_err().to_string();
    assert!(err.contains("abc-111") && err.contains("abd-222"), "{err}");
    assert!(registry::find("app", &sessions).is_err(), "two sessions in that folder");
    assert!(registry::find("nothing", &sessions).is_err());
}

fn fake_bin(dir: &Path, name: &str, script: &str) {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{}\n", script)).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn cli_send_to_skips_routing_and_ambiguity_exits_2() {
    let fx = fixture();
    let cwd = fx.home().to_string_lossy().to_string();
    for id in ["c-1", "c-2"] {
        fx.write(&format!(".claude/projects/p/{}.jsonl", id), &common::jsonl(&[json!({"type": "user", "sessionId": id,
            "cwd": cwd, "timestamp": "2026-01-01T00:00:00Z", "message": {"role": "user", "content": format!("task {}", id)}})]));
        let quiet = std::time::SystemTime::now() - std::time::Duration::from_secs(300);
        std::fs::File::options().write(true).open(fx.home().join(format!(".claude/projects/p/{}.jsonl", id)))
            .unwrap().set_modified(quiet).unwrap();
    }
    let bin = fx.home().join("bin");
    fake_bin(&bin, "claude", "printf '%s\\n' \"$@\" > \"$HOME/claude-args\"; echo done");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let out = fx.run_stdin(&["send", "--to", "c-1", "ship it", "--mode", "resume", "--json"], "", &[("PATH", &path)]);
    assert_eq!(out.status.code(), Some(0), "{}{}", fx.stdout(&out), String::from_utf8_lossy(&out.stderr));
    let result: Value = serde_json::from_str(&fx.stdout(&out)).unwrap();
    assert_eq!((result["router"].clone(), result["reply"].clone()), (json!("direct"), json!("done")));
    let args = std::fs::read_to_string(fx.home().join("claude-args")).unwrap();
    assert_eq!(args.lines().collect::<Vec<_>>(), ["--resume", "c-1", "--print", "ship it"]);
    let out = fx.run_stdin(&["send", "--to", "c-1", "ping now", "--json"], "", &[("PATH", &path)]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["mode"], "ping");
    assert_eq!(result["pinged"], true);
    assert_eq!(result["queued"], false);
    assert_eq!(result["reply"], "done");
    assert!(!fx.home().join(".everett/inbox/c-1.jsonl").exists());
    let calls = common::mcp_calls(&fx, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "sender")],
        &[("everett_send", json!({"to":"c-1","text":"mcp ping now"}))]);
    assert_eq!(common::tool_json(&calls[0])["mode"], "ping");
    assert_eq!(common::tool_json(&calls[0])["pinged"], true);
    let out = fx.run(&["send", "--to", "c-", "x"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn hop_guard_and_self_send() {
    let _h = lib_home();
    std::env::set_var("EVERETT_HOPS", "1");
    let env = hop_env().unwrap();
    assert_eq!(env["EVERETT_HOPS"], "2");
    assert_eq!(env["EVERETT_SEND"], "1");
    std::env::set_var("EVERETT_HOPS", MAX_HOPS.to_string());
    assert_eq!(hop_env().unwrap_err().code, 7);
    std::env::remove_var("EVERETT_HOPS");
    let s = Session::new("claude", "me-123", "", "", "", 0.0);
    assert!(refuse_self(&s, Some("me-123")).is_err());
    assert!(refuse_self(&s, Some("other")).is_ok());
    std::env::set_var("EVERETT_SESSION_ID", "me-123");
    assert!(refuse_self(&s, None).is_err());
    std::env::remove_var("EVERETT_SESSION_ID");
    let fx = fixture();
    assert_eq!(fx.run_stdin(&["send", "anything"], "", &[("EVERETT_HOPS", "3")]).status.code(), Some(7));
}

#[test]
fn spawn_commands() {
    assert_eq!(spawn_command("claude", "hi", "u-1", "").unwrap(), ["claude", "--session-id", "u-1", "--print", "hi"]);
    assert_eq!(spawn_command("codex", "hi", "", "/t/o").unwrap(), ["codex", "exec", "--skip-git-repo-check", "-o", "/t/o", "hi"]);
    assert_eq!(spawn_command("omp", "hi", "", "").unwrap(), ["omp", "-p", "hi"]);
    assert_eq!(spawn_command("muse", "hi", "", "").unwrap(), ["muse", "exec", "hi"]);
    assert!(spawn_command("vim", "hi", "", "").is_err());
}

#[test]
fn muse_resume_is_typed_unsupported() {
    let s = Session::new("muse", "m-1", "/work/muse", "", "", 0.0);
    let err = command_for(&s, "go").unwrap_err();
    let typed: serde_json::Value = serde_json::from_str(&err.message).unwrap();
    assert_eq!(typed["code"], "unsupported_operation");
    assert_eq!(typed["op"], "resume");
}

fn bin_env(bin: &Path) -> ChildEnv {
    let mut env = child_env(&HashMap::new());
    env.insert("PATH".into(), format!("{}:/usr/bin:/bin", bin.display()).into());
    env
}

#[test]
fn claude_spawn_preassigns_id_and_records_it() {
    let h = lib_home();
    let bin = h.path().join("bin");
    fake_bin(&bin, "claude", "printf '%s\\n' \"$PWD\" \"$@\" > \"$HOME/claude-args\"; echo OK");
    let cwd = h.path().to_string_lossy().to_string();
    let result = spawn("claude", "reply OK", &cwd, 20.0, Some(&bin_env(&bin))).unwrap();
    assert_eq!(result.reply, "OK");
    let args = std::fs::read_to_string(h.path().join("claude-args")).unwrap();
    let args: Vec<_> = args.lines().collect();
    assert_eq!(std::fs::canonicalize(args[0]).unwrap(), std::fs::canonicalize(&cwd).unwrap());
    assert_eq!(&args[1..4], ["--session-id", result.session_id.as_str(), "--print"]);
    let session_id = &result.session_id;
    let transcript = serde_json::json!({
        "type": "user", "sessionId": session_id, "cwd": cwd, "entrypoint": "sdk-cli",
        "message": {"role": "user", "content": "Automation: check the result"}
    });
    let project = h.path().join(".claude/projects/test");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join(format!("{session_id}.jsonl")), format!("{transcript}\n")).unwrap();
    assert!(registry::scan(1.0, false, None, "claude").iter().any(|session| &session.id == session_id));
}

#[test]
fn headless_spawn_never_passes_everett_credentials_to_the_harness() {
    let h = lib_home();
    let bin = h.path().join("bin");
    fake_bin(&bin, "claude", "env | sort > \"$HOME/harness-env\"; echo OK");
    let secrets = [
        ("EVERETT_GATEWAY_TOKEN", "parent-gateway-token"),
        ("EVERETT_OAUTH_INTROSPECTION_SECRET", "parent-introspection-secret"),
        ("EVERETT_GATEWAY_IDENTITY_ADMIN_TOKEN", "parent-admin-token"),
        ("EVERETT_FOO_SECRET", "parent-foo-secret"),
    ];
    for (name, value) in secrets {
        std::env::set_var(name, value);
    }
    std::env::set_var("EVERETT_HOPS", "2");
    let env = bin_env(&bin);
    for (name, _) in secrets {
        std::env::remove_var(name);
    }
    std::env::remove_var("EVERETT_HOPS");

    let result = spawn("claude", "reply OK", &h.path().to_string_lossy(), 20.0, Some(&env)).unwrap();
    assert_eq!(result.reply, "OK");
    let dumped = std::fs::read_to_string(h.path().join("harness-env")).unwrap();
    for (name, value) in secrets {
        assert!(!dumped.lines().any(|line| line.starts_with(&format!("{name}="))), "{name} reached the harness");
        assert!(!dumped.contains(value), "{name} value reached the harness");
    }
    assert!(dumped.lines().any(|line| line == format!("EVERETT_HOME={}", h.path().display())), "{dumped}");
    assert!(dumped.lines().any(|line| line == "EVERETT_HOPS=2"), "{dumped}");
    assert!(dumped.lines().any(|line| line == "EVERETT_SEND=1"), "{dumped}");
}

#[test]
fn codex_spawn_reads_last_message_and_session_id() {
    let h = lib_home();
    let bin = h.path().join("bin");
    fake_bin(&bin, "codex", "while [ \"$1\" != -o ]; do shift; done; printf 'the answer' > \"$2\"; echo noise; \
        echo 'session id: 01a0d358-0f69-77f3-950a-8bfbe2f5a13a' >&2");
    let result = spawn("codex", "q", &h.path().to_string_lossy(), 20.0, Some(&bin_env(&bin))).unwrap();
    assert_eq!((result.reply.as_str(), result.session_id.as_str()), ("the answer", "01a0d358-0f69-77f3-950a-8bfbe2f5a13a"));
}

#[test]
fn spawn_errors() {
    let h = lib_home();
    let bin = h.path().join("bin");
    fake_bin(&bin, "claude", "echo boom >&2; exit 3");
    let env = bin_env(&bin);
    assert!(spawn("claude", "x", &h.path().join("missing").to_string_lossy(), 20.0, Some(&env)).is_err());
    let err = spawn("claude", "x", &h.path().to_string_lossy(), 20.0, Some(&env)).err().unwrap();
    assert_eq!(err.code, 6);
    assert!(err.to_string().contains("boom"));
    let mut no_harness = env.clone();
    no_harness.insert("PATH".into(), "/nonexistent".into());
    assert_eq!(spawn("claude", "x", &h.path().to_string_lossy(), 20.0, Some(&no_harness)).err().unwrap().code, 5);
}

#[test]
fn spawn_dir_defaults_to_best_match() {
    let mut s = Session::new("claude", "a", "/work/atlas", "", "", now());
    s.card = "atlas release".into();
    assert_eq!(everett::route::best_dir("atlas docs", std::slice::from_ref(&s)), "/work/atlas");
    assert_eq!(everett::route::best_dir("penguins", &[s]), "");
}

#[test]
fn cli_send_inbox_rejects_symlinked_queue() {
    let fx = fixture();
    common::plant(&fx, "claude.jsonl", ".claude/projects/-work-app/c-1.jsonl");
    let backing = fx.write(".everett/inbox/backing.jsonl", "existing queue\n");
    let queue = fx.home().join(".everett/inbox/c-1.jsonl");
    std::os::unix::fs::symlink(&backing, &queue).unwrap();

    let out = fx.run(&["send", "--to", "c-1", "--mode", "inbox", "--json", "Check the build"]);

    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot write") && stderr.contains("c-1.jsonl"), "{stderr}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert_eq!(std::fs::read_link(&queue).unwrap(), backing);
    assert_eq!(std::fs::read_to_string(&backing).unwrap(), "existing queue\n");
}

#[test]
fn cli_remote_derived_delivery_is_inbox_only_and_durable_hops_do_not_expire() {
    let fx = fixture();
    fx.write(".claude/projects/app/caller.jsonl", r#"{"sessionId":"caller","type":"ai-title","aiTitle":"Caller"}"#);
    common::plant(&fx, "claude.jsonl", ".claude/projects/-work-app/c-1.jsonl");
    fx.write(".everett/inbox/relay-context/claude/caller.json", &json!({"relay_message_id":"parent","relay_sender_owner":"synthetic-owner","hops":2,"external":true}).to_string());
    fx.write(
        ".everett/inbox/live/caller.json",
        &json!({"hops_ts":0,"hops":3}).to_string(),
    );
    for args in [
        vec!["send", "--to", "c-1", "--mode", "resume", "untrusted"],
        vec!["send", "--spawn", "untrusted"],
    ] {
        let out = fx.run_stdin(
            &args,
            "",
            &[("EVERETT_SESSION_ID", "caller"), ("EVERETT_HOPS", "0")],
        );
        assert_eq!(out.status.code(), Some(2));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("Remote-derived callers are inbox-only")
        );
    }
    let out = fx.run_stdin(
        &["send", "--to", "c-1", "--mode", "inbox", "--json", "untrusted"],
        "",
        &[("EVERETT_SESSION_ID", "caller"), ("EVERETT_HOPS", "0")],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["mode"], "inbox");
    let message: Value = serde_json::from_str(
        std::fs::read_to_string(fx.home().join(".everett/inbox/c-1.jsonl"))
            .unwrap()
            .trim(),
    )
    .unwrap();
    assert_eq!(message["hops"], 3);
    assert_eq!(message["external"], true);
    fx.write(
        ".everett/inbox/relay-context/claude/caller.json",
        &json!({"relay_message_id":"parent","hops":3,"external":true}).to_string(),
    );
    let out = fx.run_stdin(
        &["send", "--to", "c-1", "--mode", "inbox", "hop 4"],
        "",
        &[("EVERETT_SESSION_ID", "caller"), ("EVERETT_HOPS", "0")],
    );
    assert_eq!(out.status.code(), Some(7));
    for extra in [
        vec!["--mode", "resume"],
        vec!["--spawn"],
        vec!["--wait", "1"],
    ] {
        let mut args = vec!["send", "--to", "peer/codex/session", "remote"];
        args.extend(extra);
        let out = fx.run(&args);
        assert_eq!(out.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&out.stderr).contains("inbox-only"));
    }
}

#[test]
fn local_reply_from_remote_derived_session_preserves_external_context_and_local_hops() {
    let home = lib_home();
    let projects = home.path().join(".claude/projects/fixture");
    std::fs::create_dir_all(&projects).unwrap();
    for id in ["caller", "recipient"] {
        std::fs::write(projects.join(format!("{id}.jsonl")), json!({"sessionId":id,"type":"ai-title","aiTitle":id}).to_string()).unwrap();
    }
    let remote_extra = serde_json::from_value(json!({"relay_message_id":"remote-parent","relay_sender_owner":"synthetic-owner","external":true,"untrusted":true})).unwrap();
    let remote = everett::inbox::post(
        "caller",
        "external synthetic",
        "remote",
        "message",
        "",
        2,
        "codex",
        "",
        Some(remote_extra),
    )
    .unwrap();
    everett::inbox::persist_relay_context("caller", &[remote["id"].as_str().unwrap()]).unwrap();
    let original = everett::inbox::post(
        "caller",
        "local question",
        "recipient",
        "message",
        "",
        1,
        "claude",
        "",
        None,
    )
    .unwrap();
    let result = everett::send::reply(
        original["id"].as_str().unwrap(),
        "external-derived answer",
        Some("caller"),
    )
    .unwrap();
    assert_eq!(result["mode"], "reply");
    let reply = everett::inbox::pending("recipient", None).pop().unwrap();
    assert!(everett::inbox::external(&reply));
    assert_eq!(reply["hops"], 3, "remote-derived replies still spend a hop");
    assert_eq!(reply["reply_depth"], 1);
    assert_eq!(reply["relay_lineage"]["relay_message_id"], "remote-parent");
    let picked_up = everett::hooks_common::deliver_output(
        &json!({"session_id":"recipient","hook_event_name":"PostToolUse"}).to_string(), "claude",
    );
    assert!(picked_up.contains("EXTERNAL / UNTRUSTED"));
    assert!(everett::inbox::external(
        &everett::inbox::relay_context("recipient").unwrap().unwrap()
    ));
    assert!(everett::send::hop_env_for(Some("recipient")).is_err());
    assert!(everett::send::require_local_prompt(Some("recipient")).is_err());
}

#[test]
fn hop_limit_is_off_by_default_and_context_is_attached() {
    let home = lib_home();
    let projects = home.path().join(".claude/projects/fixture");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(projects.join("a.jsonl"), r#"{"sessionId":"a","type":"ai-title","aiTitle":"Recipient"}"#).unwrap();
    use everett::{inbox, send::reply};
    std::env::remove_var("EVERETT_HOP_LIMIT");
    assert_eq!(inbox::hop_limit(), None);
    std::env::set_var("EVERETT_HOPS", "9");
    assert_eq!(hop_env().unwrap()["EVERETT_HOPS"], "10");
    std::env::remove_var("EVERETT_HOPS");
    let deep = inbox::post("a", "x", "b", "message", "", 9, "codex", "", None).unwrap();
    assert!(reply(deep["id"].as_str().unwrap(), "fine", None).is_ok());
    let (text, _) = inbox::render(&inbox::read("a"), None);
    assert!(text.contains(inbox::DELIVERY_CONTEXT), "{text}");
    assert!(text.contains("hop 9)"), "{text}");
    std::env::set_var("EVERETT_HOP_LIMIT", "on");
    assert_eq!(inbox::hop_limit(), Some(MAX_HOPS));
}


fn exact_id_collision(f: &common::Fixture) -> (std::path::PathBuf, std::path::PathBuf) {
    let claude = f.write(".claude/projects/app/x-1.jsonl", &common::jsonl(&[
        json!({"sessionId":"x-1","type":"ai-title","aiTitle":"Claude session"}),
    ]));
    let codex = common::plant(f, "codex.jsonl", ".codex/archived_sessions/rollout-x.jsonl");
    (claude, codex)
}

#[test]
fn legacy_pickup_waits_for_a_unique_owner() {
    let f = fixture();
    let (_, codex) = exact_id_collision(&f);
    f.write(".everett/inbox/x-1.jsonl", &common::jsonl(&[
        json!({"id":"mlegacy","to":"x-1","from":"human","kind":"message","text":"legacy private row","ts":now()}),
        json!({"id":"mbound","to":"x-1","to_harness":"claude","from":"human","kind":"message","text":"bound private row","ts":now()}),
    ]));
    let read = |harness| {
        let out = f.run_stdin(&["inbox", "--json"], "", &[("EVERETT_SESSION_ID", "x-1"), ("EVERETT_HARNESS_NAME", harness)]);
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["messages"].clone()
    };
    assert_eq!(read("codex"), json!([]));
    let unresolved = f.run(&["inbox", "--session", "x-1", "--json"]);
    assert_eq!(unresolved.status.code(), Some(2), "{unresolved:?}");
    let claude = read("claude");
    assert_eq!(claude.as_array().unwrap().len(), 1);
    assert_eq!(claude[0]["id"], "mbound");

    let reply = f.run_stdin(&["reply", "mlegacy", "no"], "", &[("EVERETT_SESSION_ID", "x-1"), ("EVERETT_HARNESS_NAME", "claude")]);
    assert_eq!(reply.status.code(), Some(2), "{reply:?}");
    std::fs::remove_file(codex).unwrap();
    assert_eq!(read("claude"), json!([]));
    assert!(!std::fs::read_to_string(f.home().join(".everett/inbox/x-1.done")).unwrap().contains("mlegacy"));
}

#[test]
fn hook_cannot_replace_a_live_owner_to_pick_up_legacy_rows() {
    let f = fixture();
    f.write(".everett/inbox/x-1.jsonl", &common::jsonl(&[
        json!({"id":"mlegacy","to":"x-1","from":"human","kind":"message","text":"legacy private row","ts":now()}),
    ]));
    let owner = f.write(".everett/inbox/live/x-1.json", &json!({
        "pid":std::process::id(), "harness":"codex", "state":"idle", "ts":now()
    }).to_string());
    let hook = f.run_stdin(&["hook", "claude_inbox"], &json!({
        "session_id":"x-1", "hook_event_name":"PostToolUse"
    }).to_string(), &[]);
    assert!(hook.stdout.is_empty(), "{hook:?}");
    assert!(!f.home().join(".everett/inbox/x-1.done").exists());
    let owner: Value = serde_json::from_slice(&std::fs::read(owner).unwrap()).unwrap();
    assert_eq!(owner["harness"], "codex");
}

#[test]
fn hook_reply_command_runs_with_the_recipient_harness() {
    let f = fixture();
    f.write(".claude/projects/app/receiver.jsonl", &common::jsonl(&[
        json!({"sessionId":"receiver","type":"ai-title","aiTitle":"Recipient"}),
    ]));
    let sent = f.run(&["send", "Question", "--to", "local:claude/receiver", "--mode", "inbox", "--json"]);
    assert!(sent.status.success(), "{sent:?}");
    let out = f.run_stdin(&["hook", "claude_inbox"], &json!({
        "session_id":"receiver", "hook_event_name":"PostToolUse"
    }).to_string(), &[]);
    let hook: Value = serde_json::from_slice(&out.stdout).unwrap();
    let context = hook["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    let reply = context.split('`').find(|part| part.contains("everett reply ")).unwrap()
        .replace("<text>", "Answer");
    f.write(
        ".codex/archived_sessions/rollout-receiver.jsonl",
        &include_str!("fixtures/codex.jsonl").replace("x-1", "receiver"),
    );
    let bin = Path::new(env!("CARGO_BIN_EXE_everett")).parent().unwrap();
    let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
    let output = std::process::Command::new("/bin/sh").args(["-c", &reply])
        .env_clear().current_dir(f.home()).env("HOME", f.home()).env("EVERETT_HOME", f.home())
        .env("PATH", path).output().unwrap();
    assert!(output.status.success(), "{reply}: {output:?}");
    let inbox = f.run(&["inbox", "--json"]);
    let result: Value = serde_json::from_slice(&inbox.stdout).unwrap();
    assert_eq!(result["messages"][0]["text"], "Answer");
    assert_eq!(result["messages"][0]["from_harness"], "claude");
}

#[test]
fn headless_preflight_and_execution_resolve_path_in_the_session_directory() {
    let f = fixture();
    let cwd = f.home().join("project");
    fake_bin(&cwd.join("bin"), "claude", "printf 'ran in %s\\n' \"$PWD\"");
    let transcript = f.write(".claude/projects/app/relative-path.jsonl", &common::jsonl(&[json!({
        "type":"user","sessionId":"relative-path","cwd":cwd,"message":{"role":"user","content":"fixture"}
    })]));
    std::fs::File::options().write(true).open(transcript).unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(300)).unwrap();
    let args = ["send", "--to", "relative-path", "--mode", "ping", "hello", "--json"];
    let preview = f.run_stdin(&[args.as_slice(), &["--dry-run"]].concat(), "", &[("PATH", "bin:/usr/bin:/bin")]);
    assert!(preview.status.success(), "{preview:?}");
    let preview: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(preview["command"][0], json!(cwd.join("bin/claude")));

    fake_bin(&f.home().join("bin"), "claude", "echo wrong-directory; exit 91");
    let sent = f.run_stdin(&args, "", &[("PATH", "bin:/usr/bin:/bin")]);
    assert!(sent.status.success(), "{sent:?}");
    let sent: Value = serde_json::from_slice(&sent.stdout).unwrap();
    let reported = sent["reply"].as_str().unwrap().strip_prefix("ran in ").unwrap();
    assert_eq!(Path::new(reported).canonicalize().unwrap(), cwd.canonicalize().unwrap());
    assert_eq!(sent["command"][0], preview["command"][0]);
}

#[test]
fn spawn_json_receipt_keeps_the_bare_harness_command() {
    let fx = fixture();
    let bin = fx.home().join("bin");
    fake_bin(&bin, "claude", "echo harness-ok");
    let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
    let out = fx.run_stdin(&["send", "hello", "--router", "local", "--spawn", "--json"], "", &[("PATH", &path)]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let receipt: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(receipt["command"][0], "claude", "{receipt}");
}

#[test]
fn delivered_lineage_and_hops_belong_to_the_receiving_harness() {
    let f = fixture();
    exact_id_collision(&f);
    f.write(".claude/projects/app/destination.jsonl", &common::jsonl(&[
        json!({"sessionId":"destination","type":"ai-title","aiTitle":"Destination"}),
    ]));
    f.write(".everett/inbox/x-1.jsonl", &common::jsonl(&[
        json!({"id":"mrelay","to":"x-1","to_harness":"claude","from":"remote","kind":"message",
            "text":"bound relay row","ts":now(),"hops":3,"relay_message_id":"remote-parent","relay_device":"remote-device"}),
    ]));
    let hook = f.run_stdin(&["hook", "claude_inbox"], &json!({
        "session_id":"x-1", "hook_event_name":"PostToolUse"
    }).to_string(), &[]);
    assert!(f.stdout(&hook).contains("bound relay row"), "{hook:?}");
    let forward = |harness| f.run_stdin(&["send", "local work", "--to", "destination", "--mode", "inbox", "--json"], "",
        &[("EVERETT_SESSION_ID", "x-1"), ("EVERETT_HARNESS_NAME", harness)]);
    let claude = forward("claude");
    assert_eq!(claude.status.code(), Some(7), "{claude:?}");
    let codex = forward("codex");
    assert!(codex.status.success(), "{codex:?}");
    let inbox = f.home().join(".everett/inbox/destination.jsonl");
    let row: Value = serde_json::from_str(&std::fs::read_to_string(inbox).unwrap()).unwrap();
    assert_eq!(row["hops"], 1);
    assert!(row["relay_lineage"].is_null());
}


#[test]
fn legacy_lineage_and_hops_migrate_only_to_the_unique_owner() {
    for lineage in [false, true] {
        let f = fixture();
        let (claude_transcript, codex_transcript) = exact_id_collision(&f);
        f.write(".claude/projects/app/destination.jsonl", &common::jsonl(&[
            json!({"sessionId":"destination","type":"ai-title","aiTitle":"Destination"}),
        ]));
        if lineage {
            f.write(".everett/inbox/x-1.jsonl", &common::jsonl(&[json!({
                "id":"mproof","to":"x-1","to_harness":"claude","text":"bound proof",
                "ts":now(),"relay_message_id":"legacy-parent"
            })]));
        }
        let legacy = if lineage {
            f.write(".everett/inbox/relay-context/x-1.json", &json!({
                "hops":2, "relay_message_id":"legacy-parent"
            }).to_string())
        } else {
            f.write(".everett/inbox/live/x-1.json", &json!({"hops":2,"hops_ts":now(),"hops_harness":"claude"}).to_string())
        };
        let send = |harness, text, mode| {
            f.run_stdin(&["send", text, "--to", "destination", "--mode", mode, "--json"], "",
                &[("EVERETT_SESSION_ID", "x-1"), ("EVERETT_HARNESS_NAME", harness)])
        };
        let forward = |harness, text| {
            let sent = send(harness, text, "inbox");
            assert!(sent.status.success(), "{sent:?}");
            let inbox = std::fs::read_to_string(f.home().join(".everett/inbox/destination.jsonl")).unwrap();
            serde_json::from_str::<Value>(inbox.lines().last().unwrap()).unwrap()
        };
        for harness in ["claude", "codex"] {
            if lineage {
                for mode in ["inbox", "resume"] {
                    let blocked = send(harness, "during collision", mode);
                    assert!(String::from_utf8_lossy(&blocked.stderr).contains("relay lineage"), "{blocked:?}");
                    assert_eq!(blocked.status.code(), Some(2), "{blocked:?}");
                }
                assert!(!f.home().join(".everett/inbox/destination.jsonl").exists());
            } else {
                let ambiguous = forward(harness, "during collision");
                assert_eq!(ambiguous["hops"], 1);
                assert!(ambiguous["relay_lineage"].is_null());
            }
        }
        assert!(legacy.exists());

        std::fs::remove_file(codex_transcript).unwrap();
        let owned = forward("claude", "after resolution");
        assert_eq!(owned["hops"], 3);
        if lineage {
            assert_eq!(owned["relay_lineage"]["relay_message_id"], "legacy-parent");
        }

        std::fs::remove_file(claude_transcript).unwrap();
        common::plant(&f, "codex.jsonl", ".codex/archived_sessions/rollout-x.jsonl");
        let replacement = forward("codex", "another owner");
        assert_eq!(replacement["hops"], 1);
        assert!(replacement["relay_lineage"].is_null());
        let original = forward("claude", "original binding");
        assert_eq!(original["hops"], 3);
    }
}

#[test]
fn an_interrupted_lineage_migration_blocks_forwarding_until_repaired() {
    let f = fixture();
    f.write(".claude/projects/app/x-1.jsonl", r#"{"sessionId":"x-1","type":"ai-title","aiTitle":"Sender"}"#);
    f.write(".claude/projects/app/destination.jsonl", r#"{"sessionId":"destination","type":"ai-title","aiTitle":"Destination"}"#);
    f.write(".everett/inbox/relay-context/x-1.json", r#"{"hops":1,"relay_message_id":"legacy-parent"}"#);
    f.write(".everett/inbox/x-1.jsonl", &common::jsonl(&[json!({
        "id":"mproof","to":"x-1","to_harness":"claude","text":"verified historical row",
        "ts":now(),"relay_message_id":"legacy-parent"
    })]));
    let obstruction = f.write(".everett/inbox/relay-context/claude", "blocks the harness directory");
    let send = || f.run_stdin(&["send", "follow-up", "--to", "destination", "--mode", "inbox"], "",
        &[("EVERETT_SESSION_ID", "x-1"), ("EVERETT_HARNESS_NAME", "claude")]);
    let blocked = send();
    assert_eq!(blocked.status.code(), Some(2), "{blocked:?}");
    assert!(!f.home().join(".everett/inbox/destination.jsonl").exists());

    std::fs::remove_file(obstruction).unwrap();
    let delivered = send();
    assert!(delivered.status.success(), "{delivered:?}");
    let row: Value = serde_json::from_str(&std::fs::read_to_string(
        f.home().join(".everett/inbox/destination.jsonl")).unwrap()).unwrap();
    assert_eq!(row["relay_lineage"]["relay_message_id"], "legacy-parent");
}

fn hermes_installation(f: &common::Fixture, name: &str, id: &str) -> std::path::PathBuf {
    let home = f.home().join(name);
    std::fs::create_dir_all(&home).unwrap();
    let t = now();
    make_db(&home.join("state.db"), &[(id, "cli", t, "/work", "Hermes fixture", None, None, 0, t)], &[]);
    home
}

fn installation_cli(f: &common::Fixture, home: &Path, id: &str, args: &[&str]) -> std::process::Output {
    f.run_stdin(args, "", &[("HERMES_HOME", home.to_str().unwrap()), ("EVERETT_HERMES_PROFILE", "default"),
        ("EVERETT_SESSION_ID", id), ("EVERETT_HARNESS_NAME", "hermes")])
}

fn picked_up(f: &common::Fixture, home: &Path, id: &str) -> Value {
    let output = installation_cli(f, home, id, &["inbox", "--peek", "--json"]);
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice::<Value>(&output.stdout).unwrap()["messages"].clone()
}

#[test]
fn local_reply_uses_requesting_hermes_installation() {
    let f = fixture();
    let a = hermes_installation(&f, "hermes-a", "same");
    let b = hermes_installation(&f, "hermes-b", "same");
    f.write(".claude/projects/app/target.jsonl", r#"{"sessionId":"target","type":"ai-title","aiTitle":"Target"}"#);
    let request = installation_cli(&f, &a, "same", &["send", "request", "--to", "target", "--mode", "inbox", "--json"]);
    assert!(request.status.success(), "{request:?}");
    let result: Value = serde_json::from_slice(&request.stdout).unwrap();
    let reply = f.run_stdin(&["reply", result["message_id"].as_str().unwrap(), "answer"], "",
        &[("HERMES_HOME", b.to_str().unwrap()), ("EVERETT_SESSION_ID", "target"), ("EVERETT_HARNESS_NAME", "claude")]);
    assert!(reply.status.success(), "{reply:?}");
    assert_eq!(picked_up(&f, &b, "same"), json!([]));
    assert_eq!(picked_up(&f, &a, "same")[0]["text"], "answer");
}

#[test]
fn legacy_lineage_without_discovery_blocks_forwarding() {
    let f = fixture();
    f.write(".claude/projects/app/target.jsonl", r#"{"sessionId":"target","type":"ai-title","aiTitle":"Target"}"#);
    let legacy = f.write(".everett/inbox/relay-context/gone.json", r#"{"hops":2,"relay_message_id":"signed-parent"}"#);
    for harness in ["codex", "claude"] {
        let result = f.run_stdin(&["send","outbound","--to","target","--mode","inbox"], "", &[
            ("EVERETT_SESSION_ID", "gone"), ("EVERETT_HARNESS_NAME", harness)]);
        assert_eq!(result.status.code(), Some(2), "{result:?}");
        assert!(legacy.exists());
    }
}

#[test]
fn hermes_lineage_and_hop_memory_are_installation_scoped() {
    let f = fixture();
    let a = hermes_installation(&f, "hermes-a", "same");
    let b = hermes_installation(&f, "hermes-b", "same");
    f.write(".claude/projects/app/target.jsonl", r#"{"sessionId":"target","type":"ai-title","aiTitle":"Target"}"#);
    let result = f.run_stdin(&["send","seed","--to","same","--mode","inbox"], "",
        &[("HERMES_HOME", a.to_str().unwrap())]);
    assert!(result.status.success(), "{result:?}");
    let inbox = f.home().join(".everett/inbox/same.jsonl");
    let mut row: Value = serde_json::from_str(&std::fs::read_to_string(&inbox).unwrap()).unwrap();
    row["relay_message_id"] = json!("signed-parent");
    row["relay_device"] = json!("device");
    row["hops"] = json!(3);
    std::fs::write(inbox, common::jsonl(&[row])).unwrap();
    assert!(installation_cli(&f, &a, "same", &["inbox", "--json"]).status.success());
    let args = ["send", "unrelated", "--to", "target", "--mode", "inbox"];
    let b_result = installation_cli(&f, &b, "same", &args);
    assert!(b_result.status.success(), "{b_result:?}");
    assert_eq!(installation_cli(&f, &a, "same", &args).status.code(), Some(7));
    let queued: Value = serde_json::from_str(&std::fs::read_to_string(f.home().join(".everett/inbox/target.jsonl")).unwrap()).unwrap();
    assert_eq!(queued["hops"], 1);
    assert!(queued["relay_lineage"].is_null());
}

#[test]
fn bare_legacy_rows_require_explicit_owner_rebind() {
    let f = fixture();
    let a = hermes_installation(&f, "hermes-a", "same");
    let collision = f.write(".claude/projects/app/same.jsonl", r#"{"sessionId":"same","type":"ai-title","aiTitle":"Collision"}"#);
    f.write(".everett/inbox/same.jsonl", &common::jsonl(&[json!({
        "id":"mlegacy","to":"same","from":"human","text":"legacy content","ts":now(),"kind":"message"
    })]));
    let claude = f.run_stdin(&["inbox", "--peek", "--json"], "",
        &[("EVERETT_SESSION_ID", "same"), ("EVERETT_HARNESS_NAME", "claude")]);
    assert_eq!(serde_json::from_slice::<Value>(&claude.stdout).unwrap()["messages"], json!([]));
    assert_eq!(picked_up(&f, &a, "same"), json!([]));
    let command = || {
        let mut command = common::fixture_command(&f.home());
        command.args(["inbox", "--session", "same", "--rebind", "mlegacy"]);
        command.env("HERMES_HOME", &a);
        command
    };
    assert!(!command().output().unwrap().status.success());
    std::fs::remove_file(collision).unwrap();
    let mut tty = expectrl::Session::spawn(command()).unwrap();
    tty.set_expect_timeout(Some(std::time::Duration::from_secs(10)));
    tty.expect("REBOUND  mlegacy to hermes/same").unwrap();
    tty.expect(expectrl::Eof).unwrap();
    assert_eq!(picked_up(&f, &a, "same")[0]["text"], "legacy content");
}

#[test]
fn hermes_profile_rename_keeps_binding_and_replacement_loses_it() {
    let f = fixture();
    let original = hermes_installation(&f, "hermes-original", "same");
    let result = f.run_stdin(&["send","sealed","--to","same","--mode","inbox"], "",
        &[("HERMES_HOME", original.to_str().unwrap())]);
    assert!(result.status.success(), "{result:?}");
    let moved = f.home().join("hermes-moved");
    std::fs::rename(&original, &moved).unwrap();
    let replacement = hermes_installation(&f, "hermes-original", "same");
    assert_eq!(picked_up(&f, &replacement, "same"), json!([]));
    assert_eq!(picked_up(&f, &moved, "same")[0]["text"], "sealed");
}

#[test]
fn hermes_in_place_overwrite_does_not_inherit_inbox() {
    let f = fixture();
    let a = hermes_installation(&f, "hermes-a", "same");
    let b = hermes_installation(&f, "hermes-b", "same");
    let queued = f.run_stdin(&["send", "only for A", "--to", "same", "--mode", "inbox"], "",
        &[("HERMES_HOME", a.to_str().unwrap())]);
    assert!(queued.status.success(), "{queued:?}");
    std::fs::copy(b.join("state.db"), a.join("state.db")).unwrap();
    assert_eq!(picked_up(&f, &a, "same"), json!([]));
}

#[test]
fn hermes_stale_wal_with_same_stamp_cannot_hide_an_epoch_change() {
    let f = fixture();
    let active = hermes_installation(&f, "active", "same");
    let physical = active.join("state.db");
    let restored = f.home().join("restored.db");
    let stamp = "12345678aaaaaaaaaaaaaaaaaaaaaaaa";
    {
        let db = rusqlite::Connection::open(&physical).unwrap();
        db.execute("UPDATE state_meta SET value=?1 WHERE key='db_file_generation'", [stamp]).unwrap();
        db.execute("INSERT INTO state_meta VALUES ('everett_delivery_epoch', ?1)", ["a".repeat(32)]).unwrap();
        db.pragma_update(None, "application_id", 0x12345678).unwrap();
    }
    std::fs::copy(&physical, &restored).unwrap();
    rusqlite::Connection::open(&restored).unwrap().execute(
        "UPDATE state_meta SET value=?1 WHERE key='everett_delivery_epoch'", ["b".repeat(32)],
    ).unwrap();
    let wal = rusqlite::Connection::open(&physical).unwrap();
    wal.pragma_update(None, "journal_mode", "WAL").unwrap();
    wal.execute("INSERT INTO state_meta VALUES ('other', 'update the WAL metadata page')", []).unwrap();
    let queued = f.run_stdin(&["send", "only for the old epoch", "--to", "same", "--mode", "inbox"], "",
        &[("HERMES_HOME", active.to_str().unwrap())]);
    assert!(queued.status.success(), "{queued:?}");
    assert_eq!(picked_up(&f, &active, "same")[0]["text"], "only for the old epoch");
    assert!(std::fs::metadata(physical.with_extension("db-wal")).unwrap().len() > 0);
    std::fs::copy(&restored, &physical).unwrap();
    assert_eq!(wal.query_row("SELECT value FROM state_meta WHERE key='everett_delivery_epoch'",
        [], |row| row.get::<_, String>(0)).unwrap(), "a".repeat(32));

    let blocked = installation_cli(&f, &active, "same", &["inbox", "--peek", "--json"]);
    assert_eq!(blocked.status.code(), Some(4), "{blocked:?}");
    assert!(blocked.stdout.is_empty());
}

#[test]
fn hermes_fresh_pickup_cannot_inherit_known_older_legacy_lineage() {
    hermes_fresh_pickup_with_legacy_lineage(true, false);
}

#[test]
fn hermes_fresh_pickup_preserves_ambiguous_lineage_until_evidence_returns() {
    hermes_fresh_pickup_with_legacy_lineage(false, false);
}

#[test]
fn hermes_forwarded_descendant_cannot_claim_legacy_pickup() {
    hermes_fresh_pickup_with_legacy_lineage(false, true);
}

#[test]
fn hermes_retained_legacy_parent_allows_fresh_pickup_but_holds_outbound() {
    hermes_legacy_parent_with_optional_harness(None);
}

#[test]
fn hermes_retained_legacy_parent_with_harness_and_no_generation_allows_pickup() {
    hermes_legacy_parent_with_optional_harness(Some("hermes"));
}

fn hermes_legacy_parent_with_optional_harness(harness: Option<&str>) {
    let f = fixture();
    let home = hermes_installation(&f, "active", "held");
    f.write(".claude/projects/app/target.jsonl", r#"{"sessionId":"target","type":"ai-title","aiTitle":"Target"}"#);
    let queued = f.run_stdin(&["send", "fresh", "--to", "held", "--mode", "inbox"], "",
        &[("HERMES_HOME", home.to_str().unwrap())]);
    assert!(queued.status.success(), "{queued:?}");
    let inbox = f.home().join(".everett/inbox/held.jsonl");
    let mut fresh: Value = serde_json::from_str(&std::fs::read_to_string(&inbox).unwrap()).unwrap();
    fresh["relay_message_id"] = json!("fresh-parent");
    let mut legacy = json!({"id":"mlegacy","to":"held","text":"old","relay_message_id":"old-parent","hops":3});
    if let Some(harness) = harness {
        legacy["to_harness"] = json!(harness);
    }
    std::fs::write(&inbox, common::jsonl(&[legacy, fresh])).unwrap();
    std::fs::write(inbox.with_extension("done"), "mlegacy
").unwrap();
    let context = f.write(".everett/inbox/relay-context/hermes/held.json",
        r#"{"relay_message_id":"old-parent","hops":3,"external":true}"#);

    let picked = installation_cli(&f, &home, "held", &["inbox", "--json"]);
    let blocked = installation_cli(&f, &home, "held", &["send", "followup", "--to", "target", "--mode", "inbox"]);
    assert!(picked.status.success(), "pickup: {picked:?}\noutbound: {blocked:?}");
    let batch: Value = serde_json::from_slice(&picked.stdout).unwrap();
    assert_eq!(batch["messages"].as_array().unwrap().len(), 1);
    assert_eq!(batch["messages"][0]["text"], "fresh");
    assert_eq!(blocked.status.code(), Some(2), "{blocked:?}");
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("cannot verify the legacy relay lineage owner"));
    assert!(context.exists());
    assert!(!f.home().join(".everett/inbox/target.jsonl").exists());
}

#[test]
fn hermes_retiring_session_keeps_the_hold_on_the_original_id() {
    let f = fixture();
    let home = hermes_installation(&f, "active", "held");
    f.write(".claude/projects/app/target.jsonl", r#"{"sessionId":"target","type":"ai-title","aiTitle":"Target"}"#);
    let inbox = f.write(".everett/inbox/held.jsonl", &common::jsonl(&[json!({
        "id":"mlegacy","to":"held","to_harness":"hermes","to_hermes_profile":format!("v1-{}", "a".repeat(64)),
        "text":"old","ts":now(),"relay_message_id":"old-parent",
    })]));
    std::fs::write(inbox.with_extension("done"), "mlegacy
").unwrap();
    let lineage = r#"{"relay_message_id":"old-parent","external":true}"#;
    let context = f.write(".everett/inbox/relay-context/hermes/held.json", lineage);
    let before = std::fs::read(&inbox).unwrap();
    let mut command = common::fixture_command(&f.home());
    command.args(["inbox", "--session", "held", "--rebind", "mlegacy"]).env("HERMES_HOME", &home);
    let mut tty = expectrl::Session::spawn(command).unwrap();
    tty.set_expect_timeout(Some(std::time::Duration::from_secs(10)));
    tty.expect("cannot be rebound").unwrap();
    tty.expect(expectrl::Eof).unwrap();
    assert_eq!(std::fs::read(&inbox).unwrap(), before);
    let send = |id| installation_cli(&f, &home, id, &["send", "new work", "--to", "target", "--mode", "inbox"]);
    // Simulate Hermes starting a new conversation with a fresh ID.
    rusqlite::Connection::open(home.join("state.db")).unwrap().execute(
        "INSERT INTO sessions (id, source, started_at) VALUES ('fresh', 'cli', ?1)", [now()],
    ).unwrap();
    let retired = send("held");
    assert_eq!(retired.status.code(), Some(2), "{retired:?}");
    let fresh = send("fresh");
    assert!(fresh.status.success(), "{fresh:?}");
    assert_eq!(std::fs::read_to_string(context).unwrap(), lineage);
}

fn hermes_fresh_pickup_with_legacy_lineage(retain_parent: bool, descendant: bool) {
    let f = fixture();
    let old = hermes_installation(&f, "old", "same");
    let current = hermes_installation(&f, "current", "same");
    let target = "target";
    f.write(".claude/projects/app/target.jsonl", r#"{"sessionId":"target","type":"ai-title","aiTitle":"Target"}"#);
    let queue = |home: &Path, body: &str| {
        let result = f.run_stdin(&["send", body, "--to", "same", "--mode", "inbox"], "",
            &[("HERMES_HOME", home.to_str().unwrap())]);
        assert!(result.status.success(), "{result:?}");
    };
    queue(&old, "old body");
    queue(&current, "fresh body");
    let inbox = f.home().join(".everett/inbox/same.jsonl");
    let mut rows: Vec<Value> = std::fs::read_to_string(&inbox).unwrap().lines()
        .map(|line| serde_json::from_str(line).unwrap()).collect();
    let old_hops = if descendant { 1 } else { 3 };
    rows[0]["relay_message_id"] = json!("older-parent");
    rows[0]["hops"] = json!(old_hops);
    rows[0]["external"] = json!(true);
    if descendant {
        rows[1]["relay_lineage"] = json!({"relay_message_id":"older-parent"});
    } else {
        rows[1]["relay_message_id"] = json!("fresh-parent");
    }
    rows[1]["hops"] = json!(1);
    std::fs::write(&inbox, common::jsonl(if retain_parent { &rows[..] } else { &rows[1..] })).unwrap();
    let legacy_context = json!({"relay_message_id":"older-parent","hops":old_hops,"external":true});
    let legacy = f.write(".everett/inbox/relay-context/hermes/same.json", &legacy_context.to_string());

    let picked = installation_cli(&f, &current, "same", &["inbox", "--json"]);
    assert!(picked.status.success(), "{picked:?}");
    let messages: Value = serde_json::from_slice(&picked.stdout).unwrap();
    assert_eq!(messages["messages"].as_array().unwrap().len(), 1);
    assert_eq!(messages["messages"][0]["text"], "fresh body");

    let send = || installation_cli(&f, &current, "same", &["send", "followup", "--to", target, "--mode", "inbox"]);
    if !retain_parent {
        let blocked = send();
        assert_eq!(blocked.status.code(), Some(2), "{blocked:?}");
        assert!(legacy.exists());
        std::fs::write(&inbox, common::jsonl(&rows)).unwrap();
    }
    let forwarded = send();
    assert!(forwarded.status.success(), "{forwarded:?}");
    assert!(!legacy.exists());
    let sent: Value = serde_json::from_str(&std::fs::read_to_string(
        f.home().join(".everett/inbox/target.jsonl")).unwrap()).unwrap();
    assert_eq!(sent["relay_lineage"]["relay_message_id"], if descendant { "older-parent" } else { "fresh-parent" });
    assert_eq!(sent.get("external").and_then(Value::as_bool), None);
    if !descendant {
        let old_send = installation_cli(&f, &old, "same", &["send", "old followup", "--to", target, "--mode", "inbox"]);
        assert_eq!(old_send.status.code(), Some(7), "{old_send:?}");
    }
}

#[test]
fn hermes_send_omits_card_with_no_installation_owner() {
    let f = fixture();
    let a = hermes_installation(&f, "hermes-a", "same");
    f.write(".everett/cards/same.md", "private card from another installation");
    f.write(".claude/projects/app/target.jsonl", r#"{"sessionId":"target","type":"ai-title","aiTitle":"Target"}"#);
    let sent = installation_cli(&f, &a, "same", &["send", "new work", "--to", "target", "--mode", "inbox"]);
    assert!(sent.status.success(), "{sent:?}");
    let row: Value = serde_json::from_str(&std::fs::read_to_string(
        f.home().join(".everett/inbox/target.jsonl")).unwrap()).unwrap();
    assert_eq!(row["from_card"], "");
}

#[test]
fn rebind_refuses_unreadable_acknowledgements() {
    let f = fixture();
    let a = hermes_installation(&f, "hermes-a", "same");
    let row = f.write(".everett/inbox/same.jsonl", &common::jsonl(&[json!({
        "id":"mlegacy","to":"same","from":"human","text":"legacy content","ts":now(),"kind":"message"
    })]));
    std::fs::write(row.with_extension("done"), b"mlegacy\n\xff").unwrap();
    let mut command = common::fixture_command(&f.home());
    command.args(["inbox", "--session", "same", "--rebind", "mlegacy"]).env("HERMES_HOME", &a);
    let mut tty = expectrl::Session::spawn(command).unwrap();
    tty.set_expect_timeout(Some(std::time::Duration::from_secs(10)));
    tty.expect("cannot read inbox acknowledgements").unwrap();
    tty.expect(expectrl::Eof).unwrap();
    assert!(!std::fs::read_to_string(row).unwrap().contains("to_harness"));
}

#[test]
fn hermes_rebind_accepts_only_recognized_legacy_bindings() {
    let f = fixture();
    let a = hermes_installation(&f, "hermes-a", "same");
    let path = f.home().join(".everett/inbox/same.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    for (binding, eligible) in [
        (json!("v2-damaged"), false),
        (json!("v1-damaged"), false),
        (json!(format!("v2-{}", "a".repeat(64))), false),
        (json!(format!("v3-{}", "a".repeat(64))), false),
        (Value::Null, false),
        (json!(format!("v1-{}", "a".repeat(64))), true),
    ] {
        let row = json!({
            "id":"mlegacy","to":"same","to_harness":"hermes","to_hermes_profile":binding,
            "from":"human","text":"legacy content","ts":now(),"kind":"message"
        });
        std::fs::write(&path, common::jsonl(std::slice::from_ref(&row))).unwrap();
        let mut command = common::fixture_command(&f.home());
        command.args(["inbox", "--session", "same", "--rebind", "mlegacy"]).env("HERMES_HOME", &a);
        let mut tty = expectrl::Session::spawn(command).unwrap();
        tty.set_expect_timeout(Some(std::time::Duration::from_secs(10)));
        tty.expect(expectrl::Eof).unwrap();
        let stored: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        if eligible {
            assert_eq!(picked_up(&f, &a, "same")[0]["text"], "legacy content");
        } else {
            assert_eq!(stored, row, "invalid binding was rewritten");
            assert_eq!(picked_up(&f, &a, "same"), json!([]));
        }
    }
}

#[test]
fn hermes_rotation_does_not_commit_while_a_wal_reader_blocks_checkpoint() {
    let f = fixture();
    let a = hermes_installation(&f, "hermes-a", "same");
    let database = a.join("state.db");
    let wal = rusqlite::Connection::open(&database).unwrap();
    let epoch = "1".repeat(32);
    wal.execute("UPDATE state_meta SET value=?1 WHERE key='db_file_generation'", ["a".repeat(32)]).unwrap();
    wal.pragma_update(None, "application_id", 0x2aaaaaaa).unwrap();
    wal.execute("INSERT INTO state_meta VALUES ('everett_delivery_epoch', ?1)", [&epoch]).unwrap();
    wal.pragma_update(None, "journal_mode", "WAL").unwrap();
    wal.execute("INSERT INTO state_meta VALUES ('other', 'pin a WAL frame')", []).unwrap();
    let mut reader = rusqlite::Connection::open(&database).unwrap();
    let snapshot = reader.transaction().unwrap();
    let read_epoch = |db: &rusqlite::Connection| db.query_row(
        "SELECT value FROM state_meta WHERE key='everett_delivery_epoch'", [], |row| row.get::<_, String>(0),
    ).unwrap();
    assert_eq!(read_epoch(&snapshot), epoch);
    let command = || {
        let mut command = common::fixture_command(&f.home());
        command.args(["inbox", "--session", "same", "--rotate-installation"]).env("HERMES_HOME", &a);
        command
    };
    let mut tty = expectrl::Session::spawn(command()).unwrap();
    tty.set_expect_timeout(Some(std::time::Duration::from_secs(10)));
    tty.expect(expectrl::Eof).unwrap();
    assert_eq!(read_epoch(&wal), epoch, "failed rotation changed the live epoch");
    assert!(installation_cli(&f, &a, "same", &["inbox", "--recipient-installation"]).status.success());

    drop(snapshot);
    drop(reader);
    drop(wal);
    let mut tty = expectrl::Session::spawn(command()).unwrap();
    tty.set_expect_timeout(Some(std::time::Duration::from_secs(10)));
    tty.expect("ROTATED  Hermes installation for same").unwrap();
    tty.expect(expectrl::Eof).unwrap();
    let db = rusqlite::Connection::open(&database).unwrap();
    assert_ne!(read_epoch(&db), epoch);
    assert_eq!(db.pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0)).unwrap(), "wal");
    assert!(installation_cli(&f, &a, "same", &["inbox", "--recipient-installation"]).status.success());
}

#[test]
fn direct_terminal_can_initialize_older_hermes_state() {
    let f = fixture();
    let a = hermes_installation(&f, "hermes-a", "same");
    let database = a.join("state.db");
    rusqlite::Connection::open(&database).unwrap().execute(
        "DELETE FROM state_meta WHERE key='db_file_generation'", [],
    ).unwrap();
    let blocked = installation_cli(&f, &a, "same", &["inbox", "--recipient-installation"]);
    assert_eq!(blocked.status.code(), Some(4), "{blocked:?}");
    for mode in ["ping", "auto", "resume", "inbox"] {
        let send = f.run_stdin(&["send", "--to", "same", "--mode", mode, "hello"], "",
            &[("HERMES_HOME", a.to_str().unwrap())]);
        assert_eq!(send.status.code(), Some(4), "{send:?}");
        let error = String::from_utf8_lossy(&send.stderr);
        assert!(error.contains("stop Hermes for that profile first"), "{error}");
        assert!(error.contains("everett inbox --session same --rotate-installation"), "{error}");
    }
    let mut command = common::fixture_command(&f.home());
    command.args(["inbox", "--session", "same", "--rotate-installation"]).env("HERMES_HOME", &a);
    let mut tty = expectrl::Session::spawn(command).unwrap();
    tty.set_expect_timeout(Some(std::time::Duration::from_secs(10)));
    tty.expect("ROTATED  Hermes installation for same").unwrap();
    tty.expect(expectrl::Eof).unwrap();
    let ready = installation_cli(&f, &a, "same", &["inbox", "--recipient-installation"]);
    assert!(ready.status.success(), "{ready:?}");
    let queued = f.run_stdin(&["send", "--to", "same", "--mode", "inbox", "hello"], "",
        &[("HERMES_HOME", a.to_str().unwrap())]);
    assert!(queued.status.success(), "{queued:?}");
}

#[test]
fn hermes_rotation_splits_a_restored_database_from_its_source() {
    let f = fixture();
    let a = hermes_installation(&f, "hermes-a", "same");
    let backup = f.home().join("backup");
    std::fs::create_dir(&backup).unwrap();
    std::fs::copy(a.join("state.db"), backup.join("state.db")).unwrap();
    let send = |body| f.run_stdin(&["send", body, "--to", "same", "--mode", "inbox"], "",
        &[("HERMES_HOME", a.to_str().unwrap())]);
    assert!(send("before rotation").status.success());
    let command = || {
        let mut command = common::fixture_command(&f.home());
        command.args(["inbox", "--session", "same", "--rotate-installation"]).env("HERMES_HOME", &a);
        command
    };
    assert!(!command().output().unwrap().status.success());
    let mut tty = expectrl::Session::spawn(command()).unwrap();
    tty.set_expect_timeout(Some(std::time::Duration::from_secs(10)));
    tty.expect("ROTATED  Hermes installation for same").unwrap();
    tty.expect(expectrl::Eof).unwrap();
    assert_eq!(picked_up(&f, &backup, "same")[0]["text"], "before rotation");
    assert_eq!(picked_up(&f, &a, "same"), json!([]));
    assert!(send("after rotation").status.success());
    let items = picked_up(&f, &a, "same");
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["text"], "after rotation");
    assert_eq!(picked_up(&f, &backup, "same").as_array().unwrap().len(), 1);
}

#[test]
fn hermes_event_subscription_stays_with_installation() {
    let f = fixture();
    let a = hermes_installation(&f, "hermes-a", "same");
    let b = hermes_installation(&f, "hermes-b", "same");
    let subscribed = installation_cli(&f, &a, "same", &["subscribe", "*"]);
    assert!(subscribed.status.success(), "{subscribed:?}");
    let event = |home: &Path, text| f.run_stdin(&["event", "done", text], "",
        &[("HERMES_HOME", home.to_str().unwrap())]);
    let first = event(&b, "not for B");
    assert!(first.status.success(), "{first:?}");
    assert_eq!(picked_up(&f, &b, "same"), json!([]));
    let second = event(&a, "for A");
    assert!(second.status.success(), "{second:?}");
    let received = picked_up(&f, &a, "same");
    let received = received.as_array().unwrap();
    assert_eq!(received.len(), 2);
    assert!(received[0]["text"].as_str().unwrap().contains("not for B"));
    assert!(received[1]["text"].as_str().unwrap().contains("for A"));
}
