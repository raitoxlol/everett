mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use common::{fixture, mcp_calls, tool_json};
use serde_json::{json, Value};

const THREAD: &str = "thread-123";
const CLAUDE: &str = "0f2c7f4e-1111-4a3b-9c1d-123456789abc";

/// Records argv and answers like `t3 ... --json`; exit 2 mimics "waiting for an answer".
fn fake_t3(fx: &common::Fixture, exit: i32) -> String {
    let path = fx.home().join("fake-t3");
    let send = common::t3_send_receipt(THREAD);
    let start = json!({"threadId":THREAD,"projectId":"project-1","runId":"run-1"});
    let waited = json!({"threadId":THREAD,"runId":"run-1","status":if exit == 2 { "waiting" } else { "completed" },"reply":null,"error":null});
    let list = json!([{"threadId":THREAD}]);
    fs::write(&path, format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$HOME/t3-argv\"\necho 'noise' >&2\ncase \"$2\" in\nlist) receipt='{list}' ;;\nstart) receipt='{start}' ;;\n*) receipt='{send}' ;;\nesac\nfor arg in \"$@\"; do\nif [ \"$arg\" = --wait ]; then receipt='{waited}'; fi\ndone\nprintf '%s\\n' \"$receipt\"\nexit {exit}\n"
    )).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path.to_string_lossy().into_owned()
}

fn argv(fx: &common::Fixture) -> Vec<String> {
    fs::read_to_string(fx.home().join("t3-argv")).unwrap().lines().map(str::to_string).collect()
}

fn call(fx: &common::Fixture, t3: &str, args: Value) -> Value {
    let out = mcp_calls(fx, &[], &[("EVERETT_T3_BIN", t3), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", args)]);
    out[0].clone()
}

#[test]
fn t3_threads_start_send_and_read_use_the_t3_cli() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);

    let r = tool_json(&call(&fx, &t3, json!({"action":"threads","project":"/work/p"})));
    assert_eq!(r["result"][0]["threadId"], THREAD, "{r}");
    assert_eq!(argv(&fx), ["thread", "list", "--json", "--project", "/work/p"]);

    let r = tool_json(&call(&fx, &t3, json!({"action":"start","project":"/work/p","text":"build it",
        "title":"T","worktree":"main","branch":"b","wait":true})));
    assert_eq!((r["via"].clone(), r["started"].clone(), r["result"]["threadId"].clone()), (json!("t3"), json!(true), json!(THREAD)), "{r}");
    assert_eq!(argv(&fx), ["thread", "start", "--json", "--title", "T",
        "--worktree", "main", "--branch", "b", "--wait", "/work/p", "build it"]);

    let r = tool_json(&call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"next step"})));
    assert_eq!(r["sent"], true, "{r}");
    assert_eq!(argv(&fx), ["thread", "send", "--json", THREAD, "next step"]);

    let r = tool_json(&call(&fx, &t3, json!({"action":"wake","thread":THREAD})));
    assert_eq!(r["sent"], true, "{r}");
    assert!(argv(&fx)[4].contains("everett_inbox"));

    let r = tool_json(&call(&fx, &t3, json!({"action":"read","thread":THREAD,"messages":3})));
    assert_eq!(r["thread"], THREAD, "{r}");
    assert_eq!(argv(&fx), ["thread", "show", "--json", "--messages", "3", THREAD]);
}

