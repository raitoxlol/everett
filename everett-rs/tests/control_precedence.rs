mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use common::{fixture, Fixture};
use serde_json::{json, Value};

const BASE: &str = "b5d5993";
const FIXTURE_PATH: &str = "tests/fixtures/control_precedence.json";

#[derive(Clone)]
struct Row {
    name: String,
    interface: &'static str,
    tool: &'static str,
    bound: bool,
    hops: bool,
    muse: bool,
    attached: bool,
    allow_call_log: bool,
    args: Value,
    argv: Vec<String>,
}

fn cli_row(name: &str, argv: &[&str], muse: bool) -> Row {
    Row {
        name: name.to_string(), interface: "cli", tool: "", bound: false, hops: false, muse,
        attached: false, allow_call_log: false,
        args: Value::Null, argv: argv.iter().map(|arg| arg.to_string()).collect(),
    }
}

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    let mut hop_indexes = Vec::new();
    let mut row = |name: &str, tool: &'static str, bound: bool, args: Value| {
        rows.push(Row {
            name: name.to_string(), interface: "mcp", tool, bound, hops: false, muse: false,
            attached: false, allow_call_log: false, args, argv: Vec::new(),
        });
        rows.len() - 1
    };

    for (action, field) in [
        ("threads", "model"), ("capabilities", "provider"), ("wake", "model"),
        ("read", "effort"), ("stop", "model"),
    ] {
        row(&format!("control/{action}/create-only-{field}"), "everett_control", true,
            json!({"action":action,field:"bogus"}));
    }

    row("control/start/create-only-not-applicable", "everett_control", true, json!({"action":"start","harness":"claude","cwd":".","text":"x","model":"bogus-model"}));
    row("control/start/blank-text-zero-timeout", "everett_control", true, json!({"action":"start","harness":"claude","cwd":".","text":" ","timeout":0}));
    row("control/start/blank-text-unknown-model", "everett_control", true, json!({"action":"start","harness":"claude","cwd":".","text":" ","model":"bogus-model"}));
    row("control/start/zero-timeout-unknown-provider", "everett_control", true, json!({"action":"start","harness":"claude","cwd":".","text":"x","timeout":0,"provider":"bogus-provider"}));
    row("control/start/empty-provider", "everett_control", true, json!({"action":"start","harness":"claude","cwd":".","text":"x","provider":""}));
    row("control/start/empty-model", "everett_control", true, json!({"action":"start","harness":"claude","cwd":".","text":"x","model":""}));
    row("control/start/empty-effort", "everett_control", true, json!({"action":"start","harness":"claude","cwd":".","text":"x","effort":""}));
    row("control/start/unknown-effort", "everett_control", true, json!({"action":"start","harness":"claude","cwd":".","text":"x","effort":"bogus"}));
    row("control/start/bad-harness-blank-text", "everett_control", true, json!({"action":"start","harness":"bogus","cwd":".","text":" "}));
    row("control/start/bad-harness-unknown-effort", "everett_control", true, json!({"action":"start","harness":"bogus","cwd":".","text":"x","effort":"bogus"}));
    row("control/start/bad-harness-missing-cwd", "everett_control", true, json!({"action":"start","harness":"bogus","cwd":"missing-cwd","text":"x"}));
    row("control/start/bad-harness-zero-timeout", "everett_control", true, json!({"action":"start","harness":"bogus","cwd":".","text":"x","timeout":0}));
    row("control/start/t3-missing-destination", "everett_control", true, json!({"action":"start","harness":"t3","text":"x"}));
    row("control/start/t3-missing-destination-zero-timeout", "everett_control", true, json!({"action":"start","harness":"t3","text":"x","timeout":0}));
    row("control/start/t3-blank-text-missing-destination", "everett_control", true, json!({"action":"start","harness":"t3","text":" "}));
    row("control/start/empty-harness-missing-cwd", "everett_control", true, json!({"action":"start","cwd":"missing-cwd","text":"x"}));

    row("control/send/missing-target", "everett_control", true, json!({"action":"send","text":"x"}));
    row("control/send/blank-target", "everett_control", true, json!({"action":"send","session":" ","text":"x"}));
    row("control/send/blank-text", "everett_control", true, json!({"action":"send","session":"target","text":" "}));
    row("control/send/blank-text-zero-timeout", "everett_control", true, json!({"action":"send","session":"target","text":" ","timeout":0}));
    row("control/send/missing-target-zero-timeout", "everett_control", true, json!({"action":"send","text":"x","timeout":0}));
    row("control/send/missing-target-model", "everett_control", true, json!({"action":"send","text":"x","model":"bogus-model"}));
    row("control/send/missing-target-empty-provider", "everett_control", true, json!({"action":"send","text":"x","provider":""}));
    row("control/send/missing-target-unknown-effort", "everett_control", true, json!({"action":"send","text":"x","effort":"bogus"}));
    row("control/send/blank-target-zero-timeout", "everett_control", true, json!({"action":"send","session":" ","text":"x","timeout":0}));
    row("control/send/valid-target-zero-timeout", "everett_control", true, json!({"action":"send","session":"target","text":"x","timeout":0}));
    row("control/send/unbound-nont3-valid-target", "everett_control", false, json!({"action":"send","session":"target","text":"x","timeout":5}));
    row("control/send/unbound-missing-target-zero-timeout", "everett_control", false, json!({"action":"send","text":"x","timeout":0}));

    let send_invalids = [
        "valid", "blank-text", "missing-target", "blank-target", "zero-timeout",
        "unknown-provider", "empty-provider", "unknown-model", "empty-model", "unknown-effort", "empty-effort",
    ];
    for (refusal, bound, target) in [("hop", true, "target"), ("unbound", false, "target"), ("self", true, "caller")] {
        for invalid in send_invalids {
            let mut args = json!({"action":"send","text":"x"});
            if invalid != "missing-target" {
                args["session"] = json!(if invalid == "blank-target" { " " } else { target });
            }
            match invalid {
                "blank-text" => args["text"] = json!(" "),
                "zero-timeout" => args["timeout"] = json!(0),
                "unknown-provider" => args["provider"] = json!("bogus-provider"),
                "empty-provider" => args["provider"] = json!(""),
                "unknown-model" => args["model"] = json!("bogus-model"),
                "empty-model" => args["model"] = json!(""),
                "unknown-effort" => args["effort"] = json!("bogus"),
                "empty-effort" => args["effort"] = json!(""),
                _ => {}
            }
            let index = row(&format!("matrix/send/{refusal}/{invalid}"), "everett_control", bound, args);
            if refusal == "hop" { hop_indexes.push(index); }
        }
    }

    let start_invalids = [
        "blank-text", "zero-timeout", "missing-destination", "bad-cwd", "bad-harness",
        "unknown-provider", "empty-provider", "unknown-model", "empty-model", "unknown-effort", "empty-effort",
    ];
    let valid_start_hop = row("matrix/start/hop/valid", "everett_control", true,
        json!({"action":"start","harness":"claude","cwd":".","text":"x"}));
    hop_indexes.push(valid_start_hop);
    let valid_wake_hop = row("matrix/wake/hop/valid", "everett_control", true,
        json!({"action":"wake","thread":"thread-1"}));
    hop_indexes.push(valid_wake_hop);

    for invalid in start_invalids {
        let mut args = json!({"action":"start","harness":"claude","cwd":".","text":"x"});
        match invalid {
            "blank-text" => args["text"] = json!(" "),
            "zero-timeout" => args["timeout"] = json!(0),
            "missing-destination" => {
                args["harness"] = json!("t3");
                args.as_object_mut().unwrap().remove("cwd");
            }
            "bad-cwd" => args["cwd"] = json!("missing-cwd"),
            "bad-harness" => args["harness"] = json!("bogus"),
            "unknown-provider" => args["provider"] = json!("bogus-provider"),
            "empty-provider" => args["provider"] = json!(""),
            "unknown-model" => args["model"] = json!("bogus-model"),
            "empty-model" => args["model"] = json!(""),
            "unknown-effort" => args["effort"] = json!("bogus"),
            "empty-effort" => args["effort"] = json!(""),
            _ => {}
        }
        let index = row(&format!("matrix/start/hop/{invalid}"), "everett_control", true, args);
        hop_indexes.push(index);
    }

    for (invalid, args) in [
        ("targetless", json!({"action":"wake"})),
        ("blank-target", json!({"action":"wake","session":" "})),
        ("zero-timeout", json!({"action":"wake","timeout":0})),
        ("unknown-provider", json!({"action":"wake","provider":"bogus-provider"})),
        ("empty-model", json!({"action":"wake","model":""})),
        ("unknown-effort", json!({"action":"wake","effort":"bogus"})),
    ] {
        let index = row(&format!("matrix/wake/hop/{invalid}"), "everett_control", true, args);
        hop_indexes.push(index);
    }

    row("control/wake/targetless", "everett_control", true, json!({"action":"wake"}));
    row("control/wake/targetless-zero-timeout", "everett_control", true, json!({"action":"wake","timeout":0}));
    row("control/wake/unbound-targetless", "everett_control", false, json!({"action":"wake"}));

    row("control/read/targetless", "everett_control", true, json!({"action":"read"}));
    row("control/read/targetless-zero-timeout", "everett_control", true, json!({"action":"read","timeout":0}));
    row("control/read/blank-target", "everett_control", true, json!({"action":"read","session":" "}));
    row("control/read/unbound-targetless", "everett_control", false, json!({"action":"read"}));

    row("control/stop/alone", "everett_control", true, json!({"action":"stop"}));
    row("control/stop/zero-timeout", "everett_control", true, json!({"action":"stop","timeout":0}));
    row("control/capabilities/bad-harness", "everett_control", true, json!({"action":"capabilities","harness":"bogus"}));
    row("control/threads/unbound-model", "everett_control", false, json!({"action":"threads","model":"bogus-model"}));
    row("control/capabilities/unbound-provider", "everett_control", false, json!({"action":"capabilities","provider":"bogus-provider"}));

    row("send/missing-text", "everett_send", true, json!({"to":"target"}));
    row("send/blank-text", "everett_send", true, json!({"text":" ","to":"target"}));
    row("send/blank-text-zero-timeout", "everett_send", true, json!({"text":" ","to":"target","timeout":0}));
    row("send/zero-timeout-targetless", "everett_send", true, json!({"text":"x","timeout":0}));
    row("send/zero-timeout-with-target", "everett_send", true, json!({"text":"x","to":"target","timeout":0}));
    row("send/blank-target-zero-timeout", "everett_send", true, json!({"text":"x","to":" ","timeout":0}));
    row("send/unknown-provider", "everett_send", true, json!({"text":"x","to":"target","provider":"bogus-provider"}));
    row("send/empty-provider", "everett_send", true, json!({"text":"x","to":"target","provider":""}));
    row("send/unknown-model", "everett_send", true, json!({"text":"x","to":"target","model":"bogus-model"}));
    row("send/empty-model", "everett_send", true, json!({"text":"x","to":"target","model":""}));
    row("send/unknown-effort", "everett_send", true, json!({"text":"x","to":"target","effort":"bogus"}));
    row("send/empty-effort", "everett_send", true, json!({"text":"x","to":"target","effort":""}));
    row("send/bad-harness-spawn-zero-timeout", "everett_send", true, json!({"text":"x","spawn":true,"harness":"bogus","timeout":0}));
    row("send/spawn-unbound", "everett_send", false, json!({"text":"x","spawn":true,"harness":"bogus"}));
    row("send/resume-unbound", "everett_send", false, json!({"text":"x","to":"target","mode":"resume"}));
    row("send/ping-unbound-valid-target", "everett_send", false, json!({"text":"x","to":"target","timeout":5}));
    row("send/spawn-blank-cwd-zero-timeout", "everett_send", true, json!({"text":"x","spawn":true,"harness":"bogus","dir":" ","timeout":0}));
    row("send/invalid-mode", "everett_send", true, json!({"text":"x","to":"target","mode":"bogus"}));

    for (suffix, bytes) in [("64k-minus-1", 65_535usize), ("64k", 65_536usize), ("64k-plus-1", 65_537usize)] {
        let text = if bytes % 2 == 0 {
            "é".repeat(bytes / 2)
        } else {
            format!("x{}", "é".repeat((bytes - 1) / 2))
        };
        assert_eq!(text.len(), bytes);
        row(&format!("control/send/multibyte-{suffix}"), "everett_control", true,
            json!({"action":"send","session":"target","text":text,"timeout":5}));
    }
    row("control/send/removed-cwd", "everett_control", true,
        json!({"action":"send","session":"removed-target","text":"x","timeout":5}));
    row("control/read/devin-sqlite", "everett_control", true,
        json!({"action":"read","session":"d-sqlite"}));
    row("control/threads/missing-launcher", "everett_control", true,
        json!({"action":"threads"}));
    row("control/start/t3-missing-launcher", "everett_control", true,
        json!({"action":"start","harness":"t3","project":"/work/p","text":"x"}));
    row("control/start/missing-harness-launcher", "everett_control", true,
        json!({"action":"start","harness":"claude","cwd":".","text":"x","timeout":5}));
    row("control/start/path-unset-cwd-launcher", "everett_control", true,
        json!({"action":"start","harness":"claude","cwd":".","text":"x","timeout":5}));
    row("control/start/nul-prompt", "everett_control", true,
        json!({"action":"start","harness":"claude","cwd":".","text":"x\u{0000}y","timeout":5}));
    row("control/send/case-variant-inbox-conflict", "everett_control", true,
        json!({"action":"send","session":"omp-case-target","text":"x","timeout":5}));

    for (suffix, bound) in [("bound", true), ("unbound", false)] {
        row(&format!("control/send/attached-codex-{suffix}"), "everett_control", bound,
            json!({"action":"send","session":"target","text":"x","timeout":5}));
    }

    let hop_t3 = row("control/send/hop-limit-blank-t3-text", "everett_control", true,
        json!({"action":"send","thread":"thread-1","text":" "}));
    let hop_nont3 = row("control/send/hop-limit-unbound-nont3", "everett_control", false,
        json!({"action":"send","session":"target","text":"x","timeout":5}));
    let muse_read = row("control/read/muse", "everett_control", true, json!({"action":"read","session":"m-1"}));
    rows[muse_read].muse = true;
    hop_indexes.extend([hop_t3, hop_nont3]);
    for index in hop_indexes {
        rows[index].hops = true;
    }

    rows.push(cli_row("cli/control/threads-missing-launcher", &["control", "threads"], false));
    rows.push(cli_row("cli/control/capabilities-bad-harness", &["control", "capabilities", "--harness", "bogus"], false));
    rows.push(cli_row("cli/control/read-muse", &["control", "read", "--session", "m-1"], true));
    rows.push(cli_row("cli/control/start-not-a-cli-action", &["control", "start"], false));
    rows.push(cli_row("cli/control/send-not-a-cli-action", &["control", "send"], false));
    rows.push(cli_row("cli/control/wake-not-a-cli-action", &["control", "wake"], false));
    rows.push(cli_row("cli/control/stop-not-a-cli-action", &["control", "stop"], false));

    for row in &mut rows {
        row.allow_call_log = matches!(row.name.as_str(), "control/send/multibyte-64k-minus-1" | "control/send/multibyte-64k");
        row.attached = row.name.starts_with("control/send/attached-codex-");
    }
    rows
}

