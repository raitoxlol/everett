use everett::route::{is_coordinator, local_route, rank, relevant_sessions, route_with};
use everett::session::{now, Session};
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;

const ASK: &str = "what's the status of atlas";

#[allow(clippy::too_many_arguments)]
fn session(harness: &str, id: &str, cwd: &str, age: f64, title: &str, card: &str, first: &str, last: &str) -> Session {
    let mut s = Session::new(harness, id, cwd, &format!("/tmp/{}.jsonl", id), "", now() - age);
    s.title = title.into();
    s.card = card.into();
    s.first_user = first.into();
    s.last_user = last.into();
    s
}

fn coordinator() -> Session {
    session("claude", "coord-1", "/Users/alice", 300.0, "Session sweep",
        "Coordinator session: using Everett to list sessions and ask the Atlas session about its status.",
        "use everett to check on my other sessions", "everett_send: asking the atlas session for a status update")
}

fn worker() -> Session {
    session("codex", "work-1", "/Users/alice/Atlas", 3600.0, "Atlas ingest pipeline",
        "Implementing the Atlas ingest pipeline; wiring up the scheduler next.",
        "build the atlas ingest pipeline", "wired up the scheduler for atlas ingest")
}

fn caller() -> Session {
    session("claude", "caller-1", "/Users/alice", 10.0, "Routing question", "Asking everett to route a request about atlas.", "", "")
}

fn ids(pool: &[Session]) -> Vec<&str> {
    pool.iter().map(|s| s.id.as_str()).collect()
}

#[test]
fn coordinator_detection() {
    assert!(is_coordinator(&coordinator()));
    assert!(!is_coordinator(&worker()));
}

#[test]
fn relevant_sessions_drop_coordinators_and_the_caller_but_never_strand() {
    let pool = relevant_sessions(ASK, &[coordinator(), worker()], None);
    assert_eq!(ids(&pool), ["work-1"]);
    let pool = relevant_sessions(ASK, &[worker(), caller()], Some("caller-1"));
    assert!(!ids(&pool).contains(&"caller-1"));
    let pool = relevant_sessions(ASK, &[coordinator()], None);
    assert_eq!(ids(&pool), ["coord-1"]);
}

#[test]
fn local_router_picks_the_worker() {
    let r = local_route(ASK, &[coordinator(), worker()], Some(now()), None);
    if r["decision"] == "SESSION" {
        assert_eq!(r["session"]["id"], "work-1");
    } else {
        assert_eq!(r["decision"], "ASK");
        assert!(r.get("suggested").and_then(|v| v.as_str()).unwrap_or("").contains("Atlas"), "{r:?}");
    }
    let r = local_route(ASK, &[coordinator(), worker(), caller()], Some(now()), Some("caller-1"));
    assert_ne!(r.get("session").map(|s| s["id"].clone()), Some(json!("caller-1")));
}

#[test]
fn moving_a_shared_title_term_to_an_opening_keeps_routing_ambiguous() {
    let mut sessions = [
        session("claude", "first", "", 0.0, "Zirconium", "", "Maintenance", "the"),
        session("claude", "second", "", 0.0, "Zirconium", "", "Maintenance", "the"),
    ];
    let at = sessions[0].last_active;
    sessions[1].last_active = at;

    let baseline = local_route("zirconium", &sessions, Some(at), None);
    assert_eq!(baseline["decision"], "ASK", "{baseline:?}");
    assert_eq!(baseline["confidence"], 0.55);

    sessions[1].title = "Maintenance".into();
    sessions[1].first_user = "Zirconium".into();
    let result = local_route("zirconium", &sessions, Some(at), None);
    assert_eq!(result["decision"], "ASK", "{result:?}");
    assert_eq!(result["confidence"], baseline["confidence"]);
}

