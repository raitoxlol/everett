mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use common::{fixture, mcp_calls, mcp_exchange, tool_json};
use serde_json::{json, Value};

fn fake_harness(fx: &common::Fixture, name: &str) -> PathBuf {
    let bin = fx.home().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$HOME/{name}-argv\"\nout=\nfor arg in \"$@\"; do\n  if [ \"$prev\" = -o ]; then out=\"$arg\"; fi\n  prev=\"$arg\"\ndone\n[ -n \"$out\" ] && printf 'codex answer' > \"$out\"\necho OK\n"
    );
    let path = bin.join(name);
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

fn call(fx: &common::Fixture, path: &Path, args: Value) -> Value {
    let path = format!("{}:/usr/bin:/bin", path.display());
    mcp_calls(
        fx,
        &[],
        &[("PATH", &path), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", args)],
    )
    .remove(0)
}

fn control_error(result: &Value) -> Value {
    assert_eq!(result["isError"], true, "{result}");
    tool_json(result)
}

#[test]
fn codex_selection_is_unsupported_before_dispatch() {
    let fx = fixture();
    let bin = fake_harness(&fx, "codex");
    let cwd = fx.home().to_string_lossy().to_string();
    let result = call(
        &fx,
        &bin,
        json!({
            "action": "start", "harness": "codex", "cwd": cwd, "text": "must not run",
            "model": "gpt-6.2-sol", "effort": "xhigh",
        }),
    );
    let error = control_error(&result);
    assert_eq!(error["code"], "unsupported_selection", "{error}");
    assert_eq!(
        error["message"],
        "Everett cannot verify this selection before launch; codex may substitute or clamp it.",
        "{error}"
    );
    assert!(!fx.home().join("codex-argv").exists(), "codex spawned");
}

#[test]
fn invalid_headless_selection_fails_before_any_spawn_side_effect() {
    let cases = [
        (
            "claude",
            json!({"provider": "anthropic"}),
            "unsupported_selection",
            "substitute or clamp",
        ),
        (
            "devin",
            json!({"effort": "high"}),
            "unsupported_selection",
            "substitute or clamp",
        ),
        (
            "claude",
            json!({"effort": "minimal"}),
            "unsupported_selection",
            "substitute or clamp",
        ),
        (
            "claude",
            json!({"effort": "ludicrous"}),
            "invalid_request",
            "ludicrous",
        ),
        (
            "claude",
            json!({"model": "--print"}),
            "unsupported_selection",
            "substitute or clamp",
        ),
    ];
    for (harness, selection, code, needle) in cases {
        let fx = fixture();
        let bin = fake_harness(&fx, harness);
        let cwd = fx.home().to_string_lossy().to_string();
        let mut args =
            json!({"action": "start", "harness": harness, "cwd": cwd, "text": "must not run"});
        args.as_object_mut()
            .unwrap()
            .extend(selection.as_object().unwrap().clone());
        let result = call(&fx, &bin, args);
        let error = control_error(&result);
        assert_eq!(error["code"], code, "{harness} {needle}: {error}");
        assert_eq!(error["harness"], harness, "{harness} {needle}: {error}");
        assert_eq!(error["op"], "create", "{harness} {needle}: {error}");
        assert!(
            error["message"].as_str().unwrap_or("").contains(needle),
            "{harness} {needle}: {error}"
        );
        assert!(
            !fx.home().join(format!("{harness}-argv")).exists(),
            "{harness} {needle}: CLI ran"
        );
        assert!(
            !fx.home().join(".everett/spawned.jsonl").exists(),
            "{harness} {needle}: spawn recorded"
        );
    }
}

#[test]
fn stop_is_not_an_action_and_control_wake_is_t3_only() {
    let fx = fixture();
    let bin = fake_harness(&fx, "claude");
    let session = "0f2c7f4e-1111-4a3b-9c1d-123456789abc";
    let cwd = fx.home().to_string_lossy().to_string();
    fx.write(
        &format!(".claude/projects/p/{session}.jsonl"),
        &common::jsonl(&[json!({
            "type": "user", "sessionId": session, "cwd": cwd,
            "timestamp": chrono::Utc::now().to_rfc3339(),
            "message": {"role": "user", "content": "existing work"}
        })]),
    );

    let stopped = call(&fx, &bin, json!({"action": "stop", "session": session}));
    assert!(
        stopped.get("error").is_some() || stopped["isError"] == true,
        "{stopped}"
    );

    let woken = call(&fx, &bin, json!({"action": "wake", "session": session}));
    let error = control_error(&woken);
    assert_eq!(error["code"], "unsupported_operation", "{error}");
    assert_eq!(error["op"], "wake", "{error}");
    assert!(
        error["message"]
            .as_str()
            .unwrap_or("")
            .contains("mode=inbox"),
        "{error}"
    );
    assert!(
        !fx.home().join("claude-argv").exists(),
        "wake resumed Claude"
    );
    assert!(
        !fx.home()
            .join(format!(".everett/inbox/{session}.jsonl"))
            .exists(),
        "wake queued inbox content"
    );
}

#[test]
fn control_schema_exposes_capabilities_effort_muse_and_legacy_stop() {
    let fx = fixture();
    let responses = mcp_exchange(
        &fx,
        &[],
        &[("EVERETT_SESSION_ID", "caller")],
        &[("tools/list".to_string(), json!({}))],
    );
    let tools = responses[0]["result"]["tools"].as_array().unwrap();
    let control = tools
        .iter()
        .find(|tool| tool["name"] == "everett_control")
        .unwrap();
    let props = &control["inputSchema"]["properties"];
    let actions: Vec<_> = props["action"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(actions.contains(&"capabilities"), "{control}");
    assert!(actions.contains(&"stop"), "{control}");
    assert!(props.get("effort").is_some(), "{control}");
    let harnesses: Vec<_> = props["harness"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for harness in [
        "t3", "claude", "codex", "omp", "pi", "hermes", "grok", "devin", "muse",
    ] {
        assert!(harnesses.contains(&harness), "missing {harness}: {control}");
    }
    for field in ["provider", "model", "effort"] {
        let description = props[field]["description"].as_str().unwrap_or("");
        assert!(
            description.contains("unsupported for every harness")
                && description.contains("may substitute or clamp it"),
            "{field}: {description}"
        );
    }
}

#[test]
fn capabilities_covers_every_spawnable_harness_t3_and_muse_hooks() {
    let fx = fixture();
    let bin = fx.home().join("bin");
    let result = call(&fx, &bin, json!({"action": "capabilities"}));
    assert_eq!(result["isError"], false, "{result}");
    let matrix = tool_json(&result);
    let rows = matrix["harnesses"]
        .as_array()
        .unwrap_or_else(|| panic!("no harness rows: {matrix}"));
    let names: Vec<_> = rows
        .iter()
        .filter_map(|row| row["harness"].as_str())
        .collect();
    assert_eq!(
        rows.len(),
        everett::harness::SPAWNABLE.len() + 1,
        "{matrix}"
    );
    assert!(names.contains(&"t3"), "missing t3: {matrix}");
    for harness in everett::harness::SPAWNABLE {
        assert!(names.contains(harness), "missing {harness}: {matrix}");
    }
    let muse = rows.iter().find(|row| row["harness"] == "muse").unwrap();
    assert_eq!(muse["hooked"], true, "{muse}");
    assert!(
        everett::send::inbox_hooked("muse"),
        "the inbox delivery receipt hook bit must agree"
    );
    for row in rows {
        for op in [
            "create", "resume", "steer", "cancel", "wake", "inbox", "read",
        ] {
            assert!(row["ops"][op]["state"].is_string(), "missing {op}: {row}");
        }
    }

    let filtered = call(
        &fx,
        &bin,
        json!({"action": "capabilities", "harness": "muse"}),
    );
    let filtered = tool_json(&filtered);
    assert_eq!(
        filtered["harnesses"].as_array().unwrap().len(),
        1,
        "{filtered}"
    );
    assert_eq!(filtered["harnesses"][0]["harness"], "muse", "{filtered}");
}

#[test]
fn committed_capability_doc_matches_the_spec() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let committed = fs::read_to_string(root.join("docs/capabilities.md")).unwrap();
    assert_eq!(committed, everett::capability::markdown());
}

#[test]
fn headless_provider_model_and_effort_selection_are_unsupported() {
    for harness in [
        "claude", "codex", "omp", "pi", "hermes", "grok", "devin", "muse",
    ] {
        for (field, value) in [
            ("provider", "openai"),
            ("model", "some-model"),
            ("effort", "high"),
        ] {
            let fx = fixture();
            let bin = fake_harness(&fx, harness);
            let cwd = fx.home().to_string_lossy().to_string();
            let result = call(
                &fx,
                &bin,
                json!({"action":"start","harness":harness,"cwd":cwd,"text":"must not run",field:value}),
            );
            let error = control_error(&result);
            assert_eq!(
                error["code"], "unsupported_selection",
                "{harness} {field}: {error}"
            );
            assert_eq!(
                error["message"],
                format!("Everett cannot verify this selection before launch; {harness} may substitute or clamp it."),
                "{harness} {field}: {error}"
            );
            assert!(
                !fx.home().join(format!("{harness}-argv")).exists(),
                "{harness} {field} spawned"
            );
        }
    }
}

#[test]
fn create_only_selection_is_rejected_before_non_start_target_resolution() {
    let fx = fixture();
    let bin = fx.home().join("bin");
    for action in ["threads", "capabilities", "send", "wake", "read", "stop"] {
        let result = call(
            &fx,
            &bin,
            json!({"action":action,"session":"no-such-session","model":"some-model"}),
        );
        let error = control_error(&result);
        assert_eq!(error["code"], "invalid_request", "{action}: {error}");
        assert_eq!(error["op"], "create", "{action}: {error}");
    }
}

#[test]
fn typed_control_errors_are_structured_and_stop_points_to_capabilities() {
    let fx = fixture();
    let bin = fx.home().join("bin");
    let result = call(&fx, &bin, json!({"action":"stop","session":"anything"}));
    assert_eq!(result["isError"], true, "{result}");
    assert!(result.get("structuredContent").is_some(), "{result}");
    let typed = result["structuredContent"].clone();
    assert_eq!(typed["code"], "unsupported_operation", "{typed}");
    assert!(
        typed["message"]
            .as_str()
            .unwrap_or("")
            .contains("capabilities"),
        "{typed}"
    );
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("unsupported_operation"),
        "{result}"
    );
}

#[test]
fn invalid_control_start_does_not_write_mcp_log() {
    let fx = fixture();
    let bin = fake_harness(&fx, "devin");
    let cwd = fx.home().to_string_lossy().to_string();
    let result = call(
        &fx,
        &bin,
        json!({"action":"start","harness":"devin","cwd":cwd,"text":"must not run","effort":"high"}),
    );
    assert_eq!(result["isError"], true, "{result}");
    let log = fs::read_to_string(fx.home().join(".everett/mcp.log")).unwrap_or_default();
    assert!(
        !log.contains("\"event\":\"call\""),
        "rejected call wrote a per-call record: {log}"
    );
}

fn write_muse_session(fx: &common::Fixture) {
    let data = fx.home().join(".local/share/muse");
    let log_dir = data.join("sessions/2026/12/04/m-1");
    fs::create_dir_all(&log_dir).unwrap();
    let log = log_dir.join("session.jsonl");
    fs::write(
        &log,
        "{\"payload_type\":\"runtime.user_intent.accepted\",\"payload\":{\"model_messages\":[{\"content\":[{\"kind\":\"text\",\"text\":\"muse task\"}]}]}}\n",
    )
    .unwrap();
    let con = rusqlite::Connection::open(data.join("session-index.db")).unwrap();
    let now_us = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64;
    con.execute_batch(
        "CREATE TABLE sessions (
            session_id TEXT PRIMARY KEY, session_stream_id TEXT, session_dir TEXT,
            session_log_path TEXT, layout TEXT, workspace_root TEXT, workspace_key TEXT,
            provider_id TEXT, model_id TEXT, git_branch TEXT, title TEXT,
            first_user_prompt TEXT, created_at_us INTEGER, updated_at_us INTEGER);",
    )
    .unwrap();
    con.execute(
        "INSERT INTO sessions (session_id, session_stream_id, session_dir, session_log_path,
            layout, workspace_root, title, first_user_prompt, created_at_us, updated_at_us)
         VALUES ('m-1','s-1',?1,?2,'v1',?3,'Muse task','muse task',?4,?4)",
        rusqlite::params![
            log_dir.to_string_lossy().to_string(),
            log.to_string_lossy().to_string(),
            fx.home().to_string_lossy().to_string(),
            now_us - 60_000_000
        ],
    )
    .unwrap();
}

