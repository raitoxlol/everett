//! End-to-end journey over a temp HOME: send/route/inbox/core coverage ported
//! from the retired Python suite (release_journey.rs is the packaged-binary twin).

mod common;

use common::{fixture, plant};
use serde_json::{json, Value};

fn parse(out: &std::process::Output) -> Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("not json: {}\n{}", e, stdout))
}

fn fixture_with_session() -> common::Fixture {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/app/claude.jsonl");
    fx
}

#[test]
fn ls_empty_home() {
    let fx = fixture();
    let out = fx.run(&["ls"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("no sessions"));
}

#[test]
fn ls_identical_descriptions_have_copyable_exact_targets() {
    let fx = fixture();
    let ids = ["11111111-1111-4111-8111-000000000001", "11111111-1111-4111-8111-000000000002"];
    for id in ids {
        fx.write(&format!(".claude/projects/app/{id}.jsonl"), &common::jsonl(&[json!({
            "type": "user", "sessionId": id, "cwd": "/work/dashboard",
            "message": {"role":"user","content":"check the upload retry cap".repeat(8)}
        })]));
    }
    let listing = fx.stdout(&fx.run(&["ls"]));
    let targets: Vec<_> = listing.split_whitespace().filter(|s| s.starts_with("local:")).collect();
    assert_eq!(targets.len(), 2, "{listing}");
    let ambiguous = fx.run(&["send", "Check", "--to", "dashboard", "--dry-run"]);
    assert_eq!(ambiguous.status.code(), Some(2));
    let choices = String::from_utf8_lossy(&ambiguous.stderr);
    for id in ids {
        let target = format!("local:claude/{id}");
        assert!(targets.contains(&target.as_str()), "{listing}");
        assert!(choices.contains(&format!("--to {target}")), "{choices}");
        let preview = fx.run(&["send", "Check", "--to", &target, "--dry-run", "--mode", "inbox", "--json"]);
        assert!(preview.status.success(), "{preview:?}");
        assert_eq!(parse(&preview)["session"]["id"], id);
        assert!(!fx.home().join(format!(".everett/inbox/{id}.jsonl")).exists());
    }
    let rows = fx.ls_json();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.get("target").is_none()));
    let results = common::mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "sender")], &[
        ("everett_send", json!({"to":"local:claude/11111111","text":"incomplete","mode":"inbox"})),
        ("everett_send", json!({"to":targets[1],"text":"Check","mode":"inbox"})),
    ]);
    assert_eq!(results[0]["isError"], true);
    assert_eq!(results[1]["isError"], false, "{results:?}");
    assert_eq!(common::tool_json(&results[1])["session"]["id"], targets[1].split_once('/').unwrap().1);
}

#[cfg(unix)]
#[test]
fn missing_qualified_target_does_not_probe_unrelated_processes() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture_with_session();
    let ps = fx.write("bin/ps", "#!/bin/sh\necho probe >> \"$HOME/probes\"\n");
    std::fs::set_permissions(ps, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", fx.home().join("bin").display(), common::HERMETIC_PATH);
    let preview = |target| fx.run_stdin(&[
        "send", "Check", "--to", target, "--mode", "inbox", "--dry-run", "--json",
    ], "", &[("PATH", &path)]);
    let missing = preview("local:claude/c");
    assert_eq!(missing.status.code(), Some(2), "{missing:?}");
    assert!(!fx.home().join("probes").exists());
    let found = preview("local:claude/c-1");
    assert!(found.status.success(), "{found:?}");
    assert_eq!(parse(&found)["session"]["id"], "c-1");
    assert_eq!(std::fs::read_to_string(fx.home().join("probes")).unwrap(), "probe\n");
}

#[test]
fn ls_fits_wide_text_and_never_suggests_a_malformed_destination() {
    let fx = fixture();
    for id in ["invalid id", "valid"] {
        fx.write(&format!(".claude/projects/app/{id}.jsonl"), &common::jsonl(&[json!({
            "type": "user", "sessionId": id, "cwd": "/work/日本語",
            "message": {"role": "user", "content": "見積もりの確認".repeat(22)}
        })]));
    }
    let listing = fx.stdout(&fx.run(&["ls"]));
    assert!(listing.contains("--to local:claude/valid"), "{listing}");
    assert!(listing.contains("確認") && listing.contains('…'), "{listing}");
    for line in listing.lines() {
        assert!(ratatui::text::Line::from(line).width() <= 100, "{line}");
    }
    let out = fx.run(&["send", "Check", "--to", "日本語", "--dry-run"]);
    assert_eq!(out.status.code(), Some(2));
    let choices = String::from_utf8_lossy(&out.stderr);
    assert!(choices.contains("--to local:claude/valid"), "{choices}");
    assert!(!choices.contains("--to local:claude/invalid"), "{choices}");
}

#[test]
fn command_help_explains_the_local_fallback_and_remote_consent() {
    let fx = fixture();
    let help = fx.stdout(&fx.run(&["send", "--help"]));
    assert!(help.contains("local inbox") && help.contains("remote") && help.contains("--mode inbox"), "{help}");
    assert!(!help.contains("legacy queue"));
    assert!(fx.stdout(&fx.run(&["ls", "--help"])).contains("--to"));
}

#[test]
fn ls_names_the_project_behind_a_worktree() {
    let fx = fixture();
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude.jsonl"),
    )
    .unwrap();
    fx.write(
        ".claude/projects/app/c-1.jsonl",
        &src.replace("/work/app", "/work/.t3/worktrees/everett/t3-1"),
    );
    let out = fx.run(&["ls"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("everett"), "{text}");
    assert!(!text.contains("t3-1"), "{text}");
}

#[test]
fn route_local_picks_matching_session() {
    let fx = fixture_with_session();
    let out = fx.run(&["route", "add tests to the login bug fix", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let r = parse(&out);
    assert_eq!(r["decision"], "SESSION", "{r}");
    assert_eq!(r["session"]["id"], "c-1");
    assert!(r["command"]
        .as_str()
        .unwrap()
        .contains("claude --resume c-1"));
    assert_eq!(r["router"], "local");
}

fn write_claude_session(fx: &common::Fixture, id: &str, requests: &[&str], title: Option<&str>) {
    write_claude_session_in(fx, id, requests, title, &fx.home());
}

fn write_claude_session_in(
    fx: &common::Fixture, id: &str, requests: &[&str], title: Option<&str>, cwd: &std::path::Path,
) {
    let mut rows: Vec<Value> = requests
        .iter()
        .map(|request| {
            json!({"type": "user", "sessionId": id, "cwd": cwd,
                "message": {"role": "user", "content": request}})
        })
        .collect();
    if let Some(title) = title {
        rows.push(json!({"type": "ai-title", "sessionId": id, "aiTitle": title}));
    }
    fx.write(&format!(".claude/projects/app/{id}.jsonl"), &common::jsonl(&rows));
}

fn cli_mcp_route(fx: &common::Fixture, query: &str) -> [Value; 2] {
    let cli = parse(&fx.run(&["route", query, "--router", "local", "--json"]));
    let mcp = common::mcp_calls(
        fx, &[], &[], &[("everett_route", json!({"text": query, "router": "local"}))],
    );
    [cli, common::tool_json(&mcp[0])]
}

fn assert_cli_mcp_route(
    fx: &common::Fixture, query: &str, decision: &str, confidence: f64, recipient: Option<&str>,
) {
    let [cli, mcp] = cli_mcp_route(fx, query);
    let outcome = |route: &Value| (
        route["decision"].clone(), route["confidence"].clone(), route["session"]["id"].clone(),
    );
    let expected = (json!(decision), json!(confidence), json!(recipient));
    assert_eq!([outcome(&cli), outcome(&mcp)], [expected.clone(), expected], "CLI {cli}\nMCP {mcp}");
}

fn fixture_with_titled_session() -> common::Fixture {
    let fx = fixture();
    write_claude_session(
        &fx,
        "c-1",
        &["Investigate the zirconium alert", "Add another test"],
        Some("Telemetry maintenance"),
    );
    fx
}

#[test]
fn cli_routes_by_first_request_of_titled_session() {
    let fx = fixture_with_titled_session();
    let out = fx.run(&["route", "zirconium", "--router", "local", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let route = parse(&out);
    assert_eq!(route["decision"], "SESSION", "{route}");
    assert_eq!(route["session"]["id"], "c-1");
    assert_eq!(route["session"]["title"], "Telemetry maintenance");
}

#[test]
fn mcp_routes_by_first_request_of_titled_session() {
    let fx = fixture_with_titled_session();
    let results = common::mcp_calls(
        &fx,
        &[],
        &[],
        &[("everett_route", json!({"text": "zirconium", "router": "local"}))],
    );
    let route = common::tool_json(&results[0]);
    assert_eq!(route["decision"], "SESSION", "{route}");
    assert_eq!(route["session"]["id"], "c-1");
    assert_eq!(route["session"]["title"], "Telemetry maintenance");
}

#[test]
fn cli_route_keeps_recipient_with_unrelated_opening_request() {
    let fx = fixture();
    write_claude_session(&fx, "c-1", &["the"], Some("zirconium hafnium"));
    write_claude_session(&fx, "c-2", &["the"], Some("zirconium telemetry dashboard"));
    let args = ["route", "zirconium hafnium", "--router", "local", "--json"];

    let baseline = parse(&fx.run(&args));
    assert_eq!(baseline["decision"], "SESSION", "{baseline}");
    assert_eq!(baseline["session"]["id"], "c-1");

    write_claude_session(
        &fx,
        "c-1",
        &["Review dashboard networking storage imports accounts reports queries settings notifications", "the"],
        Some("zirconium hafnium"),
    );
    let route = parse(&fx.run(&args));
    assert_eq!(route["decision"], "SESSION", "{route}");
    assert_eq!(route["session"]["id"], "c-1", "{route}");
    assert_eq!(route["confidence"], baseline["confidence"]);
}

#[test]
fn cli_route_stays_ambiguous_when_opening_repeats_normalized_title() {
    let fx = fixture();
    for id in ["c-1", "c-2"] {
        write_claude_session(&fx, id, &["Zirconium", "the"], Some("Zirconium"));
    }
    let args = ["route", "zirconium", "--router", "local", "--json"];
    let baseline = parse(&fx.run(&args));
    assert_eq!(baseline["decision"], "ASK", "{baseline}");
    assert_eq!(baseline["confidence"], 0.55);

    write_claude_session(&fx, "c-1", &["zirconium", "the"], Some("Zirconium"));
    let route = parse(&fx.run(&args));
    assert_eq!(route["decision"], "ASK", "{route}");
    assert_eq!(route["confidence"], baseline["confidence"]);
}

#[test]
fn cli_route_stays_ambiguous_when_a_common_title_term_moves_to_opening() {
    let fx = fixture();
    for id in ["c-1", "c-2", "c-3"] {
        write_claude_session(&fx, id, &["maintenance", "the"], Some("Zirconium"));
    }
    let args = ["route", "zirconium", "--router", "local", "--json"];
    let baseline = parse(&fx.run(&args));
    assert_eq!(baseline["decision"], "ASK", "{baseline}");
    assert_eq!(baseline["confidence"], 0.55);

    write_claude_session(
        &fx,
        "c-1",
        &["zirconium maintenance", "the"],
        Some("Telemetry"),
    );
    let route = parse(&fx.run(&args));
    assert_eq!(route["decision"], "ASK", "{route}");
    assert_eq!(route["confidence"], baseline["confidence"]);
}

#[test]
fn cli_route_stays_ambiguous_when_title_repeats_unrelated_opening_terms() {
    let fx = fixture();
    let opening = ["zirconium telemetry storage imports reports", "the"];
    write_claude_session(&fx, "c-1", &opening, Some("Review maintenance planning notes"));
    write_claude_session(
        &fx,
        "c-2",
        &["zirconium accounts queries settings alerts notifications", "the"],
        Some("Review pending changes in desktop dashboard modules"),
    );
    let args = ["route", "zirconium", "--router", "local", "--json"];
    let baseline = parse(&fx.run(&args));
    assert_eq!(baseline["decision"], "ASK", "{baseline}");
    assert_eq!(baseline["confidence"], 0.55);

    write_claude_session(&fx, "c-1", &opening, Some("Telemetry storage imports reports"));
    let route = parse(&fx.run(&args));
    assert_eq!(route["decision"], "ASK", "{route}");
    assert_eq!(route["confidence"], baseline["confidence"], "{route}");
}

#[test]
fn cli_route_stays_ambiguous_when_title_adds_opening_match() {
    let fx = fixture();
    let opening = ["zirconium", "the"];
    for id in ["c-1", "c-2"] {
        write_claude_session(
            &fx,
            id,
            &opening,
            Some("Maintenance dashboard provisioning"),
        );
    }
    let args = ["route", "zirconium", "--router", "local", "--json"];
    let baseline = parse(&fx.run(&args));
    assert_eq!(baseline["decision"], "ASK", "{baseline}");
    assert_eq!(baseline["confidence"], 0.55);

    write_claude_session(
        &fx,
        "c-1",
        &opening,
        Some("Zirconium dashboard provisioning"),
    );
    let route = parse(&fx.run(&args));
    assert_eq!(route["decision"], "ASK", "{route}");
    assert_eq!(route["confidence"], baseline["confidence"], "{route}");
}

#[test]
fn cli_route_keeps_the_dedicated_recipient_when_another_title_shortens_its_opening() {
    let fx = fixture();
    write_claude_session(
        &fx,
        "retention",
        &["Audit zirconium retention", "the"],
        Some("Investigate zirconium"),
    );
    let opening = ["Compare zirconium retention screenshot", "Review charts"];
    let args = ["route", "zirconium retention", "--router", "local", "--json"];

    for title in [
        Some("Compare zirconium retention screenshot"),
        Some("Compare zirconium retention"),
        Some("Retention zirconium compare retention"),
        Some("Zirconium retention"),
        None,
    ] {
        write_claude_session(&fx, "dashboard", &opening, title);
        let route = parse(&fx.run(&args));
        assert_eq!(route["session"]["id"], "retention", "title={title:?}: {route}");
        assert_eq!(route["decision"], "SESSION", "title={title:?}: {route}");
    }
}

#[test]
fn regenerating_an_auto_card_keeps_tied_sessions_ambiguous() {
    let fx = fixture();
    for id in ["c-1", "c-2"] {
        write_claude_session(&fx, id, &["zirconium hafnium"], Some("Audit zirconium hafnium"));
    }
    let query = "zirconium hafnium";
    let args = ["route", query, "--router", "local", "--json"];
    let baseline = parse(&fx.run(&args));
    assert_eq!(baseline["decision"], "ASK", "{baseline}");
    assert_eq!(baseline["confidence"], 0.55);

    let card = fx.write(".everett/cards/c-1.md", "<!-- everett:auto -->\n");
    let regenerated = fx.run(&["cards", "--regenerate-auto"]);
    assert!(regenerated.status.success(), "{regenerated:?}");
    let body = std::fs::read_to_string(card).unwrap();
    assert!(body.contains("What: zirconium hafnium\nState: zirconium hafnium"), "{body}");

    let route = parse(&fx.run(&args));
    assert_eq!(route["decision"], "ASK", "{route}");
    assert_eq!(route["confidence"], baseline["confidence"]);
    let results = common::mcp_calls(
        &fx, &[], &[], &[("everett_route", json!({"text": query, "router": "local"}))],
    );
    let route = common::tool_json(&results[0]);
    assert_eq!(route["decision"], "ASK", "{route}");
    assert_eq!(route["confidence"], baseline["confidence"]);

    fx.write(".everett/cards/c-1.md", "Review zirconium hafnium\n");
    let agent = parse(&fx.run(&args));
    assert_eq!(agent["session"]["id"], "c-1", "{agent}");
    assert_eq!(agent["confidence"], 0.70);
}

#[test]
fn route_deduplicates_reordered_requests_across_the_display_cutoff() {
    let fx = fixture();
    let alpha = " alpha".repeat(40);
    let beta = " beta".repeat(40);
    let opening = format!("zirconium{alpha}{beta}");
    let reordered = format!("zirconium{beta}{alpha}");
    for id in ["c-1", "c-2"] {
        write_claude_session(&fx, id, &[&opening, &opening], None);
    }
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);
    assert_cli_mcp_route(&fx, "beta", "NEW", 0.72, None);

    write_claude_session(&fx, "c-1", &[&opening, &reordered], None);
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);

    write_claude_session(&fx, "c-1", &[&opening, &opening], Some(&reordered));
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);
    assert_cli_mcp_route(&fx, "beta", "SESSION", 0.99, Some("c-1"));

    // Each of these sources has two non-query terms in its full text.
    let broad_latest = format!("zirconium{beta} gamma");
    write_claude_session(&fx, "c-1", &[&opening, &broad_latest], None);
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);
    assert_cli_mcp_route(&fx, "gamma", "NEW", 0.72, None);

    let focused_opening = format!("zirconium{alpha}");
    let focused_latest = format!("zirconium{beta}");
    write_claude_session(&fx, "c-2", &[&focused_opening, &focused_opening], None);
    write_claude_session(&fx, "c-1", &[&focused_opening, &focused_latest], None);
    assert_cli_mcp_route(&fx, "zirconium", "SESSION", 0.70, Some("c-1"));
    write_claude_session(&fx, "c-1", &[&focused_opening, &focused_opening], Some("zirconium beta"));
    assert_cli_mcp_route(&fx, "zirconium", "SESSION", 0.70, Some("c-1"));
}