fn assert_opening_change_keeps_routing_ambiguous(
    title: &str, latest: &str, opening: &str, replacement: &str,
) {
    let mut sessions = ["c-1", "c-2"].map(|id| {
        session("claude", id, "/work/app", 0.0, title, "", opening, latest)
    });
    let at = sessions[0].last_active;
    sessions[1].last_active = at;

    let baseline = local_route("zirconium", &sessions, Some(at), None);
    assert_eq!(baseline["decision"], "ASK", "{baseline:?}");
    assert_eq!(baseline["confidence"], 0.55);

    sessions[1].first_user = replacement.into();
    let result = local_route("zirconium", &sessions, Some(at), None);
    assert_eq!(result["decision"], "ASK", "{result:?}");
    assert_eq!(result["confidence"], baseline["confidence"]);
}

#[test]
fn opening_that_repeats_normalized_title_keeps_routing_ambiguous() {
    assert_opening_change_keeps_routing_ambiguous(
        "Zirconium", "Review dashboard provisioning notes", "Maintenance", "The ZIRCONIUM!",
    );
}

#[test]
fn opening_that_repeats_normalized_latest_request_keeps_routing_ambiguous() {
    assert_opening_change_keeps_routing_ambiguous(
        "Review dashboard provisioning notes", "Zirconium", "Maintenance", "The ZIRCONIUM!",
    );
}

#[test]
fn opening_that_reorders_title_tokens_keeps_routing_ambiguous() {
    assert_opening_change_keeps_routing_ambiguous(
        "Zirconium telemetry", "Review dashboard provisioning notes",
        "Zirconium telemetry", "Telemetry zirconium",
    );
}

#[test]
fn opening_that_reorders_latest_request_tokens_keeps_routing_ambiguous() {
    assert_opening_change_keeps_routing_ambiguous(
        "Review dashboard provisioning notes", "Zirconium telemetry",
        "Zirconium telemetry", "Telemetry zirconium",
    );
}

#[test]
fn opening_that_repeats_a_title_query_term_keeps_routing_ambiguous() {
    assert_opening_change_keeps_routing_ambiguous(
        "Zirconium telemetry", "Review dashboard provisioning notes",
        "Zirconium telemetry", "Zirconium telemetry zirconium",
    );
}

#[test]
fn opening_that_repeats_a_title_non_query_term_keeps_routing_ambiguous() {
    assert_opening_change_keeps_routing_ambiguous(
        "Zirconium telemetry", "Review dashboard provisioning notes",
        "Zirconium telemetry", "Zirconium telemetry telemetry",
    );
}

#[test]
fn opening_that_repeats_a_latest_request_query_term_keeps_routing_ambiguous() {
    assert_opening_change_keeps_routing_ambiguous(
        "Review dashboard provisioning notes", "Zirconium telemetry",
        "Zirconium telemetry", "Zirconium telemetry zirconium",
    );
}

#[test]
fn opening_that_repeats_a_latest_request_non_query_term_keeps_routing_ambiguous() {
    assert_opening_change_keeps_routing_ambiguous(
        "Review dashboard provisioning notes", "Zirconium telemetry",
        "Zirconium telemetry", "Zirconium telemetry telemetry",
    );
}

#[test]
fn distinct_opening_that_repeats_the_query_term_keeps_routing_ambiguous() {
    assert_opening_change_keeps_routing_ambiguous(
        "Maintenance dashboard", "Review pending provisioning notes",
        "Zirconium storage", "Zirconium storage zirconium",
    );
}

#[test]
fn distinct_opening_that_repeats_a_non_query_term_keeps_routing_ambiguous() {
    assert_opening_change_keeps_routing_ambiguous(
        "Maintenance dashboard", "Review pending provisioning notes",
        "Zirconium storage", "Zirconium storage storage storage storage storage",
    );
}

fn opening_match_pair(title: &str, latest: &str, opening: &str) -> [Session; 2] {
    let mut sessions = ["c-1", "c-2"].map(|id| {
        session("claude", id, "/work/app", 0.0, title, "", opening, latest)
    });
    sessions[1].last_active = sessions[0].last_active;
    sessions
}

fn assert_echo_keeps_routing_ambiguous(mut sessions: [Session; 2], echo: impl FnOnce(&mut Session)) {
    let at = Some(sessions[0].last_active);
    let baseline = local_route("zirconium", &sessions, at, None);
    assert_eq!(baseline["decision"], "ASK", "{baseline:?}");
    assert_eq!(baseline["confidence"], 0.55);

    echo(&mut sessions[1]);
    let result = local_route("zirconium", &sessions, at, None);
    assert_eq!(result["decision"], "ASK", "{result:?}");
    assert_eq!(result["confidence"], baseline["confidence"], "{result:?}");
}