fn write_claude_session(fx: &common::Fixture, id: &str) {
    let cwd = fx.home().to_string_lossy().into_owned();
    fx.write(
        &format!(".claude/projects/p/{id}.jsonl"),
        &common::jsonl(&[json!({"type":"user","sessionId":id,"cwd":cwd,
            "timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"claude task"}})]),
    );
    let quiet = std::time::SystemTime::now() - std::time::Duration::from_secs(300);
    fs::File::options()
        .write(true)
        .open(fx.home().join(format!(".claude/projects/p/{id}.jsonl")))
        .unwrap()
        .set_modified(quiet)
        .unwrap();
}

#[test]
fn capabilities_report_effective_t3_launcher_separately_from_adapter_support() {
    let fx = fixture();
    let version = "0.1.12-nightly.20261124.5191";
    let installed = fx.home().join(".t3/runtime/versions").join(version);
    fs::create_dir_all(&installed).unwrap();
    fs::write(
        fx.home().join(".t3/runtime/service-state.json"),
        json!({"protocol":4,"activeVersion":version}).to_string(),
    )
    .unwrap();
    fs::write(installed.join(".install-complete"), format!("{version}\n")).unwrap();
    let managed = installed.join("t3");
    fs::write(&managed, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&managed, fs::Permissions::from_mode(0o755)).unwrap();
    let override_bin = fake_t3(&fx);
    let result = call_t3(
        &fx,
        &override_bin,
        json!({"action":"capabilities","harness":"t3"}),
    );
    assert_eq!(result["isError"], false, "{result}");
    let row = tool_json(&result)["harnesses"][0].clone();
    assert_eq!(row["ops"]["create"]["state"], "supported", "{row}");
    assert_eq!(row["launcher"]["kind"], "env_override", "{row}");
    assert_eq!(row["launcher"]["path"], override_bin, "{row}");
    assert_eq!(row["launcher"]["found"], true, "{row}");
}

#[test]
fn wake_cells_are_scoped_to_control_and_send_entry_points() {
    let fx = fixture();
    let result = call(
        &fx,
        &fx.home().join("bin"),
        json!({"action":"capabilities"}),
    );
    assert_eq!(result["isError"], false, "{result}");
    let rows = tool_json(&result)["harnesses"].as_array().unwrap().clone();
    let row = |harness: &str| {
        rows.iter()
            .find(|row| row["harness"] == harness)
            .unwrap()
            .clone()
    };
    let claude_wake = &row("claude")["ops"]["wake"];
    assert_eq!(claude_wake["state"], "unsupported", "{claude_wake}");
    assert!(
        claude_wake["surface"]
            .as_str()
            .unwrap_or("")
            .contains("everett_control action=wake"),
        "{claude_wake}"
    );
    let send = &claude_wake["entry_points"]["everett_send mode=ping"];
    assert_eq!(send["state"], "partial", "{claude_wake}");
    assert!(
        send["reason"].as_str().unwrap_or("").contains("native"),
        "{claude_wake}"
    );
    assert!(
        send["reason"].as_str().unwrap_or("").contains("T3-bound"),
        "{claude_wake}"
    );
    let omp_send = &row("omp")["ops"]["wake"]["entry_points"]["everett_send mode=ping"];
    assert_eq!(omp_send["state"], "partial", "{omp_send}");
    assert!(
        omp_send["reason"]
            .as_str()
            .unwrap_or("")
            .contains("watcher"),
        "{omp_send}"
    );
    assert!(
        omp_send["reason"]
            .as_str()
            .unwrap_or("")
            .contains("T3-bound"),
        "{omp_send}"
    );
    assert_eq!(
        row("t3")["ops"]["wake"]["entry_points"]["everett_control action=wake"]["state"],
        "supported"
    );
}

#[test]
fn muse_ping_failure_is_typed_control_error_on_the_wire() {
    let fx = fixture();
    write_muse_session(&fx);
    let result = mcp_calls(
        &fx,
        &[],
        &[("EVERETT_SESSION_ID", "caller")],
        &[(
            "everett_send",
            json!({"to":"m-1","text":"continue","mode":"ping","timeout":1}),
        )],
    )
    .remove(0);
    assert_eq!(result["isError"], true, "{result}");
    let typed = &result["structuredContent"];
    assert_eq!(typed["code"], "unsupported_operation", "{result}");
    assert_eq!(typed["harness"], "muse", "{result}");
    assert_eq!(typed["op"], "resume", "{result}");
    assert!(
        typed["message"]
            .as_str()
            .unwrap_or("")
            .contains("muse exec --session-id"),
        "{result}"
    );
}

#[test]
fn broadcast_reports_sequential_partial_delivery_and_typed_target_failures() {
    let fx = fixture();
    write_muse_session(&fx);
    write_claude_session(&fx, "c-broadcast-partial");
    let bin = fake_harness(&fx, "claude");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let result = mcp_calls(
        &fx,
        &[],
        &[("PATH", &path), ("EVERETT_SESSION_ID", "caller")],
        &[(
            "everett_broadcast",
            json!({"targets":["m-1","c-broadcast-partial"],"text":"continue","timeout":1}),
        )],
    )
    .remove(0);
    assert_eq!(result["isError"], false, "{result}");
    let receipt = tool_json(&result);
    assert_eq!(receipt["delivery"], "sequential", "{receipt}");
    assert_eq!(receipt["partial_delivery_possible"], true, "{receipt}");
    assert_eq!(receipt["sent"], 1, "{receipt}");
    assert_eq!(receipt["failed"], 1, "{receipt}");
    let failure = receipt["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["target"] == "m-1")
        .unwrap();
    assert_eq!(failure["code"], "unsupported_operation", "{failure}");
    assert_eq!(failure["harness"], "muse", "{failure}");
    assert!(
        !failure["error"].as_str().unwrap_or("").starts_with('{'),
        "{failure}"
    );
    assert_eq!(failure["control_error"]["op"], "resume", "{failure}");
}

fn plant_t3_thread(fx: &common::Fixture, thread: &str, session: &str) {
    let path = fx.home().join(".t3/userdata/statev2.sqlite");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let con = rusqlite::Connection::open(path).unwrap();
    con.execute_batch(include_str!("fixtures/t3_v2.sql")).unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    con.execute("INSERT INTO projection_projects VALUES ('p','Project','/work/project',NULL,'[]',?1,?1,NULL)", [&now]).unwrap();
    con.execute(
        "INSERT INTO orchestration_v2_projection_threads (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,active_provider_thread_id,created_at,updated_at,payload_json) VALUES (?1,'p','T3 wake task','codex','full-access','default','provider',?2,?2,'{}')",
        [thread, &now],
    ).unwrap();
    con.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads (provider_thread_id,thread_id,provider,driver,status,updated_at,payload_json) VALUES ('provider',?1,'codex','codex','idle',?2,?3)",
        [thread, &now, &json!({"driver":"codex","nativeThreadRef":{"driver":"codex","nativeId":session,"strength":"strong"}}).to_string()],
    ).unwrap();
}

fn failing_t3_send(fx: &common::Fixture, thread: &str) -> String {
    let path = fx.home().join("fake-t3-failing");
    let receipt = json!({"threadId":thread,"messageId":"t3-message","runId":"run-1","status":"running","delivery":"started"});
    fs::write(
        &path,
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$HOME/t3-argv\"\nprintf '%s\\n' '{receipt}'\nexit 1\n"),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn broadcast_counts_retained_unconfirmed_nudge_as_possible_delivery_and_failure() {
    let fx = fixture();
    let thread = "broadcast-t3-thread";
    plant_t3_thread(&fx, thread, "broadcast-provider-session");
    write_claude_session(&fx, "c-broadcast-recovery");
    let t3 = failing_t3_send(&fx, thread);
    let bin = fake_harness(&fx, "claude");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let result = mcp_calls(
        &fx,
        &[],
        &[("PATH", &path), ("EVERETT_T3_BIN", &t3), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_broadcast", json!({"targets":[thread,"c-broadcast-recovery"],"text":"continue","timeout":1}))],
    )
    .remove(0);
    assert_eq!(result["isError"], false, "{result}");
    let receipt = tool_json(&result);
    let t3_result = receipt["results"].as_array().unwrap().iter().find(|row| row["target"] == thread).unwrap();
    assert_eq!(t3_result["ok"], false, "{t3_result}");
    assert!(t3_result["message_id"].as_str().unwrap_or("").starts_with('m'), "{t3_result}");
    assert!(receipt["results"].as_array().unwrap().iter().any(|row| row["target"] == "c-broadcast-recovery" && row["ok"] == true), "{receipt}");
    assert_eq!(receipt["partial_delivery_possible"], true, "{receipt}");
}

#[test]
fn broadcast_single_unconfirmed_target_is_not_partial_delivery() {
    let fx = fixture();
    let thread = "broadcast-t3-single";
    plant_t3_thread(&fx, thread, "broadcast-provider-single");
    let t3 = failing_t3_send(&fx, thread);
    let result = mcp_calls(
        &fx,
        &[],
        &[("EVERETT_T3_BIN", &t3), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_broadcast", json!({"targets":[thread],"text":"continue","timeout":1}))],
    )
    .remove(0);
    assert_eq!(result["isError"], false, "{result}");
    let receipt = tool_json(&result);
    assert_eq!(receipt["results"][0]["ok"], false, "{receipt}");
    assert!(receipt["results"][0]["message_id"].as_str().unwrap_or("").starts_with('m'), "{receipt}");
    assert_eq!(receipt["partial_delivery_possible"], false, "{receipt}");
}

#[test]
fn broadcast_confirmed_successes_do_not_count_retained_inbox_ids_as_failures() {
    let fx = fixture();
    let thread = "broadcast-t3-success";
    plant_t3_thread(&fx, thread, "broadcast-provider-success");
    write_claude_session(&fx, "c-broadcast-success");
    let receipt = json!({"threadId":thread,"messageId":"t3-message","runId":"run-1","status":"running","delivery":"started"});
    let t3_path = fx.home().join("fake-t3-success");
    fs::write(&t3_path, format!("#!/bin/sh\nprintf '%s\\n' '{receipt}'\n")).unwrap();
    fs::set_permissions(&t3_path, fs::Permissions::from_mode(0o700)).unwrap();
    let t3 = t3_path.to_string_lossy().into_owned();
    let bin = fake_harness(&fx, "claude");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let result = mcp_calls(
        &fx,
        &[],
        &[("PATH", &path), ("EVERETT_T3_BIN", &t3), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_broadcast", json!({"targets":[thread,"c-broadcast-success"],"text":"continue","timeout":1}))],
    )
    .remove(0);
    assert_eq!(result["isError"], false, "{result}");
    let receipt = tool_json(&result);
    assert_eq!(receipt["sent"], 2, "{receipt}");
    assert_eq!(receipt["failed"], 0, "{receipt}");
    assert_eq!(receipt["partial_delivery_possible"], false, "{receipt}");
}

#[test]
fn broadcast_description_documents_sequential_partial_delivery() {
    let fx = fixture();
    let responses = mcp_exchange(&fx, &[], &[], &[("tools/list".to_string(), json!({}))]);
    let tools = responses[0]["result"]["tools"].as_array().unwrap();
    let broadcast = tools
        .iter()
        .find(|tool| tool["name"] == "everett_broadcast")
        .unwrap();
    let description = broadcast["description"].as_str().unwrap_or("");
    assert!(description.contains("sequential"), "{description}");
    assert!(description.contains("does not roll back"), "{description}");
}

fn fake_t3(fx: &common::Fixture) -> String {
    let path = fx.home().join("fake-t3");
    let thread = "thread-123";
    let start = json!({"threadId":thread,"projectId":"project-1","runId":"run-1"});
    fs::write(
        &path,
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$HOME/t3-argv\"\nprintf '%s\\n' '{start}'\n"),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path.to_string_lossy().into_owned()
}

fn call_t3(fx: &common::Fixture, t3: &str, args: Value) -> Value {
    mcp_calls(
        fx,
        &[],
        &[("EVERETT_T3_BIN", t3), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", args)],
    )
    .remove(0)
}

#[test]
fn local_t3_selection_is_rejected_before_dispatch_and_plain_cwd_start_is_allowed() {
    for selection in [
        json!({"provider":"codex"}),
        json!({"provider":"codex","model":"gpt"}),
        json!({"model":"gpt"}),
        json!({"effort":"high"}),
    ] {
        let fx = fixture();
        let t3 = fake_t3(&fx);
        let mut request = json!({"action":"start","project":"/work/p","text":"build"});
        request
            .as_object_mut()
            .unwrap()
            .extend(selection.as_object().unwrap().clone());
        let result = call_t3(&fx, &t3, request);
        let error = control_error(&result);
        assert_eq!(error["code"], "unsupported_selection", "{error}");
        assert_eq!(error["harness"], "t3", "{error}");
        assert_eq!(
            error["message"],
            "Everett cannot verify this selection before launch; t3 may substitute or clamp it. Use the attested T3 MCP gateway path instead.",
            "{error}"
        );
        assert!(!fx.home().join("t3-argv").exists(), "selection reached t3");
    }

    let fx = fixture();
    let t3 = fake_t3(&fx);
    let cwd = fx.home().to_string_lossy().to_string();
    let result = call_t3(
        &fx,
        &t3,
        json!({"action":"start","harness":"t3","cwd":cwd,"text":"build"}),
    );
    assert_eq!(result["isError"], false, "{result}");
    assert!(
        fx.home().join("t3-argv").exists(),
        "valid plain T3 cwd start did not dispatch"
    );
}

#[test]
fn stop_and_empty_start_do_not_write_mcp_log() {
    for args in [
        json!({"action":"stop","session":"anything"}),
        json!({"action":"start","harness":"claude","cwd":".","text":"   "}),
        json!({"action":"start","harness":"claude","cwd":"/definitely/missing","text":"x"}),
    ] {
        let fx = fixture();
        let result = call(&fx, &fx.home().join("bin"), args);
        assert_eq!(result["isError"], true, "{result}");
        let log = fs::read_to_string(fx.home().join(".everett/mcp.log")).unwrap_or_default();
        assert!(
            !log.contains("\"event\":\"call\""),
            "rejected call logged: {log}"
        );
    }
}

#[test]
fn t3_missing_destination_and_zero_timeout_do_not_write_mcp_log() {
    for args in [
        json!({"action":"start","harness":"t3","text":"build"}),
        json!({"action":"start","harness":"t3","cwd":".","text":"build","timeout":0}),
    ] {
        let fx = fixture();
        let t3 = fake_t3(&fx);
        let result = call_t3(&fx, &t3, args);
        assert_eq!(result["isError"], true, "{result}");
        let log = fs::read_to_string(fx.home().join(".everett/mcp.log")).unwrap_or_default();
        assert!(
            !log.contains("\"event\":\"call\""),
            "invalid start logged: {log}"
        );
    }
}

#[test]
fn cli_capabilities_requires_local_lineage_before_launcher_discovery() {
    let fx = fixture();
    common::claude_inbox_owner(&fx.home(), "caller");
    fx.write(".everett/inbox/relay-context/claude/caller.json", &json!({"hops": 1}).to_string());
    fx.write(".t3/runtime/service-state.json", &json!({"protocol":4,"activeVersion":"secret-runtime"}).to_string());
    let mut cmd = common::fixture_command(&fx.home());
    cmd.args(["control", "capabilities"]).env("EVERETT_SESSION_ID", "caller");
    let out = cmd.output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("Remote-derived"), "{text}");
    assert!(!text.contains("secret-runtime"), "{text}");
}

#[test]
fn t3_missing_fallback_cwd_is_typed_invalid_before_log_or_launch() {
    let fx = fixture();
    let t3 = fake_t3(&fx);
    let missing = fx.home().join("missing-cwd");
    let result = call_t3(
        &fx,
        &t3,
        json!({"action":"start","harness":"t3","cwd":missing,"text":"build"}),
    );
    let error = control_error(&result);
    assert_eq!(error["code"], "invalid_request", "{error}");
    assert_eq!(error["harness"], "t3", "{error}");
    assert!(error["message"].as_str().unwrap_or("").contains("cwd"), "{error}");
    assert!(!fx.home().join("t3-argv").exists(), "missing cwd reached t3");
    let log = fs::read_to_string(fx.home().join(".everett/mcp.log")).unwrap_or_default();
    assert!(!log.contains("\"event\":\"call\""), "missing cwd logged: {log}");
}

#[test]
fn cli_capabilities_markdown_requires_local_lineage() {
    let fx = fixture();
    common::claude_inbox_owner(&fx.home(), "caller");
    fx.write(".everett/inbox/relay-context/claude/caller.json", &json!({"hops": 1}).to_string());
    let mut cmd = common::fixture_command(&fx.home());
    cmd.args(["control", "capabilities", "--markdown"]).env("EVERETT_SESSION_ID", "caller");
    let out = cmd.output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("Remote-derived"), "{text}");
    assert!(!text.contains("# Everett control capability matrix"), "{text}");
}

#[test]
fn markdown_uses_the_same_provider_and_binding_predicates_as_json() {
    let text = everett::capability::markdown();
    assert!(
        text.contains(
            "Everett cannot verify this selection before launch; t3 may substitute or clamp it."
        ),
        "{text}"
    );
    assert!(text.contains("T3-bound"), "{text}");
}
