#![cfg(windows)]

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

fn everett(home: &Path, codex_home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_everett"));
    command
        .env_clear()
        .current_dir(home)
        .env("HOME", home)
        .env("EVERETT_HOME", home)
        .env("CODEX_HOME", codex_home);
    command
}

#[test]
fn repair_removes_other_spellings_of_codex_home() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("custom profile");
    let config = profile.join("config.toml");
    let apply = |repair: bool| {
        let mut command = everett(directory.path(), &profile);
        command.args(["install-mcp", "--codex", "--apply"]);
        if repair {
            command.arg("--repair");
        }
        command.output().unwrap()
    };
    let result = apply(false);
    assert!(result.status.success(), "{result:?}");

    let mut conflicting: toml_edit::DocumentMut =
        fs::read_to_string(&config).unwrap().parse().unwrap();
    let env = &mut conflicting["mcp_servers"]["everett"]["env"];
    env["codex_home"] = toml_edit::value("old");
    env["CoDeX_HoMe"] = toml_edit::value("older");
    env["EXTRA"] = toml_edit::value("keep");
    let conflicting = conflicting.to_string();
    fs::write(&config, &conflicting).unwrap();

    let result = apply(false);
    assert!(!result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("multiple spellings of CODEX_HOME"));
    assert_eq!(fs::read_to_string(&config).unwrap(), conflicting);

    let result = apply(true);
    assert!(result.status.success(), "{result:?}");
    let repaired: toml::Value = fs::read_to_string(config).unwrap().parse().unwrap();
    let env = repaired["mcp_servers"]["everett"]["env"]
        .as_table()
        .unwrap();
    assert_eq!(env.len(), 2);
    assert_eq!(
        env["CODEX_HOME"].as_str(),
        profile.canonicalize().unwrap().to_str()
    );
    assert_eq!(env["EXTRA"].as_str(), Some("keep"));
}

#[test]
fn powershell_resumes_codex_with_the_selected_home_and_restores_the_shell() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path().join("Bob's [project]");
    fs::create_dir(&cwd).unwrap();
    let home = directory.path().join("Bob's $codex");
    let text = "Quartz pipeline migration for 'Bob' and \"Alice\"";
    let id = "session-id";
    let sessions = home.join("sessions/2026/12/04");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join("rollout.jsonl"),
        format!(
            "{}\n",
            json!({"type": "session_meta", "payload": {"id": id, "cwd": cwd}})
        ),
    )
    .unwrap();
    fs::write(
        home.join("session_index.jsonl"),
        format!("{}\n", json!({"id": id, "thread_name": text})),
    )
    .unwrap();
    let output = everett(directory.path(), &home)
        .args(["route", text, "--router", "local", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let route: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(route["decision"], "SESSION", "{route}");
    assert_eq!(route["session"]["id"], id);
    let command = route["command"].as_str().unwrap();
    let script = directory.path().join("resume.ps1");
    fs::write(
        &script,
        format!(
            "\u{feff}$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new()
$env:CODEX_HOME = 'before'
function codex {{ @{{ home = $env:CODEX_HOME; cwd = $PWD.Path; argv = $args }} | ConvertTo-Json -Compress }}
{command}
$env:CODEX_HOME
$PWD.Path
"
        ),
    )
    .unwrap();
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&script)
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut lines = stdout.lines();
    let observed: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert_eq!(
        observed,
        json!({"home": home.canonicalize().unwrap(), "cwd": cwd, "argv": ["resume", id, text]})
    );
    assert_eq!(lines.next(), Some("before"));
    assert_eq!(lines.next(), directory.path().to_str());
}