#[test]
fn title_echoing_the_opening_keeps_routing_ambiguous() {
    assert_echo_keeps_routing_ambiguous(
        opening_match_pair(
            "Maintenance dashboard", "Review pending provisioning notes", "Zirconium storage",
        ),
        |session| session.title = "Zirconium storage".into(),
    );
}

#[test]
fn latest_request_echoing_the_opening_keeps_routing_ambiguous() {
    assert_echo_keeps_routing_ambiguous(
        opening_match_pair(
            "Review pending provisioning notes", "Maintenance dashboard", "Zirconium storage",
        ),
        |session| session.last_user = "Storage zirconium".into(),
    );
}

#[test]
fn title_echoing_the_opening_does_not_add_to_a_latest_request_match() {
    assert_echo_keeps_routing_ambiguous(
        opening_match_pair(
            "Review pending provisioning notes", "Review zirconium provisioning notes",
            "Zirconium storage dashboard reports",
        ),
        |session| session.title = "Zirconium storage dashboard reports".into(),
    );
}

#[test]
fn unequal_length_opening_echo_preserves_card_scores() {
    let mut sessions = opening_match_pair(
        "Maintenance",
        "the",
        "Zirconium storage dashboard provisioning networking reports",
    );
    for session in &mut sessions {
        session.cwd.clear();
        session.card = "zirconium zirconium zirconium".into();
    }
    let at = Some(sessions[0].last_active);
    let baseline = rank("zirconium", &sessions, at);
    let original = local_route("zirconium", &sessions, at, None);
    assert_eq!(original["decision"], "ASK", "{original:?}");
    assert_eq!(original["confidence"], 0.55);

    sessions[0].last_user = sessions[0].first_user.clone();
    let result = local_route("zirconium", &sessions, at, None);
    assert_eq!(result["decision"], "ASK", "{result:?}");
    assert_eq!(result["confidence"], original["confidence"]);
    assert_eq!(rank("zirconium", &sessions, at), baseline);
}

#[test]
fn unrelated_echo_preserves_project_term_scores() {
    let mut sessions = opening_match_pair(
        "Maintenance",
        "the",
        "storage dashboard provisioning networking reports",
    );
    for session in &mut sessions {
        session.cwd = "/work/zirconium-lab".into();
    }
    let at = Some(sessions[0].last_active);
    for query in ["zirconium", "zirconium lab"] {
        let baseline = rank(query, &sessions, at);
        assert!(baseline[0].0 > 0.0);
        let mut echoed = sessions.clone();
        echoed[0].last_user = echoed[0].first_user.clone();
        assert_eq!(rank(query, &echoed, at), baseline);
    }
}

#[test]
fn adding_common_query_terms_to_the_opening_preserves_the_winner() {
    let common = "storage status dashboard telemetry accounts reports notifications provisioning";
    let query = format!("zirconium hafnium {common}");
    let mut sessions = vec![
        session("claude", "winner", "", 0.0, "Maintenance", "", "zirconium hafnium", ""),
        session("claude", "older", "", 0.0, "Zirconium", "", "", ""),
    ];
    let at = sessions[0].last_active;
    sessions[1].last_active = at - 72.0 * 3600.0 * (1.0 / 0.54 - 1.0);
    for i in 0..40 {
        let mut background =
            session("claude", &format!("background-{i}"), "", 0.0, "Maintenance", "", common, "");
        background.last_active = at;
        sessions.push(background);
    }
    let at = Some(at);
    let baseline = rank(&query, &sessions, at);
    let rare_score = rank("zirconium hafnium", &sessions, at)[0].0;
    assert_eq!((&*baseline[0].1, baseline[0].2), ("s0", 0.2));
    let original = local_route(&query, &sessions, at, None);
    assert_eq!(original["decision"], "ASK", "{original:?}");
    assert_eq!(original["confidence"], 0.554);
    assert!(original["suggested"].as_str().unwrap().starts_with("id=winner "));

    sessions[0].first_user.clone_from(&query);
    let updated = rank(&query, &sessions, at);
    let new_winner = updated.iter().find(|(_, key, _)| key == "s0").unwrap();
    let result = local_route(&query, &sessions, at, None);
    assert_eq!(new_winner.2, 1.0);
    assert!(
        new_winner.0 > baseline[0].0,
        "{:?} -> {:?}, {result:?}",
        baseline[0], new_winner
    );
    assert_eq!(rank("zirconium hafnium", &sessions, at)[0].0, rare_score);
    assert_eq!(&*updated[0].1, "s0");
    assert_eq!(result["session"]["id"], "winner", "{result:?}");
    assert_eq!(result["confidence"], 0.803);
}