#[test]
fn t3_threads_uses_the_active_managed_runtime_ahead_of_a_broken_shim() {
    let fx = fixture();
    let path = fx.home().join("bin");
    let shim = fx.write("bin/t3", "#!/bin/sh\necho broken-shim >&2\nexit 1\n");
    fs::set_permissions(shim, fs::Permissions::from_mode(0o700)).unwrap();

    let active = fx.home().join(".t3/runtime/versions/0.1.10/t3");
    fx.write(".t3/runtime/service-state.json", r#"{"protocol":3,"activeVersion":"0.1.10"}"#);
    fx.write(".t3/runtime/versions/0.1.10/.install-complete", "0.1.10\n");
    fs::rename(fake_t3(&fx, 0), &active).unwrap();

    let path = path.to_str().unwrap();
    let run = |extra: &[(&str, &str)]| {
        let mut env = vec![("PATH", path), ("EVERETT_SESSION_ID", "caller")];
        env.extend_from_slice(extra);
        mcp_calls(&fx, &[], &env, &[("everett_control", json!({"action": "threads"}))]).remove(0)
    };
    let result = run(&[]);
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(tool_json(&result)["result"][0]["threadId"], THREAD);

    let result = run(&[("EVERETT_T3_BIN", "t3")]);
    assert_eq!(result["isError"], true, "{result}");
    assert!(result.to_string().contains("broken-shim"), "{result}");

    fx.write("bin/t3", "#!/bin/sh\necho '[]'\n");
    for (version, dir, protocol, marker) in [
        ("0.1", ".t3/runtime/versions/0.1", 3, "0.1"),
        ("0.1.10", ".t3/runtime/versions/0.1.10", 999, "0.1.10"),
        ("0.1.10", ".t3/runtime/versions/0.1.10", 3, "0.1.11"),
        ("../../bin", ".t3/bin", 3, "../../bin"),
    ] {
        fx.write(".t3/runtime/service-state.json", &json!({
            "protocol": protocol, "activeVersion": version
        }).to_string());
        fx.write(&format!("{dir}/.install-complete"), marker);
        fs::rename(fake_t3(&fx, 0), fx.home().join(dir).join("t3")).unwrap();
        let result = run(&[]);
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(tool_json(&result)["result"], json!([]), "{version}: {result}");
    }
}

#[test]
fn t3_waiting_for_answer_is_reported_not_failed() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 2);
    let r = tool_json(&call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"go","wait":true})));
    assert_eq!(r["result"]["waiting_for_answer"], true, "{r}");
}

#[test]
fn t3_failure_and_bad_arguments_are_errors() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 1);
    let r = call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"go"}));
    assert_eq!(r["isError"], true, "{r}");
    let r = call(&fx, &t3, json!({"action":"start","project":"/p","text":"x","provider":"codex"}));
    assert_eq!(r["isError"], true, "{r}");
    let r = call(&fx, &t3, json!({"action":"start","text":"x"}));
    assert_eq!(r["isError"], true, "{r}");
    let r = call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"   "}));
    assert_eq!(r["isError"], true, "{r}");
}

