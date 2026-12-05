mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use common::{fixture, mcp_calls, tool_json};
use serde_json::{json, Value};

const THREAD: &str = "thread-123";

fn fake_t3(fx: &common::Fixture, exit: i32) -> String {
    let path = fx.home().join("fake-t3");
    let send = common::t3_send_receipt(THREAD);
    let start = json!({"threadId":THREAD,"projectId":"project-1","runId":"run-1"});
    let waited = json!({"threadId":THREAD,"runId":"run-1","status":if exit == 2 { "waiting" } else { "completed" },"reply":null,"error":null});
    let list = json!([{"threadId":THREAD}]);
    fs::write(&path, format!(
        "#!/bin/sh\ncase \"$2\" in\nlist) receipt='{list}' ;;\nstart) receipt='{start}' ;;\n*) receipt='{send}' ;;\nesac\nfor arg in \"$@\"; do\nif [ \"$arg\" = --wait ]; then receipt='{waited}'; fi\ndone\nprintf '%s\\n' \"$receipt\"\nexit {exit}\n"
    )).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path.to_string_lossy().into_owned()
}

fn call(fx: &common::Fixture, t3: &str, args: Value) -> Value {
    mcp_calls(fx, &[], &[("EVERETT_T3_BIN", t3), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", args)]).remove(0)
}


#[test]
fn action_schema_names_stay_in_wire_order() {
    assert_eq!(everett::control::Action::names(), vec!["threads", "capabilities", "start", "send", "wake", "read", "stop"]);
}

#[test]
fn send_t3_wrapper_rejects_a_non_t3_target_before_execution() {
    let session = everett::session::Session::new("codex", "target", ".", "", "", 0.0);
    let error = everett::control::send_t3("", Some(&session), "x", false, None, Some("caller")).unwrap_err();
    assert!(error.message.contains("No T3 thread resolves"), "{error}");
}

#[test]
fn t3_control_receipts_report_the_evidenced_run_state() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);

    let started = tool_json(&call(&fx, &t3, json!({"action":"start","project":"/work/p","text":"build it"})));
    assert_eq!(started["state"], "delivered", "{started}");
    let waited_start = tool_json(&call(&fx, &t3, json!({"action":"start","project":"/work/p","text":"build it","wait":true})));
    assert_eq!(waited_start["state"], "completed", "{waited_start}");

    let sent = tool_json(&call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"next step"})));
    assert_eq!(sent["state"], "delivered", "{sent}");

    let completed = tool_json(&call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"finish","wait":true})));
    assert_eq!(completed["state"], "completed", "{completed}");
}


#[test]
fn t3_launch_without_a_run_id_omits_run_state() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    let receipt = json!({"threadId":THREAD,"projectId":"project-1","runId":null,"messageId":"message-1"});
    fs::write(&t3, format!("#!/bin/sh\nprintf '%s\\n' '{receipt}'\n")).unwrap();
    fs::set_permissions(&t3, fs::Permissions::from_mode(0o700)).unwrap();
    let result = tool_json(&call(&fx, &t3, json!({"action":"start","project":"/work/p","text":"build it","wait":true})));
    assert!(result.get("state").is_none(), "{result}");
}


#[test]
fn t3_delivery_queued_reports_queued_not_delivered() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    let receipt = json!({"threadId":THREAD,"messageId":"message-1","runId":"run-1","status":"queued","delivery":"queued"});
    fs::write(&t3, format!("#!/bin/sh\nprintf '%s\\n' '{receipt}'\n")).unwrap();
    fs::set_permissions(&t3, fs::Permissions::from_mode(0o700)).unwrap();
    let result = tool_json(&call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"next step"})));
    assert_eq!(result["state"], "queued", "{result}");
}

fn error_json(result: &Value) -> Value {
    assert_eq!(result["isError"], true, "{result}");
    tool_json(result)
}