#[test]
fn mixed_titles_use_the_same_scale_for_duplicate_matches() {
    let context = "dashboard telemetry networking storage imports accounts reports queries settings \
                   notifications indexes models sensors alarms controls serial buffers timing planner cache";
    let mut sessions = [
        session("claude", "untitled", "", 0.0, "", context, "zirconium", "zirconium"),
        session("claude", "titled", "", 0.0, "zirconium", context, "maintenance", "maintenance"),
    ];
    let at = Some(sessions[0].last_active);
    sessions[1].last_active = sessions[0].last_active;

    let tied = local_route("zirconium", &sessions, at, None);
    assert_eq!(tied["decision"], "ASK", "{tied:?}");
    assert_eq!(tied["confidence"], 0.55);
    let ranked = rank("zirconium", &sessions, at);
    assert_eq!(ranked[0].0, ranked[1].0);
    assert_eq!(ranked[0].2, ranked[1].2);

    sessions[0].last_user = "zirconium hafnium".into();
    let distinct_match = local_route("zirconium hafnium", &sessions, at, None);
    assert_eq!(distinct_match["session"]["id"], "untitled", "{distinct_match:?}");
}

#[test]
fn opening_only_term_can_resolve_a_partial_title_match() {
    let mut sessions = opening_match_pair("Zirconium dashboard", "Review notes", "Zirconium storage");
    sessions[1].first_user = "Zirconium".into();
    let at = Some(sessions[0].last_active);
    let result = local_route("zirconium storage", &sessions, at, None);
    assert_eq!(result["decision"], "SESSION", "{result:?}");
    assert_eq!(result["session"]["id"], "c-1", "{result:?}");
}

const INCIDENTAL_ZIRCONIUM: &str = "Check dashboard filters, update charts, review layout, permissions, \
    navigation, telemetry, billing, alerts, settings, caching, and compare the zirconium screenshot.";

#[test]
fn dedicated_zirconium_session_outranks_fresher_incidental_mention() {
    let mut sessions = [
        session("claude", "zirconium", "/work/app", 0.0, "Zirconium audit", "", "Investigate zirconium", "the"),
        session("claude", "dashboard", "/work/app", 0.0, "Dashboard maintenance", "", "Review charts", INCIDENTAL_ZIRCONIUM),
    ];
    let at = sessions[1].last_active;
    sessions[0].last_active = at - 24.0 * 3600.0;

    let result = local_route("zirconium", &sessions, Some(at), None);
    assert_eq!(result["decision"], "SESSION", "{result:?}");
    assert_eq!(result["session"]["id"], "zirconium", "{result:?}");
    assert_eq!(result["confidence"], 0.775);

    sessions[0].last_active = at - 96.0 * 3600.0;
    let much_older = local_route("zirconium", &sessions, Some(at), None);
    assert_eq!(much_older["session"]["id"], "zirconium", "{much_older:?}");
    assert_eq!(much_older["confidence"], result["confidence"]);
}