#[test]
fn read_returns_any_harness_transcript_tail_and_stop_is_removed() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    let cwd = fx.home().to_string_lossy().into_owned();
    let rows = [
        json!({"type":"user","sessionId":CLAUDE,"cwd":cwd,"timestamp":"2026-11-10T00:00:00Z","message":{"role":"user","content":"first ask"}}),
        json!({"type":"assistant","sessionId":CLAUDE,"cwd":cwd,"timestamp":"2026-11-10T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"first answer"}]}}),
        json!({"type":"user","sessionId":CLAUDE,"cwd":cwd,"timestamp":"2026-11-10T00:00:02Z","message":{"role":"user","content":"second ask"}}),
    ];
    fx.write(&format!(".claude/projects/p/{CLAUDE}.jsonl"), &common::jsonl(&rows));

    let r = tool_json(&call(&fx, &t3, json!({"action":"read","session":CLAUDE,"messages":2})));
    assert_eq!(r["via"], "transcript", "{r}");
    assert_eq!(r["harness"], "claude");
    assert_eq!(r["messages"], json!([{"role":"assistant","text":"first answer"},{"role":"user","text":"second ask"}]));
    assert!(!fx.home().join("t3-argv").exists(), "a non-T3 read must not call t3");

    let r = call(&fx, &t3, json!({"action":"stop","session":CLAUDE}));
    assert_eq!(r["isError"], true, "{r}");
    assert_eq!(r["structuredContent"]["code"], "unsupported_operation", "{r}");
    assert_eq!(r["structuredContent"]["op"], "cancel", "{r}");
    assert!(r["structuredContent"]["message"].as_str().unwrap_or("").contains("action=capabilities"), "{r}");
}

#[test]
fn read_handles_hermes_db_and_grok_session_dirs() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    let db = fx.home().join(".hermes/state.db");
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let con = rusqlite::Connection::open(&db).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
    con.execute_batch("CREATE TABLE sessions (id TEXT, source TEXT, started_at REAL, cwd TEXT, title TEXT,
            profile_name TEXT, last_activity_at REAL);
         CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT);").unwrap();
    con.execute("INSERT INTO sessions VALUES ('h-1','cli',?1,'/work/herm','Hermes run','',?1)", [now - 60.0]).unwrap();
    for (role, text) in [("user", "hermes ask"), ("tool", "skip"), ("assistant", "hermes answer"), ("user", "hermes again")] {
        con.execute("INSERT INTO messages (session_id, role, content) VALUES ('h-1',?1,?2)", [role, text]).unwrap();
    }
    drop(con);
    let r = tool_json(&call(&fx, &t3, json!({"action":"read","session":"h-1","messages":2})));
    assert_eq!(r["harness"], "hermes", "{r}");
    assert_eq!(r["messages"], json!([{"role":"assistant","text":"hermes answer"},{"role":"user","text":"hermes again"}]));

    let sid = "4d1c2b3a-0000-4000-8000-00000000g0k1";
    let folder = fx.home().join(".grok/sessions").join(everett::adapters::grok::quote("/work/grok")).join(sid);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("summary.json"), json!({"info":{"id":sid,"cwd":"/work/grok"},"created_at":"2026-11-10T00:00:00Z","last_active_at":"2026-11-10T00:05:00Z"}).to_string()).unwrap();
    fs::write(folder.join("chat_history.jsonl"), common::jsonl(&[
        json!({"type":"system","content":"You are Grok."}),
        json!({"type":"user","synthetic_reason":"system_reminder","content":[{"type":"text","text":"reminder"}]}),
        json!({"type":"user","content":[{"type":"text","text":"grok ask"}]}),
        json!({"type":"assistant","content":"grok answer"}),
    ])).unwrap();
    let r = tool_json(&call(&fx, &t3, json!({"action":"read","session":sid})));
    assert_eq!(r["harness"], "grok", "{r}");
    assert_eq!(r["messages"], json!([{"role":"user","text":"grok ask"},{"role":"assistant","text":"grok answer"}]));
}

#[test]
fn hop_limit_blocks_starts_and_sends() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    for args in [json!({"action":"start","project":"/p","text":"x"}), json!({"action":"send","thread":THREAD,"text":"x"}),
                 json!({"action":"start","harness":"codex","cwd":"/","text":"x"})] {
        let out = mcp_calls(&fx, &[], &[("EVERETT_T3_BIN", t3.as_str()), ("EVERETT_SESSION_ID", "caller"), ("EVERETT_HOPS", "99")],
            &[("everett_control", args.clone())]);
        assert_eq!(out[0]["isError"], true, "{args}: {}", out[0]);
        assert!(out[0].to_string().contains("Hop limit"), "{}", out[0]);
    }
    assert!(!fx.home().join("t3-argv").exists(), "t3 must not run past the hop limit");
}

#[test]
fn remote_derived_caller_is_refused_for_every_action() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    common::claude_inbox_owner(&fx.home(), "caller");
    fx.write(".everett/inbox/relay-context/claude/caller.json", &json!({"hops": 1}).to_string());
    for action in ["threads", "read", "capabilities", "start", "send", "wake"] {
        let r = call(&fx, &t3, json!({"action": action, "thread": THREAD, "project":"/work/p", "text":"must not dispatch"}));
        assert_eq!(r["isError"], true, "{action}: {r}");
        assert!(r.to_string().contains("Remote-derived"), "{action}: {r}");
    }
    assert!(!fx.home().join("t3-argv").exists(), "t3 must not run for a remote-derived caller");
}

#[test]
fn remote_derived_caller_is_authorized_before_preflight_or_capability_data() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    common::claude_inbox_owner(&fx.home(), "caller");
    fx.write(".everett/inbox/relay-context/claude/caller.json", &json!({"hops": 1}).to_string());
    for args in [
        json!({"action":"start","harness":"codex","cwd":"/","text":"x","model":"gpt"}),
        json!({"action":"capabilities"}),
    ] {
        let r = call(&fx, &t3, args);
        assert_eq!(r["isError"], true, "{r}");
        assert!(r.to_string().contains("Remote-derived"), "{r}");
        assert!(!r.to_string().contains("unsupported_selection"), "{r}");
        assert!(!r.to_string().contains("harnesses"), "{r}");
    }
}

