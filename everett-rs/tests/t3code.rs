mod common;

use std::cell::Cell;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use chrono::{Duration, Utc};
use common::{fixture, jsonl, Fixture};
use rusqlite::{ffi, Connection, OpenFlags};
use serde_json::{json, Value};

fn run(fx: &Fixture, args: &[&str], input: &str, caller: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_everett"))
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", fx.home())
        .env("EVERETT_HOME", fx.home())
        .env("EVERETT_SESSION_ID", caller)
        .env("EVERETT_HARNESS_NAME", "codex")
        .env("EVERETT_ROUTER", "local")
        .env("EVERETT_NOTIFY", "none")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn list(fx: &Fixture, harness: &str) -> Vec<Value> {
    let out = run(fx, &["ls", "--json", "--harness", harness], "", "");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn tool(fx: &Fixture, name: &str, args: Value, caller: &str) -> Value {
    let input = jsonl(&[
        json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"synthetic-t3", "version":"1"}}}),
        json!({"jsonrpc":"2.0", "id":2, "method":"tools/call", "params":{
            "name":name, "arguments":args}}),
    ]);
    common::native_mcp_account(&fx.home());
    let out = run(fx, &["mcp"], &input, caller);
    let stdout = String::from_utf8(out.stdout).unwrap();
    let response: Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert_eq!(response["id"], 2);
    response["result"].clone()
}

fn v2(fx: &Fixture) -> Connection {
    v2_at(&fx.home())
}

fn v2_at(home: &Path) -> Connection {
    let path = home.join(".t3/userdata/statev2.sqlite");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let con = Connection::open(path).unwrap();
    con.execute_batch(include_str!("fixtures/t3_v2.sql"))
        .unwrap();
    let now = Utc::now().to_rfc3339();
    con.execute("INSERT INTO projection_projects VALUES ('p','Project','/work/project',NULL,'[]',?1,?1,NULL)",
                [&now]).unwrap();
    con
}

fn legacy_prompt_store(home: &Path) -> Connection {
    let path = home.join(".t3/userdata/state.sqlite");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let con = Connection::open(path).unwrap();
    con.execute_batch(
        "CREATE TABLE projection_threads (thread_id TEXT, project_id TEXT, title TEXT,
            created_at TEXT, updated_at TEXT, archived_at TEXT, deleted_at TEXT);
         CREATE TABLE provider_session_runtime (thread_id TEXT, provider_name TEXT, resume_cursor_json TEXT);
         CREATE TABLE projection_thread_messages (message_id TEXT, thread_id TEXT,
            role TEXT, created_at TEXT, text TEXT);",
    ).unwrap();
    con
}

