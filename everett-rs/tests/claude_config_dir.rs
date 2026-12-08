//! Relocated Claude Code configuration. Everett follows exactly one Claude
//! directory: `CLAUDE_CONFIG_DIR`, else `claude_config_dir` saved by an
//! install, else `~/.claude`. Profiles are never merged.
#![cfg(unix)]

mod common;

use common::{fixture, fixture_command, jsonl, mcp_calls, tool_json, Fixture};
use serde_json::{json, Value};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

const HOOK_EVENTS: [&str; 4] = ["SessionStart", "Stop", "UserPromptSubmit", "PostToolUse"];

fn relocated(f: &Fixture) -> PathBuf {
    f.home().join("claude-work")
}

/// A quiet (not busy) Claude transcript under `root`, relative to the fixture home.
fn session(f: &Fixture, root: &str, id: &str) {
    let path = f.write(
        &format!("{root}/projects/app/{id}.jsonl"),
        &jsonl(&[json!({
            "type": "user", "sessionId": id, "cwd": f.home(),
            "timestamp": chrono::Utc::now().to_rfc3339(),
            "message": {"role": "user", "content": format!("work on {id}")}
        })]),
    );
    let quiet = std::time::SystemTime::now() - std::time::Duration::from_secs(300);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(quiet).unwrap();
}

fn both_profiles() -> Fixture {
    let f = fixture();
    session(&f, ".claude", "default-session");
    session(&f, "claude-work", "relocated-session");
    f
}

fn run(f: &Fixture, config_dir: Option<&Path>, args: &[&str]) -> Output {
    let mut command = fixture_command(&f.home());
    if let Some(dir) = config_dir {
        command.env("CLAUDE_CONFIG_DIR", dir);
    }
    command.args(args).output().unwrap()
}