#[test]
fn t3_send_carries_hops_to_the_receiving_session() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    let db = fx.home().join(".t3/userdata/statev2.sqlite");
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let con = rusqlite::Connection::open(&db).unwrap();
    con.execute_batch(include_str!("fixtures/t3_v2.sql")).unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    con.execute("INSERT INTO projection_projects VALUES ('p','Project','/work/project',NULL,'[]',?1,?1,NULL)", [&now]).unwrap();
    con.execute("INSERT INTO orchestration_v2_projection_threads (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,active_provider_thread_id,created_at,updated_at,payload_json) VALUES (?1,'p','T','codex','full-access','default','provider',?2,?2,'{}')", [THREAD, &now]).unwrap();
    con.execute("INSERT INTO orchestration_v2_projection_provider_threads (provider_thread_id,thread_id,provider,driver,status,updated_at,payload_json) VALUES ('provider',?1,'codex','codex','idle',?2,?3)",
        [THREAD, &now, &json!({"driver":"codex","nativeThreadRef":{"driver":"codex","nativeId":"recv-session","strength":"strong"}}).to_string()]).unwrap();
    drop(con);
    let send = |caller: &str, hops: &str| mcp_calls(&fx, &[], &[("EVERETT_T3_BIN", t3.as_str()), ("EVERETT_SESSION_ID", caller), ("EVERETT_HOPS", hops)],
        &[("everett_control", json!({"action":"send","thread":THREAD,"text":"go"}))])[0].clone();
    let invalid = call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"must not send","timeout":0}));
    assert_eq!(invalid["isError"], true, "{invalid}");
    assert!(!fx.home().join(".everett/inbox/hops/codex/recv-session.json").exists(), "invalid arguments must not taint the receiver");
    // The fake t3 snapshots the receiver's hop record while it is still running.
    fs::write(&t3, format!("#!/bin/sh\ncat \"$HOME/.everett/inbox/hops/codex/recv-session.json\" > \"$HOME/hops-during-send\" 2>/dev/null\nprintf '%s\\n' '{}'\n", common::t3_send_receipt(THREAD))).unwrap();
    assert_ne!(send("caller", "2")["isError"], true);
    let during: Value = serde_json::from_str(&fs::read_to_string(fx.home().join("hops-during-send")).unwrap()).unwrap();
    assert_eq!(during["hops"], 3, "hop state must exist before the receiver runs");
    // The receiving session now carries hop 3 (the limit), so it cannot forward again.
    let r = send("recv-session", "0");
    assert_eq!(r["isError"], true, "{r}");
    assert!(r.to_string().contains("Hop limit"), "{r}");
}

#[test]
fn t3_without_a_json_receipt_never_claims_start_or_send_success() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    for exit in [0, 2] {
        fs::write(&t3, format!("#!/bin/sh\nprintf '%s\\n' 'USAGE: t3 <subcommand>'\nexit {exit}\n")).unwrap();
        for args in [
            json!({"action":"start","project":"/work/p","text":"build it"}),
            json!({"action":"send","thread":THREAD,"text":"next step"}),
        ] {
            let r = call(&fx, &t3, args);
            assert_eq!(r["isError"], true, "exit {exit}: {r}");
            assert!(r.to_string().contains("JSON receipt"), "{r}");
        }
    }
}

