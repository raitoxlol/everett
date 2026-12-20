//! `everett setup uninstall`: dry run by default, removes only what Everett wrote,
//! and leaves everything else (including the binary and `~/.everett`) alone.
#![cfg(unix)]

mod common;

use common::{copy_executable, fixture, output_retrying_etxtbsy, Fixture, HERMETIC_PATH};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_everett");

/// Files holding settings that setup edits and the user also owns.
const USER_SETTINGS: &[&str] = &[
    ".claude/settings.json",
    ".claude.json",
    ".codex/hooks.json",
    ".codex/config.toml",
    ".grok/config.toml",
    ".omp/agent/mcp.json",
    ".config/devin/mcp_config.json",
    ".config/devin/config.json",
    ".config/muse/settings.json",
];

const EXTENSIONS: &[&str] = &[".omp/agent/extensions/everett.ts", ".pi/agent/extensions/everett.ts"];

fn command_hook(command: &str) -> Value {
    json!({"hooks": [{"type": "command", "command": command}]})
}

/// A user who already has their own hooks and MCP servers in every harness.
fn seeded() -> Fixture {
    let f = fixture();
    for store in [
        ".claude/projects",
        ".codex/sessions",
        ".omp/agent/sessions",
        ".pi/agent/sessions",
        ".grok/sessions",
        ".local/share/devin/cli",
        ".local/share/muse",
    ] {
        std::fs::create_dir_all(f.home().join(store)).unwrap();
    }
    let server = json!({"command": "other-server", "args": ["--stdio"]});
    f.write(".claude/settings.json", &json!({
        "model": "opus",
        "permissions": {"allow": ["Bash(ls)"]},
        "hooks": {
            "Stop": [command_hook("notify-send done")],
            "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "guard"}]}]
        }
    }).to_string());
    f.write(".claude.json", &json!({
        "numStartups": 3,
        "mcpServers": {"other": server},
        "projects": {"/work": {"mcpServers": {}}}
    }).to_string());
    f.write(".codex/hooks.json", &json!({"hooks": {"Stop": [command_hook("codex-user-stop")]}}).to_string());
    f.write(
        ".codex/config.toml",
        "model = \"gpt\"\n\n# my own server\n[mcp_servers.other]\ncommand = \"other-server\" # keep\n\n[profiles.work]\nmodel = \"x\"\n",
    );
    f.write(".grok/config.toml", "theme = \"dark\"\n");
    f.write(".grok/hooks/mine.json", &json!({"hooks": {"Stop": [command_hook("mine")]}}).to_string());
    f.write(".omp/agent/mcp.json", &json!({"mcpServers": {"other": server}}).to_string());
    f.write(".omp/agent/extensions/mine.ts", "export default () => {};\n");
    f.write(".pi/agent/extensions/mine.ts", "export default () => {};\n");
    f.write(".config/devin/mcp_config.json", &json!({"mcpServers": {"other": server}}).to_string());
    f.write(".config/devin/config.json", &json!({"theme": "light"}).to_string());
    f.write(".config/muse/settings.json", &json!({
        "schema_version": 1,
        "hooks": {"Stop": [command_hook("muse-user")]},
        "mcp_servers": {"other": server}
    }).to_string());
    f.write(".everett/cards/keep.md", "What: mine\n");
    f
}

fn text(out: &std::process::Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

fn ok(f: &Fixture, args: &[&str]) -> String {
    let out = f.run(args);
    assert!(out.status.success(), "{args:?}: {}", text(&out));
    text(&out)
}

fn setup(f: &Fixture) {
    let report = ok(f, &["onboard", "--yes", "--no-backfill"]);
    for path in EXTENSIONS {
        assert!(f.home().join(path).is_file(), "setup did not write {path}: {report}");
    }
    for path in USER_SETTINGS.iter().chain(&[".grok/hooks/everett.json"]) {
        assert!(read(f, path).contains("everett"), "setup did not register in {path}: {report}");
    }
}

fn read(f: &Fixture, rel: &str) -> String {
    std::fs::read_to_string(f.home().join(rel)).unwrap_or_else(|error| panic!("{rel}: {error}"))
}

fn parsed(f: &Fixture, rel: &str) -> Value {
    let text = read(f, rel);
    if rel.ends_with(".toml") {
        serde_json::to_value(text.parse::<toml::Table>().unwrap()).unwrap()
    } else {
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("{rel}: {error}: {text}"))
    }
}

fn json_file(f: &Fixture, rel: &str) -> Value {
    parsed(f, rel)
}