#[test]
fn focused_corroboration_is_capped_and_normalized_copies_preserve_scores() {
    let mut sessions = opening_match_pair("Zirconium audit", "", "");
    let at = Some(sessions[0].last_active);
    let baseline = rank("zirconium", &sessions, at);

    sessions[0].first_user = "The zirconium! Audit. Zirconium.".into();
    assert_eq!(rank("zirconium", &sessions, at), baseline);

    sessions[0].first_user = "Investigate zirconium".into();
    let corroborated = rank("zirconium", &sessions, at);
    assert_eq!(corroborated[0].0, 1.5 * baseline[0].0);
    assert_eq!(corroborated[0].2, baseline[0].2);
    assert_eq!(corroborated[1], baseline[1]);

    sessions[0].last_user = "Zirconium investigate investigate".into();
    assert_eq!(rank("zirconium", &sessions, at), corroborated);
    sessions[0].card = "Zirconium".into();
    assert_eq!(rank("zirconium", &sessions, at), corroborated);
    sessions[0].card = "Review zirconium".into();
    assert_eq!(rank("zirconium", &sessions, at), corroborated);
}

#[test]
fn a_visible_context_term_shared_in_full_does_not_corroborate() {
    use everett::adapters::claude;

    let query = "zirconium hafnium";
    let padding = " the".repeat(50);
    let opening = format!("{query} alpha{padding} beta");
    let latest = format!("{query} beta{padding} gamma");
    let mut log = tempfile::NamedTempFile::new().unwrap();
    for content in [&opening, &latest] {
        let row = json!({"type": "user", "sessionId": "c-1", "cwd": "/work/app",
            "message": {"role": "user", "content": content}});
        writeln!(log, "{row}").unwrap();
    }
    let candidate = claude::parse(log.path()).unwrap();
    let control = session("claude", "c-2", "/work/app", 0.0, query, "", "", "");
    let ranked = rank(query, &[candidate, control], None);
    assert_eq!((ranked[0].0, ranked[0].2), (ranked[1].0, ranked[1].2), "{ranked:?}");
}

#[test]
fn exact_query_aliases_in_different_sessions_share_rarity_and_coverage() {
    let sessions = [
        session("claude", "composed", "", 0.0, "zirconium café", "", "", ""),
        session("claude", "decomposed", "", 0.0, "zirconium cafe\u{301}", "", "", ""),
        session("claude", "background", "", 0.0, "maintenance", "", "", ""),
    ];
    let query = "zirconium café cafe\u{301} hafnium";
    let ranked = rank(query, &sessions, None);
    let rarity = (1.0_f64 + 1.5 / 2.5).ln();
    for &(score, _, coverage) in &ranked[..2] {
        assert_eq!((score, coverage), (2.0 * rarity, 2.0 / 3.0), "{ranked:?}");
    }
}

#[test]
fn opening_excerpts_preserve_source_evidence_under_normalization() {
    let mut sessions = opening_match_pair(
        "", "Audit zirconium", "Compare zirconium screenshot dashboards reports",
    );
    let at = Some(sessions[0].last_active);
    let query = "zirconium screensh";
    let baseline = rank(query, &sessions, at);
    for title in [
        "Compare zirconium",
        "Zirconium compare zirconium",
        "Compare zirconium screenshot",
        "SCREENSHOT: Zirconium compare zirconium",
    ] {
        sessions[0].title = title.into();
        assert_eq!(rank(query, &sessions, at), baseline, "{title}");
    }
}

#[test]
fn adapter_clipped_opening_excerpts_do_not_index_a_partial_word() {
    for (filler, partial, complete) in [
        (format!("{}a ", "the ".repeat(23)), "screensh", "screenshot"),
        ("the ".repeat(25), "屏幕", "屏幕截图"),
    ] {
        let opening = format!("{filler}Compare zirconium {complete}");
        let mut sessions = opening_match_pair("", "Audit zirconium", &opening);
        let at = Some(sessions[0].last_active);
        let query = format!("zirconium {partial}");
        let baseline = rank(&query, &sessions, at);

        let mut log = tempfile::NamedTempFile::new().unwrap();
        for line in [
            json!({"type": "user", "sessionId": "c-1", "cwd": "/work/app",
                "message": {"role": "user", "content": opening}}),
            json!({"type": "user", "message": {"role": "user", "content": "Audit zirconium"}}),
            json!({"type": "ai-title", "aiTitle": opening}),
        ] {
            writeln!(log, "{line}").unwrap();
        }
        sessions[0] = everett::adapters::claude::parse(log.path()).unwrap();
        sessions[0].last_active = sessions[1].last_active;
        assert!(sessions[0].title.ends_with(partial), "{}", sessions[0].title);
        assert_eq!(rank(&query, &sessions, at), baseline);
        assert_eq!(rank(&format!("zirconium {complete}"), &sessions, at)[0].2, 1.0);

        // A complete occurrence in another field still counts.
        sessions[0].last_user = format!("Inspect {partial}");
        let independent = rank(partial, &sessions, at);
        assert_eq!((&*independent[0].1, independent[0].2), ("s0", 1.0));
    }
}

