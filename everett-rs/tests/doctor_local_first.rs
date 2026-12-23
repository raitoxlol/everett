//! `everett setup doctor` on a signed-out machine: it proves a real MCP tool call,
//! and broken hook or extension registrations reach the summary and `Next:`.

mod common;

use std::path::Path;
use std::process::Command;

fn doctor(home: &Path) -> (i32, String) {
    let output = common::fixture_command(home).arg("doctor").output().unwrap();
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

fn everett(home: &Path, args: &[&str]) {
    let output = common::fixture_command(home).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn write(home: &Path, relative: &str, content: &str) {
    let path = home.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn next_steps(report: &str) -> &str {
    report.split_once("\nNext:\n").expect("a Next list").1
}

fn mkdir(home: &Path, relative: &str) {
    std::fs::create_dir_all(home.join(relative)).unwrap();
}

#[test]
fn signed_out_doctor_proves_a_real_tool_call() {
    let home = tempfile::tempdir().unwrap();
    mkdir(home.path(), ".claude/projects");
    everett(home.path(), &["install-mcp", "--claude", "--apply"]);

    let (code, report) = doctor(home.path());

    assert_eq!(code, 0, "{report}");
    assert!(report.contains("account: not signed in to Cloudflare"), "{report}");
    assert!(report.contains("local tools work signed out"), "{report}");
    assert!(
        report.contains("tools over stdio (initialize + tools/list + tools/call passed)"),
        "{report}"
    );
    assert!(!report.contains("setup needs attention"), "{report}");
}

#[test]
fn doctor_respects_an_explicit_full_catalog() {
    let home = tempfile::tempdir().unwrap();
    mkdir(home.path(), ".claude/projects");
    everett(home.path(), &["install-mcp", "--claude", "--apply"]);
    let config = home.path().join(".claude.json");
    let mut data: serde_json::Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    data["mcpServers"]["everett"]["args"] = serde_json::json!(["connect", "mcp", "--all-tools"]);
    std::fs::write(config, data.to_string()).unwrap();
    let (code, report) = doctor(home.path());
    assert_eq!(code, 0, "{report}");
    assert!(report.contains("server: 9 tools") && report.contains("claude  24 tools"), "{report}");
}

#[test]
fn a_server_that_lists_tools_but_cannot_call_them_is_a_problem() {
    let home = tempfile::tempdir().unwrap();
    mkdir(home.path(), ".claude/projects");
    everett(home.path(), &["install-mcp", "--claude", "--apply"]);
    // A gateway-bound server requires an account for every call, so a signed-out
    // registration like this one initializes and lists tools but cannot call any.
    let config = home.path().join(".claude.json");
    let mut data: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    data["mcpServers"]["everett"]["env"] =
        serde_json::json!({"EVERETT_GATEWAY_EXACT_IDS": "1"});
    std::fs::write(&config, serde_json::to_string(&data).unwrap()).unwrap();

    let (code, report) = doctor(home.path());

    assert_eq!(code, 1, "{report}");
    assert!(report.contains("MCP tool call failed"), "{report}");
    assert!(report.contains("setup needs attention"), "{report}");
    assert!(
        next_steps(&report).contains("everett setup mcp --claude --repair --apply"),
        "{report}"
    );
}

#[test]
fn missing_hooks_appear_in_the_next_list() {
    let home = tempfile::tempdir().unwrap();
    mkdir(home.path(), ".claude/projects");
    mkdir(home.path(), ".pi/agent/sessions");
    mkdir(home.path(), ".local/share/devin/cli");

    let (_, report) = doctor(home.path());

    assert!(
        next_steps(&report).contains("everett setup hooks --claude --pi --devin --apply"),
        "{report}"
    );
    assert!(!report.contains("\nReady.\n"), "{report}");
}

#[test]
fn broken_pi_and_devin_registrations_are_problems_with_a_next_step() {
    let home = tempfile::tempdir().unwrap();
    mkdir(home.path(), ".pi/agent/sessions");
    mkdir(home.path(), ".local/share/devin/cli");
    let dead = home.path().join("gone/everett");
    write(
        home.path(),
        ".pi/agent/extensions/everett.ts",
        &format!(
            "const EVERETT_BIN = existsSync(\"{0}\") ? \"{0}\" : \"everett\";\n",
            dead.display()
        ),
    );
    let hook = serde_json::json!([{"hooks": [{"type": "command", "command": format!("{} hook devin_bind", dead.display())}]}]);
    write(
        home.path(),
        ".config/devin/config.json",
        &serde_json::json!({"hooks": {"SessionStart": hook, "UserPromptSubmit": hook}}).to_string(),
    );

    let (code, report) = doctor(home.path());

    assert_eq!(code, 1, "{report}");
    assert!(report.contains("[warn]   pi      stale extension"), "{report}");
    assert!(report.contains("[warn]   devin   stale"), "{report}");
    assert!(report.contains("setup needs attention"), "{report}");
    assert!(
        next_steps(&report).contains("everett setup hooks --pi --devin --apply"),
        "{report}"
    );
}


#[test]
fn an_old_pi_extension_with_a_working_binary_is_stale() {
    let home = tempfile::tempdir().unwrap();
    mkdir(home.path(), ".pi/agent/sessions");
    let binary = env!("CARGO_BIN_EXE_everett");
    write(
        home.path(),
        ".pi/agent/extensions/everett.ts",
        &format!(
            "const EVERETT_BIN = existsSync(\"{0}\") ? \"{0}\" : \"everett\";\n// pre-registerTool bridge\n",
            binary
        ),
    );

    let (code, report) = doctor(home.path());

    assert_eq!(code, 1, "{report}");
    assert!(report.contains("[warn]   pi      stale extension"), "{report}");
    assert!(
        next_steps(&report).contains("everett setup hooks --pi --apply"),
        "{report}"
    );
    let mcp = report.split_once("\nmcp:\n").unwrap().1.split_once("\nversions:\n").unwrap().0;
    assert!(
        !mcp.lines().any(|line| line.starts_with("[ok  ]   pi ")),
        "{report}"
    );
}

#[cfg(unix)]
#[test]
fn pi_binary_paths_with_backslashes_are_written_and_read_as_js_strings() {
    let home = tempfile::tempdir().unwrap();
    mkdir(home.path(), ".pi/agent/sessions");
    let bindir = home.path().join("bin\\toolchain");
    std::fs::create_dir_all(&bindir).unwrap();
    let binary = bindir.join("everett");
    std::fs::copy(env!("CARGO_BIN_EXE_everett"), &binary).unwrap();

    // The copy is fresh, so a parallel test's fork may still hold a write fd to it.
    let install = common::output_retrying_etxtbsy(
        Command::new(&binary)
            .args(["install-hooks", "--pi", "--apply"])
            .env_clear()
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("EVERETT_HOME", home.path())
            .env("EVERETT_NOTIFY", "none")
            .env("PATH", common::HERMETIC_PATH),
    );
    assert!(install.status.success(), "{}", String::from_utf8_lossy(&install.stderr));

    let source = std::fs::read_to_string(home.path().join(".pi/agent/extensions/everett.ts")).unwrap();
    let binary_text = binary.display().to_string();
    let encoded = serde_json::to_string(&binary_text).unwrap();
    assert!(source.contains(&format!("existsSync({encoded})")), "{source}");
    assert!(!source.contains(&format!("existsSync(\"{binary_text}\")")), "{source}");

    let (code, report) = doctor(home.path());
    assert_eq!(code, 0, "{report}");
    assert!(report.contains("[ok  ]   pi      installed"), "{report}");
}

#[test]
fn installed_pi_and_devin_registrations_are_healthy() {
    let home = tempfile::tempdir().unwrap();
    mkdir(home.path(), ".pi/agent/sessions");
    mkdir(home.path(), ".local/share/devin/cli");
    everett(home.path(), &["install-hooks", "--pi", "--devin", "--apply"]);
    everett(home.path(), &["install-mcp", "--devin", "--apply"]);

    let (code, report) = doctor(home.path());

    assert_eq!(code, 0, "{report}");
    assert!(report.contains("[ok  ]   pi      installed"), "{report}");
    assert!(report.contains("[ok  ]   devin   installed"), "{report}");
    // Pi reaches MCP through its extension, so the binary it launches is probed.
    let mcp = report.split_once("\nmcp:\n").unwrap().1;
    assert!(
        mcp.lines().any(|line| line.starts_with("[ok  ]   pi ") && line.contains("tools/call passed")),
        "{report}"
    );
    assert!(!next_steps(&report).contains("setup hooks"), "{report}");
}