fn ok(f: &Fixture, config_dir: Option<&Path>, args: &[&str]) -> String {
    let out = run(f, config_dir, args);
    assert!(
        out.status.success(),
        "{args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn ids(f: &Fixture, config_dir: Option<&Path>) -> Vec<String> {
    let rows: Vec<Value> = serde_json::from_str(&ok(f, config_dir, &["ls", "--json"])).unwrap();
    rows.iter().map(|row| row["id"].as_str().unwrap().to_string()).collect()
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
}

fn saved_config(f: &Fixture) -> String {
    std::fs::read_to_string(f.home().join(".everett/config.toml")).unwrap_or_default()
}

fn assert_default_profile_untouched(f: &Fixture) {
    assert!(!f.home().join(".claude.json").exists(), "wrote the default MCP config");
    assert!(!f.home().join(".claude/settings.json").exists(), "wrote the default hook config");
}

#[test]
fn discovery_follows_the_variable_and_the_default_is_unchanged() {
    let f = both_profiles();
    assert_eq!(ids(&f, None), ["default-session"]);
    assert_eq!(ids(&f, Some(&relocated(&f))), ["relocated-session"]);
    assert_eq!(ids(&f, Some(Path::new(""))), ["default-session"], "an empty variable is unset");
    assert_eq!(ids(&f, Some(Path::new("claude-work"))), ["relocated-session"], "relative to the cwd");
}

#[test]
fn install_writes_only_the_relocated_profile_and_saves_the_choice() {
    let f = both_profiles();
    let dir = relocated(&f);
    let hooks = ok(&f, Some(&dir), &["install-hooks", "--claude", "--apply"]);
    let mcp = ok(&f, Some(&dir), &["install-mcp", "--claude", "--apply"]);
    assert_default_profile_untouched(&f);

    let settings = read_json(&dir.join("settings.json"));
    for event in HOOK_EVENTS {
        assert!(settings["hooks"][event].is_array(), "{event}: {settings}");
    }
    let entry = read_json(&dir.join(".claude.json"))["mcpServers"]["everett"].clone();
    assert_eq!(entry["args"], json!(["mcp"]), "{entry}");
    assert_eq!(entry["env"]["CLAUDE_CONFIG_DIR"], json!(dir), "{entry}");

    let config = saved_config(&f);
    assert!(config.contains(&format!("claude_config_dir = \"{}\"", dir.display())), "{config}");
    let mode = std::fs::metadata(f.home().join(".everett/config.toml")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(hooks.contains("saved claude_config_dir"), "{hooks}");
    assert!(!mcp.contains("saved claude_config_dir"), "an unchanged choice is not re-announced: {mcp}");
}

#[test]
fn onboarding_writes_only_the_relocated_profile() {
    let f = both_profiles();
    let dir = relocated(&f);
    ok(&f, Some(&dir), &["onboard", "--yes", "--no-backfill"]);
    assert_default_profile_untouched(&f);
    assert!(dir.join("settings.json").is_file());
    assert!(read_json(&dir.join(".claude.json"))["mcpServers"]["everett"].is_object());
}

#[test]
fn default_install_saves_nothing_and_forwards_nothing() {
    let f = both_profiles();
    ok(&f, None, &["install-hooks", "--claude", "--apply"]);
    ok(&f, None, &["install-mcp", "--claude", "--apply"]);
    assert!(f.home().join(".claude/settings.json").is_file());
    let entry = read_json(&f.home().join(".claude.json"))["mcpServers"]["everett"].clone();
    assert!(entry.get("env").is_none(), "{entry}");
    assert!(!saved_config(&f).contains("claude_config_dir"));
    assert!(!relocated(&f).join("settings.json").exists());
}

#[test]
fn a_non_utf8_profile_is_refused_before_install_writes() {
    for args in [
        &["install-hooks", "--claude", "--apply"][..],
        &["install-mcp", "--claude", "--apply"][..],
    ] {
        let f = fixture();
        let mut bytes = f.home().as_os_str().as_encoded_bytes().to_vec();
        bytes.extend_from_slice(b"/claude-\xff");
        let dir = PathBuf::from(std::ffi::OsString::from_vec(bytes));
        let out = run(&f, Some(&dir), args);
        assert!(!out.status.success(), "{args:?} unexpectedly succeeded");
        assert!(String::from_utf8_lossy(&out.stderr).contains("not valid UTF-8"), "{out:?}");
        assert!(!dir.exists(), "{args:?} wrote before refusing the profile");
        assert_default_profile_untouched(&f);
    }
}

#[test]
fn an_unsaveable_everett_config_is_refused_before_install_writes() {
    for args in [
        &["install-hooks", "--claude", "--apply"][..],
        &["install-mcp", "--claude", "--apply"][..],
    ] {
        let f = fixture();
        let config = f.home().join(".everett/config.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, b"claude_config_dir = \xff\n").unwrap();
        let dir = relocated(&f);
        let out = run(&f, Some(&dir), args);
        assert!(!out.status.success(), "{args:?} unexpectedly succeeded");
        assert!(String::from_utf8_lossy(&out.stderr).contains("cannot save claude_config_dir"), "{out:?}");
        assert!(!dir.exists(), "{args:?} wrote before refusing the config");
        assert_default_profile_untouched(&f);
    }
}

#[test]
fn an_unwritable_everett_config_is_refused_before_install_writes() {
    struct Restore<'a>(&'a Path);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    for args in [
        &["install-hooks", "--claude", "--apply"][..],
        &["install-mcp", "--claude", "--apply"][..],
    ] {
        let f = fixture();
        let everett_dir = f.home().join(".everett");
        std::fs::create_dir_all(&everett_dir).unwrap();
        std::fs::write(everett_dir.join("config.toml"), "vault = \"local\"\n").unwrap();
        std::fs::set_permissions(&everett_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let _restore = Restore(&everett_dir);
        let dir = relocated(&f);
        let out = run(&f, Some(&dir), args);
        assert!(!out.status.success(), "{args:?} unexpectedly succeeded");
        assert!(String::from_utf8_lossy(&out.stderr).contains("cannot save claude_config_dir"), "{out:?}");
        assert!(!dir.exists(), "{args:?} wrote before refusing the config");
        assert_default_profile_untouched(&f);
    }
}

#[test]
fn saving_a_profile_preserves_a_symlinked_everett_config() {
    let f = fixture();
    let everett_dir = f.home().join(".everett");
    let dotfiles = f.home().join("dotfiles");
    std::fs::create_dir_all(&everett_dir).unwrap();
    std::fs::create_dir_all(&dotfiles).unwrap();
    let target = dotfiles.join("config.toml");
    std::fs::write(&target, "router = \"local\"\n").unwrap();
    let link = everett_dir.join("config.toml");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let dir = relocated(&f);
    ok(&f, Some(&dir), &["install-hooks", "--claude", "--apply"]);
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    let saved = std::fs::read_to_string(&target).unwrap();
    assert!(saved.contains("router = \"local\""), "{saved}");
    assert!(saved.contains(&format!("claude_config_dir = \"{}\"", dir.display())), "{saved}");
}

#[test]
fn switching_saved_profiles_reports_the_old_and_new_directories() {
    let f = both_profiles();
    let first = f.home().join("claude-one");
    let second = f.home().join("claude-two");
    let initial = ok(&f, Some(&first), &["install-hooks", "--claude", "--apply"]);
    assert!(initial.contains(&format!("saved claude_config_dir ({})", first.display())), "{initial}");
    let switched = ok(&f, Some(&second), &["install-hooks", "--claude", "--apply"]);
    assert!(
        switched.contains(&format!("saved claude_config_dir ({} -> {})", first.display(), second.display())),
        "{switched}"
    );
    assert!(saved_config(&f).contains(&format!("claude_config_dir = \"{}\"", second.display())));
}

#[test]
fn processes_without_the_variable_use_the_saved_profile() {
    let f = both_profiles();
    let dir = relocated(&f);
    ok(&f, Some(&dir), &["install-mcp", "--claude", "--apply"]);

    assert_eq!(ids(&f, None), ["relocated-session"]);
    // An MCP server started by another harness has no CLAUDE_CONFIG_DIR.
    let results = mcp_calls(&f, &[], &[], &[("everett_ls", json!({}))]);
    let listed = tool_json(&results[0]).to_string();
    assert!(listed.contains("relocated-session"), "{listed}");
    assert!(!listed.contains("default-session"), "{listed}");

    // Installs from such a process keep writing the saved profile.
    ok(&f, None, &["install-hooks", "--claude", "--apply"]);
    assert!(dir.join("settings.json").is_file());
    assert_default_profile_untouched(&f);
}

#[test]
fn the_variable_overrides_a_saved_profile() {
    let f = both_profiles();
    session(&f, "claude-other", "other-session");
    ok(&f, Some(&relocated(&f)), &["install-mcp", "--claude", "--apply"]);
    let other = f.home().join("claude-other");
    assert_eq!(ids(&f, Some(&other)), ["other-session"]);
    assert_eq!(ids(&f, None), ["relocated-session"], "reading never rewrites the saved choice");
}

#[test]
fn a_session_copied_between_profiles_still_has_one_inbox_owner() {
    let f = fixture();
    session(&f, ".claude", "copied-session");
    session(&f, "claude-work", "copied-session");
    ok(&f, Some(&relocated(&f)), &["install-mcp", "--claude", "--apply"]);
    for dir in [Some(relocated(&f)), None] {
        ok(&f, dir.as_deref(), &["send", "hello", "--to", "local:claude/copied-session", "--mode", "inbox"]);
    }
}

fn fake_claude(f: &Fixture) -> String {
    let bin = f.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = bin.join("claude");
    std::fs::write(&path, "#!/bin/sh\necho \"profile=${CLAUDE_CONFIG_DIR-unset}\"\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    format!("{}:/usr/bin:/bin", bin.display())
}

#[test]
fn headless_claude_resume_uses_the_profile_that_owns_the_session() {
    let f = both_profiles();
    let path = fake_claude(&f);
    let reply = |id: &str| {
        let args = ["send", "--to", id, "ship it", "--mode", "resume", "--json"];
        let out = f.run_stdin(&args, "", &[("PATH", &path)]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["reply"].clone()
    };
    assert_eq!(reply("default-session"), json!("profile=unset"));
    ok(&f, Some(&relocated(&f)), &["install-mcp", "--claude", "--apply"]);
    assert_eq!(reply("relocated-session"), json!(format!("profile={}", relocated(&f).display())));
}

#[test]
fn printed_resume_command_names_a_relocated_profile() {
    let f = both_profiles();
    let command = |dir: Option<&Path>, title: &str| {
        let out = ok(&f, dir, &["route", title, "--router", "local", "--json"]);
        serde_json::from_str::<Value>(&out).unwrap()["command"].as_str().unwrap().to_string()
    };
    let default = command(None, "work on default-session");
    assert!(default.contains("&& claude --resume default-session"), "{default}");
    let dir = relocated(&f);
    let moved = command(Some(&dir), "work on relocated-session");
    let expected = format!("CLAUDE_CONFIG_DIR={} claude --resume relocated-session", dir.display());
    assert!(moved.contains(&expected), "{moved}");
}

#[test]
fn skills_come_from_the_selected_profile() {
    let f = fixture();
    for (root, name) in [(".claude", "default-skill"), ("claude-work", "relocated-skill"), ("claude-work/plugins/p", "relocated-plugin")] {
        f.write(
            &format!("{root}/skills/{name}/SKILL.md"),
            &format!("---\nname: {name}\ndescription: Fixture {name}.\n---\n\n{name} body\n"),
        );
    }
    let names = |dir: Option<&Path>| {
        let rows: Vec<Value> = serde_json::from_str(&ok(&f, dir, &["skills", "--json"])).unwrap();
        let mut names: Vec<String> = rows
            .iter()
            .filter(|row| row["source"].as_str().unwrap().starts_with("claude"))
            .map(|row| row["name"].as_str().unwrap().to_string())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(None), ["default-skill"]);
    assert_eq!(names(Some(&relocated(&f))), ["relocated-plugin", "relocated-skill"]);
}

#[test]
fn the_prompt_hook_leaves_relocated_claude_skills_to_claude() {
    let f = fixture();
    for (root, name) in [("claude-work", "relocated-skill"), (".agents", "shared-skill")] {
        f.write(
            &format!("{root}/skills/{name}/SKILL.md"),
            &format!("---\nname: {name}\ndescription: Fixture {name}.\n---\n\n{name} body\n"),
        );
    }
    let hook = |name: &str| {
        let input = json!({"hook_event_name": "UserPromptSubmit", "session_id": "s1",
            "prompt": format!("/{name} please"), "cwd": f.home()});
        let dir = relocated(&f);
        let out = f.run_stdin(&["hook", "claude_inbox"], &input.to_string(), &[("CLAUDE_CONFIG_DIR", dir.to_str().unwrap())]);
        String::from_utf8(out.stdout).unwrap()
    };
    // Control: a skill Claude does not load itself is delivered.
    assert!(hook("shared-skill").contains("shared-skill body"));
    let own = hook("relocated-skill");
    assert!(!own.contains("relocated-skill body"), "{own}");
}

#[test]
fn doctor_names_the_selected_profile_and_flags_an_unsaved_one() {
    let f = both_profiles();
    let dir = relocated(&f);
    let doctor = |dir: Option<&Path>| String::from_utf8(run(&f, dir, &["doctor"]).stdout).unwrap();

    let default = doctor(None);
    assert!(!default.contains("claude config"), "{default}");

    let unsaved = doctor(Some(&dir));
    assert!(unsaved.contains(&format!("claude config: {} (from CLAUDE_CONFIG_DIR", dir.display())), "{unsaved}");
    assert!(unsaved.contains("not saved"), "{unsaved}");
    assert!(unsaved.contains(&dir.join("projects").display().to_string()), "{unsaved}");

    ok(&f, Some(&dir), &["install-mcp", "--claude", "--apply"]);
    let saved = doctor(None);
    assert!(saved.contains("(from claude_config_dir in "), "{saved}");
    assert!(!saved.contains("not saved"), "{saved}");
}


#[test]
fn doctor_warns_when_a_saved_profile_aliases_the_default_directory() {
    let f = both_profiles();
    let default = f.home().join(".claude");
    ok(&f, Some(&default), &["install-mcp", "--claude", "--apply"]);
    let doctor = String::from_utf8(run(&f, None, &["doctor"]).stdout).unwrap();
    assert!(doctor.contains("this is the default directory"), "{doctor}");
    assert!(doctor.contains(".claude/.claude.json"), "{doctor}");
    assert!(doctor.contains("remove that line to use ~/.claude"), "{doctor}");
}

#[test]
fn a_registration_forwarding_another_profile_is_stale_until_repaired() {
    let f = both_profiles();
    let dir = relocated(&f);
    ok(&f, Some(&dir), &["install-mcp", "--claude", "--apply"]);
    let path = dir.join(".claude.json");
    let mut data = read_json(&path);
    data["mcpServers"]["everett"]["env"] = json!({"CLAUDE_CONFIG_DIR": "/moved/away", "KEEP": "yes"});
    std::fs::write(&path, data.to_string()).unwrap();

    let refused = run(&f, Some(&dir), &["install-mcp", "--claude", "--apply"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("CLAUDE_CONFIG_DIR"), "{refused:?}");
    ok(&f, Some(&dir), &["install-mcp", "--claude", "--repair", "--apply"]);
    let env = read_json(&path)["mcpServers"]["everett"]["env"].clone();
    assert_eq!(env, json!({"CLAUDE_CONFIG_DIR": dir, "KEEP": "yes"}));
}
