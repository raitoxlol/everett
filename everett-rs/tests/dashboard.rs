mod common;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Stdio};
use std::time::Duration;

use everett::messaging::AuthorCard;
use everett::session::Session;

struct Dashboard(Child);

#[test]
fn authored_cards_copy_inbox_for_remote_and_ping_for_current_device() {
    let remote = AuthorCard {
        owner: "fixture-owner".into(),
        author: "alice<&>".into(),
        agent: "agent-1".into(),
        session: "session-1".into(),
        harness: "codex".into(),
        card: "Repair login\n<script>alert(1)</script>".into(),
        updated_at: 1_000.0,
        target: "id:agent-1/codex/session-1".into(),
    };
    let current = AuthorCard {
        agent: "fixture-agent".into(),
        target: "id:fixture-agent/codex/session-1".into(),
        ..remote.clone()
    };
    let home = common::lib_home();
    let local = Session::new("codex", "session-1", home.dir.path().to_str().unwrap(), "local task", "", 0.0);
    let bin = home.dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    common::copy_executable(&bin.join(format!("codex{}", std::env::consts::EXE_SUFFIX)));
    let path = std::env::join_paths([bin]).unwrap();
    let _path = lib_path(path.to_str().unwrap());
    let other = Session::new("claude", "session-1", "", "other task", "", 0.0);
    let sessions = [local, other];
    let page = everett::dashboard::render_with_authors(
        &sessions,
        &[remote.clone(), current],
        &sessions,
        Some("fixture-agent"),
        "",
        72.0,
        10.0,
    );
    for text in [
        "Author: alice&lt;&amp;&gt;",
        "Agent: agent-1",
        "Agent: fixture-agent",
        "Session: session-1",
        "Agent: local",
        "Repair login\n&lt;script&gt;alert(1)&lt;/script&gt;",
        "everett connect relay authors",
    ] {
        assert!(page.contains(text), "missing {text}");
    }
    assert!(!page.contains("<script>alert(1)</script>"));
    let mut cards = page.split(r#"<article class="author-card">"#).skip(1);
    for (command, label) in [
        (
            "everett send &quot;Your message&quot; --to id:agent-1/codex/session-1 --mode inbox",
            "Copy inbox command",
        ),
        (
            "everett send &quot;Your message&quot; --to local:codex/session-1",
            "Copy ping command",
        ),
    ] {
        let card = cards.next().expect("missing author card");
        assert!(
            card.contains(&format!(r#"<code>{command}</code><button type="button" data-copy="{command}">{label}</button>"#)),
            "missing {label} for {command}"
        );
    }
    let unavailable = everett::dashboard::render_with_authors(
        &[],
        &[],
        &[],
        None,
        "Directory unavailable <error>",
        72.0,
        10.0,
    );
    assert!(unavailable.contains("Directory unavailable &lt;error&gt;"));

    let fixture = common::fixture();
    common::native_mcp_account(&fixture.home());
    let output = fixture.run(&[
        "send",
        "Your message",
        "--to",
        &remote.target,
        "--mode",
        "inbox",
        "--dry-run",
    ]);
    assert!(output.status.success(), "{output:?}");
    let receipt: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["target"], remote.target);
    assert_eq!(receipt["mode"], "inbox");
    assert_eq!(receipt["transport"], "cloudflare");
    assert_eq!(receipt["dry_run"], true);
}

fn current_author_card(harness: &str, session: &str) -> AuthorCard {
    AuthorCard {
        owner: "fixture-owner".into(),
        author: "fixture-author".into(),
        agent: "fixture-agent".into(),
        session: session.into(),
        harness: harness.into(),
        card: String::new(),
        updated_at: 1_000.0,
        target: format!("id:fixture-agent/{harness}/{session}"),
    }
}

#[test]
fn authored_card_omits_ping_without_a_unique_local_match() {
    let card = current_author_card("claude", "older-session");
    let older = Session::new("claude", &card.session, "", "old task", "", 0.0);
    let mut recent = Session::new("claude", "recent", "", "new task", "", 0.0);
    recent.title.clone_from(&card.session);
    let wrong_harness = Session::new("codex", &card.session, "", "other task", "", 0.0);
    for sessions in [
        vec![recent, wrong_harness],
        vec![older.clone(), older.clone()],
    ] {
        let page = everett::dashboard::render_with_authors(
            std::slice::from_ref(&older),
            std::slice::from_ref(&card),
            &sessions,
            Some(&card.agent),
            "",
            72.0,
            10.0,
        );
        let authored = page.split(r#"<article class="author-card">"#).nth(1).unwrap();
        let authored = authored.split("</article>").next().unwrap();
        assert!(authored.contains("Session: older-session"));
        assert!(!authored.contains("data-copy="), "{authored}");
    }
}

#[test]
fn authored_external_card_omits_inbox_for_collisions_inside_and_outside_the_send_window() {
    use std::fs::{File, FileTimes};
    use std::time::SystemTime;

    let home = common::lib_home();
    let fixture = common::Fixture { dir: home.dir };
    let card = current_author_card("openai-dot", "c-1");
    let transcript = common::plant(&fixture, "claude.jsonl", ".claude/projects/app/c-1.jsonl");
    let registered = fixture.run(&[
        "external", "add", "--id", &card.session, "--harness", &card.harness,
    ]);
    assert!(registered.status.success(), "{registered:?}");
    for (age, count) in [(0, 2), (96, 1)] {
        File::open(&transcript).unwrap()
            .set_times(FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(age * 3600)))
            .unwrap();
        let sessions = everett::registry::scan(72.0, true, None, "");
        assert_eq!(sessions.len(), count);
        let page = everett::dashboard::render_with_authors(
            &sessions, std::slice::from_ref(&card), &sessions, Some(&card.agent), "", 72.0, 10.0,
        );
        assert!(page.contains("Session: c-1"));
        assert!(!page.contains("Copy inbox command"));
    }
}

#[test]
fn authored_claude_card_omits_ping_when_the_recorded_project_is_gone() {
    let home = common::lib_home();
    let fixture = common::Fixture { dir: home.dir };
    let card = current_author_card("claude", "1f57ab77-c669-4bb6-9ac8-f9a9073de8ea");
    fixture.write(".claude/projects/removed/session.jsonl", &common::jsonl(&[serde_json::json!({
        "type": "user", "sessionId": card.session, "cwd": fixture.home().join("removed"),
        "message": {"role": "user", "content": "Claude task"},
    })]));
    fixture.write(&format!(".everett/inbox/live/{}.json", card.session), &serde_json::json!({
        "pid": std::process::id(),
        "harness": "claude",
        "ts": everett::session::now(),
    }).to_string());
    let target = format!("local:claude/{}", card.session);
    // No native nudge without the project: a send previews the inbox fallback instead.
    let output = fixture.run(&["send", "Your message", "--to", &target, "--dry-run"]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("ping fallback; not pinged"), "{output:?}");

    let sessions = everett::registry::scan(72.0, true, None, "");
    let render = || everett::dashboard::render_with_authors(
        &sessions, std::slice::from_ref(&card), &sessions, Some(&card.agent), "", 72.0, 10.0,
    );
    let page = render();
    assert!(page.contains(&format!("Session: {}", card.session)));
    assert!(!page.contains("Copy ping command"));

}

#[cfg(unix)]
fn fake_ping_cli(fixture: &common::Fixture, name: &str, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let binary = fixture.write(&format!("bin/{name}"), body);
    std::fs::set_permissions(binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    format!("{}:{}", fixture.home().join("bin").display(), common::HERMETIC_PATH)
}

fn lib_path(path: &str) -> impl Drop {
    struct RestorePath(Option<std::ffi::OsString>);
    impl Drop for RestorePath {
        fn drop(&mut self) {
            match self.0.take() {
                Some(path) => std::env::set_var("PATH", path),
                None => std::env::remove_var("PATH"),
            }
        }
    }
    let previous = std::env::var_os("PATH");
    std::env::set_var("PATH", path);
    RestorePath(previous)
}

#[cfg(unix)]
#[test]
fn authored_claude_card_requires_a_matching_background_agent() {
    let home = common::lib_home();
    let fixture = common::Fixture { dir: home.dir };
    let card = current_author_card("claude", "1f57ab77-c669-4bb6-9ac8-f9a9073de8ea");
    fixture.write(".claude/projects/app/session.jsonl", &common::jsonl(&[serde_json::json!({
        "type": "user", "sessionId": card.session, "cwd": fixture.home(),
        "message": {"role": "user", "content": "Claude task"},
    })]));
    fixture.write(&format!(".everett/inbox/live/{}.json", card.session), &serde_json::json!({
        "pid": std::process::id(), "harness": "claude", "ts": everett::session::now(),
    }).to_string());
    let path = fake_ping_cli(&fixture, "claude", r#"#!/bin/sh
case "$1" in
  --version) echo '2.1.285 (Claude Code)' ;;
  agents) cat "$HOME/agents.json" ;;
  *) exit 99 ;;
esac
"#);
    let _path = lib_path(&path);
    let sessions = everett::registry::scan(72.0, true, None, "");
    let target = format!("local:claude/{}", card.session);
    for (kind, eligible) in [("foreground", false), ("background", true)] {
        fixture.write("agents.json", &serde_json::json!([{
            "sessionId": card.session, "kind": kind, "pid": std::process::id(), "cwd": fixture.home(),
            "state": "done", "status": "busy",
        }]).to_string());
        let page = everett::dashboard::render_with_authors(
            &sessions, std::slice::from_ref(&card), &sessions, Some(&card.agent), "", 72.0, 10.0,
        );
        let output = fixture.run_stdin(&["send", "presence", "--to", &target, "--dry-run"], "", &[("PATH", &path)]);
        // A foreground session has no native nudge: the dry run previews the inbox fallback.
        assert!(output.status.success(), "{kind}: {output:?}");
        assert_eq!(page.contains("Copy ping command"), eligible, "{kind}: {output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout).contains("ping fallback"), !eligible, "{kind}: {output:?}");
        assert!(!fixture.home().join(format!(".everett/inbox/{}.jsonl", card.session)).exists());
    }
}

#[cfg(unix)]
#[test]
fn authored_headless_card_requires_a_working_directory_and_executable() {
    let home = common::lib_home();
    let fixture = common::Fixture { dir: home.dir };
    let card = current_author_card("codex", "headless-fixture");
    let cwd = fixture.home().join("removed");
    let transcript = fixture.write(".codex/sessions/2026/12/04/session.jsonl", &common::jsonl(&[serde_json::json!({
        "type": "session_meta", "payload": {"id": card.session, "cwd": cwd},
    })]));
    let path = fake_ping_cli(&fixture, "codex", r#"#!/bin/sh
out=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o|--output-last-message) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
echo delivered
[ -n "$out" ] && echo delivered > "$out"
exit 0
"#);
    let _path = lib_path(&path);
    let sessions = everett::registry::scan(72.0, true, None, "");
    let target = format!("local:codex/{}", card.session);
    let check = |eligible| {
        let page = everett::dashboard::render_with_authors(
            &sessions, std::slice::from_ref(&card), &sessions, Some(&card.agent), "", 72.0, 10.0,
        );
        let output = fixture.run_stdin(&["send", "presence", "--to", &target, "--dry-run"], "", &[("PATH", &path)]);
        assert_eq!(output.status.success(), eligible, "{output:?}");
        page
    };
    let execute = || fixture.run_stdin(
        &["send", "presence", "--to", &target], "", &[("PATH", &path)],
    );
    assert!(!check(false).contains("Copy ping command"));
    let result = execute();
    assert!(String::from_utf8_lossy(&result.stderr).contains("existing working directory"), "{result:?}");
    std::fs::create_dir(cwd).unwrap();
    let fresh = execute();
    assert_eq!(fresh.status.code(), Some(4), "{fresh:?}");
    assert!(!check(true).contains("Copy ping command"), "fresh transcript has no immediate ping");

    std::fs::File::options().write(true).open(transcript).unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(90)).unwrap();
    let page = check(true);
    let command = page.split_once("data-copy=\"").unwrap().1.split_once('"').unwrap().0
        .replace("&quot;", "\"");
    assert_eq!(command, format!(r#"everett send "Your message" --to {target}"#));
    let bin = std::path::Path::new(env!("CARGO_BIN_EXE_everett")).parent().unwrap();
    let copied = std::process::Command::new("/bin/sh").args(["-c", &command])
        .env_clear().current_dir(fixture.home())
        .env("HOME", fixture.home()).env("EVERETT_HOME", fixture.home())
        .env("PATH", format!("{}:{path}", bin.display())).output().unwrap();
    assert!(copied.status.success(), "{copied:?}");
    assert!(fixture.stdout(&copied).contains("delivered"), "{copied:?}");

    for (key, value, code, reason) in [
        ("CODEX_THREAD_ID", card.session.as_str(), 2, "calling session itself"),
        ("EVERETT_HOPS", "3", 7, "Hop limit reached"),
    ] {
        std::env::set_var(key, value);
        std::env::set_var("EVERETT_HOP_LIMIT", "on");
        let page = everett::dashboard::render_with_authors(
            &sessions, std::slice::from_ref(&card), &sessions, Some(&card.agent), "", 72.0, 10.0,
        );
        std::env::remove_var(key);
        std::env::remove_var("EVERETT_HOP_LIMIT");
        let output = fixture.run_stdin(
            &["send", "presence", "--to", &target], "",
            &[("PATH", &path), (key, value), ("EVERETT_HOP_LIMIT", "on")],
        );
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
        assert!(!page.contains("Copy ping command"), "{reason} must suppress the copy action");
    }

    std::fs::remove_file(fixture.home().join("bin/codex")).unwrap();
    assert!(!check(false).contains("Copy ping command"));
    let result = execute();
    assert!(String::from_utf8_lossy(&result.stderr).contains("codex` is not on PATH"), "{result:?}");
}

#[test]
fn authored_card_copies_inbox_command_for_hermes_chat() {
    let home = common::lib_home();
    let profile = home.dir.path().join(".hermes");
    std::fs::create_dir(&profile).unwrap();
    let db = rusqlite::Connection::open(profile.join("state.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT, started_at REAL, last_activity_at REAL);
         CREATE TABLE state_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         INSERT INTO state_meta VALUES ('db_file_generation', '1234567890ab4cde8f1234567890abcd');",
    ).unwrap();
    db.execute("INSERT INTO sessions VALUES ('telegram-session', 'telegram', ?1, ?1)", [everett::session::now()]).unwrap();
    let card = current_author_card("hermes", "telegram-session");
    let sessions = everett::adapters::hermes::scan(24.0);
    assert_eq!(sessions.len(), 1);
    let page = everett::dashboard::render_with_authors(
        &sessions, std::slice::from_ref(&card), &sessions, Some(&card.agent), "", 72.0, 10.0,
    );
    assert!(page.contains("everett send &quot;Your message&quot; --to local:hermes/telegram-session --mode inbox"));
    assert!(page.contains("Copy inbox command"));
    assert!(!page.contains("Copy ping command"));
}

#[test]
fn authored_card_omits_ping_for_attached_standalone_codex() {
    let home = common::lib_home();
    let fixture = common::Fixture { dir: home.dir };
    common::plant(&fixture, "codex.jsonl", ".codex/sessions/2026/09/20/session.jsonl");
    let card = current_author_card("codex", "x-1");
    fixture.write(".everett/inbox/live/x-1.json", &serde_json::json!({
        "pid": std::process::id(),
        "harness": "codex",
        "ts": everett::session::now(),
    }).to_string());
    let output = fixture.run_stdin(
        &["send", "Your message", "--to", "local:codex/x-1", "--dry-run"],
        "", &[("EVERETT_CODEX_QUEUE", "0")],
    );
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("ping fallback; not pinged"), "{output:?}");

    let sessions: Vec<Session> = fixture
        .ls_json()
        .into_iter()
        .map(|value| serde_json::from_value(value).unwrap())
        .collect();
    // The dashboard renders in-process while the fixture holds the environment lock.
    let queue = std::env::var_os("EVERETT_CODEX_QUEUE");
    std::env::set_var("EVERETT_CODEX_QUEUE", "0");
    let page = everett::dashboard::render_with_authors(
        &sessions,
        std::slice::from_ref(&card),
        &sessions,
        Some(&card.agent),
        "",
        72.0,
        10.0,
    );
    match queue {
        Some(value) => std::env::set_var("EVERETT_CODEX_QUEUE", value),
        None => std::env::remove_var("EVERETT_CODEX_QUEUE"),
    }
    assert!(page.contains("Session: x-1"));
    assert!(!page.contains("Copy ping command"));
}

#[test]
fn session_commands_include_the_lookback_and_external_mode() {
    let fx = common::lib_home();
    let fixture = common::Fixture { dir: fx.dir };
    let registration = fixture.run(&[
        "external", "add", "--id", "writer", "--harness", "openai-dot",
        "--device", "other/openai-dot/remote-writer",
    ]);
    assert!(registration.status.success(), "{registration:?}");
    let sessions = everett::registry::scan(168.0, false, None, "");
    let page = everett::dashboard::render(&sessions, 168.0, 1_000.0);
    let line = page.lines().find(|line| line.contains("Copy preview command")).unwrap();
    let command = line.split_once("data-copy=\"").unwrap().1.split_once('"').unwrap().0;
    assert!(command.contains("--to local:openai-dot/writer") && command.contains("--mode inbox"), "{command}");
    assert!(command.contains("--hours 168"), "{command}");
    assert!(command.contains("--dry-run"), "{command}");
    assert!(page.contains("another device"));
    assert!(fixture.stdout(&fixture.run(&["ls"])).contains("--to local:openai-dot/writer --mode inbox --dry-run"));
    let mut args = command.split_whitespace().skip_while(|s| *s != "--to").collect::<Vec<_>>();
    args.splice(..0, ["send", "Check", "--json"]);
    let result = fixture.run(&args);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap()["target"], "other/openai-dot/remote-writer");
}

#[test]
fn authored_external_card_copies_local_inbox_command() {
    let home = common::lib_home();
    let fixture = common::Fixture { dir: home.dir };
    let card = current_author_card("openai-dot", "external-inbox");
    let registered = fixture.run(&[
        "external", "add", "--id", &card.session, "--harness", &card.harness,
    ]);
    assert!(registered.status.success(), "{registered:?}");
    let sessions: Vec<Session> = fixture
        .ls_json()
        .into_iter()
        .map(|value| serde_json::from_value(value).unwrap())
        .collect();
    let page = everett::dashboard::render_with_authors(
        &sessions,
        std::slice::from_ref(&card),
        &sessions,
        Some(&card.agent),
        "",
        72.0,
        10.0,
    );
    let target = "local:openai-dot/external-inbox";
    let command = format!("everett send &quot;Your message&quot; --to {target} --mode inbox");
    assert!(page.contains(&format!(r#"<code>{command}</code><button type="button" data-copy="{command}">Copy inbox command</button>"#)));
    assert!(!page.contains("Copy ping command"));

    let output = fixture.run(&[
        "send", "Your message", "--to", target, "--mode", "inbox", "--json",
    ]);
    assert!(output.status.success(), "{output:?}");
    let receipt: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["session"]["id"], card.session);
    assert_eq!(receipt["session"]["harness"], card.harness);
    assert_eq!(receipt["mode"], "inbox");
    assert_eq!(receipt["queued"], true);
    assert!(fixture.home().join(".everett/inbox/external-inbox.jsonl").is_file());
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn request(port: u16, method: &str, path: &str, host: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

#[test]
fn dashboard_serves_local_sessions_without_mutating_stores() {
    let fixture = common::fixture();
    let transcript = common::plant(
        &fixture,
        "claude.jsonl",
        ".claude/projects/app/claude.jsonl",
    );
    let before = std::fs::read(&transcript).unwrap();
    let card = format!(
        "API: repair the login retry path\n\n{}\nEND-OF-FULL-CARD & <safe>",
        "Long card line\n".repeat(60)
    );
    fixture.write(".everett/cards/c-1.md", &card);
    let listed = fixture.run(&["ls", "--json"]);
    assert!(listed.status.success());
    let sessions: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert!(!sessions[0]["card"]
        .as_str()
        .unwrap()
        .contains("END-OF-FULL-CARD"));
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut command = common::fixture_command(&fixture.home());
    command
        .args(["dashboard", "--no-open", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = command.spawn().unwrap();
    let _dashboard = Dashboard(child);
    let host = format!("127.0.0.1:{port}");
    let mut ready = false;
    for _ in 0..100 {
        if request(port, "GET", "/healthz", &host).is_ok() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ready, "dashboard did not become ready");
    let page = request(port, "GET", "/", &host).unwrap();
    assert!(page.starts_with("HTTP/1.1 200"));
    assert!(page.contains("API: repair the login retry path"));
    assert!(page.contains("API: repair the login retry path\n\nLong card line\n"));
    assert!(page.contains("END-OF-FULL-CARD &amp; &lt;safe&gt;"));
    // Idle transcripts must not bring expired cards back to life on the dashboard.
    for (path, hours) in [(&transcript, 30), (&fixture.home().join(".everett/cards/c-1.md"), 32)] {
        std::fs::File::options().write(true).open(path).unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(hours * 3600)).unwrap();
    }
    let idle = request(port, "GET", "/", &host).unwrap();
    assert!(idle.contains("everett events --session c-1"));
    assert!(!idle.contains("END-OF-FULL-CARD"));
    assert!(!idle.contains("API: repair the login retry path"));
    assert_eq!(fixture.ls_json()[0]["card"], "");
    assert!(page.contains("Copy route command"));
    assert!(page.contains("everett events --session c-1"));
    assert!(page.contains("Claude Code"));
    assert!(page.contains("Content-Security-Policy:"));
    assert!(request(port, "POST", "/", &host)
        .unwrap()
        .starts_with("HTTP/1.1 405"));
    assert!(request(port, "GET", "/", "untrusted.example")
        .unwrap()
        .starts_with("HTTP/1.1 403"));
    assert!(request(port, "GET", "/missing", &host)
        .unwrap()
        .starts_with("HTTP/1.1 404"));
    assert_eq!(std::fs::read(transcript).unwrap(), before);
    assert_eq!(
        std::fs::read_to_string(fixture.home().join(".everett/cards/c-1.md")).unwrap(),
        card
    );
}

#[test]
fn dashboard_rejects_invalid_parameters() {
    let fixture = common::fixture();
    for args in [
        vec!["dashboard", "--port", "0", "--no-open"],
        vec!["--hours", "NaN", "dashboard", "--no-open"],
    ] {
        let output = fixture.run(&args);
        assert_eq!(output.status.code(), Some(2));
    }
}

#[test]
fn remote_card_omits_inbox_command_when_caller_has_no_hops_left() {
    let _home = common::lib_home();
    let card = current_author_card("codex", "remote-session");
    std::env::set_var("EVERETT_HOPS", "3");
    std::env::set_var("EVERETT_HOP_LIMIT", "on");
    let page = everett::dashboard::render_with_authors(&[], &[card], &[], Some("other-device"), "", 72.0, 10.0);
    std::env::remove_var("EVERETT_HOPS");
    std::env::remove_var("EVERETT_HOP_LIMIT");
    assert!(page.contains("Session: remote-session"));
    assert!(!page.contains("Copy inbox command"));
}

#[test]
fn remote_hermes_author_card_requires_registered_address() {
    let card = current_author_card("hermes", "remote-session");
    let fixture = common::fixture();
    common::native_mcp_account(&fixture.home());

    let output = fixture.run(&[
        "send", "Your message", "--to", &card.target, "--mode", "inbox", "--dry-run",
    ]);
    let _home = common::lib_home();
    let page = everett::dashboard::render_with_authors(
        &[], &[card], &[], Some("other-device"), "", 72.0, 10.0,
    );
    assert!(page.contains("Session: remote-session"));
    assert!(!page.contains("Copy inbox command"), "A bare remote Hermes target cannot queue an inbox message");
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("registered inbox address"));
}