fn cutoff_copy() -> String {
    format!("alpha zirconium {}beta", "the ".repeat(50))
}

#[test]
fn route_does_not_promote_a_reordered_copy_at_the_display_cutoff() {
    let fx = fixture();
    let opening = "zirconium alpha beta";
    for id in ["c-1", "c-2"] {
        write_claude_session(&fx, id, &[opening, opening], None);
    }
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);

    let copy = cutoff_copy();
    write_claude_session(&fx, "c-1", &[opening, &copy], None);
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);
}

#[cfg(unix)]
#[test]
fn send_spawn_keeps_source_copies_ambiguous() {
    let cutoff = cutoff_copy();
    for (opening, copy) in [
        ("zirconium alpha beta", cutoff.as_str()),
        ("zirconium οσ", "zirconium ΟΣ"),
        ("zirconium café", "zirconium cafe\u{301}"),
    ] {
        let fx = fixture();
        let path = claude_argv_stub(&fx);
        write_claude_session(&fx, "c-1", &[opening, copy], None);
        write_claude_session(&fx, "c-2", &[opening, opening], None);
        set_claude_activity(&fx, "c-1", 3600);
        set_claude_activity(&fx, "c-2", 3600);

        let args = ["send", "zirconium", "--router", "local", "--spawn", "--json"];
        let out = fx.run_stdin(&args, "", &[("PATH", &path)]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let sent = parse(&out);
        let argv = std::fs::read_to_string(fx.home().join("claude-argv")).ok();
        assert_eq!(sent["decision"], "ASK", "{copy:?}: {sent}\nClaude argv: {argv:?}");
        assert_eq!(sent["confidence"], 0.55, "{sent}");
        assert_ne!(sent["delivered"], true, "{sent}");
        assert_ne!(sent["spawn"], true, "{sent}");
        assert!(argv.is_none(), "{argv:?}");
    }
}

fn assert_unicode_request_copy_is_ambiguous(original: &str, copy: &str, copy_term: &str) {
    let fx = fixture();
    for id in ["c-1", "c-2"] {
        write_claude_session(&fx, id, &[original, original], None);
    }
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);
    assert_cli_mcp_route(&fx, copy_term, "NEW", 0.72, None);

    write_claude_session(&fx, "c-1", &[original, copy], None);
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);
    assert_cli_mcp_route(&fx, copy_term, "SESSION", 0.99, Some("c-1"));
}

#[test]
fn route_deduplicates_unicode_casefolded_requests() {
    assert_unicode_request_copy_is_ambiguous("zirconium οσ", "zirconium ΟΣ", "ος");
}

#[test]
fn route_deduplicates_unicode_canonical_requests() {
    assert_unicode_request_copy_is_ambiguous("zirconium café", "zirconium cafe\u{301}", "cafe\u{301}");
}

fn assert_ambiguous_route_and_send(fx: &common::Fixture, query: &str) {
    let [cli, mcp] = cli_mcp_route(fx, query);
    #[cfg(unix)]
    let (sent, argv) = {
        let path = claude_argv_stub(fx);
        for id in ["c-1", "c-2"] {
            set_claude_activity(fx, id, 3600);
        }
        let args = ["send", query, "--router", "local", "--spawn", "--json"];
        let out = fx.run_stdin(&args, "", &[("PATH", &path)]);
        assert!(out.status.success(), "{out:?}");
        let argv = std::fs::read_to_string(fx.home().join("claude-argv")).ok();
        (parse(&out), argv)
    };
    #[cfg(unix)]
    let send = format!("\nSend {sent}\nClaude argv: {argv:?}");
    #[cfg(not(unix))]
    let send = "";

    for route in [&cli, &mcp] {
        assert_eq!(
            (&route["decision"], &route["confidence"]),
            (&json!("ASK"), &json!(0.55)),
            "CLI {cli}\nMCP {mcp}{send}",
        );
    }
    #[cfg(unix)]
    {
        assert_eq!(sent["decision"], "ASK", "{send}");
        assert_eq!(sent["confidence"], 0.55, "{send}");
        assert_eq!(sent["delivered"], false, "{send}");
        assert_ne!(sent["spawn"], true, "{send}");
        assert!(argv.is_none(), "{send}");
    }
}

#[test]
fn round_18_route_deduplicates_unicode_copies_across_token_boundaries() {
    let fx = fixture();
    let opening = "zirconium ≠alpha";
    for id in ["c-1", "c-2"] {
        write_claude_session(&fx, id, &[opening, opening], None);
    }
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);

    let copy = "zirconium =\u{338}alpha";
    write_claude_session(&fx, "c-1", &[opening, copy], None);
    assert_ambiguous_route_and_send(&fx, "zirconium");
    assert_cli_mcp_route(&fx, "\u{338}alpha", "SESSION", 0.99, Some("c-1"));
    assert_cli_mcp_route(&fx, "alpha", "ASK", 0.55, None);
}

#[test]
fn round_18_route_requires_visible_context_from_both_corroborating_sources() {
    let fx = fixture();
    let prefix = format!("zirconium {}", "the ".repeat(50));
    let alpha = format!("{prefix}alpha");
    let beta = format!("{prefix}beta");
    for id in ["c-1", "c-2"] {
        write_claude_session(&fx, id, &[&alpha, &alpha], None);
    }
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);

    write_claude_session(&fx, "c-1", &[&alpha, &beta], None);
    let listed = parse(&fx.run(&["ls", "--json"]));
    for session in listed.as_array().unwrap() {
        assert_eq!(session["first_user"], session["last_user"]);
        assert_eq!(session["first_user"], json!(&prefix[..200]));
    }
    assert_ambiguous_route_and_send(&fx, "zirconium");

    write_claude_session(&fx, "c-1", &[&alpha, "zirconium beta"], None);
    assert_ambiguous_route_and_send(&fx, "zirconium");

    write_claude_session(&fx, "c-1", &["zirconium alpha", "zirconium beta"], None);
    assert_cli_mcp_route(&fx, "zirconium", "SESSION", 0.70, Some("c-1"));
}