#[test]
fn non_start_selection_is_create_only_before_effort_validation() {
    let fx = fixture();
    let result = mcp_calls(
        &fx,
        &[],
        &[("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"send","session":"missing","text":"hi","effort":"bogus"}))],
    )
    .remove(0);
    let error = error_json(&result);
    assert_eq!(error["code"], "invalid_request", "{error}");
    assert!(error["message"].as_str().unwrap().contains("create-only"), "{error}");
}


fn codex_session_in(fx: &common::Fixture, id: &str, cwd: &str) {
    let path = format!(".codex/sessions/2026/11/14/{id}.jsonl");
    fx.write(&path, &common::jsonl(&[
        json!({"type":"session_meta","payload":{"id":id,"cwd":cwd,"timestamp":chrono::Utc::now().to_rfc3339()}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ready"}]}}),
    ]));
    fs::File::open(fx.home().join(path)).unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120)).unwrap();
}

fn codex_session(fx: &common::Fixture, id: &str) {
    let cwd = fx.home().to_string_lossy().into_owned();
    codex_session_in(fx, id, &cwd);
}

#[test]
fn t3_waiting_for_other_run_does_not_mark_queued_run_awaiting_approval() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 2);
    let receipt = json!({"threadId":THREAD,"runId":"run-1","status":"waiting","reply":null,"error":null});
    fs::write(&t3, format!("#!/bin/sh\nprintf '%s\\n' '{receipt}'\nexit 2\n")).unwrap();
    fs::set_permissions(&t3, fs::Permissions::from_mode(0o700)).unwrap();
    let result = tool_json(&call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"finish","wait":true})));
    assert_eq!(result["result"]["waiting_for_answer"], true, "{result}");
    assert_ne!(result["state"], "awaiting_approval", "{result}");
    assert_eq!(result["state"], "accepted", "{result}");
}

#[test]
fn blank_start_text_precedes_timeout_validation() {
    let fx = fixture();
    let cwd = fx.home().to_string_lossy().to_string();
    let result = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"start","harness":"claude","cwd":cwd,"text":" ","timeout":0}))]).remove(0);
    let error = error_json(&result);
    assert_eq!(error["code"], "invalid_request", "{error}");
    assert!(error["message"].as_str().unwrap().contains("text must not be empty"), "{error}");
}

#[test]
fn empty_provider_is_unsupported_selection_not_params() {
    let fx = fixture();
    let cwd = fx.home().to_string_lossy().to_string();
    let result = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"start","harness":"claude","cwd":cwd,"text":"x","provider":""}))]).remove(0);
    let error = error_json(&result);
    assert_eq!(error["code"], "unsupported_selection", "{error}");
    assert!(error["message"].as_str().unwrap().contains("Everett cannot verify this selection before launch; claude may substitute or clamp it."), "{error}");
}

#[test]
fn missing_send_target_is_params_before_log() {
    let fx = fixture();
    let result = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"send","text":"hi"}))]).remove(0);
    assert_eq!(result["error"]["code"], -32602, "{result}");
    assert!(result["error"]["message"].as_str().unwrap().contains("send needs session or thread"), "{result}");
    let log = fs::read_to_string(fx.home().join(".everett/mcp.log")).unwrap_or_default();
    assert!(!log.contains("\"event\":\"call\""), "missing target logged: {log}");
}


#[test]
fn t3_waited_delivery_field_does_not_mark_queued_run_awaiting_approval() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 2);
    let receipt = json!({"threadId":THREAD,"runId":"run-1","status":"waiting","delivery":"steered","reply":null,"error":null});
    fs::write(&t3, format!("#!/bin/sh\nprintf '%s\n' '{receipt}'\nexit 2\n")).unwrap();
    fs::set_permissions(&t3, fs::Permissions::from_mode(0o700)).unwrap();
    let result = tool_json(&call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"finish","wait":true})));
    assert_eq!(result["result"]["waiting_for_answer"], true, "{result}");
    assert_eq!(result["state"], "accepted", "{result}");
}

#[test]
fn unbound_stdio_control_send_is_refused_before_state_writes() {
    let fx = fixture();
    let id = "codex-state-target";
    codex_session(&fx, id);
    let result = mcp_calls(&fx, &[], &[],
        &[("everett_control", json!({"action":"send","session":id,"text":"go","timeout":5}))]).remove(0);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Cannot authenticate the calling session for delivery"), "{result}");
    let log = fs::read_to_string(fx.home().join(".everett/mcp.log")).unwrap_or_default();
    assert!(!log.contains("\"event\":\"call\""), "{log}");
    assert!(!fx.home().join(".everett/inbox").exists(), "inbox was written");
}


