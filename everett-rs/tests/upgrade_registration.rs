//! Registered executable paths must survive a package-manager upgrade.
//! Layout mimics Homebrew: `bin/everett` is a symlink into a versioned cellar.
#![cfg(unix)]

mod common;

use common::{copy_executable, fixture, output_retrying_etxtbsy, Fixture, HERMETIC_PATH};
use serde_json::{json, Value};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::io::Write;
use std::process::{Command, Output, Stdio};

fn cellar(f: &Fixture, version: &str) -> PathBuf {
    let path = f.home().join(format!("Cellar/everett/{version}/bin/everett"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    copy_executable(&path);
    path
}

/// A fixture with a Claude session store, so doctor inspects Claude's hooks.
fn claude_user() -> Fixture {
    let f = fixture();
    f.write(".claude/projects/app/s.jsonl", &common::jsonl(&[json!({"sessionId": "s", "type": "ai-title", "aiTitle": "s"})]));
    f
}

fn link(f: &Fixture, dir: &str, target: &Path) -> PathBuf {
    let launcher = f.home().join(dir).join("everett");
    std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(&launcher);
    symlink(target, &launcher).unwrap();
    launcher
}

fn run(f: &Fixture, program: &Path, path_dirs: &[PathBuf], args: &[&str]) -> Output {
    let mut path: Vec<String> = path_dirs.iter().map(|dir| dir.display().to_string()).collect();
    path.push(HERMETIC_PATH.to_string());
    let mut command = Command::new(program);
    command
        .env_clear()
        .current_dir(f.home())
        .env("HOME", f.home())
        .env("EVERETT_HOME", f.home())
        .env("EVERETT_NOTIFY", "none")
        .env("PATH", path.join(":"))
        .args(args);
    output_retrying_etxtbsy(&mut command)
}

fn install(f: &Fixture, program: &Path, path_dirs: &[PathBuf]) -> String {
    let mut report = String::new();
    for args in [
        &["install-hooks", "--claude", "--omp", "--pi", "--apply"][..],
        &["install-mcp", "--claude", "--codex", "--apply"][..],
    ] {
        let out = run(f, program, path_dirs, args);
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        report.push_str(&String::from_utf8_lossy(&out.stdout));
    }
    report
}

/// Every place Everett records its own executable path.
fn recorded(f: &Fixture) -> Vec<(&'static str, String)> {
    let read = |rel: &str| std::fs::read_to_string(f.home().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
    let settings: Value = serde_json::from_str(&read(".claude/settings.json")).unwrap();
    let hook = settings["hooks"]["Stop"][0]["hooks"][0]["command"].as_str().unwrap();
    let mcp: Value = serde_json::from_str(&read(".claude.json")).unwrap();
    let codex: toml::Table = read(".codex/config.toml").parse().unwrap();
    vec![
        ("claude hook", hook.strip_suffix(" hook claude_stop").unwrap().to_string()),
        ("claude mcp", mcp["mcpServers"]["everett"]["command"].as_str().unwrap().to_string()),
        ("codex mcp", codex["mcp_servers"]["everett"]["command"].as_str().unwrap().to_string()),
        ("omp extension", read(".omp/agent/extensions/everett.ts")),
        ("pi extension", read(".pi/agent/extensions/everett.ts")),
    ]
}

fn assert_recorded(f: &Fixture, expected: &Path) {
    let expected = expected.display().to_string();
    for (what, value) in recorded(f) {
        if what.ends_with("extension") {
            assert!(value.contains(&expected), "{what} lacks {expected}");
        } else {
            assert_eq!(value, expected, "{what}");
        }
    }
}

#[test]
fn launcher_registration_survives_an_upgrade_and_cleanup() {
    let f = claude_user();
    let old = cellar(&f, "1.0.0");
    let launcher = link(&f, "brew/bin", &old);
    let path = [f.home().join("brew/bin")];

    let report = install(&f, &launcher, &path);
    assert_recorded(&f, &launcher);
    assert!(!report.contains("exact path was recorded"), "{report}");

    let new = cellar(&f, "2.0.0");
    link(&f, "brew/bin", &new);
    std::fs::remove_dir_all(f.home().join("Cellar/everett/1.0.0")).unwrap();

    let doctor = run(&f, &launcher, &path, &["doctor"]);
    let text = String::from_utf8_lossy(&doctor.stdout);
    assert!(text.contains("claude  installed"), "{text}");
    assert!(!text.contains("stale"), "{text}");
    assert!(!text.contains("registered executable is missing"), "{text}");
    let again = install(&f, &launcher, &path);
    assert!(again.contains("claude: already installed"), "{again}");
}

#[test]
fn a_versioned_hook_path_moves_to_a_same_target_launcher() {
    let f = claude_user();
    let old = cellar(&f, "1.0.0");
    install(&f, &old, &[]);
    assert_recorded(&f, &old);

    // Adding a package-manager launcher must move existing hook/extension
    // registrations to that stable spelling even while it still targets the
    // same versioned file. Waiting until the target changes leaves users with
    // no warning before the old cellar is cleaned.
    let launcher = link(&f, "brew/bin", &old);
    let path = [f.home().join("brew/bin")];
    let doctor = run(&f, &launcher, &path, &["doctor"]);
    let text = String::from_utf8_lossy(&doctor.stdout);
    assert!(text.contains("claude  stale"), "{text}");

    let out = run(&f, &launcher, &path, &["install-hooks", "--claude", "--omp", "--pi", "--apply"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(!report.contains("claude: already installed"), "{report}");
    let rows = recorded(&f);
    assert_eq!(rows[0].1, launcher.display().to_string(), "claude hook");
    assert!(rows[3].1.contains(&launcher.display().to_string()), "omp extension");
    assert!(rows[4].1.contains(&launcher.display().to_string()), "pi extension");
}


#[test]
fn wrapper_and_user_hooks_that_mention_everett_are_not_removed() {
    let f = fixture();
    let launcher = link(&f, "brew/bin", &cellar(&f, "1.0.0"));
    let user = f.write("tools/everett-extras/log_then_claude_stop.sh", "#!/bin/sh\nexit 0\n");
    std::fs::set_permissions(&user, std::fs::Permissions::from_mode(0o755)).unwrap();
    let session = format!("timeout 2 {} hook claude_session_start", launcher.display());
    let prompt = format!("/usr/bin/env EVERETT_NOTIFY=none {} hook claude_inbox", launcher.display());
    f.write(
        ".claude/settings.json",
        &json!({"hooks":{
            "Stop":[{"hooks":[{"type":"command","command":user.display().to_string()}]}],
            "SessionStart":[{"hooks":[{"type":"command","command":session}]}],
            "UserPromptSubmit":[{"hooks":[{"type":"command","command":prompt}]}]
        }}).to_string(),
    );

    let out = run(&f, &launcher, &[f.home().join("brew/bin")], &["install-hooks", "--claude", "--apply"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let settings: Value = serde_json::from_str(&std::fs::read_to_string(f.home().join(".claude/settings.json")).unwrap()).unwrap();
    let text = settings.to_string();
    assert!(text.contains(&user.display().to_string()), "{text}");
    assert!(text.contains("timeout 2"), "{text}");
    assert!(text.contains("EVERETT_NOTIFY=none"), "{text}");
}


#[test]
fn spelling_migration_removes_only_everetts_own_old_hook() {
    let f = fixture();
    let old = cellar(&f, "1.0.0");
    let launcher = link(&f, "brew/bin", &old);
    let tilde = "~/tools/everett-extras/log_claude_stop.sh";
    let assignment = format!("EVERETT_NOTIFY=none {} hook claude_stop", launcher.display());
    f.write(
        ".claude/settings.json",
        &json!({"hooks":{"Stop":[
            {"hooks":[{"type":"command","command":format!("{} hook claude_stop", old.display())}]},
            {"hooks":[{"type":"command","command":tilde}]},
            {"hooks":[{"type":"command","command":assignment}]}
        ]}}).to_string(),
    );

    let out = run(&f, &launcher, &[f.home().join("brew/bin")], &["install-hooks", "--claude", "--apply"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let text = std::fs::read_to_string(f.home().join(".claude/settings.json")).unwrap();
    assert!(text.contains(tilde), "{text}");
    assert!(text.contains("EVERETT_NOTIFY=none"), "{text}");
    assert!(!text.contains(&format!("{} hook claude_stop", old.display())), "{text}");
    assert!(text.contains(&format!("{} hook claude_stop", launcher.display())), "{text}");
}


#[test]
fn a_user_hook_does_not_hide_an_old_everett_hook_from_migration() {
    let f = fixture();
    let old = cellar(&f, "1.0.0");
    let launcher = link(&f, "brew/bin", &old);
    let user = f.write("tools/everett-extras/log_claude_stop.sh", "#!/bin/sh\nexit 0\n");
    std::fs::set_permissions(&user, std::fs::Permissions::from_mode(0o755)).unwrap();
    f.write(
        ".claude/settings.json",
        &json!({"hooks":{"Stop":[
            {"hooks":[{"type":"command","command":format!("{} hook claude_stop", old.display())}]},
            {"hooks":[{"type":"command","command":user.display().to_string()}]}
        ]}}).to_string(),
    );

    let out = run(&f, &launcher, &[f.home().join("brew/bin")], &["install-hooks", "--claude", "--apply"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let text = std::fs::read_to_string(f.home().join(".claude/settings.json")).unwrap();
    assert!(text.contains(&user.display().to_string()), "{text}");
    assert!(!text.contains(&format!("{} hook claude_stop", old.display())), "{text}");
    assert!(text.contains(&format!("{} hook claude_stop", launcher.display())), "{text}");
}


#[test]
fn prompt_hooks_without_commands_do_not_crash_install_or_doctor() {
    let f = claude_user();
    let launcher = link(&f, "brew/bin", &cellar(&f, "1.0.0"));
    f.write(
        ".claude/settings.json",
        &json!({"hooks":{"Stop":[{"hooks":[{"type":"prompt","prompt":"x"}]}]}}).to_string(),
    );
    let path = [f.home().join("brew/bin")];

    let install = run(&f, &launcher, &path, &["install-hooks", "--claude", "--apply"]);
    assert!(install.status.success(), "{}", String::from_utf8_lossy(&install.stderr));
    let doctor = run(&f, &launcher, &path, &["doctor"]);
    assert!(doctor.status.success(), "{}", String::from_utf8_lossy(&doctor.stdout));
    let settings: Value = serde_json::from_str(&std::fs::read_to_string(f.home().join(".claude/settings.json")).unwrap()).unwrap();
    assert_eq!(settings["hooks"]["Stop"][0]["hooks"][0]["prompt"], "x");
}


#[test]
fn a_user_hook_does_not_hide_a_legacy_python_hook_from_migration() {
    let f = fixture();
    let launcher = link(&f, "brew/bin", &cellar(&f, "1.0.0"));
    let user = f.write("tools/everett-extras/log_claude_stop.sh", "#!/bin/sh\nexit 0\n");
    std::fs::set_permissions(&user, std::fs::Permissions::from_mode(0o755)).unwrap();
    f.write(
        ".claude/settings.json",
        &json!({"hooks":{"Stop":[
            {"hooks":[{"type":"command","command":"python3 /old/everett/hooks/claude_stop.py"}]},
            {"hooks":[{"type":"command","command":user.display().to_string()}]}
        ]}}).to_string(),
    );

    let out = run(&f, &launcher, &[f.home().join("brew/bin")], &["install-hooks", "--claude", "--apply"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let text = std::fs::read_to_string(f.home().join(".claude/settings.json")).unwrap();
    assert!(text.contains(&user.display().to_string()), "{text}");
    assert!(!text.contains("claude_stop.py"), "{text}");
    assert!(text.contains(&format!("{} hook claude_stop", launcher.display())), "{text}");
}

#[test]
fn launcher_is_found_when_the_versioned_directory_comes_first_on_path() {
    let f = fixture();
    let old = cellar(&f, "1.0.0");
    let launcher = link(&f, "brew/bin", &old);
    install(&f, &old, &[old.parent().unwrap().to_path_buf(), f.home().join("brew/bin")]);
    assert_recorded(&f, &launcher);
}

#[test]
fn a_different_everett_on_path_is_never_recorded() {
    let f = fixture();
    let running = cellar(&f, "2.0.0");
    // Earlier on PATH: a launcher for another version, and an unrelated script.
    let other = cellar(&f, "1.0.0");
    link(&f, "other/bin", &other);
    let script = f.write("scripts/everett", "#!/bin/sh\nexit 0\n");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = [f.home().join("other/bin"), f.home().join("scripts")];

    let report = install(&f, &running, &path);
    assert_recorded(&f, &running);
    assert!(report.contains("exact path was recorded"), "{report}");
}

#[test]
fn relative_path_entries_are_never_recorded() {
    let f = fixture();
    let running = cellar(&f, "1.0.0");
    link(&f, "relative", &running);
    install(&f, &running, &[PathBuf::from("relative")]);
    assert_recorded(&f, &running);
}

#[test]
fn a_working_versioned_hook_path_moves_to_the_launcher() {
    let f = claude_user();
    let old = cellar(&f, "1.0.0");
    // Registered before any launcher existed. The old binary still exists, so a
    // health check that only tests executability must not leave it behind.
    install(&f, &old, &[]);
    assert_recorded(&f, &old);

    let launcher = link(&f, "brew/bin", &cellar(&f, "2.0.0"));
    let path = [f.home().join("brew/bin")];
    let doctor = run(&f, &launcher, &path, &["doctor"]);
    let text = String::from_utf8_lossy(&doctor.stdout);
    assert!(text.contains("claude  stale"), "{text}");

    let out = run(&f, &launcher, &path, &["install-hooks", "--claude", "--omp", "--pi", "--apply"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(!report.contains("claude: already installed"), "{report}");
    let out = run(&f, &launcher, &path, &["install-mcp", "--claude", "--codex", "--repair", "--apply"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_recorded(&f, &launcher);
}


#[test]
fn peer_install_records_the_launcher() {
    let f = fixture();
    let versioned = cellar(&f, "1.0.0");
    let launcher = link(&f, "brew/bin", &versioned);
    let key = f.home().join("client_key");
    assert!(Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .status()
        .unwrap()
        .success());
    let public_key = std::fs::read_to_string(key.with_extension("pub")).unwrap();
    let input = json!({"client_id":"client", "public_key":public_key.trim()}).to_string() + "
";

    let mut path = vec![f.home().join("brew/bin").display().to_string()];
    path.push(HERMETIC_PATH.to_string());
    let mut command = Command::new(&launcher);
    command
        .env_clear()
        .current_dir(f.home())
        .env("HOME", f.home())
        .env("EVERETT_HOME", f.home())
        .env("EVERETT_NOTIFY", "none")
        .env("PATH", path.join(":"))
        .args(["peer", "install"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let keys = std::fs::read_to_string(f.home().join(".ssh/authorized_keys")).unwrap();
    let expected_command = format!("command={}{} peer serve --client client{}", '"', launcher.display(), '"');
    assert!(keys.contains(&expected_command), "{keys}");
    assert!(!keys.contains(&versioned.display().to_string()), "{keys}");
}

#[test]
fn doctor_reports_a_removed_version_and_repair_records_the_launcher() {
    let f = claude_user();
    let old = cellar(&f, "1.0.0");
    // Registered before any launcher existed, as the resolved versioned path.
    install(&f, &old, &[]);
    assert_recorded(&f, &old);
    let launcher = link(&f, "brew/bin", &cellar(&f, "2.0.0"));
    std::fs::remove_dir_all(f.home().join("Cellar/everett/1.0.0")).unwrap();
    let path = [f.home().join("brew/bin")];

    let doctor = run(&f, &launcher, &path, &["doctor"]);
    let text = String::from_utf8_lossy(&doctor.stdout);
    assert!(text.contains("claude  stale"), "{text}");
    assert!(text.contains("registered executable is missing"), "{text}");

    for args in [
        &["install-hooks", "--claude", "--omp", "--pi", "--apply"][..],
        &["install-mcp", "--claude", "--codex", "--repair", "--apply"][..],
    ] {
        assert!(run(&f, &launcher, &path, args).status.success());
    }
    assert_recorded(&f, &launcher);
}

#[cfg(target_os = "linux")]
#[test]
fn scheduled_merge_runs_the_launcher() {
    let f = fixture();
    let launcher = link(&f, "brew/bin", &cellar(&f, "1.0.0"));
    let systemctl = f.write("stub/systemctl", "#!/bin/sh\nexit 0\n");
    std::fs::set_permissions(&systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = [f.home().join("stub"), f.home().join("brew/bin")];
    let out = run(&f, &launcher, &path, &["trunk", "schedule", "--apply"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let unit = std::fs::read_to_string(f.home().join(".config/systemd/user/dev.everett.core-merge.service")).unwrap();
    assert!(unit.contains(&format!("ExecStart=:\"{}\" trunk merge", launcher.display())), "{unit}");
}

#[test]
fn printed_snippets_use_the_launcher() {
    let f = fixture();
    let launcher = link(&f, "brew/bin", &cellar(&f, "1.0.0"));
    let out = run(&f, &launcher, &[f.home().join("brew/bin")], &["install-mcp", "--claude"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains(&format!("\"command\": {}", json!(launcher))), "{text}");
}