#[test]
fn round_18_route_counts_canonical_query_aliases_once() {
    let fx = fixture();
    write_claude_session(&fx, "c-1", &["zirconium café cafe\u{301}"], None);
    write_claude_session(&fx, "c-2", &["zirconium café"], None);
    assert_cli_mcp_route(&fx, "zirconium café", "ASK", 0.55, None);

    assert_ambiguous_route_and_send(&fx, "zirconium café cafe\u{301}");
    assert_cli_mcp_route(&fx, "cafe\u{301}", "SESSION", 0.99, Some("c-1"));
}

#[test]
fn round_19_route_counts_aliases_across_exact_token_boundaries_once() {
    let fx = fixture();
    write_claude_session(&fx, "c-1", &["zirconium ≠alpha =\u{338}alpha"], None);
    write_claude_session(&fx, "c-2", &["zirconium ≠alpha"], None);
    assert_cli_mcp_route(&fx, "zirconium ≠alpha", "ASK", 0.55, None);

    assert_ambiguous_route_and_send(&fx, "zirconium ≠alpha =\u{338}alpha");
    assert_cli_mcp_route(&fx, "=\u{338}alpha", "SESSION", 0.99, Some("c-1"));
}

#[test]
fn round_19_exact_matches_cannot_corroborate_themselves_as_context() {
    let fx = fixture();
    let query = "zirconium \u{338}alpha";
    let opening = "zirconium =\u{338}alpha";
    write_claude_session(&fx, "c-1", &[opening, "zirconium beta"], None);
    write_claude_session(&fx, "c-2", &[opening], None);
    assert_ambiguous_route_and_send(&fx, query);

    let opening = "zirconium =\u{338}alpha gamma";
    write_claude_session(&fx, "c-1", &[opening, "zirconium beta"], None);
    write_claude_session(&fx, "c-2", &[opening], None);
    assert_cli_mcp_route(&fx, query, "SESSION", 0.64, Some("c-1"));
}

#[test]
fn round_20_route_keeps_word_clipped_next_from_corroborating() {
    let fx = fixture();
    let next = format!("zirconium gamma {}beta", "the ".repeat(14));
    let opening = "zirconium beta";
    for id in ["c-1", "c-2"] {
        write_claude_session(&fx, id, &[opening], None);
    }
    let transcript = fx.home().join(".claude/projects/app/c-1.jsonl");
    use std::io::Write;
    writeln!(
        std::fs::OpenOptions::new().append(true).open(transcript).unwrap(),
        "{}",
        json!({"type":"assistant", "message":{"content":[{"type":"text", "text":format!("Next: {next}")}]}})
    ).unwrap();
    let card = fx.write(
        ".everett/cards/c-1.md",
        &format!("<!-- everett:auto -->\nWhat: Review filters\nState: Review filters\nNext: {next}\n"),
    );
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);

    let regenerated = fx.run(&["cards", "--regenerate-auto"]);
    assert!(regenerated.status.success(), "{regenerated:?}");
    let body = std::fs::read_to_string(card).unwrap();
    assert!(body.contains(&format!("Next: zirconium gamma {}…", "the ".repeat(13))), "{body}");
    assert_ambiguous_route_and_send(&fx, "zirconium");

    assert!(body.ends_with("<!--everett:next=assistant-clipped-->\n"), "{body}");
    let legacy = body.replace("<!--everett:next=assistant-clipped-->", "");
    fx.write(".everett/cards/c-1.md", &legacy);
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);
    assert_cli_mcp_route(&fx, "gamma", "SESSION", 0.99, Some("c-1"));

    fx.write(".everett/cards/c-1.md", &legacy.replace("the …", ""));
    assert_cli_mcp_route(&fx, "zirconium", "SESSION", 0.70, Some("c-1"));
}

#[test]
fn round_20_route_uses_hidden_context_at_the_card_display_cutoff() {
    let fx = fixture();
    let opening = "zirconium hafnium beta";
    for id in ["c-1", "c-2"] {
        write_claude_session(&fx, id, &[opening], None);
    }
    let visible = format!("zirconium hafnium gamma {}", "・".repeat(300));
    let card = format!("<!-- everett:auto -->\nWhat: Review filters\nState: Ready\nNext: {visible}");
    fx.write(
        ".everett/cards/c-1.md",
        &format!("{card} beta<!--everett:next=assistant-->\n"),
    );
    let listing = fx.ls_json();
    let displayed = listing.iter().find(|session| session["id"] == "c-1").unwrap()["card"]
        .as_str().unwrap();
    assert_eq!(displayed.chars().count(), 300, "{displayed}");
    assert!(!displayed.contains("beta"), "{displayed}");
    assert_ambiguous_route_and_send(&fx, "zirconium hafnium");

    fx.write(".everett/cards/c-1.md", &format!("{card}<!--everett:next=assistant-->\n"));
    assert_cli_mcp_route(&fx, "zirconium hafnium", "SESSION", 0.70, Some("c-1"));
}

fn regenerate_next(fx: &common::Fixture, state: &str, next: &str) -> String {
    write_claude_session(fx, "c-1", &["zirconium beta", state], None);
    write_claude_session(fx, "c-2", &["zirconium beta"], None);
    let transcript = fx.home().join(".claude/projects/app/c-1.jsonl");
    use std::io::Write;
    writeln!(
        std::fs::OpenOptions::new().append(true).open(transcript).unwrap(),
        "{}",
        json!({"type":"assistant", "message":{"content":[{"type":"text", "text":format!("Next: {next}")}]}})
    ).unwrap();
    let card = fx.write(".everett/cards/c-1.md", "<!-- everett:auto -->\nWhat: Stale\n");
    let regenerated = fx.run(&["cards", "--regenerate-auto"]);
    assert!(regenerated.status.success(), "{regenerated:?}");
    std::fs::read_to_string(card).unwrap()
}

#[test]
fn auto_card_routing_excludes_next_consumed_by_cross_row_markup() {
    let fx = fixture();
    let body = regenerate_next(&fx, "Literal <a attribute", "zirconium gamma >");
    let marker = "<!--everett:next=assistant-complete-->";
    assert!(body.contains(&format!("State: Literal <a attribute\nNext: zirconium gamma >{marker}")), "{body}");
    for metadata in [marker, "<!--everett:next=assistant-->", ""] {
        fx.write(".everett/cards/c-1.md", &body.replace(marker, metadata));
        let listing = fx.ls_json();
        let session = listing.iter().find(|session| session["id"] == "c-1").unwrap();
        assert_eq!(session["card"], "What: zirconium beta State: Literal");
        assert_ambiguous_route_and_send(&fx, "zirconium");
        assert_cli_mcp_route(&fx, "gamma", "NEW", 0.72, None);
    }

    let partial = body.replace("zirconium gamma >", "> zirconium gamma");
    fx.write(".everett/cards/c-1.md", &partial);
    let listing = fx.ls_json();
    let session = listing.iter().find(|session| session["id"] == "c-1").unwrap();
    assert_eq!(session["card"], "What: zirconium beta State: Literal zirconium gamma");
    assert_ambiguous_route_and_send(&fx, "zirconium");
}

#[test]
fn generated_next_distinguishes_literal_ellipsis_from_word_clipping() {
    let fx = fixture();
    let body = regenerate_next(&fx, "zirconium beta", "zirconium gamma …");
    let marker = "<!--everett:next=assistant-complete-->";
    assert!(body.ends_with(&format!("Next: zirconium gamma …{marker}\n")), "{body}");
    assert_cli_mcp_route(&fx, "zirconium", "SESSION", 0.70, Some("c-1"));

    for legacy in ["<!--everett:next=assistant-->", ""] {
        fx.write(".everett/cards/c-1.md", &body.replace(marker, legacy));
        assert_ambiguous_route_and_send(&fx, "zirconium");
        assert_cli_mcp_route(&fx, "gamma", "SESSION", 0.99, Some("c-1"));
    }
}

#[test]
fn round_20_exact_spellings_with_no_query_keys_still_exclude_context() {
    let fx = fixture();
    let query = "zirconium =\u{338}";
    let opening = "zirconium \u{338}";
    write_claude_session(&fx, "c-1", &[opening, "zirconium beta"], None);
    write_claude_session(&fx, "c-2", &[opening], None);
    assert_ambiguous_route_and_send(&fx, query);
    assert_cli_mcp_route(&fx, "zirconium", "SESSION", 0.70, Some("c-1"));
}

#[cfg(unix)]
#[test]
fn round_20_jev_retains_auto_card_coordinator_filter_and_role() {
    let fx = fixture();
    let coordinator = "00000000-0000-4000-8000-0000000000c1";
    let resume = "00000000-0000-4000-8000-0000000000c2";
    let project = fx.home().join("dispatch-lab");
    std::fs::create_dir(&project).unwrap();
    write_claude_session_in(&fx, coordinator, &["zirconium"], None, &project);
    write_claude_session(&fx, resume, &["zirconium"], None);
    set_claude_activity(&fx, coordinator, 1800);
    set_claude_activity(&fx, resume, 3600);
    fx.write(&format!(".everett/cards/{coordinator}.md"), "<!-- everett:auto -->\nWhat: Coordinator\nState: Ready\n");
    fx.write(".everett/config.toml", "typesafe_api_key = \"fixture\"\n");
    let path = claude_argv_stub(&fx);
    let run = |query, url: &str| {
        let env = [("EVERETT_JEV_URL", url), ("PATH", &path)];
        let cli = parse(&fx.run_stdin(&["route", query, "--router", "jev", "--json"], "", &env));
        let mcp = common::mcp_calls(
            &fx, &[], &env, &[("everett_route", json!({"text": query, "router": "jev"}))],
        );
        (cli, common::tool_json(&mcp[0]))
    };
    let url = common::jev_stub(200, r#"{"answers":{"route":{"choice":"s0","confidence":0.9}}}"#);
    let (cli, mcp) = run("zirconium", &url);
    let sent = parse(&fx.run_stdin(
        &["send", "zirconium", "--router", "jev", "--spawn", "--json"], "",
        &[("EVERETT_JEV_URL", &url), ("PATH", &path)],
    ));
    let argv = std::fs::read_to_string(fx.home().join("claude-argv")).unwrap();

    let url = common::jev_stub(200, r#"{"answers":{"route":{"choice":"s0","confidence":0.5}}}"#);
    let (project_cli, project_mcp) = run("dispatch lab zirconium", &url);
    let evidence = format!("CLI {cli}\nMCP {mcp}\nSend {sent}\nClaude argv: {argv:?}\nProject CLI {project_cli}\nProject MCP {project_mcp}");
    for route in [&cli, &mcp] {
        assert_eq!(route["router"], "jev", "{evidence}");
        assert_eq!(route["decision"], "SESSION", "{evidence}");
        assert_eq!(route["confidence"], 0.9, "{evidence}");
        assert_eq!(route["session"]["id"], resume, "{evidence}");
    }
    assert_eq!(argv, format!("--resume\n{resume}\n--print\nzirconium\n"), "{evidence}");
    for route in [&project_cli, &project_mcp] {
        assert_eq!(route["decision"], "ASK", "{evidence}");
        assert_eq!(route["confidence"], 0.5, "{evidence}");
        let suggested = route["suggested"].as_str().unwrap();
        assert!(suggested.starts_with(&format!("id={coordinator} ")), "{evidence}");
        assert!(suggested.contains(" role=coordinator "), "{evidence}");
    }
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);
}

#[test]
fn round_19_hermes_fallback_card_is_display_only() {
    let fx = fixture();
    let db = fx.home().join(".hermes/state.db");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    let con = rusqlite::Connection::open(db).unwrap();
    con.execute_batch(
        "CREATE TABLE sessions (id TEXT, source TEXT, started_at REAL, last_activity_at REAL, title TEXT);
         CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT);
         INSERT INTO messages (session_id, role, content) VALUES ('h-1','user','Review dashboard filters');",
    ).unwrap();
    con.execute(
        "INSERT INTO sessions VALUES ('h-1','cli',?1,?1,'Dashboard layout')",
        [everett::session::now() - 3600.0],
    ).unwrap();
    drop(con);
    let query = "resume session";
    assert_cli_mcp_route(&fx, query, "NEW", 0.72, None);
    let body = "<!-- everett:auto -->\nWhat: Hermes (cli) session\nState: Session ended\nNext: Resume session if more work is needed.";
    for marker in ["", "<!--everett:next=template-->"] {
        fx.write(".everett/cards/h-1.md", &format!("{body}{marker}\n"));
        assert_cli_mcp_route(&fx, query, "NEW", 0.72, None);
        let list = fx.ls_json();
        assert_eq!(list[0]["card"], "What: Hermes (cli) session State: Session ended Next: Resume session if more work is needed.");
        assert_eq!(list[0]["card_source"], "auto");
    }

    let changed_template = body.replace("Resume session if more work is needed.", "Resume session when ready.");
    fx.write(".everett/cards/h-1.md", &format!("{changed_template}<!--everett:next=template-->\n"));
    assert_cli_mcp_route(&fx, query, "NEW", 0.72, None);

    fx.write(".everett/cards/h-1.md", &format!("{body}<!--everett:next=assistant-->\n"));
    assert_cli_mcp_route(&fx, query, "SESSION", 0.99, Some("h-1"));

    fx.write(".everett/cards/h-1.md", &format!("{body}\nNext: Validate zirconium<!--everett:next=assistant-->\n"));
    assert_cli_mcp_route(&fx, query, "NEW", 0.72, None);
    assert_cli_mcp_route(&fx, "zirconium", "SESSION", 0.99, Some("h-1"));
}

