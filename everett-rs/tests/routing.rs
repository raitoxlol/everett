use everett::route::{is_coordinator, local_route, relevant_sessions, route_with};
use everett::session::{now, Session};
use serde_json::{json, Map, Value};
use std::cell::RefCell;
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
fn opening_only_term_can_resolve_a_partial_title_match() {
    let mut sessions = opening_match_pair("Zirconium dashboard", "Review notes", "Zirconium storage");
    sessions[1].first_user = "Zirconium".into();
    let at = Some(sessions[0].last_active);
    let result = local_route("zirconium storage", &sessions, at, None);
    assert_eq!(result["decision"], "SESSION", "{result:?}");
    assert_eq!(result["session"]["id"], "c-1", "{result:?}");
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
