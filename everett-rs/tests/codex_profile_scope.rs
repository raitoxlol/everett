mod common;

use common::{fixture, fixture_command, jsonl, Fixture};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

const DEFAULT_ID: &str = "default-codex";
const CUSTOM_ID: &str = "custom-codex";
const DEFAULT_TITLE: &str = "Orchard inventory reconciliation";
const CUSTOM_TITLE: &str = "Quartz pipeline migration";
const CUSTOM_ROOT: &str = "custom codex";

fn seed(fx: &Fixture) {
    for (root, id, title) in [
        (".codex", DEFAULT_ID, DEFAULT_TITLE),
        (CUSTOM_ROOT, CUSTOM_ID, CUSTOM_TITLE),
    ] {
        fx.write(
            &format!("{root}/sessions/2026/12/04/rollout-{id}.jsonl"),
            &jsonl(&[
                json!({"type": "session_meta", "payload": {"id": id, "cwd": fx.home()}}),
                json!({"type": "response_item", "payload": {
                    "type": "message", "role": "user",
                    "content": [{"type": "input_text", "text": "Continue planning"}]
                }}),
            ]),
        );
        fx.write(
            &format!("{root}/session_index.jsonl"),
            &jsonl(&[json!({"id": id, "thread_name": title})]),
        );
    }
}

fn run(fx: &Fixture, codex_home: Option<&Path>, args: &[&str]) -> String {
    let mut command = fixture_command(&fx.home());
    command.env("PATH", fx.home()).args(args);
    if let Some(path) = codex_home {
        command.env("CODEX_HOME", path);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    fx.stdout(&output)
}

#[test]
fn listing_reads_sessions_and_titles_from_the_selected_codex_home() {
    let fx = fixture();
    seed(&fx);
    let custom = fx.home().join(CUSTOM_ROOT);
    for (root, id, title) in [
        (None, DEFAULT_ID, DEFAULT_TITLE),
        (Some(Path::new("")), DEFAULT_ID, DEFAULT_TITLE),
        (Some(custom.as_path()), CUSTOM_ID, CUSTOM_TITLE),
    ] {
        let output = run(&fx, root, &["ls", "--harness", "codex", "--json"]);
        let sessions: Vec<Value> = serde_json::from_str(&output).unwrap();
        let listed: Vec<_> = sessions.iter().map(|s| (&s["id"], &s["title"])).collect();
        assert_eq!(listed, [(&json!(id), &json!(title))], "CODEX_HOME={root:?}");
    }
}

#[test]
fn routing_selects_sessions_from_the_selected_codex_home() {
    let fx = fixture();
    seed(&fx);
    let custom = fx.home().join(CUSTOM_ROOT);
    for (root, id, title) in [
        (None, DEFAULT_ID, DEFAULT_TITLE),
        (Some(custom.as_path()), CUSTOM_ID, CUSTOM_TITLE),
    ] {
        let output = run(&fx, root, &["route", title, "--router", "local", "--json"]);
        let route: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(route["decision"], "SESSION", "{route}");
        assert_eq!(route["session"]["id"], id, "{route}");
        assert!(route["command"]
            .as_str()
            .unwrap()
            .contains(&format!("codex resume {id}")));
    }
    let output = run(
        &fx,
        Some(&custom),
        &["route", DEFAULT_TITLE, "--router", "local", "--json"],
    );
    let route: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(route["decision"], "NEW", "{route}");
}

#[test]
fn doctor_reports_presence_from_the_selected_codex_home() {
    let fx = fixture();
    seed(&fx);
    let custom = fx.home().join(CUSTOM_ROOT);
    let missing = fx.home().join("missing");
    for (root, expected, state) in [
        (None, fx.home().join(".codex"), "found"),
        (Some(custom.as_path()), custom.clone(), "found"),
        (Some(missing.as_path()), missing.clone(), "not found"),
    ] {
        let output = run(&fx, root, &["doctor"]);
        assert!(
            output.contains(&format!(
                "{} ({state})",
                expected.join("sessions").display()
            )),
            "{output}"
        );
    }
}

#[test]
fn registration_writes_hooks_and_mcp_to_the_selected_codex_home() {
    let fx = fixture();
    let default = fx.home().join(".codex");
    let custom = fx.home().join(CUSTOM_ROOT);
    for (root, destination, untouched) in [
        (Some(custom.as_path()), &custom, &default),
        (None, &default, &custom),
    ] {
        let other_hooks = untouched.join("hooks.json");
        let other_config = untouched.join("config.toml");
        let before_hooks = fs::read(&other_hooks).ok();
        let before_config = fs::read(&other_config).ok();
        run(&fx, root, &["install-hooks", "--codex", "--apply"]);
        run(&fx, root, &["install-mcp", "--codex", "--apply"]);
        let hooks: Value =
            serde_json::from_slice(&fs::read(destination.join("hooks.json")).unwrap()).unwrap();
        let config: toml::Value = fs::read_to_string(destination.join("config.toml"))
            .unwrap()
            .parse()
            .unwrap();
        let command = hooks["hooks"]["SessionStart"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert!(command.ends_with(" hook codex_session_start"), "{command}");
        assert!(config["mcp_servers"]["everett"]["command"].is_str());
        assert_eq!(fs::read(other_hooks).ok(), before_hooks);
        assert_eq!(fs::read(other_config).ok(), before_config);
    }
    let hooks_preview = run(&fx, Some(&custom), &["install-hooks", "--codex"]);
    let mcp_preview = run(&fx, Some(&custom), &["install-mcp", "--codex"]);
    assert!(hooks_preview.contains(&custom.join("hooks.json").display().to_string()));
    assert!(hooks_preview.contains(&custom.join("config.toml").display().to_string()));
    assert!(mcp_preview.contains(&custom.join("config.toml").display().to_string()));
}