#[test]
fn route_ignores_a_coordinator_phrase_from_the_generated_card_project() {
    let fx = fixture();
    let project = fx.home().join("coordinate sessions");
    write_claude_session_in(&fx, "c-1", &["zirconium"], None, &project);
    write_claude_session(&fx, "c-2", &["zirconium"], None);
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);

    let card = fx.write(".everett/cards/c-1.md", "<!-- everett:auto -->\n");
    let regenerated = fx.run(&["cards", "--regenerate-auto"]);
    assert!(regenerated.status.success(), "{regenerated:?}");
    let body = std::fs::read_to_string(card).unwrap();
    assert!(body.contains("What: Coordinate sessions: zirconium\nState: zirconium"), "{body}");
    assert_cli_mcp_route(&fx, "zirconium", "ASK", 0.55, None);

    fx.write(".everett/cards/c-1.md", &format!("{body}Next: Coordinate sessions\n"));
    assert_cli_mcp_route(&fx, "zirconium", "SESSION", 0.99, Some("c-2"));
    fx.write(".everett/cards/c-1.md", "What: Coordinate sessions: zirconium\n");
    assert_cli_mcp_route(&fx, "zirconium", "SESSION", 0.99, Some("c-2"));
}

#[test]
fn auto_card_routes_on_its_assistant_excerpt_without_generated_labels() {
    let fx = fixture();
    write_claude_session(&fx, "c-1", &["Review filters"], Some("Dashboard layout"));
    let card = fx.write(
        ".everett/cards/c-1.md",
        "<!-- everett:auto -->\nWhat: Review filters\nState: Review filters\nNext: Validate zirconium\n",
    );
    assert_cli_mcp_route(&fx, "what state next", "NEW", 0.72, None);
    assert_cli_mcp_route(&fx, "zirconium", "SESSION", 0.99, Some("c-1"));

    let transcript = fx.home().join(".claude/projects/app/c-1.jsonl");
    use std::io::Write;
    writeln!(
        std::fs::OpenOptions::new().append(true).open(transcript).unwrap(),
        "{}",
        json!({"type":"assistant", "message":{"content":[{"type":"text", "text":"Next: Validate zirconium"}]}})
    ).unwrap();
    let regenerated = fx.run(&["cards", "--regenerate-auto"]);
    assert!(regenerated.status.success(), "{regenerated:?}");
    let body = std::fs::read_to_string(card).unwrap();
    assert!(body.ends_with("Next: Validate zirconium<!--everett:next=assistant-complete-->\n"), "{body}");
    assert_cli_mcp_route(&fx, "what state next", "NEW", 0.72, None);
    assert_cli_mcp_route(&fx, "zirconium", "SESSION", 0.99, Some("c-1"));
}

#[cfg(unix)]
fn assert_send_with_cutoff(
    opening: &str, latest: &str, title: &str, shown: (&str, &str), query: &str, resumes: bool,
) {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let session_id = format!("7e837a15-cee0-44ef-827e-{:012x}", 0x0ab26c4c6587u64 + id);
    let fx = fixture();
    let path = claude_argv_stub(&fx);
    write_claude_session(&fx, &session_id, &[opening, latest], Some(title));
    set_claude_activity(&fx, &session_id, 3600);
    let listed = parse(&fx.run(&["ls", "--json"]));
    assert_eq!(listed[0]["title"], shown.0);
    assert_eq!(listed[0]["first_user"], shown.1);
    let args = ["send", query, "--router", "local", "--spawn", "--json"];
    let out = fx.run_stdin(&args, "", &[("PATH", &path)]);
    assert!(out.status.success(), "{out:?}");
    let sent = parse(&out);
    assert_eq!(sent["delivered"], true, "{sent}");
    let argv = std::fs::read_to_string(fx.home().join("claude-argv")).unwrap();
    if resumes {
        assert_eq!(sent["decision"], "SESSION", "{sent}");
        assert_eq!(sent["confidence"], 0.99, "{sent}");
        assert_eq!(argv, format!("--resume\n{session_id}\n--print\n{query}\n"));
    } else {
        assert_eq!(sent["decision"], "NEW", "{sent}");
        assert_eq!(sent["confidence"], 0.72, "{sent}");
        assert_eq!(sent["spawn"], true, "{sent}");
        assert_eq!(argv, format!("--session-id\n{}\n--print\n{query}\n",
            sent["session_id"].as_str().unwrap()));
    }
}

#[cfg(unix)]
#[test]
fn send_spawn_ignores_a_title_fragment_with_a_different_opening() {
    let filler = format!("{}x ", "the ".repeat(28));
    let shown = format!("{filler}TOKENI");
    let title = format!("{filler}TOKENIZER");
    assert_eq!(shown.chars().count(), 120);
    let lower = title.to_lowercase();
    for opening in [&lower, "Review parser"] {
        assert_send_with_cutoff(opening, "Review notes", &title, (&shown, opening), "tokeni", false);
    }
    // A provider title ending at the same display position can contain a whole term.
    assert_send_with_cutoff(&lower, "Review notes", &shown, (&shown, &lower), "tokeni", true);
    assert_send_with_cutoff(&lower, "Review notes", &title, (&shown, &lower), "tokenizer", true);
}

#[cfg(unix)]
#[test]
fn send_spawn_preserves_full_title_casing_at_a_unicode_boundary() {
    for filler in [format!("{}x ", "the ".repeat(29)), format!("{}İ ", "the ".repeat(29))] {
        let shown = format!("{filler}ΟΣ");
        let original = format!("{shown}'Α");
        assert_eq!(shown.chars().count(), 120);
        // The apostrophe is a token boundary but still affects the case of sigma.
        assert_send_with_cutoff(&original, "Review notes", &original, (&shown, &original), "ος", false);
        assert_send_with_cutoff("Review parser", "Review notes", &original, (&shown, "Review parser"), "οσ", true);
        assert_send_with_cutoff("Review parser", "Review notes", &shown, (&shown, "Review parser"), "ος", true);
        assert_send_with_cutoff(&original, "Review notes", &original, (&shown, &original), "οσ", true);
        assert_send_with_cutoff("Review parser", "Review notes", &original, (&shown, "Review parser"), "οσ", true);
    }
}

#[cfg(unix)]
#[test]
fn send_spawn_ignores_adapter_request_fragments() {
    let filler = format!("{}x ", "the ".repeat(48));
    let shown = format!("{filler}tokeni");
    let full = format!("{filler}tokenizer");
    let title = "Parser maintenance";
    assert_eq!(shown.chars().count(), 200);
    assert_send_with_cutoff(&full, "Review notes", title, (title, &shown), "tokeni", false);
    assert_send_with_cutoff("Review notes", &full, title, (title, "Review notes"), "tokeni", false);
    assert_send_with_cutoff(&shown, "Review notes", title, (title, &shown), "tokeni", true);
    assert_send_with_cutoff(&full, "Review tokeni", title, (title, &shown), "tokeni", true);
}

#[test]
fn registry_keeps_cutoff_evidence_when_it_uses_the_latest_request_as_the_opening() {
    let fx = fixture();
    let request = format!("{}x tokenizer", "the ".repeat(48));
    let shown: String = request.chars().take(200).collect();
    assert!(shown.ends_with(" tokeni"));
    let rows = [
        json!({"type": "metadata", "padding": "x".repeat(everett::session::CHUNK + 1)}),
        json!({"type": "user", "sessionId": "late-prompt", "cwd": fx.home(),
            "message": {"role": "user", "content": request}}),
    ];
    fx.write(".claude/projects/app/late-prompt.jsonl", &common::jsonl(&rows));
    let listed = parse(&fx.run(&["ls", "--json"]));
    assert_eq!(listed[0]["first_user"], shown);
    assert_eq!(listed[0]["last_user"], shown);

    let route = parse(&fx.run(&["route", "tokeni", "--router", "local", "--json"]));
    assert_eq!(route["decision"], "NEW", "{route}");
    assert_eq!(route["confidence"], 0.72);
}

fn set_claude_activity(fx: &common::Fixture, id: &str, age_seconds: u64) {
    let path = fx.home().join(format!(".claude/projects/app/{id}.jsonl"));
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(age_seconds))
        .unwrap();
}

#[cfg(unix)]
fn claude_argv_stub(fx: &common::Fixture) -> String {
    use std::os::unix::fs::PermissionsExt;

    let stub = fx.write(
        "bin/claude",
        r#"#!/bin/sh
printf '%s\n' "$@" > "$HOME/claude-argv"
printf 'fixture reply\n'
"#,
    );
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o700)).unwrap();
    format!("{}:{}", stub.parent().unwrap().display(), common::HERMETIC_PATH)
}

