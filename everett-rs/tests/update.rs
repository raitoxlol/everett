//! `everett setup update` against a release server on this machine.
#![cfg(target_os = "linux")]
mod common;

use common::{fixture, fixture_command, Fixture};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Output};

const NEW: &str = "99.0.0";

fn target() -> String {
    format!("{}-unknown-linux-musl", std::env::consts::ARCH)
}

/// Serves one release whose binary is a script reporting `reports`.
fn server(reports: &str, corrupt: bool) -> String {
    let dir = tempfile::tempdir().unwrap();
    let name = format!("everett-{}", target());
    let binary = dir.path().join(&name).join("everett");
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::write(&binary, format!("#!/bin/sh\necho \"$@\" >> \"$HOME/new-everett-calls\"\necho 'everett {reports}'\n")).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    let archive = dir.path().join("a.tar.gz");
    assert!(Command::new("tar").arg("-czf").arg(&archive).arg("-C").arg(dir.path()).arg(&name).status().unwrap().success());
    let bytes = fs::read(&archive).unwrap();
    let sum = if corrupt { "0".repeat(64) } else { hex::encode(Sha256::digest(&bytes)) };
    let file = format!("/download/v{NEW}/{name}.tar.gz");
    let files = HashMap::from([(format!("{file}.sha256"), format!("{sum}  {name}.tar.gz\n").into_bytes()), (file, bytes)]);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
        let request = lines.next().unwrap().unwrap();
        while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
        let path = request.split(' ').nth(1).unwrap();
        let head = |status: &str, extra: &str, length: usize| format!("HTTP/1.1 {status}\r\n{extra}Content-Length: {length}\r\nConnection: close\r\n\r\n");
        if path == "/latest" {
            stream.write_all(head("302 Found", &format!("Location: /tag/v{NEW}\r\n"), 0).as_bytes()).unwrap();
        } else if let Some(body) = files.get(path) {
            stream.write_all(head("200 OK", "", body.len()).as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        } else {
            stream.write_all(head("404 Not Found", "", 0).as_bytes()).unwrap();
        }
    });
    url
}

/// An install whose `everett` on PATH is a link, as Homebrew and hand installs use.
fn installed() -> (Fixture, PathBuf) {
    let fx = fixture();
    let bin = fx.home().join("bin/everett");
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    symlink(env!("CARGO_BIN_EXE_everett"), &bin).unwrap();
    (fx, bin)
}

fn update(fx: &Fixture, url: &str, args: &[&str]) -> Output {
    let mut command = fixture_command(&fx.home());
    command.args(["setup", "update"]).args(args).env("EVERETT_UPDATE_URL", url)
        .env("PATH", format!("{}:{}", fx.home().join("bin").display(), common::HERMETIC_PATH));
    command.output().unwrap()
}