fn add_prompt_thread(con: &Connection, current: bool, id: &str, driver: &str, updated: &str) {
    let native = format!("native-{id}");
    if current {
        add(con, id, Some(&native), driver);
        con.execute(
            "UPDATE orchestration_v2_projection_threads SET updated_at=?1 WHERE thread_id=?2",
            [updated, id],
        ).unwrap();
    } else {
        let key = if driver == "codex" { "threadId" } else { "resume" };
        con.execute(
            "INSERT INTO projection_threads VALUES (?1,'p','T3 task',?2,?2,NULL,NULL)",
            [id, updated],
        ).unwrap();
        con.execute(
            "INSERT INTO provider_session_runtime VALUES (?1,?2,?3)",
            [id, driver, &json!({key: native}).to_string()],
        ).unwrap();
        for (index, prompt) in ["first real request", "latest real request"].into_iter().enumerate() {
            con.execute(
                "INSERT INTO projection_thread_messages VALUES (?1,?2,'user',?3,?4)",
                [&format!("{id}-{index}"), id, updated, prompt],
            ).unwrap();
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PromptWork {
    statements: usize,
    vm_steps: usize,
}

thread_local! {
    static PROMPT_WORK: Cell<Option<(&'static str, PromptWork)>> = const { Cell::new(None) };
}

unsafe extern "C" fn profile_prompt(
    _: c_uint,
    _: *mut c_void,
    statement: *mut c_void,
    _: *mut c_void,
) -> c_int {
    let _ = PROMPT_WORK.try_with(|sample| {
        let Some((table, mut work)) = sample.get() else {
            return;
        };
        let statement = statement.cast::<ffi::sqlite3_stmt>();
        // SQLITE_TRACE_PROFILE supplies a live prepared statement for this callback.
        let sql = unsafe { ffi::sqlite3_sql(statement) };
        if sql.is_null() {
            return;
        }
        let sql = unsafe { CStr::from_ptr(sql) }.to_string_lossy();
        // The index check can emit its own internal PRAGMA statements.
        if sql.contains(table) && !sql.starts_with("PRAGMA ") {
            // Reset the counter because indexed endpoint lookups reuse the same statement.
            let steps = unsafe {
                ffi::sqlite3_stmt_status(statement, ffi::SQLITE_STMTSTATUS_VM_STEP, 1)
            };
            work.statements += 1;
            work.vm_steps += steps as usize;
            sample.set(Some((table, work)));
        }
    });
    0
}

unsafe extern "C" fn install_prompt_profile(
    db: *mut ffi::sqlite3,
    _: *mut *mut c_char,
    _: *const ffi::sqlite3_api_routines,
) -> c_int {
    if PROMPT_WORK.try_with(|sample| sample.get().is_some()).unwrap_or(false) {
        // The auto-extension receives a live connection, and the callback keeps no pointers.
        return unsafe {
            ffi::sqlite3_trace_v2(db, ffi::SQLITE_TRACE_PROFILE as c_uint, Some(profile_prompt), std::ptr::null_mut())
        };
    }
    ffi::SQLITE_OK
}

fn profile_listing(message_table: &'static str) -> PromptWork {
    struct UnregisterProfile;
    impl Drop for UnregisterProfile {
        fn drop(&mut self) {
            // Unregister only this test's callback, even if listing panics.
            unsafe { ffi::sqlite3_cancel_auto_extension(Some(install_prompt_profile)) };
            PROMPT_WORK.set(None);
        }
    }
    // Register for the connection opened inside listing. Only this test thread collects work.
    assert_eq!(
        unsafe { ffi::sqlite3_auto_extension(Some(install_prompt_profile)) },
        ffi::SQLITE_OK,
    );
    let _cleanup = UnregisterProfile;
    PROMPT_WORK.set(Some((message_table, PromptWork::default())));
    let rows = everett::registry::scan(24.0, false, Some(everett::registry::CAP), "codex");
    assert_eq!(rows.len(), 3);
    PROMPT_WORK.get().unwrap().1
}

#[test]
fn list_limits_t3_prompt_work_to_eligible_threads() {
    let mut failures = Vec::new();
    for current in [false, true] {
        let env = common::lib_home();
        let home = env.path();
        let (con, threads, messages) = if current {
            (v2_at(&home), "orchestration_v2_projection_threads", "orchestration_v2_projection_messages")
        } else {
            (legacy_prompt_store(&home), "projection_threads", "projection_thread_messages")
        };
        let now = Utc::now();
        let fresh = (now - Duration::hours(1)).to_rfc3339();
        let older = (now - Duration::hours(2)).to_rfc3339();
        let stale = (now - Duration::hours(25)).to_rfc3339();
        add_prompt_thread(&con, current, "recent", "codex", &fresh);
        add_prompt_thread(&con, current, "recent-2", "codex", &older);
        let store = home.join(".codex/sessions/2026/12/04");
        std::fs::create_dir_all(&store).unwrap();
        for id in ["old-link", "archived", "deleted"] {
            add_prompt_thread(&con, current, id, "codex", &stale);
            std::fs::write(store.join(format!("rollout-{id}.jsonl")), jsonl(&[
                json!({"type":"session_meta","payload":{"id":format!("native-{id}"),"cwd":"/work/native","timestamp":now.to_rfc3339()}}),
            ])).unwrap();
        }
        con.execute_batch(&format!(
            "UPDATE {threads} SET archived_at=updated_at WHERE thread_id='archived';
             UPDATE {threads} SET deleted_at=updated_at WHERE thread_id='deleted';"
        )).unwrap();

        let listing = || -> Vec<Value> {
            let out = common::fixture_command(&home)
                .args(["ls", "--json", "--hours", "24", "--harness", "codex"])
                .output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            serde_json::from_slice(&out.stdout).unwrap()
        };
        let expected = listing();
        assert_eq!(expected.len(), 3);
        for id in ["recent", "recent-2", "old-link"] {
            let native = format!("native-{id}");
            let row = expected.iter().find(|row| row["id"] == native).unwrap();
            assert_eq!(row["t3_thread_id"], id);
            assert_eq!(row["title"], "T3 task");
            let (first, last) = if id == "old-link" {
                ("", "")
            } else {
                ("first real request", "latest real request")
            };
            assert_eq!(row["first_user"], first);
            assert_eq!(row["last_user"], last);
        }

        let small_unindexed = profile_listing(messages);
        const EXCLUDED_THREADS_PER_KIND: usize = 64;
        for i in 0..EXCLUDED_THREADS_PER_KIND {
            add_prompt_thread(&con, current, &format!("stale-{i}"), "codex", &stale);
            add_prompt_thread(&con, current, &format!("claude-{i}"), "claudeAgent", &fresh);
        }
        assert_eq!(listing(), expected);
        let unindexed = profile_listing(messages);

        con.execute_batch(&format!(
            "CREATE INDEX message_ends ON {messages}(thread_id, created_at, message_id)"
        )).unwrap();
        assert_eq!(listing(), expected);
        let indexed = profile_listing(messages);

        // The unindexed path still scans the table. Skipping a row should cost a few
        // predicate instructions, far less than sorting and ranking it in both windows.
        let excluded_messages = EXCLUDED_THREADS_PER_KIND * 2 * 2;
        eprintln!("v2={current}, unindexed before/after clutter={small_unindexed:?}/{unindexed:?}, indexed={indexed:?}");
        if unindexed.statements != 1 || unindexed.vm_steps > small_unindexed.vm_steps + 32 * excluded_messages {
            failures.push(format!("v2={current}: unindexed prompt ranking grew with excluded messages"));
        }
        if indexed.statements != 2 {
            failures.push(format!("v2={current}: expected 2 indexed prompt statements, got {}", indexed.statements));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn add(con: &Connection, thread: &str, native: Option<&str>, driver: &str) {
    let now = Utc::now().to_rfc3339();
    let provider_id = format!("provider-{}", thread);
    let payload = json!({"worktreePath":"/work/tree"}).to_string();
    con.execute(
        "INSERT INTO orchestration_v2_projection_threads \
         (thread_id,project_id,title,default_provider,provider_instance_id,runtime_mode,interaction_mode, \
          active_provider_thread_id,created_at,updated_at,payload_json) \
         VALUES (?1,'p','T3 task','custom-instance','custom-instance','full-access','default',?2,?3,?3,?4)",
        [thread, &provider_id, &now, &payload]
    ).unwrap();
    let native_ref = native.map(|sid| json!({"driver":driver,"nativeId":sid,"strength":"strong"}));
    let payload = json!({"driver":driver,"providerInstanceId":"custom-instance",
                         "nativeThreadRef":native_ref})
    .to_string();
    con.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads \
         (provider_thread_id,thread_id,provider,driver,provider_instance_id,status,updated_at,payload_json) \
         VALUES (?1,?2,'custom-instance',?3,'custom-instance','idle',?4,?5)",
        [&provider_id, thread, driver, &now, &payload]
    ).unwrap();
    for (index, text) in ["first real request", "latest real request"]
        .iter()
        .enumerate()
    {
        con.execute(
            "INSERT INTO orchestration_v2_projection_messages \
             (message_id,thread_id,role,streaming,created_at,updated_at,payload_json) \
             VALUES (?1,?2,'user',0,?3,?3,?4)",
            [
                format!("{}-{}", thread, index),
                thread.into(),
                now.clone(),
                json!({"text":text}).to_string(),
            ],
        )
        .unwrap();
    }
}

#[test]
fn listings_distinguish_t3_thread_and_native_session_ids() {
    let fx = fixture();
    let con = v2(&fx);
    add(&con, "chat-a", Some("native-a"), "codex");
    add(&con, "chat-b", Some("native-b"), "codex");
    let cli = list(&fx, "codex");
    let mcp = tool(&fx, "everett_ls", json!({"harness":"codex"}), "native-a");
    for rows in [&cli, mcp["structuredContent"]["sessions"].as_array().unwrap()] {
        assert_eq!(rows.len(), 2);
        for (native, thread) in [("native-a", "chat-a"), ("native-b", "chat-b")] {
            let row = rows.iter().find(|row| row["id"] == native).unwrap();
            assert_eq!(row["t3_thread_id"], thread);
        }
    }
}

#[test]
fn current_t3_without_provider_transcript_uses_native_driver_and_readonly_projection() {
    let fx = fixture();
    let con = v2(&fx);
    add(&con, "app-1", Some("native-1"), "codex");
    let path = fx.home().join(".t3/userdata/statev2.sqlite");
    let before = std::fs::read(&path).unwrap();
    let sessions = list(&fx, "codex");
    assert_eq!(sessions.len(), 1);
    let s = &sessions[0];
    assert_eq!(s["id"], "native-1");
    assert_eq!(s["harness"], "codex");
    assert_eq!(s["source"], "t3code");
    assert_eq!(s["cwd"], "/work/tree");
    assert_eq!(s["first_user"], "first real request");
    assert_eq!(s["last_user"], "latest real request");
    assert!(list(&fx, "claude").is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    con.execute("CREATE INDEX message_ends ON orchestration_v2_projection_messages(thread_id, created_at, message_id)", []).unwrap();
    assert_eq!(list(&fx, "codex"), sessions, "indexed and unindexed stores use the same endpoints");
    let ro = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert!(ro
        .execute("DELETE FROM orchestration_v2_projection_threads", [])
        .is_err());
}

#[test]
fn devin_threads_from_the_acp_registry_driver_are_recognized() {
    let fx = fixture();
    let con = v2(&fx);
    add(&con, "devin-chat", Some("dirt-carrot"), "acpRegistry");
    add(&con, "other-acp", Some("other-native"), "acpRegistry");
    con.execute(
        "UPDATE orchestration_v2_projection_provider_threads          SET payload_json=json_set(payload_json,'$.providerInstanceId','devin') WHERE thread_id='devin-chat'",
        [],
    )
    .unwrap();
    let sessions = list(&fx, "devin");
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    assert_eq!(sessions[0]["id"], "dirt-carrot");
    assert_eq!(sessions[0]["source"], "t3code");
    assert_eq!(sessions[0]["t3_thread_id"], "devin-chat");
}

#[test]
fn t3_filters_old_deleted_archived_unknown_missing_and_mismatched_native_references() {
    let fx = fixture();
    let con = v2(&fx);
    for id in ["old", "deleted", "archived", "bad", "valid"] {
        add(&con, id, Some(id), "codex");
    }
    add(&con, "empty", None, "codex");
    add(&con, "unsupported", Some("cursor-native"), "cursor");
    let old = (Utc::now() - Duration::hours(100)).to_rfc3339();
    con.execute(
        "UPDATE orchestration_v2_projection_threads SET updated_at=?1 WHERE thread_id='old'",
        [&old],
    )
    .unwrap();
    con.execute("UPDATE orchestration_v2_projection_threads SET deleted_at=updated_at WHERE thread_id='deleted'", []).unwrap();
    con.execute("UPDATE orchestration_v2_projection_threads SET archived_at=updated_at WHERE thread_id='archived'", []).unwrap();
    con.execute("UPDATE orchestration_v2_projection_provider_threads SET payload_json=?1 WHERE thread_id='bad'",
        [json!({"nativeThreadRef":{"driver":"claudeAgent","nativeId":"bad"}}).to_string()]).unwrap();
    con.execute(
        "UPDATE orchestration_v2_projection_threads SET payload_json='{}' WHERE thread_id='valid'",
        [],
    )
    .unwrap();
    let sessions = list(&fx, "codex");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["id"], "valid");
    assert_eq!(sessions[0]["cwd"], "/work/project");
}

#[test]
fn hidden_t3_threads_do_not_reappear_through_provider_transcripts() {
    let fx = fixture();
    let con = v2(&fx);
    for id in ["active", "archived", "deleted", "deleted-project"] {
        add(&con, id, Some(id), "codex");
    }
    con.execute("UPDATE orchestration_v2_projection_threads SET archived_at=updated_at WHERE thread_id='archived'", []).unwrap();
    con.execute("UPDATE orchestration_v2_projection_threads SET deleted_at=updated_at,active_provider_thread_id=NULL WHERE thread_id='deleted'", []).unwrap();
    con.execute("INSERT INTO projection_projects SELECT 'gone',title,workspace_root,default_model,scripts_json,created_at,updated_at,updated_at FROM projection_projects WHERE project_id='p'", []).unwrap();
    con.execute("UPDATE orchestration_v2_projection_threads SET project_id='gone' WHERE thread_id='deleted-project'", []).unwrap();
    for id in ["archived", "deleted", "deleted-project"] {
        con.execute("INSERT INTO orchestration_v2_projection_provider_threads
            (provider_thread_id,thread_id,provider,driver,status,updated_at,payload_json)
            VALUES (?1,?2,'codex','codex','idle',?3,?4)",
            [format!("old-provider-{id}"), id.to_string(), Utc::now().to_rfc3339(),
             json!({"nativeThreadRef":{"driver":"codex","nativeId":format!("old-{id}")}}).to_string()]).unwrap();
    }
    for id in ["active", "archived", "deleted", "deleted-project", "standalone", "old-archived", "old-deleted", "old-deleted-project"] {
        fx.write(&format!(".codex/sessions/2026/10/09/rollout-{id}.jsonl"), &jsonl(&[
            json!({"type":"session_meta","payload":{"id":id,"cwd":"/work/provider","timestamp":Utc::now().to_rfc3339()}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":format!("review {id}")}]}}),
        ]));
    }
    let before = std::fs::read(fx.home().join(".t3/userdata/statev2.sqlite")).unwrap();
    let mut ids: Vec<String> = list(&fx, "codex").iter()
        .map(|s| s["id"].as_str().unwrap().to_string()).collect();
    ids.sort();
    assert_eq!(ids, ["active", "standalone"]);
    let active = tool(&fx, "everett_send", json!({"to":"active","text":"inspect","mode":"inbox"}), "sender");
    assert_eq!(active["isError"], false, "{active}");
    for id in ["archived", "deleted", "deleted-project", "old-archived", "old-deleted", "old-deleted-project"] {
        let hidden = tool(&fx, "everett_send", json!({"to":id,"text":"inspect","mode":"inbox"}), "sender");
        assert_eq!(hidden["isError"], true, "{hidden}");
        assert!(hidden["content"][0]["text"].as_str().unwrap().contains("no session matches"), "{hidden}");
    }
    assert_eq!(std::fs::read(fx.home().join(".t3/userdata/statev2.sqlite")).unwrap(), before);
}

#[test]
fn active_t3_link_keeps_a_native_session_shared_with_an_archived_link() {
    let fx = fixture();
    let con = v2(&fx);
    add(&con, "active", Some("shared-native"), "codex");
    add(&con, "archived", Some("archived-current"), "codex");
    con.execute("UPDATE orchestration_v2_projection_threads SET archived_at=updated_at WHERE thread_id='archived'", []).unwrap();
    con.execute("INSERT INTO orchestration_v2_projection_provider_threads
        (provider_thread_id,thread_id,provider,driver,status,updated_at,payload_json)
        VALUES ('archived-older','archived','codex','codex','idle',?1,?2)",
        [Utc::now().to_rfc3339(), json!({"nativeThreadRef":{"driver":"codex","nativeId":"shared-native"}}).to_string()]).unwrap();
    fx.write(".codex/sessions/2026/10/09/rollout-shared-native.jsonl", &jsonl(&[
        json!({"type":"session_meta","payload":{"id":"shared-native","cwd":"/work/provider","timestamp":Utc::now().to_rfc3339()}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"shared session"}]}}),
    ]));
    let sessions = list(&fx, "codex");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["id"], "shared-native");
    assert_eq!(sessions[0]["source"], "t3code");
}

#[test]
fn provider_transcript_is_preserved_and_current_store_does_not_revive_legacy_rows() {
    let fx = fixture();
    let con = v2(&fx);
    add(&con, "app-1", Some("native-1"), "codex");
    add(&con, "app-2", Some("native-1"), "codex");
    fx.write(".codex/sessions/2026/10/09/rollout-native-1.jsonl", &jsonl(&[
        json!({"type":"session_meta","payload":{"id":"native-1","cwd":"/work/provider","timestamp":Utc::now().to_rfc3339()}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"provider request"}]}}),
    ]));
    let legacy = Connection::open(fx.home().join(".t3/userdata/state.sqlite")).unwrap();
    legacy.execute_batch("CREATE TABLE projection_threads (thread_id TEXT, project_id TEXT, title TEXT, created_at TEXT, updated_at TEXT, deleted_at TEXT);
        CREATE TABLE provider_session_runtime (thread_id TEXT, provider_name TEXT, resume_cursor_json TEXT);").unwrap();
    let now = Utc::now().to_rfc3339();
    legacy
        .execute(
            "INSERT INTO projection_threads VALUES ('stale','p','Old copy',?1,?1,NULL)",
            [&now],
        )
        .unwrap();
    legacy.execute("INSERT INTO provider_session_runtime VALUES ('stale','codex','{\"threadId\":\"stale-native\"}')", []).unwrap();
    let sessions = list(&fx, "codex");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["id"], "native-1");
    assert_eq!(sessions[0]["cwd"], "/work/provider");
    assert_eq!(sessions[0]["first_user"], "provider request");
    assert_eq!(sessions[0]["source"], "t3code");
}

#[test]
fn legacy_t3_missing_transcript_uses_only_real_cursor() {
    let fx = fixture();
    let path = fx.home().join(".t3/userdata/state.sqlite");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let con = Connection::open(&path).unwrap();
    con.execute_batch("CREATE TABLE projection_threads (thread_id TEXT, project_id TEXT, title TEXT, created_at TEXT, updated_at TEXT, deleted_at TEXT);
        CREATE TABLE provider_session_runtime (thread_id TEXT, provider_name TEXT, resume_cursor_json TEXT);").unwrap();
    let now = Utc::now().to_rfc3339();
    for id in ["app-legacy", "no-native"] {
        con.execute(
            "INSERT INTO projection_threads VALUES (?1,'p','Legacy task',?2,?2,NULL)",
            [id, &now],
        )
        .unwrap();
    }
    con.execute("INSERT INTO provider_session_runtime VALUES ('app-legacy','claudeAgent','{\"resume\":\"legacy-native\"}')", []).unwrap();
    con.execute("INSERT INTO provider_session_runtime VALUES ('no-native','claudeAgent','{\"threadId\":\"app-only\"}')", []).unwrap();
    let sessions = list(&fx, "claude");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["id"], "legacy-native");
    assert_eq!(sessions[0]["source"], "t3code");
    assert!(list(&fx, "codex").is_empty());
    assert_eq!(everett::adapters::t3code::threads(&path).len(), 1);
}

#[test]
fn null_message_payload_drops_only_that_threads_prompts_not_the_map() {
    let fx = fixture();
    let con = v2(&fx);
    add(&con, "null-text", Some("native-null"), "codex");
    add(&con, "fine", Some("native-fine"), "codex");
    con.execute_batch(
        "CREATE TABLE m2 (message_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT, \
         node_id TEXT, role TEXT NOT NULL, streaming INTEGER NOT NULL, created_at TEXT NOT NULL, \
         updated_at TEXT NOT NULL, payload_json TEXT);
         INSERT INTO m2 SELECT * FROM orchestration_v2_projection_messages;
         DROP TABLE orchestration_v2_projection_messages;
         ALTER TABLE m2 RENAME TO orchestration_v2_projection_messages;",
    )
    .unwrap();
    let now = Utc::now().to_rfc3339();
    con.execute(
        "UPDATE orchestration_v2_projection_messages SET payload_json=NULL \
         WHERE thread_id='null-text' AND message_id='null-text-1'",
        [],
    )
    .unwrap();
    con.execute(
        "INSERT INTO orchestration_v2_projection_messages \
         (message_id,thread_id,role,streaming,created_at,updated_at,payload_json) \
         VALUES ('null-text-bad','null-text','user',0,?1,?1,'{unclosed')",
        [&now],
    )
    .unwrap();
    let sessions = list(&fx, "codex");
    assert_eq!(sessions.len(), 2);
    let fine = sessions.iter().find(|s| s["id"] == "native-fine").unwrap();
    assert_eq!(fine["last_user"], "latest real request");
    let null = sessions
        .iter()
        .find(|s| s["id"] == "native-null")
        .unwrap();
    assert_eq!(null["first_user"], "first real request");
    assert_eq!(null["last_user"], "");
}

#[test]
fn synthetic_t3_mcp_routes_polls_replies_and_learns_without_provider_resume() {
    let fx = fixture();
    let con = v2(&fx);
    add(&con, "app-1", Some("native-1"), "codex");
    let routed = tool(
        &fx,
        "everett_route",
        json!({"text":"first real request", "router":"local"}),
        "sender",
    );
    assert_eq!(routed["isError"], false);
    let guidance = routed["structuredContent"]["command"].as_str().unwrap();
    assert!(guidance.contains("everett_inbox"));
    assert!(!guidance.contains("codex resume"));
    let refused = tool(
        &fx,
        "everett_send",
        json!({"to":"native-1","text":"Do not silently queue"}),
        "sender",
    );
    assert_eq!(refused["isError"], true);
    assert!(refused.to_string().contains("Nothing was queued"));
    assert!(!fx.home().join(".everett/inbox/native-1.jsonl").exists());
    let queued = tool(
        &fx,
        "everett_send",
        json!({"to":"native-1","text":"Review the T3 task","mode":"inbox"}),
        "sender",
    );
    assert_eq!(queued["isError"], false);
    let queued = &queued["structuredContent"];
    assert_eq!(queued["queued"], true);
    assert_eq!(queued["delivered"], false);
    assert_eq!(queued["pickup"], "poll");
    assert_eq!(queued["hooked"], false);
    assert_eq!(queued["poll_session_id"], "native-1");
    assert!(queued["note"].as_str().unwrap().contains("Queued only"));
    assert!(!queued["note"].as_str().unwrap().contains("it is injected"));
    let self_send = tool(
        &fx,
        "everett_send",
        json!({"to":"native-1","text":"loop","session_id":"native-1"}),
        "native-1",
    );
    assert_eq!(self_send["isError"], true);
    let polled = tool(
        &fx,
        "everett_inbox",
        json!({"session_id":"native-1"}),
        "native-1",
    );
    assert_eq!(
        polled["structuredContent"]["messages"][0]["id"],
        queued["message_id"]
    );
    let empty = tool(
        &fx,
        "everett_inbox",
        json!({"session_id":"native-1"}),
        "native-1",
    );
    assert_eq!(empty["structuredContent"]["messages"], json!([]));
    let answered = tool(
        &fx,
        "everett_send",
        json!({"reply_to":queued["message_id"],"text":"Reviewed","session_id":"native-1"}),
        "native-1",
    );
    assert_eq!(answered["isError"], false);
    let response = tool(
        &fx,
        "everett_inbox",
        json!({"session_id":"sender"}),
        "sender",
    );
    assert_eq!(
        response["structuredContent"]["messages"][0]["text"],
        "Reviewed"
    );
    assert_eq!(
        response["structuredContent"]["messages"][0]["reply_to"],
        queued["message_id"]
    );
    let learned = tool(
        &fx,
        "everett_learn",
        json!({"fact":"T3 messages require explicit inbox polling","project":"/work/tree"}),
        "native-1",
    );
    assert_eq!(learned["isError"], false);
    let core = tool(
        &fx,
        "everett_core",
        json!({"project":"/work/tree"}),
        "native-1",
    );
    assert_eq!(core["structuredContent"]["pending_learnings"], 1);
    run(&fx, &["trunk", "merge", "--llm", "none"], "", "");
    let shared = tool(
        &fx,
        "everett_core",
        json!({"project":"/work/tree"}),
        "sender",
    );
    assert_eq!(shared["structuredContent"]["pending_learnings"], 0);
    assert!(shared["structuredContent"]["core"]
        .as_str()
        .unwrap()
        .contains("T3 messages require explicit inbox polling"));
}

#[test]
fn doctor_reports_the_t3_database_the_adapter_reads() {
    let fx = fixture();
    let con = v2(&fx);
    add(&con, "app-1", Some("native-1"), "codex");
    let out = run(&fx, &["doctor"], "", "");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains(".t3/userdata/statev2.sqlite (found)"),
        "{text}"
    );
    assert!(!text.contains(".t3/userdata/state.sqlite"), "{text}");
}