fn assert_no_control_call_log(fx: &common::Fixture) {
    let log = fs::read_to_string(fx.home().join(".everett/mcp.log")).unwrap_or_default();
    assert!(!log.contains("\"event\":\"call\""), "refusal logged a call: {log}");
}

#[test]
fn hop_limited_start_fails_in_authorize_before_log() {
    let fx = fixture();
    let result = mcp_calls(&fx, &[], &[
        ("EVERETT_SESSION_ID", "caller"), ("EVERETT_HOPS", "99"), ("EVERETT_HOP_LIMIT", "on"),
    ], &[("everett_control", json!({"action":"start","harness":"claude","cwd":".","text":"x"}))]).remove(0);
    assert!(result["content"][0]["text"].as_str().unwrap().contains("Hop limit reached"), "{result}");
    assert_no_control_call_log(&fx);
}

#[test]
fn hop_limited_wake_fails_in_authorize_before_log() {
    let fx = fixture();
    let result = mcp_calls(&fx, &[], &[
        ("EVERETT_SESSION_ID", "caller"), ("EVERETT_HOPS", "99"), ("EVERETT_HOP_LIMIT", "on"),
    ], &[("everett_control", json!({"action":"wake","thread":THREAD}))]).remove(0);
    assert!(result["content"][0]["text"].as_str().unwrap().contains("Hop limit reached"), "{result}");
    assert_no_control_call_log(&fx);
}

#[test]
fn non_t3_self_send_fails_in_authorize_before_log() {
    let fx = fixture();
    codex_session(&fx, "caller");
    let result = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"send","session":"caller","text":"x","timeout":5}))]).remove(0);
    assert!(result["content"][0]["text"].as_str().unwrap().contains("Refusing to send to the calling session itself"), "{result}");
    assert_no_control_call_log(&fx);
}

#[test]
fn removed_headless_cwd_fails_in_authorize_before_log() {
    let fx = fixture();
    let missing = fx.home().join("removed-cwd");
    codex_session_in(&fx, "removed-target", &missing.to_string_lossy());
    let bin = fx.home().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    fs::write(&codex, "#!/bin/sh
echo should-not-run
").unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
    let result = mcp_calls(&fx, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"send","session":"removed-target","text":"go","timeout":5}))]).remove(0);
    assert!(result["content"][0]["text"].as_str().unwrap().contains("Resume requires the existing working directory"), "{result}");
    assert_no_control_call_log(&fx);
}

fn devin_sqlite_session(fx: &common::Fixture, id: &str) {
    let base = fx.home().join(".local/share/devin/cli");
    fs::create_dir_all(&base).unwrap();
    let db = rusqlite::Connection::open(base.join("sessions.db")).unwrap();
    db.execute_batch("CREATE TABLE sessions (id TEXT, working_directory TEXT, title TEXT, created_at REAL, last_activity_at REAL);").unwrap();
    db.execute("INSERT INTO sessions VALUES (?1,?2,'Devin task',?3,?3)",
        rusqlite::params![id, fx.home().to_string_lossy().to_string(), everett::session::now() - 60.0]).unwrap();
}

#[test]
fn devin_sqlite_read_fails_in_authorize_before_log() {
    let fx = fixture();
    devin_sqlite_session(&fx, "d-sqlite");
    let result = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"read","session":"d-sqlite"}))]).remove(0);
    assert!(result["content"][0]["text"].as_str().unwrap().contains("read is not supported for devin SQLite sessions yet"), "{result}");
    assert_no_control_call_log(&fx);
}

#[test]
fn non_t3_control_send_reports_evidenced_state() {
    let fx = fixture();
    let id = "codex-state-target";
    codex_session(&fx, id);
    let bin = fx.home().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    fs::write(&codex, "#!/bin/sh\nout=\nfor arg in \"$@\"; do\n  if [ \"$prev\" = -o ]; then out=\"$arg\"; fi\n  prev=\"$arg\"\ndone\n[ -n \"$out\" ] && printf 'codex answer' > \"$out\"\necho OK\n").unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
    let result = mcp_calls(&fx, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"send","session":id,"text":"go","timeout":5}))]).remove(0);
    let receipt = tool_json(&result);
    assert_eq!(receipt["state"], "replied", "{receipt}");
}