/// Every file and link under the fixture home, with its bytes.
fn tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let kind = std::fs::symlink_metadata(&path).unwrap().file_type();
            if kind.is_symlink() {
                out.insert(path.clone(), std::fs::read_link(&path).unwrap().into_os_string().into_encoded_bytes());
            } else if kind.is_dir() {
                out.insert(path.clone(), Vec::new());
                walk(&path, out);
            } else {
                out.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, &mut out);
    out
}

fn backups(f: &Fixture, rel: &str) -> Vec<Vec<u8>> {
    let path = f.home().join(rel);
    let prefix = format!("{}.everett-bak-", path.file_name().unwrap().to_string_lossy());
    std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|entry| entry.file_name().unwrap().to_string_lossy().starts_with(&prefix))
        .map(|entry| std::fs::read(entry).unwrap())
        .collect()
}

#[test]
fn dry_run_reports_what_would_go_and_changes_nothing() {
    let f = seeded();
    setup(&f);
    let before = tree(&f.home());

    let report = ok(&f, &["uninstall"]);

    assert_eq!(tree(&f.home()), before, "a dry run must not create, edit or remove anything");
    assert!(report.contains("dry run"), "{report}");
    for path in USER_SETTINGS.iter().chain(EXTENSIONS).chain(&[".grok/hooks/everett.json"]) {
        assert!(report.contains(&f.home().join(path).display().to_string()), "{path} missing: {report}");
    }
    assert!(report.contains("would remove"), "{report}");
    assert!(report.contains("everett setup uninstall --apply"), "{report}");
}

#[test]
fn setup_then_uninstall_restores_the_parsed_config() {
    let f = seeded();
    let original: BTreeMap<&str, Value> = USER_SETTINGS.iter().map(|path| (*path, parsed(&f, path))).collect();
    let toml_before = [read(&f, ".codex/config.toml"), read(&f, ".grok/config.toml")];
    setup(&f);
    let installed: BTreeMap<&str, String> = USER_SETTINGS.iter().map(|path| (*path, read(&f, path))).collect();
    let everett_state = tree(&f.home().join(".everett"));

    let report = ok(&f, &["uninstall", "--apply"]);

    for path in USER_SETTINGS {
        assert_eq!(parsed(&f, path), original[path], "{path}: {report}");
        assert!(
            backups(&f, path).iter().any(|bytes| bytes == installed[path].as_bytes()),
            "{path} was not backed up before editing"
        );
    }
    // Comments and layout in TOML survive.
    assert_eq!([read(&f, ".codex/config.toml"), read(&f, ".grok/config.toml")], toml_before);
    // Files that only ever held Everett's entries are gone.
    for path in EXTENSIONS.iter().chain(&[".grok/hooks/everett.json"]) {
        assert!(!f.home().join(path).exists(), "{path} remains: {report}");
        assert_eq!(backups(&f, path).len(), 1, "{path} backup");
    }
    for path in [".grok/hooks/mine.json", ".omp/agent/extensions/mine.ts", ".pi/agent/extensions/mine.ts"] {
        assert!(f.home().join(path).is_file(), "{path}");
    }
    assert_eq!(tree(&f.home().join(".everett")), everett_state, "~/.everett must be preserved");
    assert!(Path::new(BIN).is_file(), "the binary must be preserved");
    assert!(report.contains("Kept"), "{report}");
}

#[test]
fn a_second_apply_changes_nothing() {
    let f = seeded();
    setup(&f);
    ok(&f, &["uninstall", "--apply"]);
    let before = tree(&f.home());

    let again = ok(&f, &["uninstall", "--apply"]);

    assert_eq!(tree(&f.home()), before, "{again}");
    assert!(again.contains("Nothing to remove"), "{again}");
}

#[test]
fn uninstall_on_a_machine_without_everett_registrations_creates_nothing() {
    let f = fixture();
    let report = ok(&f, &["uninstall", "--apply"]);
    assert!(report.contains("Nothing to remove"), "{report}");
    assert_eq!(tree(&f.home()), BTreeMap::new(), "{report}");
}