fn json_of(out: &Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn runs(binary: &PathBuf) -> String {
    let out = Command::new(binary).arg("--version").env("HOME", binary.parent().unwrap()).output().unwrap();
    String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or_default().to_owned()
}

#[test]
fn checking_changes_nothing() {
    let (fx, bin) = installed();
    let result = json_of(&update(&fx, &server(NEW, false), &["--json"]));
    assert_eq!((&result["available"], &result["updated"], &result["latest"]), (&json!(true), &json!(false), &json!(NEW)));
    assert!(bin.is_symlink());
}

#[test]
fn apply_installs_and_rollback_restores() {
    let (fx, bin) = installed();
    let url = server(NEW, false);
    assert_eq!(json_of(&update(&fx, &url, &["--apply", "--json"]))["updated"], true);
    assert_eq!(runs(&bin), format!("everett {NEW}"));
    let previous = bin.with_file_name("everett.previous");
    assert_eq!(runs(&previous), format!("everett {}", env!("CARGO_PKG_VERSION")));
    // The replaced version undoes the update.
    let back = fixture_command(&fx.home()).args(["setup", "update", "--rollback", "--json"]).output().unwrap();
    assert!(!back.status.success(), "a binary outside PATH must not guess what to restore: {back:?}");
    fs::rename(&bin, bin.with_file_name("new")).unwrap();
    symlink(env!("CARGO_BIN_EXE_everett"), &bin).unwrap();
    let restored = json_of(&update(&fx, &url, &["--rollback", "--json"]));
    assert_eq!(restored["current"], env!("CARGO_PKG_VERSION"));
    let hook = fixture_command(&fx.home()).args(["hook", "pi_card_context", "s1"]).output().unwrap();
    assert!(!String::from_utf8_lossy(&hook.stdout).contains(NEW), "agents were told to undo the rollback: {hook:?}");
}

#[test]
fn a_bad_download_leaves_the_install_alone() {
    for (url, reason) in [(server(NEW, true), "checksum mismatch"), (server("1.0.0", false), "does not run as")] {
        let (fx, bin) = installed();
        let out = update(&fx, &url, &["--apply"]);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains(reason), "{out:?}");
        assert!(bin.is_symlink());
        let left: Vec<_> = fs::read_dir(bin.parent().unwrap()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(left, ["everett"]);
    }
}

#[test]
fn apply_repoints_registrations_that_start_another_everett() {
    let (fx, bin) = installed();
    let old = fx.write("old/everett", "#!/bin/sh\necho 'everett 2.3.2'\n");
    fs::set_permissions(&old, fs::Permissions::from_mode(0o755)).unwrap();
    fx.write(".claude/settings.json", &json!({"hooks":{"Stop":[{"hooks":[{"type":"command",
        "command":format!("{} hook claude_stop", old.display())}]}]}}).to_string());
    fx.write(".claude.json", &json!({"mcpServers":{"everett":{"command":old,"args":["mcp"]}}}).to_string());
    update(&fx, &server(NEW, false), &["--apply"]);
    let calls = fs::read_to_string(fx.home().join("new-everett-calls")).unwrap();
    assert!(calls.contains("setup hooks --claude --apply") && calls.contains("setup mcp --claude --repair --apply"), "{calls}");
    assert_eq!(runs(&bin), format!("everett {NEW}"));
}

#[test]
fn apply_leaves_disabled_and_customized_servers_alone() {
    for entry in [json!({"command":"/opt/old/everett","args":["mcp","--all-tools"]}),
        json!({"command":"/opt/old/everett","args":["mcp"],"disabled":true}),
        json!({"command":"ssh","args":["box","everett","mcp"]})] {
        let (fx, _) = installed();
        fx.write(".claude.json", &json!({"mcpServers":{"everett":entry}}).to_string());
        assert!(update(&fx, &server(NEW, false), &["--apply"]).status.success());
        let calls = fs::read_to_string(fx.home().join("new-everett-calls")).unwrap();
        assert!(!calls.contains("--repair"), "{entry}: {calls}");
    }
}

#[test]
fn agents_hear_about_a_newer_release_after_a_check() {
    let (fx, _) = installed();
    update(&fx, &server(NEW, false), &["--json"]);
    let hook = fixture_command(&fx.home()).args(["hook", "pi_card_context", "s1"]).output().unwrap();
    assert!(String::from_utf8_lossy(&hook.stdout).contains("everett setup update --apply"), "{hook:?}");
}

/// The commands that repair a registration must move it to the PATH install.
#[test]
fn repair_moves_hooks_and_mcp_to_the_path_install() {
    let (fx, bin) = installed();
    let old = fx.home().join("old/everett");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    symlink(env!("CARGO_BIN_EXE_everett"), &old).unwrap();
    let settings = fx.write(".claude/settings.json", &json!({"hooks":{"Stop":[{"hooks":[{"type":"command",
        "command":format!("{} hook claude_stop", old.display())}]}]}}).to_string());
    let mcp = fx.write(".claude.json", &json!({"mcpServers":{"everett":{"command":old,"args":["mcp"]}}}).to_string());
    for args in [["setup", "hooks", "--claude", "--apply"].as_slice(), &["setup", "mcp", "--claude", "--repair", "--apply"]] {
        let out = Command::new(&bin).args(args).env_clear().env("HOME", fx.home()).env("EVERETT_HOME", fx.home())
            .env("PATH", format!("{}:{}", bin.parent().unwrap().display(), common::HERMETIC_PATH)).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    for file in [settings, mcp] {
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains(&*bin.to_string_lossy()) && !text.contains(&*old.to_string_lossy()), "{}: {text}", file.display());
    }
}

#[test]
fn background_updates_need_the_owner_to_turn_them_on() {
    let (fx, bin) = installed();
    let url = server(NEW, false);
    assert!(update(&fx, &url, &["--background"]).status.success());
    assert!(bin.is_symlink(), "an update was installed without consent");
    assert!(update(&fx, &url, &["--auto", "on"]).status.success());
    assert!(update(&fx, &url, &["--background"]).status.success());
    assert_eq!(runs(&bin), format!("everett {NEW}"));
}

#[test]
fn a_homebrew_install_is_left_to_homebrew() {
    let fx = fixture();
    let keg = fx.home().join("Cellar/everett/1/bin/everett");
    fs::create_dir_all(keg.parent().unwrap()).unwrap();
    // A link would resolve to the build directory, so this one must be a real file.
    if fs::hard_link(env!("CARGO_BIN_EXE_everett"), &keg).is_err() {
        fs::copy(env!("CARGO_BIN_EXE_everett"), &keg).unwrap();
    }
    fs::create_dir_all(fx.home().join("bin")).unwrap();
    symlink(&keg, fx.home().join("bin/everett")).unwrap();
    let mut command = Command::new(&keg);
    let out = command.args(["setup", "update", "--apply"]).env_clear().env("HOME", fx.home()).env("EVERETT_HOME", fx.home())
        .env("EVERETT_UPDATE_URL", server(NEW, false))
        .env("PATH", format!("{}:{}", fx.home().join("bin").display(), common::HERMETIC_PATH)).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("brew upgrade everett"), "{out:?}");
}

/// Another address or a remote server must never be accepted.
#[test]
fn only_a_loopback_server_can_stand_in_for_github() {
    let (fx, _) = installed();
    let out = update(&fx, "http://example.invalid", &["--json"]);
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(!text.contains("example.invalid"), "{text}");
}