#[cfg(unix)]
#[test]
fn send_spawn_resumes_the_dedicated_session_with_an_adapter_clipped_title() {
    let fx = fixture();
    let path = claude_argv_stub(&fx);
    write_claude_session(
        &fx,
        "retention",
        &["Audit zirconium retention", "the"],
        Some("Investigate zirconium"),
    );
    set_claude_activity(&fx, "retention", 7200);
    let opening = format!("{}Compare zirconium retention screenshot", "the ".repeat(21));
    let clipped: String = opening.chars().take(120).collect();
    assert!(clipped.ends_with(" screensh"), "{clipped}");

    let query = "zirconium retention";
    let args = ["send", query, "--router", "local", "--spawn", "--json"];
    let mut decisions = Vec::new();
    for title in [clipped.trim_end_matches(" screensh"), &opening] {
        write_claude_session(&fx, "dashboard", &[&opening, "Compare zirconium"], Some(title));
        set_claude_activity(&fx, "dashboard", 3600);
        let out = fx.run_stdin(&args, "", &[("PATH", &path)]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let sent = parse(&out);
        assert_eq!(sent["decision"], "SESSION", "{sent}");
        assert_eq!(sent["delivered"], true, "{sent}");
        assert!(sent.get("spawn").is_none(), "{sent}");
        let argv = std::fs::read_to_string(fx.home().join("claude-argv")).unwrap();
        decisions.push((sent["session"]["id"].clone(), sent["confidence"].clone(), argv));
    }
    assert_eq!(decisions[0].0, "retention", "{decisions:?}");
    assert_eq!(decisions[0].1, 0.64);
    assert_eq!(decisions[0].2, format!("--resume\nretention\n--print\n{query}\n"));
    assert_eq!(decisions[1], decisions[0], "{decisions:?}");
}

#[cfg(unix)]
#[test]
fn send_spawn_resumes_a_complete_title_with_a_word_prefix_of_the_opening() {
    let fx = fixture();
    let path = claude_argv_stub(&fx);
    for opening in ["Audit tokenizer diagnostics", "Audit parser diagnostics"] {
        write_claude_session(&fx, "audit", &[opening, "Review notes"], Some("Audit token."));
        set_claude_activity(&fx, "audit", 3600);
        let args = ["send", "token", "--router", "local", "--spawn", "--json"];
        let out = fx.run_stdin(&args, "", &[("PATH", &path)]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let sent = parse(&out);
        assert_eq!(sent["decision"], "SESSION", "{opening}: {sent}");
        assert_eq!(sent["session"]["id"], "audit", "{sent}");
        assert_eq!(sent["confidence"], 0.99, "{sent}");
        assert_eq!(sent["delivered"], true, "{sent}");
        let argv = std::fs::read_to_string(fx.home().join("claude-argv")).unwrap();
        assert_eq!(argv, "--resume\naudit\n--print\ntoken\n");
    }
}

#[cfg(unix)]
#[test]
fn send_spawn_does_not_resume_for_an_adapter_clipped_greek_word() {
    let fx = fixture();
    let path = claude_argv_stub(&fx);
    let opening = format!("{}x ΟΣΑ", "the ".repeat(29));
    let clipped: String = opening.chars().take(120).collect();
    assert!(clipped.ends_with(" ΟΣ"), "{clipped}");
    write_claude_session(&fx, "greek", &[&opening, "Review notes"], Some(&opening));
    set_claude_activity(&fx, "greek", 3600);
    let listed = parse(&fx.run(&["ls", "--json"]));
    assert_eq!(listed[0]["title"], clipped);

    let args = ["send", "ος", "--router", "local", "--spawn", "--json"];
    let out = fx.run_stdin(&args, "", &[("PATH", &path)]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let sent = parse(&out);
    assert_eq!(sent["decision"], "NEW", "{sent}");
    assert_eq!(sent["confidence"], 0.72, "{sent}");
    assert_eq!(sent["spawn"], true, "{sent}");
    assert_eq!(sent["delivered"], true, "{sent}");
    let argv = std::fs::read_to_string(fx.home().join("claude-argv")).unwrap();
    assert_eq!(argv, format!("--session-id\n{}\n--print\nος\n", sent["session_id"].as_str().unwrap()));

    let title_with_boundary = format!("{clipped}. Diagnostics");
    let opening_with_boundary = format!("{clipped} Α");
    for (first, title) in [
        (opening.as_str(), clipped.as_str()),
        (opening.as_str(), title_with_boundary.as_str()),
        (opening_with_boundary.as_str(), opening_with_boundary.as_str()),
    ] {
        write_claude_session(&fx, "greek", &[first, "Review notes"], Some(title));
        set_claude_activity(&fx, "greek", 3600);
        let out = fx.run_stdin(&args, "", &[("PATH", &path)]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let sent = parse(&out);
        assert_eq!(sent["decision"], "SESSION", "{title}: {sent}");
        assert_eq!(sent["session"]["id"], "greek", "{sent}");
        assert_eq!(sent["confidence"], 0.99, "{sent}");
        assert_eq!(sent["delivered"], true, "{sent}");
        let argv = std::fs::read_to_string(fx.home().join("claude-argv")).unwrap();
        assert_eq!(argv, "--resume\ngreek\n--print\nος\n");
    }
}

#[test]
fn cli_route_prefers_a_single_focused_match_to_a_newer_incidental_mention() {
    let fx = fixture();
    write_claude_session(&fx, "zirconium", &["Maintenance", "the"], Some("Zirconium"));
    write_claude_session(
        &fx,
        "dashboard",
        &["Review charts", "Review filters layout permissions settings and the zirconium screenshot"],
        Some("Dashboard"),
    );
    set_claude_activity(&fx, "zirconium", 3600);

    let args = ["route", "zirconium", "--router", "local", "--json"];
    let route = parse(&fx.run(&args));
    assert_eq!(route["decision"], "SESSION", "{route}");
    assert_eq!(route["session"]["id"], "zirconium", "{route}");
    assert_eq!(route["confidence"], 0.663, "{route}");
}

#[test]
fn cli_route_counts_a_single_untitled_request_once() {
    let fx = fixture();
    write_claude_session(&fx, "c-1", &["zirconium"], None);
    write_claude_session(&fx, "c-2", &["zirconium", "the"], None);
    let args = ["route", "zirconium", "--router", "local", "--json"];
    let tied = parse(&fx.run(&args));
    assert_eq!(tied["decision"], "ASK", "{tied}");
    assert_eq!(tied["confidence"], 0.55);

    write_claude_session(&fx, "c-2", &["maintenance", "the"], None);
    let route = parse(&fx.run(&args));
    assert_eq!(route["decision"], "SESSION", "{route}");
    assert_eq!(route["session"]["id"], "c-1");
}

#[test]
fn route_jev_without_key_is_code_3() {
    let fx = fixture_with_session();
    let out = fx.run(&["route", "x", "--router", "jev"]);
    assert_eq!(
        out.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn send_to_dry_run_prints_argv_not_shell() {
    let fx = fixture_with_session();
    let transcript = fx.home().join(".claude/projects/app/claude.jsonl");
    let body = std::fs::read_to_string(&transcript).unwrap();
    std::fs::write(transcript, body.replace("/work/app", fx.home().to_str().unwrap())).unwrap();
    let bin = fx.home().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let executable = bin.join(format!("claude{}", std::env::consts::EXE_SUFFIX));
    common::copy_executable(&executable);
    let path = std::env::join_paths([bin]).unwrap();
    let out = fx.run_stdin(&["send", "a request", "--to", "c-1", "--dry-run", "--json"], "", &[("PATH", path.to_str().unwrap())]);
    assert_eq!(out.status.code(), Some(0));
    let r = parse(&out);
    assert_eq!(r["delivered"], false);
    assert_eq!(
        r["command"],
        json!([executable, "--resume", "c-1", "--print", "a request"])
    );
}

#[test]
fn send_new_route_delivers_nothing() {
    let fx = fixture();
    let out = fx.run(&["send", "a brand new request", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let r = parse(&out);
    assert_eq!(r["delivered"], false);
    assert_eq!(r["decision"], "NEW");
}

#[test]
fn send_spawn_does_not_plan_a_new_session_when_another_candidate_meets_coverage() {
    let fx = fixture();
    write_claude_session(&fx, "retention", &["the", "Retry timeout"], Some("Retry timeout"));
    write_claude_session(
        &fx, "dashboard", &["Review charts", "Compare the zirconium screenshot"], Some("Dashboard maintenance"),
    );
    write_claude_session(
        &fx, "catalog", &["the", "retry timeout storage inventory provisioning billing telemetry dashboard documentation"],
        Some("Retry timeouts inventory"),
    );
    write_claude_session(
        &fx, "billing", &["the", "retry timeout review storage inventory provisioning billing telemetry dashboard documentation"],
        Some("Retry timeout review"),
    );

    let query = "repair zirconium retry timeout during migration";
    let out = fx.run(&["send", query, "--router", "local", "--spawn", "--dry-run", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let result = parse(&out);
    assert_eq!(result["decision"], "ASK", "{result}");
    assert_eq!(result["delivered"], false);
    assert!(result.get("spawn").is_none(), "{result}");
    assert!(result.get("command").is_none(), "{result}");

    let results = common::mcp_calls(
        &fx, &[], &[], &[("everett_route", json!({"text": query, "router": "local"}))],
    );
    let route = common::tool_json(&results[0]);
    assert_eq!(route["decision"], "ASK", "{route}");
    assert_eq!(route["confidence"], result["confidence"]);
    assert_eq!(route["suggested"], result["suggested"]);
}

#[test]
fn learn_then_core_shows_fact() {
    let fx = fixture();
    let out = fx.run(&["learn", "the ports are merged in tree mode"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("learned (global)"), "{stdout}");
    // Unmerged learnings sit in the inbox; `core` reports them pending.
    let core = fx.run(&["core"]);
    let core_out = String::from_utf8_lossy(&core.stdout);
    assert!(core_out.contains("1 learning(s) waiting"), "{core_out}");
    let inbox = std::fs::read_to_string(fx.home().join(".everett/core/inbox.jsonl")).unwrap();
    assert!(inbox.contains("ports are merged"));
}

#[test]
fn learn_rejects_secret() {
    let fx = fixture();
    let out = fx.run(&["learn", "api_key sk-1234567890abcdefghijklmnop"]);
    assert_eq!(out.status.code(), Some(2));
    let core = fx.run(&["core"]);
    assert!(!String::from_utf8_lossy(&core.stdout).contains("sk-1234567890"));
}

#[test]
fn event_reaches_subscriber_inbox() {
    let fx = fixture();
    fx.write(".claude/projects/app/watcher.jsonl", &common::jsonl(&[
        json!({"sessionId":"watcher1","type":"ai-title","aiTitle":"Subscriber"}),
    ]));
    let out = fx.run(&["subscribe", "*", "--as", "watcher1"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = fx.run(&[
        "event",
        "done",
        "finished the rewrite",
        "--session",
        "sess-a",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = fx.run(&["inbox", "--session", "watcher1", "--json"]);
    let r = parse(&out);
    let messages = r["messages"].as_array().unwrap();
    assert!(
        messages.iter().any(|m| m["text"]
            .as_str()
            .unwrap_or("")
            .contains("finished the rewrite")
            && m["kind"] == "event"),
        "{r}"
    );
}

#[test]
fn inbox_empty_for_human() {
    let fx = fixture();
    let out = fx.run(&["inbox"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("empty"));
}

#[test]
fn inbox_message_acks_only_that_message() {
    let fx = fixture_with_session();
    let mut ids = Vec::new();
    for text in ["first task", "second task", "third task"] {
        let out = fx.run(&["send", text, "--to", "c-1", "--mode", "inbox", "--json"]);
        assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        ids.push(parse(&out)["message_id"].as_str().unwrap().to_string());
    }
    let out = fx.run(&["inbox", "--session", "c-1", "--message", &ids[1]]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("second task"), "{stdout}");
    assert!(!stdout.contains("first task") && !stdout.contains("third task"), "{stdout}");
    let pending = |fx: &common::Fixture| -> Vec<String> {
        parse(&fx.run(&["inbox", "--session", "c-1", "--peek", "--json"]))["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["id"].as_str().map(String::from))
            .collect()
    };
    assert_eq!(pending(&fx), vec![ids[0].clone(), ids[2].clone()]);
    let out = fx.run(&["inbox", "--session", "c-1", "--message", "m-unknown"]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(pending(&fx), vec![ids[0].clone(), ids[2].clone()]);
}

#[test]
fn cards_reports_coverage() {
    let fx = fixture_with_session();
    let out = fx.run(&["cards"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Sessions (last 72 hours): 1"), "{stdout}");
    assert!(stdout.contains("claude: 1 sessions"), "{stdout}");
}

#[test]
fn trunk_view_dry_run_lists_sessions() {
    let fx = fixture_with_session();
    let out = fx.run(&["trunk", "--dry-run"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("c-1") || stdout.contains("Login bug fix"),
        "{stdout}"
    );
}

#[test]
fn hook_claude_session_start_writes_card_context() {
    let fx = fixture();
    let out = fx.run_stdin(
        &["hook", "claude_session_start"],
        "{\"session_id\": \"abc\"}",
        &[],
    );
    assert_eq!(out.status.code(), Some(0));
    let r = parse(&out);
    let ctx = r["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        ctx.contains(&format!("{}/.everett/cards/abc.md", fx.home().display())),
        "{ctx}"
    );
}

#[test]
fn hook_is_silent_for_headless_send() {
    let fx = fixture();
    let out = fx.run_stdin(
        &["hook", "claude_session_start"],
        "{\"session_id\": \"abc\"}",
        &[("EVERETT_SEND", "1")],
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
}

#[test]
fn hook_malformed_input_is_silent() {
    let fx = fixture();
    let out = fx.run_stdin(&["hook", "claude_session_start"], "not json", &[]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
}

#[test]
fn mcp_stdio_roundtrip() {
    let fx = fixture();
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{},\"clientInfo\":{\"name\":\"t\",\"version\":\"1\"}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"everett_ls\",\"arguments\":{\"hours\":72}}}\n",
    );
    common::native_mcp_account(&fx.home());
    let out = fx.run_stdin(&["mcp"], input, &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let replies: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let init = replies.iter().find(|r| r["id"] == 1).unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "everett");
    assert_eq!(
        init["result"]["capabilities"]["tools"]["listChanged"],
        false
    );
    let list = replies.iter().find(|r| r["id"] == 2).unwrap();
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 26, "{names:?}");
    for want in [
        "everett_ask",
        "everett_answers",
        "everett_ls",
        "everett_send",
        "everett_route",
        "everett_inbox",
        "everett_sent",
        "everett_status",
        "everett_retry",
        "everett_learn",
        "everett_directory",
        "everett_search",
        "everett_peers",
        "everett_broadcast",
        "everett_tasks",
    ] {
        assert!(names.contains(&want), "{names:?}");
    }
    let call = replies.iter().find(|r| r["id"] == 3).unwrap();
    assert_eq!(call["result"]["isError"], false);
    assert_eq!(call["result"]["structuredContent"]["sessions"], json!([]));
}

#[test]
fn install_hooks_apply_is_idempotent() {
    let fx = fixture();
    let out = fx.run(&["install-hooks", "--claude", "--apply"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let settings = fx.home().join(".claude/settings.json");
    assert!(settings.is_file());
    let first = std::fs::read_to_string(&settings).unwrap();
    let out = fx.run(&["install-hooks", "--claude", "--apply"]);
    assert_eq!(out.status.code(), Some(0));
    let second = std::fs::read_to_string(&settings).unwrap();
    let data: Value = serde_json::from_str(&second).unwrap();
    for event in ["SessionStart", "Stop", "UserPromptSubmit", "PostToolUse"] {
        let count = data["hooks"][event]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|e| e["hooks"].as_array().unwrap())
            .filter(|h| h["command"].as_str().unwrap_or("").contains("everett hook"))
            .count();
        // SessionStart and Stop also carry the Claude wake watcher (asyncRewake).
        let expected = if matches!(event, "SessionStart" | "Stop") { 2 } else { 1 };
        assert_eq!(count, expected, "{event} duplicated:\n{first}\n{second}");
    }
    // The untouched parts of the file survive a re-apply.
    assert!(second.contains("SessionStart"));
}

#[test]
fn install_mcp_apply_writes_registration() {
    let fx = fixture();
    let out = fx.run(&["install-mcp", "--claude", "--apply"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let data: Value =
        serde_json::from_str(&std::fs::read_to_string(fx.home().join(".claude.json")).unwrap())
            .unwrap();
    let entry = &data["mcpServers"]["everett"];
    assert_eq!(entry["args"], json!(["mcp"]));
    assert!(entry["command"].as_str().unwrap().ends_with("everett"));
}

#[test]
fn doctor_runs_on_empty_home() {
    let fx = fixture();
    let out = fx.run(&["doctor"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("[ok  ] everett"), "{stdout}");
}

#[test]
fn events_json_lists_recorded_event() {
    let fx = fixture();
    fx.run(&["event", "info", "checkpoint", "--session", "sess-a"]);
    let out = fx.run(&["events", "--json"]);
    let events = parse(&out);
    assert!(events
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["text"] == "checkpoint"));
}

#[cfg(unix)]
struct TuiProc {
    session: expectrl::Session,
    vt: vt100::Parser,
}

#[cfg(unix)]
impl TuiProc {
    fn drain(&mut self) {
        let mut buf = [0u8; 8192];
        while let Ok(n) = self.session.try_read(&mut buf) {
            if n == 0 {
                break;
            }
            self.vt.process(&buf[..n]);
        }
    }

    fn screen(&mut self) -> String {
        self.drain();
        self.vt.screen().contents()
    }

    fn see(&mut self, needle: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let screen = self.screen();
            if screen.contains(needle) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "never saw {needle:?} on screen:\n{screen}"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    fn see_line_ending(&mut self, suffix: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let screen = self.screen();
            if screen
                .lines()
                .any(|line| line.trim_end().ends_with(suffix))
            {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "never saw a line ending {suffix:?} on screen:\n{screen}"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    fn send(&mut self, keys: &str) {
        self.session.send(keys).unwrap();
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.session
            .get_process_mut()
            .set_window_size(cols, rows)
            .unwrap();
        self.vt.set_size(rows, cols);
    }

    fn exited(&mut self) {
        for _ in 0..100 {
            self.drain();
            if self
                .vt
                .screen()
                .contents()
                .contains("Teach your agents about Everett")
            {
                self.send("\r");
            }
            if !self.session.is_alive().unwrap() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("wizard did not exit");
    }

    fn frame(&mut self) -> Value {
        self.drain();
        let screen = self.vt.screen();
        let (rows, cols) = screen.size();
        let color = |color| match color {
            vt100::Color::Default => Value::Null,
            vt100::Color::Idx(index) => json!(index),
            vt100::Color::Rgb(r, g, b) => json!([r, g, b]),
        };
        let mut cells = Vec::new();
        for row in 0..rows {
            for col in 0..cols {
                let cell = screen.cell(row, col).unwrap();
                if cell.contents().is_empty() || cell.is_wide_continuation() {
                    continue;
                }
                cells.push(json!([
                    col,
                    row,
                    cell.contents(),
                    color(cell.fgcolor()),
                    color(cell.bgcolor()),
                    cell.bold(),
                    cell.inverse()
                ]));
            }
        }
        json!({"rows": rows, "cols": cols, "cells": cells})
    }
}

#[cfg(unix)]
fn spawn_tui(fx: &common::Fixture) -> TuiProc {
    spawn_tui_with(fx, &[], 80, 24)
}

#[cfg(unix)]
fn spawn_tui_with(fx: &common::Fixture, args: &[&str], cols: u16, rows: u16) -> TuiProc {
    let mut cmd = tui_command(fx, args);
    cmd.env("EVERETT_NO_ANIM", "1");
    spawn_tui_command(cmd, cols, rows)
}

#[cfg(unix)]
fn tui_command(fx: &common::Fixture, args: &[&str]) -> std::process::Command {
    let home = fx.home().to_path_buf();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_everett"));
    cmd.arg("onboard")
        .args(args)
        .env_clear()
        .env("HOME", &home)
        .env("EVERETT_HOME", &home)
        .env("EVERETT_AUTH_PROVIDER", "oidc")
        .env("PATH", "/nonexistent")
        .env("LANG", "en_US.UTF-8")
        .env("TERM", "xterm");
    cmd
}

#[cfg(unix)]
fn spawn_tui_command(cmd: std::process::Command, cols: u16, rows: u16) -> TuiProc {
    let mut session = expectrl::Session::spawn(cmd).unwrap();
    session
        .get_process_mut()
        .set_window_size(cols, rows)
        .unwrap();
    TuiProc {
        session,
        vt: vt100::Parser::new(rows, cols, 0),
    }
}

#[cfg(unix)]
#[test]
fn ask_picker_search_review_and_detach() {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/app/c-1.jsonl");
    plant(&fx, "codex.jsonl", ".codex/sessions/2026/09/20/session.jsonl");
    let inbox = fx.home().join(".everett/inbox");
    let start = || {
        let mut cmd = common::fixture_command(&fx.home());
        cmd.args(["ask", "Which retry test?"]).env("TERM", "xterm").env("LANG", "en_US.UTF-8");
        spawn_tui_command(cmd, 54, 14)
    };
    let mut ui = start();
    ui.see("0 selected");
    ui.send("/query with no matches\r ");
    ui.see("No matches");
    ui.send("\x7f/CLAUDE\r ");
    ui.see("1 selected");
    ui.see("local:claude/c-1");
    ui.send("\x7f/codex\r \r");
    ui.see("Ask 2 sessions");
    ui.see("claude");
    ui.see("codex");
    ui.send("\r\rb");
    ui.see("Review selection");
    ui.send("\r");
    ui.see("everett / review");
    ui.resize(40, 11);
    ui.see("Resize");
    ui.send("a\r");
    std::thread::sleep(std::time::Duration::from_millis(150));
    ui.resize(54, 14);
    ui.see("everett / review");
    ui.send("q");
    ui.exited();
    assert!(!inbox.join("c-1.jsonl").exists() && !inbox.join("x-1.jsonl").exists());

    let mut ui = start();
    ui.see("0 selected");
    ui.send(" j \r");
    ui.see("Ask 2 sessions");
    ui.send("a");
    ui.see("0 of 2 replies");
    ui.see("everett answers q");
    ui.send("q");
    ui.exited();
    let recovered = parse(&fx.run(&["answers", "--json"]));
    assert_eq!(recovered["sent"], 2);
    for who in ["c-1","x-1"] {
        assert_eq!(std::fs::read_to_string(inbox.join(format!("{who}.jsonl"))).unwrap().lines().count(), 1);
    }
}

#[cfg(unix)]
#[test]
fn onboard_tui_quit_makes_no_changes() {
    let fx = fixture();
    let mut p = spawn_tui(&fx);
    p.see("Welcome to Everett");
    p.send("q");
    p.see("Setup stopped. Applied changes, if any, are kept.");
    assert!(!fx.home().join(".claude.json").exists());
}

#[cfg(unix)]
#[test]
fn onboard_tui_compact_account_keeps_local_and_quit_choices_visible() {
    let fx = fixture();
    let mut cmd = tui_command(&fx, &[]);
    cmd.env("EVERETT_AUTH_PROVIDER", "cloudflare")
        .env("EVERETT_NO_ANIM", "1");
    let mut p = spawn_tui_command(cmd, 54, 14);
    p.see("Welcome to Everett");
    p.see("Local setup and MCP need no account.");
    p.see("Sign in for Cloudflare relay.");
    let screen = p.screen();
    assert!(screen.contains("Enter ↵   Continue on this computer"), "{screen}");
    assert!(screen.contains("d explore"), "{screen}");
    assert!(screen.contains("g sign in with GitHub"), "{screen}");
    assert!(screen.contains("q quit"), "{screen}");
    p.send("\r");
    p.see("Choose your agents");
    p.see("No supported agents found");
    assert!(!p.screen().contains("space pick"));
    p.send("b");
    p.see("Welcome to Everett");
    p.send("l");
    p.see("Choose your agents");
    p.send("q");
    p.see("Setup stopped. Applied changes, if any, are kept.");
    assert!(!fx.home().join(".everett/cloudflare-auth.json").exists());
    assert!(!fx.home().join(".everett/onboarding-complete").exists());
}

#[cfg(unix)]
#[test]
fn onboard_tui_full_wizard_applies() {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/app/claude.jsonl");
    fx.write("AGENTS.md", "Existing user rules.\n");
    let mut p = spawn_tui(&fx);
    p.see("Welcome to Everett");
    p.see("Local setup and MCP need no account.");
    p.see("Cloudflare sign-in unavailable.");
    p.see("Enter ↵   Continue on this computer");
    p.send("\r");
    p.see("Choose your agents");
    p.send("\r");
    p.see("Review your setup");
    p.see("a   Apply local changes");
    // Repeating Enter through the wizard must stop at the write decision.
    p.send("\r\rd");
    p.see("Files and optional changes");
    assert!(!fx.home().join(".claude/settings.json").exists());
    assert!(!fx.home().join(".claude.json").exists());
    p.send("b");
    p.see("Review your setup");
    p.send("a");
    p.see("Local setup applied");
    p.see("Agent tools are not verified yet.");
    p.see("Restart Claude Code");
    p.see("call `everett_ls`");
    p.see("Local tools need no sign-in.");
    if let Ok(path) = std::env::var("EVERETT_SUMMARY_FRAME") {
        std::fs::write(path, serde_json::to_vec(&p.frame()).unwrap()).unwrap();
    }
    p.send("d");
    p.see("checks configuration and the MCP launcher");
    p.see("does not prove a client loaded Everett tools");
    p.see("Restart each selected MCP client");
    p.see("even empty, verifies the tool");
    p.see("only adds Cloudflare relay");
    p.send("jjj");
    p.see("Saved settings alone are not proof");
    p.send("\r");
    p.see("d results   enter continue   q exit");
    p.see("Get your agent instruction prompt");
    p.send("\r");
    p.see("Teach your agents about Everett");
    p.see("Prompt / review before applying");
    p.see("Wait for my approval before editing.");
    p.send("\r");
    p.see("Copy into your selected agents:");
    assert_eq!(
        std::fs::read_to_string(fx.home().join("AGENTS.md")).unwrap(),
        "Existing user rules.\n"
    );
    for _ in 0..100 {
        p.drain();
        if !p.session.is_alive().unwrap() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(!p.session.is_alive().unwrap(), "wizard did not exit");
    let settings: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(fx.home().join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    assert!(settings["hooks"]["SessionStart"].is_array());
    let claude_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(fx.home().join(".claude.json")).unwrap())
            .unwrap();
    assert!(claude_json["mcpServers"]["everett"].is_object());
}

#[cfg(unix)]
#[test]
fn onboard_tui_compact_summary_shows_priority_next_steps() {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/app/claude.jsonl");
    let mut p = spawn_tui_with(&fx, &[], 54, 14);
    p.see("Welcome to Everett");
    p.send("\r");
    p.see("Choose your agents");
    p.send("\r");
    p.see("Review your setup");
    p.send("a");
    p.see("Local setup applied");
    let summary = p.screen();
    assert!(summary.contains("Local tools need no sign-in."), "{summary}");
    assert!(summary.contains("Restart Claude Code."), "{summary}");
    assert!(summary.contains("Ask it to call `everett_ls`."), "{summary}");
    assert!(!summary.contains("Remote setup pending"), "{summary}");
    assert!(fx.home().join(".claude/settings.json").exists());
    p.send("q");
    p.exited();
    assert!(!p.screen().contains("Do not include credentials."));
    assert!(fx.home().join(".everett/onboarding-complete").is_file());
}

#[cfg(unix)]
#[test]
fn onboard_tui_compact_summary_covers_both_configured_clients() {
    let fx = fixture_with_session();
    plant(&fx, "codex.jsonl", ".codex/sessions/2026/09/20/rollout-x-1.jsonl");
    let mut p = spawn_tui_with(&fx, &[], 54, 14);
    p.see("Welcome to Everett");
    p.send("\r\r");
    p.see("Review your setup");
    p.send("a");
    p.see("Local setup applied");
    let summary = p.screen();
    for line in ["Restart Claude Code and Codex.", "Ask each to call `everett_ls`.", "Local tools need no sign-in."] {
        assert!(summary.contains(line), "{summary}");
    }
    assert!(!summary.contains("Remote setup pending"), "{summary}");
    p.send("q");
    p.exited();
}

#[cfg(unix)]
#[test]
fn onboard_tui_agents_empty_and_hermes_plugin_guide() {
    let fx = fixture();
    let mut p = spawn_tui(&fx);
    p.see("Welcome to Everett");
    p.send("\r");
    p.see("No supported agents found");
    p.see("everett onboard again.");
    p.send("q");
    p.see("Setup stopped. Applied changes, if any, are kept.");

    std::fs::create_dir_all(fx.home().join(".hermes")).unwrap();
    let mut p = spawn_tui_with(&fx, &[], 54, 14);
    p.see("Welcome to Everett");
    p.see("Enter ↵   Continue on this computer");
    p.send("\r");
    p.see("plugin (d)");
    p.see("Enter ↵   Continue without integrations");
    p.send(" d");
    p.see("Hermes Agent plugin");
    p.see("hermes plugins install");
    p.send("b\r");
    p.see("Hermes Agent / setup guide");
    p.see("hermes plugins install");
    p.send("\r");
    p.see("Review your setup");
    p.send("a");
    p.see("Enable the Hermes plugin");
    p.send("q");
    p.exited();
    assert!(!fx.home().join(".hermes/config.yaml").exists());
}

#[cfg(unix)]
#[test]
fn onboard_tui_custom_agent_selection_survives_resize_and_back() {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/app/claude.jsonl");
    plant(
        &fx,
        "codex.jsonl",
        ".codex/sessions/2026/09/20/rollout-x-1.jsonl",
    );
    let mut p = spawn_tui(&fx);
    p.see("Welcome to Everett");
    p.send("\r");
    p.see("Choose your agents");
    p.see("[x] Claude Code");
    p.see("[x] Codex");
    println!("80x24 agent selection:\n{}", p.screen());
    p.send("d");
    p.see("Claude Code / setup details");
    p.see(".claude/settings");
    p.send("k");
    p.see(".claude.json");
    p.send(" \r");
    p.see("[-] Claude Code");
    p.see("Custom selection.");
    p.resize(54, 14);
    p.see("Enter ↵   Continue with 2 agents");
    p.send("j");
    p.see("Selected. Changes are reviewed before applying.");
    let compact = p.screen();
    assert!(compact.contains("[-] Claude Code") && compact.contains("[x] Codex"), "{compact}");
    println!("54x14 agent selection:\n{}", p.screen());
    p.send("d");
    p.see("Codex / setup details");
    assert!(p.screen().contains("~/.codex/hooks.json"));
    p.send("k");
    p.see("Everett tools (MCP server)");
    p.see("File changed on apply:");
    assert!(p.screen().contains("~/.codex/config.toml"));
    p.resize(80, 24);
    p.see("Receive messages after tool calls");
    assert!(p.screen().contains("> ☑ Everett tools (MCP server)"));
    p.send("b");
    p.see("Choose your agents");
    p.send("\r");
    p.see("Review your setup");
    p.see("Instruction files stay unchanged.");
    p.see("Claude Code / hooks");
    p.see("Codex / hooks + tools");
    p.resize(54, 14);
    p.see("Apply local changes");
    let review = p.screen();
    for line in ["Claude Code / hooks", "Codex / hooks + tools", "Instruction files stay unchanged.", "Apply local changes"] {
        assert!(review.contains(line), "{review}");
    }
    p.resize(80, 24);
    p.send("d");
    p.see("~/.claude/settings.json");
    p.see("~/.codex/hooks.json");
    p.send("b");
    p.see("Review your setup");
    p.send("b");
    p.see("[-] Claude Code");
    p.send("q");
    p.see("Setup stopped. Applied changes, if any, are kept.");
    assert!(!fx.home().join(".claude/settings.json").exists());
    assert!(!fx.home().join(".claude.json").exists());
    assert!(!fx.home().join(".codex/config.toml").exists());
}

#[cfg(unix)]
#[test]
fn onboard_tui_keeps_an_alternate_profile_path_explicit() {
    let fx = fixture_with_session();
    let user = fixture();
    let mut cmd = tui_command(&fx, &[]);
    cmd.env("HOME", user.home()).env("EVERETT_NO_ANIM", "1");
    let mut p = spawn_tui_command(cmd, 130, 30);
    p.see("Welcome to Everett");
    p.send("\rd");
    p.see("Claude Code / setup details");
    p.see(&fx.home().join(".claude/settings.json").display().to_string());
    p.send("q");
    p.exited();
    assert!(!fx.home().join(".claude/settings.json").exists());
}

#[cfg(unix)]
#[test]
fn undersized_terminal_shows_the_required_dimensions() {
    let fx = fixture();
    let mut p = spawn_tui(&fx);
    p.see("Welcome to Everett");
    for (cols, rows) in [(40, 10), (16, 1)] {
        p.resize(cols, rows);
        p.see("54x14");
    }
    p.resize(54, 14);
    p.see("Welcome to Everett");
    p.send("q");
    p.exited();
}

#[cfg(unix)]
#[test]
fn onboard_tui_deselected_agent_preserves_existing_settings() {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/app/claude.jsonl");
    plant(
        &fx,
        "codex.jsonl",
        ".codex/sessions/2026/09/20/rollout-x-1.jsonl",
    );
    let settings = "{\"permissions\":{\"allow\":[\"Read\"]}}\n";
    let mcp = "{\"mcpServers\":{\"other\":{\"command\":\"other\"}}}\n";
    fx.write(".claude/settings.json", settings);
    fx.write(".claude.json", mcp);
    let mut p = spawn_tui_with(&fx, &["--no-backfill"], 80, 24);
    p.see("Welcome to Everett");
    p.send("\r");
    p.see("Choose your agents");
    p.send(" ");
    p.see("[ ] Claude Code");
    p.see("Skipped. Existing settings will be left as they are.");
    p.send("\r");
    p.see("Review your setup");
    p.send("a");
    p.see("Local setup applied");
    p.see("Restart Codex.");
    assert!(!p.screen().contains("Restart Claude Code"));
    p.send("\r");
    p.see("Print prompt and finish");
    p.send("q");
    p.exited();
    assert!(!p.screen().contains("Do not include credentials."));
    assert_eq!(
        std::fs::read_to_string(fx.home().join(".claude/settings.json")).unwrap(),
        settings
    );
    assert_eq!(
        std::fs::read_to_string(fx.home().join(".claude.json")).unwrap(),
        mcp
    );
    assert!(
        std::fs::read_to_string(fx.home().join(".codex/config.toml"))
            .unwrap()
            .contains("mcp_servers.everett")
    );
}

#[cfg(unix)]
#[test]
fn onboard_tui_agent_toggle_respects_no_mcp() {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/app/claude.jsonl");
    let mut p = spawn_tui_with(&fx, &["--no-mcp", "--no-backfill"], 80, 24);
    p.see("Welcome to Everett");
    p.send("\r");
    p.see("Choose your agents");
    p.send("  ");
    p.see("[x] Claude Code");
    p.send("\r");
    p.see("Review your setup");
    p.send("a");
    p.see("Local setup applied");
    assert!(!p.screen().contains("Agent tools are not verified yet."));
    p.send("\r");
    p.exited();
    assert!(!fx.home().join(".claude.json").exists());
    let settings: Value = serde_json::from_str(
        &std::fs::read_to_string(fx.home().join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    assert!(settings["hooks"]["SessionStart"].is_array());
}

#[cfg(unix)]
#[test]
fn onboard_tui_animation_and_multiple_colors_reach_the_terminal() {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/app/claude.jsonl");
    plant(
        &fx,
        "codex.jsonl",
        ".codex/sessions/2026/09/20/rollout-x-1.jsonl",
    );
    std::fs::create_dir_all(fx.home().join(".hermes")).unwrap();
    let mut p = spawn_tui_command(tui_command(&fx, &["--no-backfill"]), 80, 24);
    p.see("Welcome to Everett");
    p.see("Enter ↵   Continue on this computer");
    let first = p.screen();
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_ne!(first, p.screen(), "welcome animation did not reach the PTY");
    let mut frames = Vec::new();
    let mut record = |p: &mut TuiProc, count| {
        for _ in 0..count {
            frames.push(p.frame());
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    record(&mut p, 45);
    let pressed = std::time::Instant::now();
    p.send("\r");
    p.see("Choose your agents");
    assert!(
        pressed.elapsed() < std::time::Duration::from_secs(2),
        "animation delayed input"
    );
    p.see("Enter ↵   Continue with 2 agents");
    record(&mut p, 12);
    p.send("j");
    record(&mut p, 10);
    p.send(" ");
    p.see("Skipped. Existing settings will be left as they are.");
    p.see("Enter ↵   Continue with 1 agent");
    record(&mut p, 10);
    p.send("j");
    p.see("HERMES PLUGIN");
    record(&mut p, 10);
    p.send("2");
    p.see("OpenAI Dots / setup needed");
    record(&mut p, 10);
    p.send(" ");
    p.see("[x] OpenAI Dots");
    record(&mut p, 10);
    p.send("3 ");
    p.see("[x] Muse");
    record(&mut p, 10);
    p.send("\r");
    p.see("Hermes Agent / setup guide");
    record(&mut p, 10);
    p.send("\r");
    p.see("OpenAI Dots / setup needed");
    record(&mut p, 10);
    p.send("\r");
    p.see("Muse / setup needed");
    record(&mut p, 10);
    p.send("\r");
    p.see("Review your setup");
    p.see("OpenAI Dots / pending, not added");
    record(&mut p, 10);
    let emitted: std::collections::HashSet<_> = frames
        .iter()
        .flat_map(|frame| {
            frame["cells"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|cell| cell[3].as_u64())
        })
        .collect();
    for index in [81, 114, 141, 209, 221] {
        assert!(
            emitted.contains(&index),
            "terminal never received palette color {index}: {emitted:?}"
        );
    }
    if let Ok(path) = std::env::var("EVERETT_TUI_FRAMES") {
        std::fs::write(
            path,
            serde_json::to_vec(&json!({"frame_ms": 50, "frames": frames})).unwrap(),
        )
        .unwrap();
    }
    p.send("q");
    p.see("Setup stopped. Applied changes, if any, are kept.");
    assert!(!fx.home().join(".everett/onboarding-complete").exists());
}

#[cfg(unix)]
#[test]
fn onboard_tui_motion_and_color_can_be_disabled_independently() {
    let fx = fixture();
    let mut p = spawn_tui(&fx);
    p.see("Welcome to Everett");
    p.see("q quit");
    let first = p.frame();
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(
        first == p.frame(),
        "EVERETT_NO_ANIM changed a complete terminal frame"
    );
    assert!(first["cells"]
        .as_array()
        .unwrap()
        .iter()
        .any(|cell| cell[3].is_number()));
    p.send("q");
    p.see("Setup stopped. Applied changes, if any, are kept.");

    let mut cmd = tui_command(&fx, &[]);
    cmd.env("NO_COLOR", "1");
    let mut p = spawn_tui_command(cmd, 80, 24);
    p.see("Welcome to Everett");
    p.see("q quit");
    let first = p.frame();
    std::thread::sleep(std::time::Duration::from_millis(200));
    let second = p.frame();
    assert_ne!(first, second, "NO_COLOR unexpectedly stopped motion");
    for frame in [first, second] {
        assert!(frame["cells"]
            .as_array()
            .unwrap()
            .iter()
            .all(|cell| cell[3].is_null() && cell[4].is_null()));
    }
    p.send("\x03");
    p.see("Setup stopped. Applied changes, if any, are kept.");
}

#[cfg(unix)]
#[test]
fn onboard_tui_optional_explanation_and_account_back_navigation() {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/app/claude.jsonl");
    let mut p = spawn_tui(&fx);
    p.see("Enter ↵   Continue on this computer");
    p.send("d");
    p.see("What can Everett do?");
    p.see("Hand off work");
    p.see("Share context");
    p.see("Get a reply");
    p.send("2");
    p.see("Claude Code / Codex / OMP / Pi / Hermes");
    p.see("No account for local tools; relay needs sign-in.");
    p.send("3");
    p.see("OpenAI Dots / Grok Bot");
    p.see("Hark: connection support needs verification.");
    p.see("Queued work is not a confirmed reply.");
    p.send("4");
    p.see("Muse registers as an external inbox agent.");
    p.resize(54, 14);
    p.see("1 Overview");
    p.see("Enter ↵   Check this computer");
    p.send("jjjjjjjjjjjjjjj");
    p.see("Verify send, inbox read and reply.");
    p.send("b");
    p.see("Welcome to Everett");
    p.see("Cloudflare sign-in unavailable.");
    p.send("d\r");
    p.see("Choose your agents");
    p.send("b");
    p.see("Welcome to Everett");
    p.send("\r3q");
    p.see("Setup stopped. Applied changes, if any, are kept.");
    assert!(!fx.home().join(".claude/settings.json").exists());
    assert!(!fx.home().join(".claude.json").exists());
    assert!(!fx.home().join(".everett/onboarding-complete").exists());
}

#[cfg(unix)]
#[test]
fn onboard_tui_cloud_vm_choices_remain_pending_and_cancel_without_writes() {
    let fx = fixture();
    let mut p = spawn_tui(&fx);
    p.see("Welcome to Everett");
    p.send("\r2");
    p.see("OpenAI Dots / setup needed");
    p.see("Hark / unverified");
    p.send(" ");
    p.see("[x] OpenAI Dots");
    p.send("3 ");
    p.see("[x] Muse / setup needed");
    p.resize(54, 14);
    p.see("Review connection setup");
    p.send("\r");
    p.see("OpenAI Dots / setup needed");
    p.send("\x1b[F");
    p.see("It stays pending; no client grant is added.");
    p.send("\r");
    p.see("Muse / setup needed");
    p.resize(80, 26);
    p.see("Register the receiving inbox inside the Muse VM.");
    let screen = p.screen();
    let mut vm_step = screen
        .lines()
        .skip_while(|line| !line.contains("Register the receiving inbox"));
    assert!(vm_step.next().is_some(), "{screen}");
    assert_eq!(
        vm_step.next().map(str::trim),
        Some("everett external add --id muse --harness muse-agent"),
        "{screen}"
    );
    p.see("--replace --device 'PEER/muse-agent/muse'");
    p.resize(54, 14);
    // The 54-col wrap is the redraw signal. "Muse / setup needed"
    // was already on the 80x26 screen, so see() would return too early
    // and Enter could be dropped before the resize settled.
    p.see_line_ending("--harness");
    p.see("muse-agent");
    p.send("\r");
    p.see("Review your setup");
    p.see("OpenAI Dots / pending, not added");
    p.see("Muse / pending, not added");
    p.send("bb");
    p.see("OpenAI Dots / setup needed");
    p.send("b");
    p.see("Choose your agents");
    p.send("2");
    p.see("[x] OpenAI Dots");
    p.send("3");
    p.see("[x] Muse");
    p.send("q");
    p.see("Setup stopped. Applied changes, if any, are kept.");
    assert!(!fx.home().join(".everett/auth.json").exists());
    assert!(!fx.home().join(".everett/external").exists());
    assert!(!fx.home().join(".everett/onboarding-complete").exists());
}

#[cfg(unix)]
#[test]
fn onboard_tui_review_hides_advanced_and_preserves_opt_in() {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/app/claude.jsonl");
    let mut p = spawn_tui_with(&fx, &[], 54, 14);
    p.see("Welcome to Everett");
    p.send("\r\r");
    p.see("Review your setup");
    p.send("\x1b[F");
    p.see("Older cards: off / nightly merge: off");
    p.see("Apply local changes");
    p.send("v");
    p.see("Advanced / optional");
    p.send("2");
    p.see("Backfill cards / optional");
    p.see("☐ enabled");
    p.see("Enable to count older sessions.");
    p.send(" \r\r");
    p.see("Review your setup");
    p.send("\x1b[F");
    p.see("Older cards: on / nightly merge: off");
    p.send("b\r");
    p.see("Review your setup");
    p.send("\x1b[F");
    p.see("Older cards: on / nightly merge: off");
    p.send("q");
    p.see("Setup stopped. Applied changes, if any, are kept.");
    assert!(!fx.home().join(".everett/cards").exists());
}

#[cfg(unix)]
#[test]
fn onboard_tui_apply_failure_has_no_completion_marker() {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/app/claude.jsonl");
    let broken = "{invalid mcp config";
    fx.write(".claude.json", broken);
    let mut p = spawn_tui(&fx);
    p.see("Welcome to Everett");
    p.send("\r\r");
    p.see("Review your setup");
    p.send("a");
    p.see("Setup needs attention");
    p.see("Run: everett doctor");
    p.send("d");
    p.see("Needs attention:");
    p.see("claude tools:");
    p.send("b\r");
    p.exited();
    assert_eq!(
        std::fs::read_to_string(fx.home().join(".claude.json")).unwrap(),
        broken
    );
    assert!(!fx.home().join(".everett/onboarding-complete").exists());
    let out = fx.run(&["onboard", "--yes", "--no-backfill"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).contains("setup needs attention"));
    assert!(!fx.home().join(".everett/onboarding-complete").exists());
}

#[cfg(unix)]
#[test]
fn onboard_tui_remote_only_apply_never_claims_a_connection() {
    let fx = fixture();
    let mut p = spawn_tui(&fx);
    p.see("Welcome to Everett");
    p.send("\r2 \r");
    p.see("OpenAI Dots / setup needed");
    p.send("\r");
    p.see("Review your setup");
    p.send("a");
    p.see("Remote setup pending");
    p.see("No cloud client or VM connection was added.");
    p.see("Press d for OpenAI Dots setup steps.");
    p.send("d\x1b[F");
    p.see("It stays pending; no client grant is added.");
    p.send("b\r");
    p.exited();
    assert!(!fx.home().join(".everett/auth.json").exists());
    assert!(!fx.home().join(".everett/external").exists());
}

#[cfg(unix)]
#[test]
fn onboard_tui_masked_key_accepts_q_and_escape_cancels() {
    let fx = fixture();
    let mut p = spawn_tui(&fx);
    p.see("Welcome to Everett");
    p.send("\r\rv1p");
    p.see("Paste the Jev key");
    p.send("qx");
    p.see("> **");
    assert!(!p.screen().contains("qx"));
    p.send("\x1b");
    p.see("Setup stopped. Applied changes, if any, are kept.");
    assert!(!fx.home().join(".everett/config.toml").exists());
    assert!(!fx.home().join(".everett/onboarding-complete").exists());
}

#[cfg(unix)]
#[test]
fn onboard_tui_too_small_terminal_cannot_apply_hidden_review() {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/app/claude.jsonl");
    let mut p = spawn_tui(&fx);
    p.see("Welcome to Everett");
    p.send("\r\r");
    p.see("Review your setup");
    p.resize(40, 10);
    p.see("terminal too small");
    p.send("a\r");
    std::thread::sleep(std::time::Duration::from_millis(200));
    p.see("terminal too small");
    assert!(!fx.home().join(".claude/settings.json").exists());
    assert!(!fx.home().join(".claude.json").exists());
    p.resize(54, 14);
    p.see("Review your setup");
    p.send("q");
    p.see("Setup stopped. Applied changes, if any, are kept.");
    assert!(!fx.home().join(".everett/onboarding-complete").exists());
}