#[test]
fn invalid_control_timeout_never_dispatches_or_queues() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    fx.write(&format!(".claude/projects/p/{CLAUDE}.jsonl"), &common::jsonl(&[
        json!({"type":"user","sessionId":CLAUDE,"cwd":fx.home(),"timestamp":chrono::Utc::now().to_rfc3339(),"message":{"role":"user","content":"hello"}}),
    ]));
    for timeout in [0.0, -1.0] {
        for target in [json!({"thread":THREAD}), json!({"session":CLAUDE})] {
            let mut args = target.as_object().unwrap().clone();
            args.extend(json!({"action":"send","text":"must not send","timeout":timeout}).as_object().unwrap().clone());
            let r = call(&fx, &t3, Value::Object(args));
            assert_eq!(r["isError"], true, "{r}");
            assert!(r.to_string().contains("timeout"), "{r}");
        }
    }
    assert!(!fx.home().join("t3-argv").exists());
    assert!(!fx.home().join(format!(".everett/inbox/{CLAUDE}.jsonl")).exists());
    let log = fs::read_to_string(fx.home().join(".everett/mcp.log")).unwrap_or_default();
    assert!(!log.contains("\"event\":\"call\""), "invalid timeout logged: {log}");
}

#[test]
fn control_forwards_timeout_to_non_t3_ping() {
    let fx = fixture();
    let id = "codex-timeout-target";
    fx.write(".codex/sessions/2026/11/14/target.jsonl", &common::jsonl(&[
        json!({"type":"session_meta","payload":{"id":id,"cwd":fx.home(),"timestamp":chrono::Utc::now().to_rfc3339()}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ready"}]}}),
    ]));
    fs::File::open(fx.home().join(".codex/sessions/2026/11/14/target.jsonl")).unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120)).unwrap();
    let binary = fx.write("bin/codex", "#!/bin/sh\nprintf invoked > \"$HOME/codex-invoked\"\nexec sleep 3\n");
    fs::set_permissions(binary, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", fx.home().join("bin").display(), common::HERMETIC_PATH);
    let results = mcp_calls(&fx, &[], &[("PATH",&path),("EVERETT_SESSION_ID","caller")],
        &[("everett_control",json!({"action":"send","session":id,"text":"go","timeout":1}))]);
    assert!(fx.home().join("codex-invoked").exists(), "{}", results[0]);
    assert_eq!(results[0]["isError"],true,"{}",results[0]);
    assert!(results[0].to_string().contains("did not reply within 1s"),"{}",results[0]);
}

#[test]
fn t3_semantically_invalid_receipts_never_confirm_dispatch() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    for receipt in [json!({"accepted":false}), json!({}), json!([])] {
        fs::write(&t3, format!("#!/bin/sh\nprintf '%s\\n' '{}'\n", receipt)).unwrap();
        for args in [
            json!({"action":"start","project":"/work/p","text":"build it"}),
            json!({"action":"send","thread":THREAD,"text":"next step"}),
            json!({"action":"wake","thread":THREAD}),
        ] {
            let r = call(&fx, &t3, args.clone());
            assert_eq!(r["isError"], true, "receipt {receipt}, request {args}: {r}");
            assert!(r.to_string().contains("Dispatch is unconfirmed"), "{r}");
        }
    }
}

#[test]
fn empty_t3_thread_list_is_not_a_dispatch_receipt() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    fs::write(&t3, "#!/bin/sh\nprintf '[]\\n'\n").unwrap();
    let r = call(&fx, &t3, json!({"action":"threads"}));
    assert_ne!(r["isError"], true, "{r}");
    assert_eq!(tool_json(&r)["result"], json!([]));
}

