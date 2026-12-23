mod common;

use common::{fixture, fixture_command, jsonl, Fixture};
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

const DEFAULT_ID: &str = "default-codex";
const CUSTOM_ID: &str = "custom-codex";
const DEFAULT_TITLE: &str = "Orchard inventory reconciliation";
const CUSTOM_TITLE: &str = "Quartz pipeline migration";
const CUSTOM_ROOT: &str = "custom codex";
const PROJECT: &str = "session project";

fn seed(fx: &Fixture) {
    let cwd = fx.home().join(PROJECT);
    fs::create_dir(&cwd).unwrap();
    for (root, id, title) in [
        (".codex", DEFAULT_ID, DEFAULT_TITLE),
        (CUSTOM_ROOT, CUSTOM_ID, CUSTOM_TITLE),
    ] {
        fx.write(
            &format!("{root}/sessions/2026/12/04/rollout-{id}.jsonl"),
            &jsonl(&[
                json!({"type": "session_meta", "payload": {"id": id, "cwd": cwd}}),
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
    command
        .env(
            "PATH",
            format!("{}:{}", fx.home().display(), common::HERMETIC_PATH),
        )
        .args(args);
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
fn installers_accept_a_search_only_profile_ancestor() {
    // Root can open the test directory regardless of its mode.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let fx = fixture();
    for (installer, name, original) in [
        ("install-hooks", "hooks.json", r#"{"hooks":{}}"#),
        ("install-mcp", "config.toml", "model = 'custom'\n"),
    ] {
        let ancestor = fx.home().join(installer);
        let fresh = ancestor.join("fresh");
        let existing = ancestor.join("existing");
        fs::create_dir_all(&fresh).unwrap();
        fs::create_dir_all(&existing).unwrap();
        fs::write(existing.join(name), original).unwrap();
        fs::set_permissions(&ancestor, fs::Permissions::from_mode(0o111)).unwrap();
        let results = [&fresh, &existing].map(|profile| {
            fixture_command(&fx.home())
                .env("CODEX_HOME", profile)
                .args([installer, "--codex", "--apply"])
                .output()
                .unwrap()
        });
        fs::set_permissions(&ancestor, fs::Permissions::from_mode(0o700)).unwrap();
        for (profile, result) in [&fresh, &existing].into_iter().zip(results) {
            assert!(
                result.status.success(),
                "{installer} {profile:?}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert!(fs::read_to_string(profile.join(name)).unwrap().contains("everett"));
        }
    }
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
        let entry = &config["mcp_servers"]["everett"];
        assert!(entry["command"].is_str());
        assert_eq!(
            entry["env"]["CODEX_HOME"].as_str(),
            destination.canonicalize().unwrap().to_str()
        );
        assert_eq!(fs::read(other_hooks).ok(), before_hooks);
        assert_eq!(fs::read(other_config).ok(), before_config);
    }
    let hooks_preview = run(&fx, Some(&custom), &["install-hooks", "--codex"]);
    let mcp_preview = run(&fx, Some(&custom), &["install-mcp", "--codex"]);
    assert!(hooks_preview.contains(&custom.join("hooks.json").display().to_string()));
    assert!(hooks_preview.contains(&custom.join("config.toml").display().to_string()));
    assert!(mcp_preview.contains(&custom.join("config.toml").display().to_string()));
}

#[test]
fn codex_hook_install_refuses_a_symlinked_hooks_file() {
    let fx = fixture();
    let custom = fx.home().join(CUSTOM_ROOT);
    fs::create_dir(&custom).unwrap();
    let before = "{\"hooks\":{}}\n";
    let target = fx.write("shared/hooks.json", before);
    let hooks = custom.join("hooks.json");
    symlink(&target, &hooks).unwrap();

    let install = fixture_command(&fx.home())
        .env("CODEX_HOME", &custom)
        .args(["install-hooks", "--codex", "--apply"])
        .output()
        .unwrap();
    assert!(!install.status.success(), "{}", fx.stdout(&install));
    let detail = String::from_utf8_lossy(&install.stderr);
    assert!(
        detail.contains("hooks.json") && detail.contains("symlink"),
        "{detail}"
    );
    assert_eq!(fs::read_link(&hooks).unwrap(), target);
    assert_eq!(fs::read_to_string(target).unwrap(), before);
    assert_eq!(fs::read_dir(custom).unwrap().count(), 1);
}

fn create_raw_byte_profile(
    profile: &Path,
    create: impl FnOnce(&Path) -> std::io::Result<()>,
) -> bool {
    match create(profile) {
        Ok(()) => true,
        // APFS requires valid UTF-8 names. Other filesystems can support this
        // fixture even on macOS, so use the result of the actual operation.
        Err(error) if cfg!(target_os = "macos") && error.raw_os_error() == Some(libc::EILSEQ) => {
            eprintln!("{} cannot host the raw-byte test fixture: {error}", profile.display());
            false
        }
        Err(error) => panic!("cannot create raw-byte fixture {profile:?}: {error}"),
    }
}

#[test]
fn codex_mcp_refuses_a_non_utf8_canonical_home() {
    let fx = fixture();
    let target = fx.home().join(OsStr::from_bytes(b"profile-\xff"));
    if !create_raw_byte_profile(&target, |profile| fs::create_dir(profile)) {
        for installer in ["install-hooks", "install-mcp"] {
            let result = fixture_command(&fx.home())
                .env("CODEX_HOME", &target)
                .args([installer, "--codex", "--apply"])
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(1));
            let detail = String::from_utf8_lossy(&result.stderr);
            assert!(detail.contains("CODEX_HOME") && detail.contains("UTF-8"), "{detail}");
        }
        return;
    }
    let alias = fx.home().join("profile-alias");
    symlink(&target, &alias).unwrap();
    let config = target.join("config.toml");
    let before = "[features]\nhooks = true\n";
    fs::write(&config, before).unwrap();

    let install = fixture_command(&fx.home())
        .env("CODEX_HOME", &alias)
        .args(["install-mcp", "--codex", "--apply"])
        .output()
        .unwrap();
    assert!(!install.status.success(), "{}", fx.stdout(&install));
    let detail = String::from_utf8_lossy(&install.stderr);
    assert!(detail.contains("CODEX_HOME") && detail.contains("UTF-8"), "{detail}");
    assert_eq!(fs::read_to_string(config).unwrap(), before);
    assert_eq!(fs::read_dir(target).unwrap().count(), 1);
}

fn assert_codex_mcp_preview_matches_apply(directory: &str) {
    let fx = fixture();
    let profile = fx.home().join(directory);
    let preview = run(&fx, Some(&profile), &["install-mcp", "--codex"]);
    let preview: toml::Value = preview.parse().unwrap_or_else(|error| panic!("{error}"));
    run(&fx, Some(&profile), &["install-mcp", "--codex", "--apply"]);
    let applied: toml::Value = fs::read_to_string(profile.join("config.toml"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(preview, applied);
    assert_eq!(
        preview["mcp_servers"]["everett"]["env"]["CODEX_HOME"].as_str(),
        profile.canonicalize().unwrap().to_str()
    );
}

#[test]
fn codex_mcp_preview_round_trips_a_home_with_a_newline() {
    assert_codex_mcp_preview_matches_apply("profile\nsecond line");
}

#[test]
fn codex_mcp_preview_round_trips_a_home_with_del() {
    assert_codex_mcp_preview_matches_apply("profile\u{7f}");
}

#[test]
fn codex_mcp_preview_resolves_the_parent_of_a_new_profile() {
    let fx = fixture();
    let parent = fx.home().join("profiles");
    fs::create_dir(&parent).unwrap();
    let alias = fx.home().join("profiles-alias");
    symlink(&parent, &alias).unwrap();
    let profile = alias.join("new/nested");
    let preview = run(&fx, Some(&profile), &["install-mcp", "--codex"]);
    assert!(!profile.exists());
    let preview: toml::Value = preview.parse().unwrap();
    run(&fx, Some(&profile), &["install-mcp", "--codex", "--apply"]);
    let applied: toml::Value = fs::read_to_string(parent.join("new/nested/config.toml"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(preview, applied);
}

#[test]
fn control_reads_a_codex_transcript_under_a_non_utf8_home() {
    let fx = fixture();
    seed(&fx);
    let profile = fx.home().join(OsStr::from_bytes(b"profile-\xff"));
    if !create_raw_byte_profile(&profile, |path| fs::rename(fx.home().join(CUSTOM_ROOT), path)) {
        return;
    }

    let listing = run(&fx, Some(&profile), &["ls", "--harness", "codex", "--json"]);
    let sessions: Vec<Value> = serde_json::from_str(&listing).unwrap();
    assert_eq!(sessions[0]["id"], CUSTOM_ID);
    let output = run(
        &fx,
        Some(&profile),
        &["control", "read", "--session", CUSTOM_ID, "--messages", "1"],
    );
    let result: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(result["messages"], json!([{"role":"user","text":"Continue planning"}]));
}

#[test]
fn registered_mcp_lists_only_the_selected_codex_profile_with_filtered_env() {
    let fx = fixture();
    seed(&fx);
    common::native_mcp_account(&fx.home());
    run(
        &fx,
        Some(Path::new(CUSTOM_ROOT)),
        &["install-mcp", "--codex", "--apply"],
    );
    assert_registered_mcp_lists_custom_profile(&fx);
}

fn assert_registered_mcp_lists_custom_profile(fx: &Fixture) {
    let config: toml::Value = fs::read_to_string(fx.home().join(CUSTOM_ROOT).join("config.toml"))
        .unwrap()
        .parse()
        .unwrap();
    let entry = &config["mcp_servers"]["everett"];
    let mut command = Command::new(entry["command"].as_str().unwrap());
    command
        .args(
            entry["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap()),
        )
        .env_clear()
        .env("HOME", fx.home())
        .env("PATH", common::HERMETIC_PATH)
        .current_dir(fx.home().join(PROJECT))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(env) = entry.get("env").and_then(toml::Value::as_table) {
        command.envs(
            env.iter()
                .map(|(key, value)| (key, value.as_str().unwrap())),
        );
    }
    let mut child = command.spawn().unwrap();
    child.stdin.take().unwrap().write_all(jsonl(&[
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}
        }}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"everett_ls","arguments":{"harness":"codex"}
        }}),
    ]).as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let response = fx
        .stdout(&output)
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|response| response["id"] == 1)
        .unwrap();
    let sessions = response["result"]["structuredContent"]["sessions"]
        .as_array()
        .unwrap_or_else(|| panic!("{response}"));
    let listed: Vec<_> = sessions.iter().map(|session| &session["id"]).collect();
    assert_eq!(listed, [&json!(CUSTOM_ID)], "{response}");
}

#[test]
fn registered_mcp_stays_with_its_profile_when_codex_home_alias_is_retargeted() {
    let fx = fixture();
    seed(&fx);
    common::native_mcp_account(&fx.home());
    let alias = fx.home().join("alias");
    symlink(fx.home().join(CUSTOM_ROOT), &alias).unwrap();
    run(&fx, Some(&alias), &["install-mcp", "--codex", "--apply"]);

    fs::remove_file(&alias).unwrap();
    symlink(fx.home().join(".codex"), &alias).unwrap();
    assert_registered_mcp_lists_custom_profile(&fx);
}

#[test]
fn codex_mcp_treats_a_registered_profile_alias_as_stale_before_retargeting() {
    let fx = fixture();
    let custom = fx.home().join(CUSTOM_ROOT);
    run(&fx, Some(&custom), &["install-mcp", "--codex", "--apply"]);
    let config = custom.join("config.toml");
    let alias = fx.home().join("alias");
    symlink(&custom, &alias).unwrap();
    let installed = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        installed.replace(
            &serde_json::to_string(&custom.canonicalize().unwrap()).unwrap(),
            &serde_json::to_string(&alias).unwrap(),
        ),
    )
    .unwrap();

    let stale = fixture_command(&fx.home())
        .env("CODEX_HOME", &alias)
        .args(["install-mcp", "--codex", "--apply"])
        .output()
        .unwrap();
    assert!(!stale.status.success(), "{stale:?}");
    let detail = String::from_utf8_lossy(&stale.stderr);
    assert!(
        detail.contains("setup mcp --codex --repair --apply"),
        "{detail}"
    );
    run(
        &fx,
        Some(&alias),
        &["install-mcp", "--codex", "--repair", "--apply"],
    );
    let repaired: toml::Value = fs::read_to_string(&config).unwrap().parse().unwrap();
    assert_eq!(
        repaired["mcp_servers"]["everett"]["env"]["CODEX_HOME"].as_str(),
        custom.canonicalize().unwrap().to_str()
    );
}

#[test]
fn codex_mcp_repair_preserves_server_with_a_quoted_dot_in_its_name() {
    let fx = fixture();
    let path = fx.write(
        "custom codex/config.toml",
        r#"[mcp_servers.everett]
command = "everett"
args = ["mcp"]

# This is a separate server.
[mcp_servers."everett.extra"]
command = "other"
"#,
    );
    run(
        &fx,
        Some(&fx.home().join(CUSTOM_ROOT)),
        &["install-mcp", "--codex", "--repair", "--apply"],
    );
    let text = fs::read_to_string(path).unwrap();
    assert!(text.contains("# This is a separate server."));
    let config: toml::Value = text.parse().unwrap();
    assert_eq!(
        config["mcp_servers"]
            .get("everett.extra")
            .and_then(|entry| entry["command"].as_str()),
        Some("other"),
        "{text}"
    );
}

#[test]
fn codex_mcp_repair_preserves_a_multiline_string_containing_a_header() {
    let fx = fixture();
    let path = fx.write(
        "custom codex/config.toml",
        r#"instructions = """
Keep these lines.
[mcp_servers.everett]
This line is part of the string.
"""

[mcp_servers.everett]
command = "everett"
args = ["mcp"]
"#,
    );
    let before: toml::Value = fs::read_to_string(&path).unwrap().parse().unwrap();
    run(
        &fx,
        Some(&fx.home().join(CUSTOM_ROOT)),
        &["install-mcp", "--codex", "--repair", "--apply"],
    );
    let text = fs::read_to_string(path).unwrap();
    let after: toml::Value = text.parse().unwrap_or_else(|e| panic!("{e}\n{text}"));
    assert_eq!(after["instructions"], before["instructions"]);
}

#[test]
fn codex_mcp_apply_updates_an_inline_server_map() {
    let fx = fixture();
    let custom = fx.home().join(CUSTOM_ROOT);
    let path = fx.write(
        "custom codex/config.toml",
        r#"mcp_servers = { other = { command = "other" } }"#,
    );
    run(&fx, Some(&custom), &["install-mcp", "--codex", "--apply"]);
    let installed = fs::read_to_string(&path).unwrap();
    let canonical = custom.canonicalize().unwrap();
    fs::write(
        &path,
        installed.replace(
            &serde_json::to_string(&canonical).unwrap(),
            r#""../old-profile""#,
        ),
    )
    .unwrap();
    run(
        &fx,
        Some(&custom),
        &["install-mcp", "--codex", "--repair", "--apply"],
    );
    let repaired: toml::Value = fs::read_to_string(path).unwrap().parse().unwrap();
    let before: toml::Value = installed.parse().unwrap();
    assert_eq!(repaired, before);
    assert_eq!(
        repaired["mcp_servers"]["other"]["command"].as_str(),
        Some("other")
    );
    assert_eq!(
        repaired["mcp_servers"]["everett"]["env"]["CODEX_HOME"].as_str(),
        canonical.to_str()
    );
}

#[test]
fn grok_mcp_installs_from_a_symlinked_config() {
    let fx = fixture();
    let grok = fx.home().join(".grok");
    fs::create_dir(&grok).unwrap();
    let target = fx.home().join("shared.toml");
    let original = "# shared defaults\nmodel = 'custom'\n";
    fs::write(&target, original).unwrap();
    let config = grok.join("config.toml");
    symlink(&target, &config).unwrap();

    run(&fx, None, &["install-mcp", "--grok", "--apply"]);

    let updated = fs::read_to_string(&config).unwrap();
    assert!(updated.starts_with(original));
    assert!(updated.contains("[mcp_servers.everett]"));
    assert_eq!(fs::read_to_string(&target).unwrap(), original);
}

#[test]
fn codex_mcp_repair_refuses_a_symlinked_config() {
    let fx = fixture();
    let custom = fx.home().join(CUSTOM_ROOT);
    fs::create_dir(&custom).unwrap();
    let before = "[mcp_servers.everett]\ncommand = \"everett\"\nargs = [\"mcp\"]\n";
    let target = fx.write("shared/config.toml", before);
    let config = custom.join("config.toml");
    symlink(&target, &config).unwrap();

    let repair = fixture_command(&fx.home())
        .env("CODEX_HOME", &custom)
        .args(["install-mcp", "--codex", "--repair", "--apply"])
        .output()
        .unwrap();
    assert!(!repair.status.success(), "{repair:?}");
    let detail = String::from_utf8_lossy(&repair.stderr);
    assert!(
        detail.contains("config.toml") && detail.contains("symlink"),
        "{detail}"
    );
    assert_eq!(fs::read_link(&config).unwrap(), target);
    assert_eq!(fs::read_to_string(target).unwrap(), before);
    assert_eq!(fs::read_dir(custom).unwrap().count(), 1);
}

#[test]
fn codex_mcp_repair_replaces_stale_home_and_preserves_other_settings() {
    let fx = fixture();
    let custom = fx.home().join(CUSTOM_ROOT);
    run(&fx, Some(&custom), &["install-mcp", "--codex", "--apply"]);
    let path = custom.join("config.toml");
    let original: toml::Value = fs::read_to_string(&path).unwrap().parse().unwrap();
    let command = original["mcp_servers"]["everett"]["command"]
        .as_str()
        .unwrap();
    for env in ["", "CODEX_HOME = \"../old-profile\"\n"] {
        let entry = format!(
            "[mcp_servers.other]\ncommand = \"other\"\n\n[mcp_servers.everett]\ncommand = {}\nargs = [\"mcp\"]\nstartup_timeout_sec = 12\n\n[mcp_servers.everett.env]\nEXTRA = \"keep\"\n{env}",
            serde_json::to_string(command).unwrap()
        );
        fs::write(&path, entry).unwrap();
        let stale = fixture_command(&fx.home())
            .env("CODEX_HOME", &custom)
            .args(["install-mcp", "--codex", "--apply"])
            .output()
            .unwrap();
        assert!(!stale.status.success(), "{stale:?}");
        let detail = String::from_utf8_lossy(&stale.stderr);
        assert!(
            detail.contains("does not forward the selected CODEX_HOME"),
            "{detail}"
        );
        assert!(
            detail.contains("setup mcp --codex --repair --apply"),
            "{detail}"
        );
        run(
            &fx,
            Some(&custom),
            &["install-mcp", "--codex", "--repair", "--apply"],
        );
        let text = fs::read_to_string(&path).unwrap();
        let parsed: toml::Value = text.parse().unwrap();
        let servers = &parsed["mcp_servers"];
        let repaired = &servers["everett"];
        assert_eq!(
            repaired["env"]
                .get("CODEX_HOME")
                .and_then(toml::Value::as_str),
            custom.canonicalize().unwrap().to_str(),
            "{text}"
        );
        assert_eq!(repaired["env"]["EXTRA"].as_str(), Some("keep"));
        assert_eq!(repaired["startup_timeout_sec"].as_integer(), Some(12));
        assert_eq!(servers["other"]["command"].as_str(), Some("other"));
        let again = run(
            &fx,
            Some(&custom),
            &["install-mcp", "--codex", "--repair", "--apply"],
        );
        assert!(again.contains("already registered"), "{again}");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
}

fn codex_resume_fixture() -> Fixture {
    let fx = fixture();
    seed(&fx);
    let transcript = fx
        .home()
        .join(CUSTOM_ROOT)
        .join(format!("sessions/2026/12/04/rollout-{CUSTOM_ID}.jsonl"));
    fs::File::options()
        .write(true)
        .open(transcript)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(300))
        .unwrap();
    let codex = fx.write(
        "codex",
        "#!/bin/sh\nout=\nwhile [ \"$#\" -gt 0 ]; do\n  case \"$1\" in\n    -o|--output-last-message) out=\"$2\"; shift 2 ;;\n    *) shift ;;\n  esac\ndone\nif [ -n \"$out\" ]; then printf '%s\\n' \"$PWD\" \"$CODEX_HOME\" > \"$out\"; fi\nprintf '%s\\n' \"$PWD\" \"$CODEX_HOME\"\n",
    );
    fs::set_permissions(codex, fs::Permissions::from_mode(0o700)).unwrap();
    fx
}

fn assert_resume_profile(fx: &Fixture, output: &str) {
    let (cwd, profile) = output.trim().split_once('\n').unwrap();
    assert_eq!(
        Path::new(cwd).canonicalize().unwrap(),
        fx.home().join(PROJECT).canonicalize().unwrap()
    );
    assert!(Path::new(profile).is_absolute(), "{output}");
    assert_eq!(
        Path::new(profile).canonicalize().unwrap(),
        fx.home().join(CUSTOM_ROOT).canonicalize().unwrap()
    );
}

#[test]
fn manual_codex_resume_keeps_relative_home_after_chdir() {
    let fx = codex_resume_fixture();
    let output = run(
        &fx,
        Some(Path::new(CUSTOM_ROOT)),
        &["route", CUSTOM_TITLE, "--router", "local", "--json"],
    );
    let route: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(route["session"]["id"], CUSTOM_ID, "{route}");
    assert_resume_profile(&fx, &run_manual_resume(&fx, &route, Path::new(CUSTOM_ROOT)));
}

#[test]
fn manual_codex_resume_keeps_discovered_home_after_alias_retarget() {
    let fx = codex_resume_fixture();
    let alias = fx.home().join("profile-alias");
    symlink(fx.home().join(CUSTOM_ROOT), &alias).unwrap();
    let output = run(
        &fx,
        Some(&alias),
        &["route", CUSTOM_TITLE, "--router", "local", "--json"],
    );
    let route: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(route["session"]["id"], CUSTOM_ID, "{route}");

    fs::remove_file(&alias).unwrap();
    symlink(fx.home().join(".codex"), &alias).unwrap();

    assert_resume_profile(&fx, &run_manual_resume(&fx, &route, &alias));
}

fn run_manual_resume(fx: &Fixture, route: &Value, codex_home: &Path) -> String {
    let resume = Command::new("/bin/sh")
        .args(["-c", route["command"].as_str().unwrap()])
        .env_clear()
        .env("PATH", fx.home())
        .env("CODEX_HOME", codex_home)
        .current_dir(fx.home())
        .output()
        .unwrap();
    assert!(resume.status.success(), "{resume:?}");
    fx.stdout(&resume)
}

#[test]
fn headless_codex_resume_keeps_relative_home_after_chdir() {
    let fx = codex_resume_fixture();
    let output = run(
        &fx,
        Some(Path::new(CUSTOM_ROOT)),
        &[
            "send", "--to", CUSTOM_ID, "ship it", "--mode", "resume", "--json",
        ],
    );
    let send: Value = serde_json::from_str(&output).unwrap();
    for mode in ["resume", "ping", "auto"] {
        let preview = run(
            &fx,
            Some(Path::new(CUSTOM_ROOT)),
            &["send", "--to", CUSTOM_ID, "ship it", "--mode", mode, "--dry-run", "--json"],
        );
        let preview: Value = serde_json::from_str(&preview).unwrap();
        assert_eq!(preview["command"], send["command"], "{mode}");
    }
    assert_eq!(
        send["command"],
        json!(["codex", "exec", "--skip-git-repo-check", "resume", CUSTOM_ID, "ship it"])
    );
    assert_resume_profile(&fx, send["reply"].as_str().unwrap());
}

fn retarget_resume_profile(fx: &Fixture) -> PathBuf {
    let alias = fx.home().join("profile-alias");
    symlink(fx.home().join(CUSTOM_ROOT), &alias).unwrap();
    // The registry probes ps after reading the transcripts.
    let ps = fx.write("ps", "#!/bin/sh\nln -sfn \"$HOME/.codex\" \"$HOME/profile-alias\"\n");
    fs::set_permissions(ps, fs::Permissions::from_mode(0o700)).unwrap();
    let codex = fx.write(
        "codex",
        "#!/bin/sh\nout=\nwhile [ \"$#\" -gt 0 ]; do\n  case \"$1\" in\n    -o|--output-last-message) out=\"$2\"; shift 2 ;;\n    *) shift ;;\n  esac\ndone\nif [ -n \"$out\" ]; then { printf '%s\\n' \"$PWD\"; cd \"$CODEX_HOME\" && pwd -P; } > \"$out\"; fi\nprintf '%s\\n' \"$PWD\"\ncd \"$CODEX_HOME\" && pwd -P\n",
    );
    fs::set_permissions(codex, fs::Permissions::from_mode(0o700)).unwrap();

    alias
}

#[test]
fn headless_codex_resume_keeps_discovered_home_after_alias_retarget() {
    let fx = codex_resume_fixture();
    let alias = retarget_resume_profile(&fx);
    let output = run(
        &fx,
        Some(&alias),
        &[
            "send", "--to", CUSTOM_ID, "ship it", "--mode", "resume", "--json",
        ],
    );
    let send: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(
        send["command"],
        json!(["codex", "exec", "--skip-git-repo-check", "resume", CUSTOM_ID, "ship it"])
    );
    assert_eq!(
        alias.canonicalize().unwrap(),
        fx.home().join(".codex").canonicalize().unwrap()
    );
    assert_resume_profile(&fx, send["reply"].as_str().unwrap());
}

#[test]
fn routed_cli_resume_keeps_the_selected_codex_profile() {
    let fx = codex_resume_fixture();
    let alias = retarget_resume_profile(&fx);
    let output = run(
        &fx,
        Some(&alias),
        &["send", CUSTOM_TITLE, "--router", "local", "--mode", "resume", "--json"],
    );
    let send: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(send["session"]["id"], CUSTOM_ID);
    assert_eq!(send["delivered"], true, "{send}");
    assert!(send["session"].get("codex_home").is_none());
    assert_resume_profile(&fx, send["reply"].as_str().unwrap());
}

#[test]
fn routed_mcp_resume_keeps_the_selected_codex_profile() {
    let fx = codex_resume_fixture();
    let alias = retarget_resume_profile(&fx);
    let path = format!("{}:{}", fx.home().display(), common::HERMETIC_PATH);
    let results = common::mcp_calls(
        &fx,
        &[],
        &[
            ("PATH", &path),
            ("CODEX_HOME", alias.to_str().unwrap()),
            ("EVERETT_SESSION_ID", "caller"),
            ("EVERETT_ROUTER", "local"),
        ],
        &[("everett_send", json!({"text": CUSTOM_TITLE, "mode": "resume"}))],
    );
    let send = common::tool_json(&results[0]);
    assert_eq!(send["session"]["id"], CUSTOM_ID, "{send}");
    assert_eq!(send["delivered"], true, "{send}");
    assert_resume_profile(&fx, send["reply"].as_str().unwrap());
}

#[test]
fn headless_codex_resume_passes_a_non_utf8_home_without_changing_its_bytes() {
    let fx = codex_resume_fixture();
    let profile = fx.home().join(OsStr::from_bytes(b"profile-\xff"));
    if !create_raw_byte_profile(&profile, |path| fs::rename(fx.home().join(CUSTOM_ROOT), path)) {
        return;
    }
    let codex = fx.write(
        "codex",
        "#!/bin/sh\nprintf '%s' \"$CODEX_HOME\" > \"$HOME/child-codex-home\"\n",
    );
    fs::set_permissions(codex, fs::Permissions::from_mode(0o700)).unwrap();

    let output = run(
        &fx,
        Some(&profile),
        &[
            "send", "--to", CUSTOM_ID, "ship it", "--mode", "resume", "--json",
        ],
    );
    let send: Value = serde_json::from_str(&output).unwrap();
    assert_eq!((&send["process_exited"], &send["delivered"]), (&Value::Bool(true), &Value::Bool(false)), "the stub prints no reply");
    assert_eq!(
        fs::read(fx.home().join("child-codex-home")).unwrap(),
        profile.canonicalize().unwrap().as_os_str().as_bytes()
    );
}