#[test]
fn only_exact_everett_hooks_are_removed() {
    let f = fixture();
    let legacy = "/usr/bin/python3 '/opt/pipx/venvs/everett-sessions/lib/python3.12/site-packages/everett/hooks/claude_stop.py'";
    let owned = [
        "everett hook claude_stop",
        "/gone/Cellar/1.0.0/bin/everett hook claude_stop",
        "'/opt/My Apps/everett' hook claude_inbox",
        legacy,
    ];
    let kept = [
        "timeout 2 /usr/bin/everett hook claude_stop",
        "EVERETT_NOTIFY=none everett hook claude_stop",
        "everett hook claude_stop || true",
        "/usr/bin/everett hook claude_stop --extra",
        "/usr/bin/everett setup doctor",
        "/usr/bin/everett hook my_own_script",
        "/home/me/everett-extras/log_then_claude_stop.sh",
        "my-wrapper /usr/bin/python3 /opt/everett/hooks/claude_stop.py",
        "/usr/bin/python3 /home/me/wrap.py /opt/everett/hooks/claude_stop.py",
        "/home/me/bin/run-python-hook /opt/everett/hooks/claude_stop.py",
        "~/bin/other-tool hook claude_stop",
        "echo 'unterminated everett hook claude_stop",
    ];
    let hooks = |commands: &[&str]| -> Vec<Value> {
        commands.iter().map(|command| json!({"type": "command", "command": command, "timeout": 3})).collect()
    };
    let others = [
        json!({"type": "prompt", "prompt": "run everett hook claude_stop"}),
        json!({"type": "command"}),
        json!({"type": "command", "command": 7}),
        json!("everett hook claude_stop"),
    ];
    let mut stop = hooks(&owned);
    stop.extend(hooks(&kept));
    stop.extend(others.clone());
    f.write(".claude/settings.json", &json!({"hooks": {
        "Stop": [
            {"hooks": stop},
            {"matcher": "x", "hooks": hooks(&["everett hook claude_stop"])},
            {"hooks": []},
            "not an object"
        ],
        // Everett wrote nothing here, but an exact Everett command is still Everett's.
        "PreToolUse": [{"hooks": hooks(&["everett hook claude_inbox"])}],
        "Notification": []
    }}).to_string());

    let report = ok(&f, &["uninstall", "--apply"]);

    let mut survivors = hooks(&kept);
    survivors.extend(others);
    assert_eq!(
        json_file(&f, ".claude/settings.json"),
        json!({"hooks": {
            "Stop": [{"hooks": survivors}, {"hooks": []}, "not an object"],
            "Notification": []
        }}),
        "{report}"
    );
    assert!(report.contains("left in place"), "{report}");
    assert!(report.contains("Stop"), "{report}");
}

#[test]
fn mcp_servers_that_everett_did_not_write_are_kept() {
    let f = fixture();
    let remote = json!({"mcpServers": {"everett": {"type": "http", "url": "https://example.test/mcp"}}});
    let wrapper = json!({"mcpServers": {"everett": {"command": "ssh", "args": ["nuc", "everett", "mcp"]}}});
    let extra = json!({"mcpServers": {"everett": {"command": "everett", "args": ["mcp", "--verbose"]}}});
    let toml = "[mcp_servers.everett]\ncommand = \"npx\"\nargs = [\"some-everett\"]\n";
    f.write(".claude.json", &remote.to_string());
    f.write(".omp/agent/mcp.json", &wrapper.to_string());
    f.write(".config/devin/mcp_config.json", &extra.to_string());
    f.write(".codex/config.toml", toml);
    f.write(".grok/config.toml", "[mcp_servers.everett-owner]\ncommand = \"everett\"\nargs = [\"mcp\"]\n");
    let before = tree(&f.home());

    let report = ok(&f, &["uninstall", "--apply"]);

    assert_eq!(tree(&f.home()), before, "{report}");
    for path in [".claude.json", ".omp/agent/mcp.json", ".config/devin/mcp_config.json", ".codex/config.toml"] {
        assert!(report.contains(&f.home().join(path).display().to_string()), "{path}: {report}");
    }
    assert!(report.contains("left in place"), "{report}");
}

#[test]
fn legacy_and_disabled_registrations_are_removed() {
    let f = fixture();
    f.write(".claude.json", &json!({"mcpServers": {"everett": {
        "command": "/usr/bin/python3", "args": ["-m", "everett", "mcp"], "env": {"PYTHONPATH": "/opt/x"}
    }}}).to_string());
    f.write(
        ".codex/config.toml",
        "model = \"gpt\"\n\n[mcp_servers.everett]\ncommand = \"/gone/everett\"\nargs = [\"mcp\"]\nenabled = false\n\n[mcp_servers.everett.env]\nCODEX_HOME = \"/old\"\n\n[mcp_servers.everett.tools.everett_send]\napproval_mode = \"approve\"\n\n[mcp_servers.other]\ncommand = \"x\"\n",
    );
    f.write(
        ".omp/agent/extensions/everett.ts",
        "// Everett session cards + shared core (installed by `everett install-hooks --omp`).\nexport { default } from \"file:///opt/everett/hooks/omp_session_start.mjs\";\n",
    );

    let report = ok(&f, &["uninstall", "--apply"]);

    assert_eq!(json_file(&f, ".claude.json"), json!({}), "{report}");
    assert_eq!(read(&f, ".codex/config.toml"), "model = \"gpt\"\n\n[mcp_servers.other]\ncommand = \"x\"\n", "{report}");
    assert!(!f.home().join(".omp/agent/extensions/everett.ts").exists(), "{report}");
}

