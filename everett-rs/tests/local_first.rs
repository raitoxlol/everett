//! The local stdio MCP is local-first: only operations that need Cloudflare
//! account state ask for one.

mod common;

use common::{fixture, plant, Fixture};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl Server {
    /// No credential is created: whatever the fixture holds is what the server sees.
    fn start(fx: &Fixture, session: &str, env: &[(&str, &str)]) -> Self {
        let mut command = common::fixture_command(&fx.home());
        command
            .arg("mcp")
            .env("EVERETT_SESSION_ID", session)
            .env("EVERETT_HARNESS_NAME", "claude")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child = command.spawn().unwrap();
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self { child, stdin, stdout, next_id: 0 }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":self.next_id,"method":method,"params":params})).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        assert_ne!(self.stdout.read_line(&mut line).unwrap(), 0, "server closed during {method}");
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], self.next_id, "{response}");
        response
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request("tools/call", json!({"name":name,"arguments":arguments}));
        assert!(response.get("result").is_some(), "{name}: {response}");
        response["result"].clone()
    }

    /// A successful call's structured data.
    fn ok(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.call(name, arguments);
        assert_eq!(result["isError"], false, "{name}: {result}");
        result["structuredContent"].clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

/// Two local Claude sessions: `c-1` receives, `sender-a` asks.
fn sessions() -> Fixture {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/-work-app/c-1.jsonl");
    common::claude_inbox_owner(&fx.home(), "sender-a");
    fx
}

fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap_or("")
}

/// A loopback account service that counts requests and answers each with `status`.
fn account_service(status: u16) -> (String, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            counted.fetch_add(1, Ordering::SeqCst);
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let _ = write!(stream, "HTTP/1.1 {status} X\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
        }
    });
    (url, hits)
}

