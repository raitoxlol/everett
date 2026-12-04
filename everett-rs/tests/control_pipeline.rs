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
fn t3_control_receipts_report_the_evidenced_run_state() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);

    let started = tool_json(&call(&fx, &t3, json!({"action":"start","project":"/work/p","text":"build it"})));
    assert_eq!(started["state"], "delivered", "{started}");

    let sent = tool_json(&call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"next step"})));
    assert_eq!(sent["state"], "running", "{sent}");

    let completed = tool_json(&call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"finish","wait":true})));
    assert_eq!(completed["state"], "completed", "{completed}");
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