#[test]
fn an_extension_from_an_earlier_release_is_removed() {
    let f = fixture();
    // The Pi extension shipped in 2.0 through 2.3, with the path that install baked in.
    let old = include_str!("fixtures/extensions/pi-2.0.ts").replace("__EVERETT_BIN__", "/opt/old/bin/everett");
    f.write(".pi/agent/extensions/everett.ts", &old);
    let report = ok(&f, &["uninstall", "--apply"]);
    assert!(!f.home().join(".pi/agent/extensions/everett.ts").exists(), "{report}");
}

#[test]
fn an_edited_extension_is_left_for_the_user() {
    let f = seeded();
    setup(&f);
    let path = f.home().join(".pi/agent/extensions/everett.ts");
    let edited = format!("{}\n// my change\n", std::fs::read_to_string(&path).unwrap());
    std::fs::write(&path, &edited).unwrap();
    f.write(".omp/agent/extensions/everett.ts", "export default () => {}; // not Everett's\n");

    let out = f.run(&["uninstall", "--apply"]);
    let report = text(&out);

    assert_eq!(out.status.code(), Some(1), "{report}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), edited, "{report}");
    assert!(f.home().join(".omp/agent/extensions/everett.ts").is_file(), "{report}");
    assert!(report.contains("By hand"), "{report}");
    assert!(report.contains(&path.display().to_string()), "{report}");
}

#[test]
fn files_that_cannot_be_edited_safely_get_manual_steps() {
    let f = fixture();
    let owned = json!({"hooks": {"Stop": [command_hook("everett hook claude_stop")]}}).to_string();
    // A dotfile-managed settings file reached through a link.
    let target = f.write("dotfiles/claude.json", &owned);
    std::fs::create_dir_all(f.home().join(".claude")).unwrap();
    symlink(&target, f.home().join(".claude/settings.json")).unwrap();
    // Comments make this unreadable as JSON.
    f.write(".config/devin/config.json", "{ // mine\n \"hooks\": {\"Stop\": [{\"hooks\": [{\"command\": \"everett hook devin_bind\"}]}]}}\n");
    f.write(".codex/config.toml", "[mcp_servers.everett\ncommand = \"everett\"\n");
    // Readable but with no write access to its directory.
    let locked = f.write(".omp/agent/mcp.json", &json!({"mcpServers": {"everett": {"command": "everett", "args": ["mcp"]}}}).to_string());
    std::fs::set_permissions(locked.parent().unwrap(), std::fs::Permissions::from_mode(0o500)).unwrap();
    // And one healthy file, which must still be cleaned.
    f.write(".grok/config.toml", "[mcp_servers.everett]\ncommand = \"everett\"\nargs = [\"mcp\"]\n");
    let locked_before = std::fs::read(&locked).unwrap();
    let root = unsafe { libc::geteuid() } == 0;

    let out = f.run(&["uninstall", "--apply"]);
    let report = text(&out);
    std::fs::set_permissions(locked.parent().unwrap(), std::fs::Permissions::from_mode(0o700)).unwrap();

    assert_eq!(out.status.code(), Some(1), "{report}");
    assert!(std::fs::symlink_metadata(f.home().join(".claude/settings.json")).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), owned, "{report}");
    assert!(read(&f, ".config/devin/config.json").starts_with("{ // mine"), "{report}");
    assert!(read(&f, ".codex/config.toml").starts_with("[mcp_servers.everett\n"), "{report}");
    if !root {
        assert_eq!(std::fs::read(&locked).unwrap(), locked_before, "{report}");
        assert!(report.contains(&locked.display().to_string()), "{report}");
    }
    assert!(!read(&f, ".grok/config.toml").contains("everett"), "{report}");
    assert!(report.contains("By hand"), "{report}");
    for path in [".claude/settings.json", ".config/devin/config.json", ".codex/config.toml"] {
        assert!(report.contains(&f.home().join(path).display().to_string()), "{path}: {report}");
    }
}

#[test]
fn a_dry_run_flags_unsafe_files_without_failing() {
    let f = fixture();
    f.write(".config/devin/config.json", "{ // everett hook devin_bind\n");
    let report = ok(&f, &["uninstall"]);
    assert!(report.contains("By hand"), "{report}");
    assert!(report.contains(".config/devin/config.json"), "{report}");
}