fn credential(fx: &Fixture, issuer: &str, expires_at: u64) {
    use std::os::unix::fs::PermissionsExt;
    let path = fx.write(
        ".everett/cloudflare-auth.json",
        &json!({
            "issuer":issuer, "owner":"fixture-owner", "agent_id":"fixture-agent",
            "device_name":"Fixture", "token":format!("evt_{}", "a".repeat(64)), "expires_at":expires_at
        })
        .to_string(),
    );
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn assert_local_surface(fx: &Fixture) {
    let mut asker = Server::start(fx, "sender-a", &[]);
    let init = asker.request("initialize", json!({"protocolVersion":"2025-06-18"}));
    assert_eq!(init["result"]["serverInfo"]["name"], "everett");
    let listed = asker.request("tools/list", json!({}));
    assert!(listed["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "everett_ls"));

    let ls = asker.ok("everett_ls", json!({}));
    assert!(ls["sessions"].as_array().unwrap().iter().any(|s| s["id"] == "c-1"), "{ls}");
    asker.ok("everett_search", json!({"query":"login bug"}));
    asker.ok("everett_route", json!({"text":"fix the login bug","router":"local"}));
    asker.ok("everett_directory", json!({"ids":["c-1"]}));
    asker.ok("everett_peers", json!({}));
    asker.ok("everett_card", json!({"what":"asking","state":"testing","next":"done"}));
    assert!(fx.home().join(".everett/cards/sender-a.md").is_file());
    asker.ok("everett_learn", json!({"fact":"local-first fixtures need no account","scope":"global"}));
    asker.ok("everett_core", json!({}));
    let recalled = asker.ok("everett_recall", json!({"query":"local-first fixtures"}));
    assert!(recalled.to_string().contains("need no account"), "{recalled}");
    asker.ok("everett_skill", json!({"action":"list"}));
    asker.ok("everett_tasks", json!({"action":"add","title":"offline task"}));
    asker.ok("everett_event", json!({"kind":"info","message":"offline event"}));
    asker.ok("everett_subscribe", json!({"target":"*"}));
    asker.ok("everett_control", json!({"action":"capabilities"}));
    asker.ok("everett_agent_relay", json!({"action":"diagnose"}));

    let sent = asker.ok("everett_send", json!({"to":"c-1","text":"local request","mode":"inbox"}));
    let id = sent["message_id"].as_str().unwrap().to_string();
    let mut worker = Server::start(fx, "c-1", &[]);
    let inbox = worker.ok("everett_inbox", json!({}));
    assert!(inbox["messages"].as_array().unwrap().iter().any(|m| m["id"] == id.as_str()), "{inbox}");
    worker.ok("everett_send", json!({"reply_to":id,"text":"local reply"}));
    let status = asker.ok("everett_status", json!({"message_id":id}));
    assert!(status.to_string().contains("local reply"), "{status}");
    let history = asker.ok("everett_sent", json!({}));
    assert!(history.to_string().contains(&id), "{history}");
    // Retry stays a local operation; it fails on its own terms, never on sign-in.
    let retry = asker.call("everett_retry", json!({"message_id":id}));
    assert!(!text(&retry).contains("everett account login"), "{retry}");
}

#[test]
fn signed_out_local_tools_work() {
    let fx = sessions();
    assert_local_surface(&fx);
    let mut server = Server::start(&fx, "sender-a", &[]);
    let who = server.ok("everett_whoami", json!({}));
    assert_eq!(who["session_id"], "sender-a", "{who}");
    assert_eq!(who["identity"]["session"]["id"], "sender-a", "{who}");
    assert_eq!(who["identity"]["session"]["provenance"], "launcher_binding", "{who}");
    assert_eq!(who["identity"]["account"]["status"], "signed_out", "{who}");
    assert_ne!(who["identity"]["client"]["status"], "verified", "{who}");
    assert!(!fx.home().join(".everett/cloudflare-auth.json").exists());
}

#[test]
fn signed_out_prompts_work_and_guidance_does_not_demand_sign_in() {
    let fx = sessions();
    fx.write(
        ".claude/skills/offline-demo/SKILL.md",
        "---\nname: offline-demo\ndescription: local playbook\n---\nDo the local thing.\n",
    );
    let mut server = Server::start(&fx, "sender-a", &[]);
    let init = server.request("initialize", json!({"protocolVersion":"2025-06-18"}));
    let instructions = init["result"]["instructions"].as_str().unwrap();
    assert!(!instructions.contains("to enable tools"), "{instructions}");
    assert!(instructions.contains("work signed out"), "{instructions}");
    assert!(instructions.contains("everett account login"), "{instructions}");
    let prompts = server.request("prompts/list", json!({}));
    assert!(prompts["result"]["prompts"].as_array().is_some_and(|p| p.iter().any(|p| p["name"] == "offline-demo")), "{prompts}");
    let prompt = server.request("prompts/get", json!({"name":"offline-demo"}));
    assert!(prompt.to_string().contains("Do the local thing."), "{prompt}");
}

#[test]
fn unverifiable_and_expired_credentials_neither_block_local_tools_nor_claim_verification() {
    for (issuer, expires_at, reason) in [
        // Offline: nothing listens here.
        ("http://127.0.0.1:1", u64::MAX, "Cannot verify"),
        ("http://127.0.0.1:1", 1, "expired"),
    ] {
        let fx = sessions();
        credential(&fx, issuer, expires_at);
        let saved = std::fs::read(fx.home().join(".everett/cloudflare-auth.json")).unwrap();
        assert_local_surface(&fx);
        let mut server = Server::start(&fx, "sender-a", &[]);
        let who = server.ok("everett_whoami", json!({}));
        let account = &who["identity"]["account"];
        assert_eq!(account["status"], "unverified", "{who}");
        assert!(account["reason"].as_str().unwrap().contains(reason), "{who}");
        assert_eq!(account["issuer"], Value::Null, "{who}");
        assert_ne!(who["identity"]["client"]["status"], "verified", "{who}");
        assert_eq!(std::fs::read(fx.home().join(".everett/cloudflare-auth.json")).unwrap(), saved);
    }

    let fx = sessions();
    fx.write(".everett/cloudflare-auth.json", "not json");
    let mut server = Server::start(&fx, "sender-a", &[]);
    server.ok("everett_ls", json!({}));
    let who = server.ok("everett_whoami", json!({}));
    assert_eq!(who["identity"]["account"]["status"], "unverified", "{who}");
}

#[test]
fn local_tools_never_contact_the_account_service() {
    let fx = sessions();
    let (issuer, hits) = account_service(503);
    credential(&fx, &issuer, u64::MAX);
    assert_local_surface(&fx);
    assert_eq!(hits.load(Ordering::SeqCst), 0, "a local tool called the account service");
    let mut server = Server::start(&fx, "sender-a", &[]);
    server.ok("everett_whoami", json!({}));
    assert_eq!(hits.load(Ordering::SeqCst), 1, "whoami verifies the account exactly once");
}

/// Every Cloudflare-backed MCP operation, with the action name it must report.
fn cloudflare_calls() -> Vec<(&'static str, Value, &'static str)> {
    let relay = |action: &str| json!({"action":action,"id":"device-1","fingerprint":"a".repeat(64)});
    vec![
        ("everett_agent_relay", relay("identity"), "relay identity"),
        ("everett_agent_relay", relay("register"), "relay register"),
        ("everett_agent_relay", relay("directory"), "relay directory"),
        ("everett_agent_relay", relay("devices"), "relay devices"),
        ("everett_agent_relay", relay("authors"), "relay authors"),
        ("everett_agent_relay", relay("names"), "relay names"),
        ("everett_agent_relay", relay("expose"), "relay expose"),
        ("everett_agent_relay", relay("withdraw"), "relay withdraw"),
        ("everett_agent_relay", relay("pair"), "relay pair"),
        ("everett_agent_relay", relay("credentials"), "relay credentials"),
        ("everett_agent_relay", relay("memberships"), "relay memberships"),
        ("everett_agent_relay", relay("revoke-agent"), "relay revoke-agent"),
        ("everett_agent_relay", relay("revoke-credential"), "relay revoke-credential"),
        ("everett_agent_relay", relay("revoke-membership"), "relay revoke-membership"),
        ("everett_agent_send", json!({"agent":"device-1","harness":"claude","session":"s","text":"hi","idempotency_key":"k"}), "relay send"),
        ("everett_agent_status", json!({"message_id":"m-1"}), "relay status"),
        ("everett_send", json!({"to":"team@example","text":"hi","mode":"inbox"}), "relay send"),
        ("everett_send", json!({"to":"id:device-1/claude/s","text":"hi","mode":"inbox"}), "relay send"),
        ("everett_send", json!({"to":"laptop/claude/s","text":"hi","mode":"inbox"}), "relay send"),
    ]
}

fn assert_cloudflare_gated(fx: &Fixture, code: &str, needle: &str) {
    let mut server = Server::start(fx, "sender-a", &[]);
    for (tool, arguments, action) in cloudflare_calls() {
        let result = server.call(tool, arguments.clone());
        assert_eq!(result["isError"], true, "{tool} {arguments}: {result}");
        assert_eq!(result["structuredContent"]["code"], code, "{tool} {arguments}: {result}");
        assert_eq!(result["structuredContent"]["action"], action, "{tool} {arguments}: {result}");
        for part in [needle, action, "everett account login"] {
            assert!(text(&result).contains(part), "{tool} {arguments} lacks {part:?}: {result}");
        }
    }
    let broadcast = server.ok("everett_broadcast", json!({"targets":["team@example","c-1"],"text":"hi","mode":"inbox"}));
    assert_eq!(broadcast["failed"], 1, "{broadcast}");
    assert_eq!(broadcast["sent"], 1, "{broadcast}");
    assert_eq!(broadcast["results"][0]["code"], code, "{broadcast}");
    assert!(!fx.home().join(".everett/relay-cloudflare").exists(), "a gated call left relay state");
}

#[test]
fn signed_out_cloudflare_operations_fail_by_name_without_side_effects() {
    let fx = sessions();
    assert_cloudflare_gated(&fx, "account_required", "sign");
}

#[test]
fn unverifiable_account_keeps_cloudflare_operations_gated() {
    let fx = sessions();
    let (issuer, _) = account_service(503);
    credential(&fx, &issuer, u64::MAX);
    assert_cloudflare_gated(&fx, "account_unverified", "Cannot verify");

    let fx = sessions();
    credential(&fx, "http://127.0.0.1:1", 1);
    assert_cloudflare_gated(&fx, "account_unverified", "expired");
}

/// A reply to a relayed message is staged for the relay, so it must not report
/// a local success without a verified account.
#[test]
fn reply_to_a_relayed_message_is_not_downgraded_to_a_local_success() {
    for signed_in in [false, true] {
        let fx = sessions();
        let mut asker = Server::start(&fx, "sender-a", &[]);
        let sent = asker.ok("everett_send", json!({"to":"c-1","text":"from elsewhere","mode":"inbox"}));
        let id = sent["message_id"].as_str().unwrap().to_string();
        let path = fx.home().join(".everett/inbox/c-1.jsonl");
        let relayed: String = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| {
                let mut row: Value = serde_json::from_str(line).unwrap();
                row["relay_device"] = json!("device-1");
                row.to_string() + "\n"
            })
            .collect();
        std::fs::write(&path, relayed).unwrap();
        if signed_in {
            credential(&fx, "http://127.0.0.1:1", u64::MAX);
        }
        let before = std::fs::read(fx.home().join(".everett/inbox/sender-a.jsonl")).ok();
        let mut worker = Server::start(&fx, "c-1", &[]);
        let reply = worker.call("everett_send", json!({"reply_to":id,"text":"answer"}));
        assert_eq!(reply["isError"], true, "{reply}");
        let code = if signed_in { "account_unverified" } else { "account_required" };
        assert_eq!(reply["structuredContent"]["code"], code, "{reply}");
        assert_eq!(reply["structuredContent"]["action"], "relay reply", "{reply}");
        assert_eq!(std::fs::read(fx.home().join(".everett/inbox/sender-a.jsonl")).ok(), before);
        assert!(!fx.home().join(".everett/relay-cloudflare").exists());
    }
}


#[test]
fn an_unknown_ssh_peer_name_points_at_peer_list() {
    let fx = sessions();
    let mut server = Server::start(&fx, "sender-a", &[]);
    let result = server.call(
        "everett_send",
        json!({"to":"laptop/claude/s","text":"hi","mode":"inbox"}),
    );
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(result["structuredContent"]["code"], "account_required", "{result}");
    assert!(text(&result).contains("everett connect peer list"), "{result}");
}

#[test]
fn configured_ssh_peers_need_no_account() {
    let fx = sessions();
    fx.write(
        ".everett/peer/buildbox.json",
        &json!({"address":"buildbox.invalid","port":22,"device_id":"d","host_fingerprint":"SHA256:none"}).to_string(),
    );
    let mut server = Server::start(&fx, "sender-a", &[]);
    let peers = server.ok("everett_peers", json!({}));
    assert!(peers.to_string().contains("buildbox"), "{peers}");
    for (tool, arguments) in [
        ("everett_peers", json!({"action":"sessions","peer":"buildbox"})),
        ("everett_send", json!({"to":"buildbox/claude/s","text":"hi","mode":"inbox"})),
    ] {
        // The fixture host cannot be reached; the failure must come from SSH, not sign-in.
        let result = server.call(tool, arguments);
        assert_eq!(result["isError"], true, "{result}");
        assert!(!text(&result).contains("everett account login"), "{result}");
        assert_eq!(result["structuredContent"]["code"], Value::Null, "{result}");
    }
}

#[test]
fn gateway_bound_servers_keep_requiring_a_verified_account() {
    for binding in ["EVERETT_GATEWAY_WORKER", "EVERETT_GATEWAY_EXACT_IDS", "EVERETT_GATEWAY_OWNER_AGENT"] {
        let fx = sessions();
        let mut server = Server::start(&fx, "sender-a", &[(binding, "1")]);
        let result = server.call("everett_ls", json!({}));
        assert_eq!(result["isError"], true, "{binding}: {result}");
        assert!(text(&result).contains("everett account login"), "{binding}: {result}");
        let prompts = server.request("prompts/list", json!({}));
        assert!(prompts.get("error").is_some(), "{binding}: {prompts}");
    }
}

fn cli(home: &std::path::Path, args: &[&str]) -> String {
    let output = common::fixture_command(home).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn advanced_actions_are_reachable_from_their_groups() {
    let home = tempfile::tempdir().unwrap();
    for (group, action) in [
        ("setup", "doctor"), ("ls", "read"), ("inbox", "reply"),
        ("events", "post"), ("memory", "recall"), ("account", "devices"),
        ("connect", "access"),
    ] {
        let help = cli(home.path(), &[group, "--help"]);
        assert!(help.lines().any(|l| l.split_whitespace().next() == Some(action)), "{help}");
        let usage = cli(home.path(), &[group, action, "--help"]);
        assert!(usage.contains(&format!("Usage: everett {group} {action}")), "{usage}");
    }
}

#[test]
fn legacy_commands_resolve_to_the_same_help_as_their_replacements() {
    let home = tempfile::tempdir().unwrap();
    for (old, new) in [
        ("onboard", "setup"), ("install-hooks", "setup hooks"), ("install-mcp", "setup mcp"),
        ("control read", "ls read"), ("route", "ls route"), ("event", "events post"),
        ("sent", "status"), ("retry", "status"), ("reply", "inbox reply"),
        ("learn", "memory learn"), ("identity diagnose", "account diagnose"),
        ("relay devices", "account devices"), ("proof wake", "setup wake"),
        ("mcp", "connect mcp"), ("peer serve", "connect peer serve"),
    ] {
        let help = |path: &str| {
            let mut args: Vec<_> = path.split_whitespace().collect();
            args.push("--help");
            cli(home.path(), &args)
        };
        assert_eq!(help(old), help(new), "{old}");
    }
}

#[test]
fn invalid_action_combinations_fail_before_dispatch() {
    let fx = fixture();
    for args in [
        &["status", "--peer", "remote"][..],
        &["status", "--peer", "remote", "id", "--retry"],
        &["status", "--peer", "remote", "--to", "other", "id"],
        &["status", "--retry"], &["status", "id", "--to", "dest"],
        &["inbox", "--peek", "reply", "id", "answer"], &["setup", "--yes", "uninstall"],
        &["sent", "--retry", "id"], &["relay", "devices", "revoke", "id"],
        &["account", "devices", "--names", "revoke", "id"],
        &["onboard", "uninstall", "--apply"],
    ] {
        let output = fx.run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?} {output:?}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn an_empty_listing_says_what_to_do_next() {
    let home = tempfile::tempdir().unwrap();
    let listing = cli(home.path(), &["ls"]);
    assert!(listing.starts_with("no sessions\n"), "{listing}");
    assert!(listing.contains("`everett setup doctor`"), "{listing}");
    assert!(listing.contains("`everett ls --hours 168`"), "{listing}");
    assert!(listing.lines().count() <= 2, "{listing}");
    // The suggested command must parse, and machine output stays unchanged.
    cli(home.path(), &["ls", "--hours", "168"]);
    assert_eq!(cli(home.path(), &["ls", "--json"]).trim(), "[]");
}