/// A timed-out or crashed dispatch may still have reached T3, so the error must
/// say the outcome is uncertain (never a bare failure that invites a duplicate).
#[test]
fn t3_timeout_or_crash_after_dispatch_reports_unconfirmed_not_failed() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    let send = common::t3_send_receipt(THREAD);
    let start = json!({"threadId":THREAD,"projectId":"project-1","runId":"run-1"});
    let late = format!("#!/bin/sh\nmkdir -p \"$HOME/t3-calls\"; : > \"$(mktemp \"$HOME/t3-calls/c.XXXXXX\")\"\nsleep 4\nprintf '%s\\n' '{send}'\n");
    let crashed = format!("#!/bin/sh\nmkdir -p \"$HOME/t3-calls\"; : > \"$(mktemp \"$HOME/t3-calls/c.XXXXXX\")\"\ncase \"$2\" in start) printf '%s\\n' '{start}' ;; *) printf '%s\\n' '{send}' ;; esac\nexit 1\n");
    for (name, script) in [("late ack", late), ("crash after receipt", crashed)] {
        fs::write(&t3, script).unwrap();
        let _ = fs::remove_dir_all(fx.home().join("t3-calls"));
        let requests = [
            json!({"action":"start","project":"/work/p","text":"build it","timeout":1.0}),
            json!({"action":"send","thread":THREAD,"text":"next step","timeout":1.0}),
            json!({"action":"wake","thread":THREAD,"timeout":1.0}),
        ];
        for args in &requests {
            let r = call(&fx, &t3, args.clone());
            assert_eq!(r["isError"], true, "{name} {args}: {r}");
            let text = r.to_string();
            assert!(text.contains("Dispatch is unconfirmed"), "{name} {args}: {r}");
            if name == "late ack" {
                assert!(!text.contains("build it") && !text.contains("next step"), "timeout exposes prompt: {r}");
            }
            assert!(!text.contains("\"sent\":true") && !text.contains("\"started\":true"), "{r}");
        }
        // At most one CLI invocation per request: Everett itself never retries.
        // (Under load a killed fake may not log, so this bounds duplicates only.)
        let calls = fs::read_dir(fx.home().join("t3-calls")).map(Iterator::count).unwrap_or(0);
        assert!(calls <= requests.len(), "{name}: {calls} invocations");
    }
}

#[test]
fn cli_control_threads_lists_the_selected_project_only_for_local_callers() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    let list = || fx.run_stdin(&["control", "threads", "--project", "/work/p"], "",
        &[("EVERETT_T3_BIN", &t3), ("EVERETT_SESSION_ID", "caller")]);
    let out = list();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(serde_json::from_slice::<Value>(&out.stdout).unwrap(), json!([{"threadId": THREAD}]));
    assert_eq!(argv(&fx), ["thread", "list", "--json", "--project", "/work/p"]);
    fs::remove_file(fx.home().join("t3-argv")).unwrap();
    common::claude_inbox_owner(&fx.home(), "caller");
    fx.write(".everett/inbox/relay-context/claude/caller.json", r#"{"hops":1}"#);
    assert!(!list().status.success());
    assert!(!fx.home().join("t3-argv").exists());
}

#[test]
fn cli_control_read_requests_recent_thread_messages_only_for_local_callers() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    let read = || fx.run_stdin(&["control", "read", THREAD, "--messages", "3"], "",
        &[("EVERETT_T3_BIN", &t3), ("EVERETT_SESSION_ID", "caller")]);
    let out = read();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["thread"], THREAD);
    assert_eq!(value["via"], "t3");
    assert_eq!(argv(&fx), ["thread", "show", "--json", "--messages", "3", THREAD]);
    fs::remove_file(fx.home().join("t3-argv")).unwrap();
    common::claude_inbox_owner(&fx.home(), "caller");
    fx.write(".everett/inbox/relay-context/claude/caller.json", r#"{"hops":1}"#);
    assert!(!read().status.success());
    assert!(!fx.home().join("t3-argv").exists());
}

#[test]
fn cli_control_read_resolves_a_local_session_prefix() {
    let fx = fixture();
    let rows = ["first", "latest"].map(|text| json!({
        "type":"user", "sessionId":CLAUDE, "cwd":fx.home(), "timestamp":"2026-11-10T00:00:00Z",
        "message":{"role":"user","content":text}
    }));
    fx.write(&format!(".claude/projects/p/{CLAUDE}.jsonl"), &common::jsonl(&rows));
    let args = ["control", "read", "--session", &CLAUDE[..12], "--messages", "1"];
    let out = fx.run(&args);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["session_id"], CLAUDE);
    assert_eq!(result["messages"], json!([{"role":"user","text":"latest"}]));
    assert!(!fx.run(&["control","read",THREAD,"--session",CLAUDE]).status.success());
    assert!(!fx.run(&["control","read"]).status.success());
    common::claude_inbox_owner(&fx.home(), "caller");
    fx.write(".everett/inbox/relay-context/claude/caller.json", r#"{"hops":1}"#);
    let denied = fx.run_stdin(&["control","read","--session","unknown"], "", &[("EVERETT_SESSION_ID","caller")]);
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("Remote-derived"));
}