#[test]
fn every_known_claude_and_codex_profile_is_cleaned() {
    let f = fixture();
    let profile = f.home().join("claude-work");
    let codex = f.home().join("codex-work");
    for args in [
        &["install-hooks", "--claude", "--apply"][..],
        &["install-mcp", "--claude", "--apply"][..],
    ] {
        let out = f.run_stdin(args, "", &[("CLAUDE_CONFIG_DIR", profile.to_str().unwrap())]);
        assert!(out.status.success(), "{}", text(&out));
    }
    let out = f.run_stdin(&["install-mcp", "--codex", "--apply"], "", &[("CODEX_HOME", codex.to_str().unwrap())]);
    assert!(out.status.success(), "{}", text(&out));
    // Left behind in the default profiles by a release that ignored the relocation.
    f.write(".claude/settings.json", &json!({"hooks": {"Stop": [command_hook("everett hook claude_stop")]}}).to_string());
    f.write(".codex/hooks.json", &json!({"hooks": {"Stop": [command_hook("everett hook codex_stop")]}}).to_string());

    // The Claude profile is remembered; Codex's is only known from its variable.
    let out = f.run_stdin(&["uninstall", "--apply"], "", &[("CODEX_HOME", codex.to_str().unwrap())]);
    let report = text(&out);
    assert!(out.status.success(), "{report}");

    for path in ["claude-work/settings.json", "claude-work/.claude.json", ".claude/settings.json", ".codex/hooks.json", "codex-work/config.toml"] {
        assert!(!read(&f, path).contains("everett"), "{path}: {report}");
    }
    assert!(read(&f, ".everett/config.toml").contains("claude_config_dir"), "~/.everett is preserved");
}

#[test]
fn a_renamed_binary_removes_its_own_registrations() {
    let f = fixture();
    let binary = f.home().join("bin/evt");
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    copy_executable(&binary);
    let run = |args: &[&str]| {
        let mut command = Command::new(&binary);
        command.env_clear().current_dir(f.home()).env("HOME", f.home()).env("EVERETT_HOME", f.home()).env("PATH", HERMETIC_PATH).args(args);
        let out = output_retrying_etxtbsy(&mut command);
        assert!(out.status.success(), "{args:?}: {}", text(&out));
        text(&out)
    };
    run(&["install-hooks", "--claude", "--apply"]);
    run(&["install-mcp", "--claude", "--apply"]);
    let report = run(&["uninstall", "--apply"]);
    assert_eq!(json_file(&f, ".claude/settings.json"), json!({}), "{report}");
    assert_eq!(json_file(&f, ".claude.json"), json!({}), "{report}");
    assert!(binary.is_file());
}

#[test]
fn other_registrations_are_listed_for_the_user() {
    let f = fixture();
    let unit = if cfg!(target_os = "macos") {
        "Library/LaunchAgents/dev.everett.core-merge.plist"
    } else {
        ".config/systemd/user/dev.everett.core-merge.timer"
    };
    f.write(unit, "unit\n");
    f.write(".hermes/plugins/everett-hermes/plugin.yaml", "name: everett-hermes\n");
    f.write(".hermes/config.yaml", "mcp_servers:\n  everett:\n    command: everett\n");
    f.write(".ssh/authorized_keys", "command=\"everett peer serve\" ssh-ed25519 AAAA # everett-peer:laptop\nssh-ed25519 BBBB me\n");
    f.write(
        ".codex/config.toml",
        "[plugins.\"everett-direct@everett-direct-local\"]\nenabled = true\n\n[marketplaces.everett-direct-local]\nsource = \"/x\"\n",
    );
    let before = tree(&f.home());

    let report = ok(&f, &["uninstall", "--apply"]);

    assert_eq!(tree(&f.home()), before, "{report}");
    for step in [
        "everett memory trunk schedule --remove --apply",
        "hermes plugins remove everett-hermes",
        "mcp_servers.everett",
        "everett connect peer revoke laptop",
        "codex plugin remove everett-direct@everett-direct-local",
        "codex plugin marketplace remove everett-direct-local",
    ] {
        assert!(report.contains(step), "{step}: {report}");
    }
}

#[test]
fn help_describes_the_dry_run_default() {
    let f = fixture();
    let top = ok(&f, &["setup", "--help"]);
    assert!(top.lines().any(|line| line.trim_start().starts_with("uninstall ")), "{top}");
    let help = ok(&f, &["setup", "uninstall", "--help"]);
    assert!(help.contains("--apply"), "{help}");
    assert!(help.contains("dry run"), "{help}");
    assert!(help.contains("~/.everett"), "{help}");
}
