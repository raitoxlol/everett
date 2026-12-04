mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use common::{fixture, Fixture};
use serde_json::{json, Value};

const BASE: &str = "9470270";
const FIXTURE_PATH: &str = "tests/fixtures/control_precedence.json";

#[derive(Clone)]
struct Row {
    name: String,
    tool: &'static str,
    bound: bool,
    args: Value,
}

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    let mut row = |name: &str, tool: &'static str, bound: bool, args: Value| {
        rows.push(Row { name: name.to_string(), tool, bound, args });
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

    rows
}

fn seed(home: &Path) {
    common::native_mcp_account(home);
    let session = home.join(".codex/sessions/2026/11/14/target.jsonl");
    fs::create_dir_all(session.parent().unwrap()).unwrap();
    let rows = [
        json!({"type":"session_meta","payload":{"id":"target","cwd":home,"timestamp":"2026-11-14T00:00:00Z"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ready"}]}}),
    ];
    fs::write(&session, rows.iter().map(|row| row.to_string() + "\n").collect::<String>()).unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
    fs::File::open(&session).unwrap().set_modified(old).unwrap();
}

fn call(binary: &Path, fixture: &Fixture, row: &Row) -> Value {
    let mut command = Command::new(binary);
    command.arg("mcp").env_clear().current_dir(fixture.home())
        .env("HOME", fixture.home()).env("EVERETT_HOME", fixture.home())
        .env("EVERETT_NOTIFY", "none").env("EVERETT_HOP_LIMIT", "on")
        .env("PATH", common::HERMETIC_PATH)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    if row.bound {
        command.env("EVERETT_SESSION_ID", "caller").env("EVERETT_HARNESS_NAME", "claude");
    }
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

fn fixture_file() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_PATH)
}

#[test]
fn control_and_send_match_9470270_precedence_rows() {
    let update = std::env::var("EVERETT_UPDATE_SNAPSHOTS").as_deref() == Ok("1");
    let binary = if update {
        PathBuf::from(std::env::var("EVERETT_BASE_9470270").unwrap_or_else(|_| "/var/tmp/everett-base-target-9470270/debug/everett".into()))
    } else {
        PathBuf::from(env!("CARGO_BIN_EXE_everett"))
    };
    let rows = rows();
    if update {
        let generated = rows.iter().map(|row| {
            let fixture = fixture();
            seed(&fixture.home());
            json!({"name":row.name,"tool":row.tool,"bound":row.bound,"arguments":row.args,"response":call(&binary, &fixture, row)})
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
        assert_eq!(expected["bound"], row.bound, "{} binding drifted", row.name);
        assert_eq!(expected["arguments"], row.args, "{} arguments drifted; regenerate the fixture", row.name);
        let fixture = fixture();
        seed(&fixture.home());
        let before = everett_files(&fixture.home());
        let actual = call(&binary, &fixture, row);
        if actual != expected["response"] {
            mismatches.push(format!("{}\nexpected {}\nactual {}", row.name, expected["response"], actual));
        }
        let after = everett_files(&fixture.home());
        let unexpected = after.iter().filter(|path| path.as_str() != ".everett/mcp.log" && !before.contains(*path)).collect::<Vec<_>>();
        let log = fs::read_to_string(fixture.home().join(".everett/mcp.log")).unwrap_or_default();
        let call_logged = row.tool == "everett_control" && log.contains("\"event\":\"call\"");
        if !unexpected.is_empty() || call_logged {
            side_effects.push(format!("{}: unexpected {unexpected:?}, call-logged {}", row.name, call_logged));
        }
    }
    assert!(side_effects.is_empty() && mismatches.is_empty(),
        "{} of {} differential rows mismatched; side-effect violations {}\n{}\n{}",
        mismatches.len(), rows.len(), side_effects.len(), mismatches.join("\n---\n"), side_effects.join("\n"));
}