#[test]
fn adding_a_second_query_term_preserves_a_match_in_a_long_field() {
    let mut sessions = opening_match_pair(
        "", "the", "Review zirconium dashboard telemetry reports permissions",
    );
    let at = Some(sessions[0].last_active);
    let query = "zirconium hafnium";
    let baseline = rank(query, &sessions, at);
    sessions[0].first_user.push_str(" hafnium");
    let updated = rank(query, &sessions, at);
    assert_eq!((&*updated[0].1, updated[0].2), ("s0", 1.0));
    assert!(updated[0].0 > baseline[0].0);
    assert_eq!(updated[1], baseline[1]);
}

#[test]
fn recency_orders_equal_evidence_without_breaking_routing_ambiguity() {
    let mut sessions = opening_match_pair("Zirconium", "the", "Maintenance");
    let at = sessions[0].last_active;
    sessions[0].last_active = at - 24.0 * 3600.0;

    let result = local_route("zirconium", &sessions, Some(at), None);
    assert_eq!(result["decision"], "ASK", "{result:?}");
    assert_eq!(result["confidence"], 0.55);
    assert!(result["suggested"].as_str().unwrap().starts_with("id=c-2 "));
}

#[test]
fn recency_breaks_a_tie_between_different_terms_with_equal_weights() {
    // The finalists each match terms with document frequencies 2, 3 and 5,
    // but the term at frequency 5 appears in a different position.
    let mut sessions = [
        ("older", "alpha bravo echo"),
        ("newer", "alpha charlie delta"),
        ("background-1", "bravo charlie delta"),
        ("background-2", "bravo charlie delta"),
        ("background-3", "bravo delta echo"),
        ("background-4", "bravo delta echo"),
    ].map(|(id, title)| session("claude", id, "", 0.0, title, "", "", ""));
    let at = Some(sessions[1].last_active);
    sessions[0].last_active = sessions[1].last_active - 24.0 * 3600.0;
    let query = "alpha bravo charlie delta echo";

    let result = local_route(query, &sessions, at, None);
    let ranked = rank(query, &sessions, at);
    assert_eq!(result["decision"], "ASK", "{result:?}");
    assert!(
        result["suggested"].as_str().unwrap().starts_with("id=newer "),
        "{result:?}, {ranked:?}",
    );
    assert_eq!(ranked[0].0, ranked[1].0);
    assert_eq!(ranked[0].2, ranked[1].2);
}

#[test]
fn recency_breaks_a_tie_between_ordinary_and_corroborated_support() {
    let sessions = [
        session("claude", "older", "", 3600.0, "alpha bravo charlie delta", "", "", ""),
        session("claude", "newer", "", 60.0, "echo foxtrot golf audit", "", "foxtrot golf check", ""),
    ];
    let query = "alpha bravo charlie delta echo foxtrot golf";
    let at = Some(sessions[1].last_active);
    let ranked = rank(query, &sessions, at);

    assert_eq!(ranked[0].0, ranked[1].0, "{ranked:?}");
    assert_eq!(ranked[0].1, "s1", "{ranked:?}");
    let result = local_route(query, &sessions, at, None);
    assert_eq!(result["decision"], "ASK", "{result:?}");
    assert!(result["suggested"].as_str().unwrap().starts_with("id=newer "), "{result:?}");
}