fn seed(home: &Path) {
    common::native_mcp_account(home);
    let session = home.join(".codex/sessions/2026/11/14/target.jsonl");
    fs::create_dir_all(session.parent().unwrap()).unwrap();
    let rows = |id: &str, cwd: &Path| [
        json!({"type":"session_meta","payload":{"id":id,"cwd":cwd,"timestamp":"2026-11-14T00:00:00Z"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ready"}]}}),
    ];
    fs::write(&session, rows("target", home).iter().map(|row| row.to_string() + "\n").collect::<String>()).unwrap();
    let caller_session = home.join(".codex/sessions/2026/11/14/caller.jsonl");
    fs::write(&caller_session, rows("caller", home).iter().map(|row| row.to_string() + "\n").collect::<String>()).unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
    fs::File::open(&session).unwrap().set_modified(old).unwrap();
    fs::File::open(&caller_session).unwrap().set_modified(old).unwrap();
    let removed = home.join(".codex/sessions/2026/11/14/removed.jsonl");
    fs::write(&removed, rows("removed-target", &home.join("missing-cwd")).iter().map(|row| row.to_string() + "\n").collect::<String>()).unwrap();
    fs::File::open(&removed).unwrap().set_modified(old).unwrap();
    let bin = home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    fs::write(&codex, "#!/bin/sh\necho unexpected\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    }
    for claude in [home.join("claude"), home.join("nul-bin/claude")] {
        fs::create_dir_all(claude.parent().unwrap()).unwrap();
        fs::write(&claude, "#!/bin/sh\necho unexpected\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&claude, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    let devin = home.join(".local/share/devin/cli");
    fs::create_dir_all(&devin).unwrap();
    let db = rusqlite::Connection::open(devin.join("sessions.db")).unwrap();
    db.execute_batch("CREATE TABLE sessions (id TEXT, working_directory TEXT, title TEXT, created_at REAL, last_activity_at REAL);").unwrap();
    db.execute("INSERT INTO sessions VALUES ('d-sqlite',?1,'Devin task',?2,?2)",
        rusqlite::params![home.to_string_lossy().to_string(), everett::session::now() - 60.0]).unwrap();
}

fn seed_case_conflict(home: &Path) {
    let id = "omp-case-target";
    let write_session = |dir: &str, session: &str| {
        let path = home.join(format!(".omp/agent/sessions/{dir}/session.jsonl"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, common::jsonl(&[
            json!({"type":"session","id":session,"cwd":home,"timestamp":chrono::Utc::now().to_rfc3339()}),
            json!({"type":"message","message":{"role":"user","content":"watch inbox"}}),
        ])).unwrap();
    };
    write_session("wake", id);
    write_session("wake-upper", &id.to_ascii_uppercase());
    let identity = everett::proc::process_identity(std::process::id() as i32).unwrap();
    let lease = json!({"version":1,"session_id":id,"harness":"omp","pid":std::process::id(),"ts":everett::session::now(),"process_identity":identity});
    let live = home.join(".everett/inbox/live");
    fs::create_dir_all(&live).unwrap();
    fs::write(live.join(format!("{id}.json")), lease.to_string()).unwrap();
    let wakes = home.join(".everett/inbox/omp-wake");
    fs::create_dir_all(&wakes).unwrap();
    fs::write(wakes.join(format!("{id}.json")), lease.to_string()).unwrap();
}

fn seed_row(fixture: &Fixture, row: &Row) {
    seed(&fixture.home());
    if row.muse { seed_muse(&fixture.home()); }
    if row.attached { seed_attached(&fixture.home()); }
    if row.name == "control/send/case-variant-inbox-conflict" { seed_case_conflict(&fixture.home()); }
}

fn seed_attached(home: &Path) {
    let live = home.join(".everett/inbox/live");
    fs::create_dir_all(&live).unwrap();
    fs::write(live.join("target.json"), json!({"pid":std::process::id(),"harness":"codex","ts":everett::session::now()}).to_string()).unwrap();
}

fn seed_muse(home: &Path) {
    let data = home.join(".local/share/muse");
    let log_dir = data.join("sessions/2026/12/04/m-1");
    fs::create_dir_all(&log_dir).unwrap();
    let log = log_dir.join("session.jsonl");
    fs::write(&log, r#"{"payload_type":"runtime.user_intent.accepted","payload":{"model_messages":[{"content":[{"kind":"text","text":"muse task"}]}]}}
"#).unwrap();
    let db = rusqlite::Connection::open(data.join("session-index.db")).unwrap();
    let now_us = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as i64;
    db.execute_batch("CREATE TABLE sessions (
        session_id TEXT PRIMARY KEY, session_stream_id TEXT, session_dir TEXT,
        session_log_path TEXT, layout TEXT, workspace_root TEXT, workspace_key TEXT,
        provider_id TEXT, model_id TEXT, git_branch TEXT, title TEXT,
        first_user_prompt TEXT, created_at_us INTEGER, updated_at_us INTEGER);").unwrap();
    db.execute(
        "INSERT INTO sessions (session_id, session_stream_id, session_dir, session_log_path,
            layout, workspace_root, title, first_user_prompt, created_at_us, updated_at_us)
         VALUES ('m-1','s-1',?1,?2,'v1',?3,'Muse task','muse task',?4,?4)",
        rusqlite::params![log_dir.to_string_lossy().to_string(), log.to_string_lossy().to_string(),
            home.to_string_lossy().to_string(), now_us - 60_000_000],
    ).unwrap();
}

fn command(binary: &Path, fixture: &Fixture, row: &Row) -> Command {
    let mut command = Command::new(binary);
    if row.interface == "cli" {
        command.args(&row.argv);
    } else {
        command.arg("mcp");
    }
    let path = if row.name == "control/send/removed-cwd" {
        format!("{}:{}", fixture.home().join("bin").display(), common::HERMETIC_PATH)
    } else if row.name == "control/start/missing-harness-launcher" {
        fixture.home().join("empty-bin").to_string_lossy().into_owned()
    } else if row.name == "control/start/nul-prompt" {
        format!("{}:{}", fixture.home().join("nul-bin").display(), common::HERMETIC_PATH)
    } else {
        common::HERMETIC_PATH.to_string()
    };
    command.env_clear().current_dir(fixture.home())
        .env("HOME", fixture.home()).env("EVERETT_HOME", fixture.home())
        .env("EVERETT_NOTIFY", "none").env("EVERETT_HOP_LIMIT", "on")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if row.name != "control/start/path-unset-cwd-launcher" {
        command.env("PATH", path);
    }
    if row.name.contains("missing-launcher") {
        command.env("EVERETT_T3_BIN", fixture.home().join("missing-t3"));
    }
    if row.bound {
        command.env("EVERETT_SESSION_ID", "caller").env("EVERETT_HARNESS_NAME", "claude");
    }
    if row.hops {
        command.env("EVERETT_HOPS", "3");
    }
    command
}

fn cli_call(binary: &Path, fixture: &Fixture, row: &Row) -> Value {
    let output = command(binary, fixture, row).output().unwrap();
    json!({"exit":output.status.code().unwrap_or(-1),"stderr":String::from_utf8_lossy(&output.stderr),"stdout":String::from_utf8_lossy(&output.stdout)})
}

fn mcp_call(binary: &Path, fixture: &Fixture, row: &Row) -> Value {
    let mut command = command(binary, fixture, row);
    command.stderr(Stdio::null());
    let mut child = command.spawn().unwrap();
    let messages = [
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"precedence","version":"0"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":row.tool,"arguments":row.args}}),
    ];
    let input = messages.iter().map(|message| message.to_string() + "\n").collect::<String>();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().rfind(|line| line.contains("\"id\":1")).unwrap_or_else(|| panic!("no call response for {}: {stdout}", row.name));
    serde_json::from_str(line).unwrap()
}

fn call(binary: &Path, fixture: &Fixture, row: &Row) -> Value {
    if row.interface == "cli" { cli_call(binary, fixture, row) } else { mcp_call(binary, fixture, row) }
}

fn everett_files(home: &Path) -> Vec<String> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() { walk(&path, root, out); } else { out.push(path.strip_prefix(root).unwrap().to_string_lossy().into_owned()); }
            }
        }
    }
    let mut out = Vec::new();
    walk(&home.join(".everett"), home, &mut out);
    out.sort();
    out
}

/// MCP tool results carry the same JSON as `structuredContent` in `content[].text`.
/// #352 switched that text from pretty-printed to compact JSON on purpose, so compare
/// the parsed value instead of its whitespace.
fn normalize_text_json(mut response: Value) -> Value {
    if let Some(content) = response.pointer_mut("/result/content").and_then(Value::as_array_mut) {
        for item in content {
            let parsed = item.get("text").and_then(Value::as_str).and_then(|text| serde_json::from_str::<Value>(text).ok());
            if let Some(parsed) = parsed {
                item["text"] = parsed;
            }
        }
    }
    response
}

/// Rows whose b5d5993 refusal became an inbox fallback receipt (queued, not pinged).
const PING_FALLBACK_ROWS: &[&str] = &["control/send/attached-codex-bound"];

fn fixture_file() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_PATH)
}

#[test]
fn control_and_send_match_b5d5993_precedence_rows() {
    let update = std::env::var("EVERETT_UPDATE_SNAPSHOTS").as_deref() == Ok("1");
    let binary = if update {
        PathBuf::from(std::env::var("EVERETT_BASE_B5D5993").unwrap_or_else(|_| "/var/tmp/everett-base-target-b5d5993/debug/everett".into()))
    } else {
        PathBuf::from(env!("CARGO_BIN_EXE_everett"))
    };
    let rows = rows();
    if update {
        let generated = rows.iter().map(|row| {
            let base_fixture = fixture();
            seed_row(&base_fixture, row);
            let mut generated = json!({"name":row.name,"interface":row.interface,"tool":row.tool,"bound":row.bound,"hops":row.hops,"muse":row.muse,"attached":row.attached,"allow_call_log":row.allow_call_log,"arguments":row.args,"argv":row.argv,"response":call(&binary, &base_fixture, row)});
            if matches!(row.name.as_str(), "control/start/path-unset-cwd-launcher" | "control/start/missing-harness-launcher"
                | "control/send/multibyte-64k-minus-1" | "control/send/multibyte-64k" | "control/send/attached-codex-unbound")
                || row.name.starts_with("cli/control/") && row.name.ends_with("-not-a-cli-action") {
                let current_fixture = fixture();
                seed_row(&current_fixture, row);
                generated["changed_response"] = call(Path::new(env!("CARGO_BIN_EXE_everett")), &current_fixture, row);
            }
            generated
        }).collect::<Vec<_>>();
        fs::write(fixture_file(), serde_json::to_string_pretty(&json!({"base":BASE,"rows":generated})).unwrap() + "\n").unwrap();
        return;
    }

    let fixture_json: Value = serde_json::from_str(&fs::read_to_string(fixture_file()).unwrap()).unwrap();
    let expected = fixture_json["rows"].as_array().unwrap();
    assert_eq!(expected.len(), rows.len(), "fixture row count drifted; regenerate with EVERETT_UPDATE_SNAPSHOTS=1");
    let mut mismatches = Vec::new();
    let mut side_effects = Vec::new();
    for (row, expected) in rows.iter().zip(expected) {
        assert_eq!(expected["name"], json!(row.name), "fixture row order drifted");
        assert_eq!(expected["tool"], row.tool, "{} tool drifted", row.name);
        assert_eq!(expected["interface"], row.interface, "{} interface drifted", row.name);
        assert_eq!(expected["bound"], row.bound, "{} binding drifted", row.name);
        assert_eq!(expected["hops"], row.hops, "{} hop setup drifted", row.name);
        assert_eq!(expected["muse"], row.muse, "{} muse setup drifted", row.name);
        assert_eq!(expected["attached"], row.attached, "{} attached setup drifted", row.name);
        assert_eq!(expected["allow_call_log"], row.allow_call_log, "{} log expectation drifted", row.name);
        assert_eq!(expected["arguments"], row.args, "{} arguments drifted; regenerate the fixture", row.name);
        assert_eq!(expected["argv"], json!(row.argv), "{} argv drifted; regenerate the fixture", row.name);
        let fixture = fixture();
        seed_row(&fixture, row);
        let before = everett_files(&fixture.home());
        let actual = call(&binary, &fixture, row);
        let expected_response = expected.get("changed_response").unwrap_or(&expected["response"]);
        // Since all-ping delivery, a ping with no live path to an open session queues in its
        // inbox as the fallback instead of refusing. The receipt must say it was not pinged.
        let ping_fallback = PING_FALLBACK_ROWS.contains(&row.name.as_str());
        if ping_fallback {
            let receipt = &actual["result"]["structuredContent"];
            if actual["result"]["isError"] != json!(false) || receipt["fallback"] != "inbox"
                || receipt["pinged"] != false || receipt["queued"] != true || receipt["requested_mode"] != "ping" {
                mismatches.push(format!("{}\nexpected an honest inbox fallback receipt\nactual {}", row.name, actual));
            }
        } else if normalize_text_json(actual.clone()) != normalize_text_json(expected_response.clone()) {
            mismatches.push(format!("{}\nexpected {}\nactual {}", row.name, expected_response, actual));
        }
        let after = everett_files(&fixture.home());
        let unexpected = after.iter()
            .filter(|path| path.as_str() != ".everett/mcp.log" && !before.contains(*path))
            .filter(|path| !(ping_fallback && path.starts_with(".everett/inbox/target.")))
            .collect::<Vec<_>>();
        let log = fs::read_to_string(fixture.home().join(".everett/mcp.log")).unwrap_or_default();
        let call_logged = row.interface == "mcp" && row.tool == "everett_control" && !row.allow_call_log && !ping_fallback && log.contains("\"event\":\"call\"");
        if !unexpected.is_empty() || call_logged {
            side_effects.push(format!("{}: unexpected {unexpected:?}, call-logged {}", row.name, call_logged));
        }
    }
    assert!(side_effects.is_empty() && mismatches.is_empty(),
        "{} of {} differential rows mismatched; side-effect violations {}\n{}\n{}",
        mismatches.len(), rows.len(), side_effects.len(), mismatches.join("\n---\n"), side_effects.join("\n"));
}