#[test]
fn cli_control_read_uses_the_global_hours_window_for_local_sessions() {
    use std::time::{Duration, SystemTime};

    let fx = fixture();
    let ten_days_ago = SystemTime::now() - Duration::from_secs(10 * 24 * 60 * 60);
    let timestamp = chrono::DateTime::<chrono::Utc>::from(ten_days_ago).to_rfc3339();
    let rows = [json!({
        "type":"user", "sessionId":CLAUDE, "cwd":fx.home(), "timestamp":timestamp,
        "message":{"role":"user","content":"synthetic ten-day-old session"}
    })];
    let path = fx.write(
        &format!(".claude/projects/p/{CLAUDE}.jsonl"),
        &common::jsonl(&rows),
    );
    fs::File::open(path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(ten_days_ago))
        .unwrap();

    let listed = fx.run(&["ls", "--hours", "264", "--json"]);
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let sessions: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert!(sessions
        .as_array()
        .unwrap()
        .iter()
        .any(|session| session["id"] == CLAUDE));

    let default = fx.run(&["control", "read", "--session", CLAUDE, "--messages", "1"]);
    assert!(!default.status.success());
    assert!(String::from_utf8_lossy(&default.stderr).contains("no session matches"));

    let narrow = fx.run(&[
        "--hours",
        "168",
        "control",
        "read",
        "--session",
        CLAUDE,
        "--messages",
        "1",
    ]);
    assert!(!narrow.status.success());
    assert!(String::from_utf8_lossy(&narrow.stderr).contains("no session matches"));

    let out = fx.run(&[
        "--hours",
        "264",
        "control",
        "read",
        "--session",
        CLAUDE,
        "--messages",
        "1",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["session_id"], CLAUDE);
    assert_eq!(
        result["messages"],
        json!([{"role":"user","text":"synthetic ten-day-old session"}])
    );
}

#[cfg(target_os = "linux")]
#[test]
fn cli_reads_a_transcript_larger_than_its_memory_budget() {
    use std::io::{BufWriter, Write};
    use std::process::Command;
    let fx = fixture();
    let row = |text: &str| json!({"type":"user","sessionId":CLAUDE,"cwd":fx.home(),
        "message":{"role":"user","content":text}}).to_string();
    let path = fx.write(&format!(".claude/projects/p/{CLAUDE}.jsonl"), "");
    let mut file = BufWriter::new(fs::File::create(path).unwrap());
    let history = row(&"x".repeat(4096));
    // The transcript alone exceeds the child's 64 MiB address-space limit.
    for _ in 0..16_384 {
        writeln!(file, "{history}").unwrap();
    }
    writeln!(file, "{}", row("latest")).unwrap();
    file.flush().unwrap();
    let mut cmd = Command::new("/bin/bash");
    cmd.env_clear().env("HOME", fx.home()).env("EVERETT_HOME", fx.home())
        .env("PATH", common::HERMETIC_PATH)
        .args(["-c", r#"ulimit -c 0 && ulimit -v 65536 && exec "$@""#, "read-test",
            env!("CARGO_BIN_EXE_everett"), "control", "read", "--session", CLAUDE, "--messages", "1"]);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["messages"], json!([{"role":"user","text":"latest"}]));
}

#[test]
fn cli_reads_recent_devin_atif_messages() {
    let fx = fixture();
    let transcript = json!({"session_id":"devin-atif-example", "title":"Example", "steps":[
        {"source":"user","message":"first"},
        {"source":"agent","message":[{"type":"text","text":"answer"}]},
        {"source":"system","message":"internal"},
        {"source":"user","message":"latest","created_at":everett::session::now()}
    ]});
    fx.write("devin/transcripts/example.json", &transcript.to_string());
    let dir = fx.home().join("devin");
    let out = fx.run_stdin(&["control","read","--session","devin-atif-example","--messages","2"],
        "", &[("DEVIN_HOME", dir.to_str().unwrap())]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["messages"], json!([{"role":"assistant","text":"answer"},{"role":"user","text":"latest"}]));
    assert_eq!(result["harness"], "devin");
}