#[test]
fn low_coverage_score_leader_asks_when_another_candidate_qualifies() {
    let mut sessions = [
        session("claude", "retention", "/work/app", 0.0, "Retry timeout", "", "the", "Retry timeout"),
        session("claude", "dashboard", "/work/app", 0.0, "Dashboard maintenance", "", "Review charts", INCIDENTAL_ZIRCONIUM),
        session("claude", "catalog", "/work/app", 0.0, "Retry timeouts inventory", "", "the",
            "retry timeout storage inventory provisioning billing telemetry dashboard documentation"),
        session("claude", "billing", "/work/app", 0.0, "Retry timeout review", "", "the",
            "retry timeout review storage inventory provisioning billing telemetry dashboard documentation"),
    ];
    let at = sessions[0].last_active;
    sessions[1].last_active = at;
    sessions[2].last_active = at - 48.0 * 3600.0;
    sessions[3].last_active = sessions[2].last_active;
    let query = "repair zirconium retry timeout during migration";

    let ranked = rank(query, &sessions, Some(at));
    assert_eq!((&*ranked[0].1, ranked[0].2), ("s1", 1.0 / 6.0));
    let result = local_route(query, &sessions, Some(at), None);
    assert_eq!(result["decision"], "ASK", "{result:?}");
    assert_eq!(result["confidence"], 0.35);
    assert!(result["suggested"].as_str().unwrap().starts_with("id=retention "));
    assert!(!result.contains_key("command"));
}

#[test]
fn coverage_fallback_searches_beyond_the_first_three_candidates() {
    let mut sessions = ["zirconium-a", "zirconium-b", "zirconium-c"].map(|id| {
        session("claude", id, "/work/app", 0.0, "Zirconium", "", "", "")
    }).to_vec();
    let at = sessions[0].last_active;
    sessions.push(session("claude", "retention", "/work/app", 0.0, "Retry timeout", "", "", ""));
    for i in 0..26 {
        let title = if i < 13 { "Retry" } else { "Timeout" };
        sessions.push(session("claude", &format!("background-{i}"), "/work/app", 0.0, title, "", "", ""));
    }
    let query = "repair zirconium retry timeout during migration";
    assert_eq!(rank(query, &sessions, Some(at))[3].1, "s3");

    let result = local_route(query, &sessions, Some(at), None);
    assert_eq!(result["decision"], "ASK", "{result:?}");
    assert!(result["suggested"].as_str().unwrap().starts_with("id=retention "));
    assert_eq!(result["candidates"][0], result["suggested"]);

    sessions.remove(3);
    let result = local_route(query, &sessions, Some(at), None);
    assert_eq!(result["decision"], "NEW", "{result:?}");
    assert_eq!(result["confidence"], 0.72);
}

fn choose(option: &str, confidence: f64) -> Map<String, Value> {
    json!({"choice": option, "confidence": confidence}).as_object().unwrap().clone()
}

fn assert_worker_only(criteria: &Map<String, Value>) {
    assert_eq!(criteria.len(), 3, "{criteria:?}");
    assert!(criteria.contains_key("new") && criteria.contains_key("none"));
    assert!(criteria["s0"].as_str().unwrap().contains("Atlas ingest pipeline"));
}

#[test]
fn jev_only_sees_the_worker_as_a_candidate() {
    let seen = Rc::new(RefCell::new(Map::new()));
    let s1 = seen.clone();
    let jev = move |_: &str, crit: &Map<String, Value>, _: &str| {
        *s1.borrow_mut() = crit.clone();
        Ok(crit.iter().find(|(_, d)| d.as_str().unwrap_or("").contains("ingest pipeline"))
            .map(|(k, _)| choose(k, 0.9))
            .unwrap_or_else(|| choose("none", 0.0)))
    };
    let r = route_with(ASK, &[coordinator(), worker()], None, Some("k"), &jev, None).unwrap();
    assert_eq!((r["decision"].clone(), r["session"]["id"].clone()), (json!("SESSION"), json!("work-1")));
    assert_worker_only(&seen.borrow());

    let s2 = seen.clone();
    let jev_none = move |_: &str, crit: &Map<String, Value>, _: &str| {
        *s2.borrow_mut() = crit.clone();
        Ok(choose("none", 0.0))
    };
    route_with(ASK, &[coordinator(), worker(), caller()], None, Some("k"), &jev_none, Some("caller-1")).unwrap();
    assert_worker_only(&seen.borrow());
}
