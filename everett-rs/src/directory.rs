//! Label authorized send destinations with readable context.
//!
//! A gateway binding allowlists exact destination IDs. Remote clients receive
//! only this labeled view of those IDs: never the owner's full session list.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::adapters::{external, t3code};
use crate::session::{now, project_label, Session};

/// An owner-declared address-book entry for one destination this connection is
/// already allowlisted for. It names the inbox; it never grants access.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Contact {
    /// Human name the connection may look the inbox up by (e.g. "Max").
    pub(crate) name: String,
    /// The owner has set up a recipient-side wake (webhook bridge, live wake)
    /// for this inbox. The gateway itself still only queues.
    #[serde(default)]
    pub(crate) wakes: bool,
}

impl Contact {
    pub(crate) fn valid(&self) -> bool {
        valid_name(&self.name)
    }
}

/// A contact name or lookup: 1-100 characters, no control characters.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.chars().count() <= 100 && !name.chars().any(char::is_control)
}

fn normalized(name: &str) -> String {
    name.trim().to_lowercase()
}

/// The window gateway sends and directory listings both resolve over. Inbox
/// delivery is durable, so it is wider than the interactive default.
pub(crate) const SCAN_HOURS: f64 = 24.0 * 30.0;

/// The T3 thread a bare thread ID drives: (harness, provider session, title).
pub(crate) fn t3_thread(id: &str) -> Option<(String, String, String)> {
    t3code::threads(&t3code::db_path())
        .into_iter()
        .find(|(_, (thread, _))| thread == id)
        .map(|((harness, sid), (_, title))| (harness, sid, title))
}

/// The local inbox a `to` address reaches. A bare T3 thread ID reaches its
/// provider session's inbox; anything else already names an inbox.
pub(crate) fn queue_target(to: &str) -> (String, Option<String>) {
    if let Some((harness, sid, _)) = t3_thread(to) {
        return (sid, Some(harness));
    }
    (to.to_string(), None)
}

/// A readable label: the title, else the card's What line, else the request.
fn label(s: &Session) -> String {
    if !s.title.is_empty() {
        return s.title.chars().take(120).collect();
    }
    let what = s
        .card
        .split("What:")
        .nth(1)
        .unwrap_or("")
        .split("State:")
        .next()
        .unwrap_or("")
        .trim();
    if !what.is_empty() {
        return what.chars().take(120).collect();
    }
    s.first_user.chars().take(80).collect()
}

fn entry(id: &str) -> Map<String, Value> {
    Map::from_iter([("id".into(), json!(id)), ("host".into(), json!("local"))])
}

fn session_entry(s: &Session) -> Map<String, Value> {
    let mut e = entry(&s.id);
    e.insert("label".into(), json!(label(s)));
    e.insert("project".into(), json!(project_label(&s.cwd)));
    e.insert("harness".into(), json!(s.harness));
    e.insert(
        "minutes_ago".into(),
        json!(((now() - s.last_active).max(0.0) / 60.0) as i64),
    );
    e.insert(
        "state".into(),
        json!(if external::is_external(&s.harness) {
            "registered"
        } else if s.running {
            "running"
        } else {
            "idle"
        }),
    );
    if let Some(thread) = &s.t3_thread_id {
        e.insert("t3_thread_id".into(), json!(thread));
    }
    if s.harness == "hermes" && !s.profile.is_empty() {
        e.insert("profile".into(), json!(s.profile));
    }
    e
}

fn resolve_one(id: &str, sessions: &[Session], conversation: bool, thread: Option<&(String, String, String)>) -> Value {
    let mut e = if !crate::gateway::valid_destination(id) {
        let mut e = entry(id);
        e.insert("kind".into(), json!("invalid"));
        e.insert("state".into(), json!("unknown"));
        e.insert("actions".into(), json!([]));
        e.insert(
            "note".into(),
            json!("not a valid Everett destination ID"),
        );
        e
    } else if let Some(s) = sessions.iter().find(|s| s.id == id) {
        let mut e = session_entry(s);
        if external::is_external(&s.harness) && external::device_target(&s.id).is_some() {
            e.insert("kind".into(), json!("conversation"));
            e.insert("actions".into(), json!([]));
            e.insert("note".into(), json!(
                "its inbox lives on a paired remote device; this connection delivers to local inboxes only"
            ));
        } else {
            e.insert(
                "kind".into(),
                json!(if external::is_external(&s.harness) {
                    "conversation"
                } else {
                    "session"
                }),
            );
            e.insert("actions".into(), json!(["send"]));
        }
        e
    } else if let Some((harness, sid, title)) = thread {
        let mut e = entry(id);
        e.insert("kind".into(), json!("t3_thread"));
        e.insert("label".into(), json!(title));
        e.insert("harness".into(), json!(harness));
        e.insert("session_id".into(), json!(sid));
        match sessions.iter().find(|s| &s.id == sid && &s.harness == harness) {
            Some(s) => {
                e.insert("project".into(), json!(project_label(&s.cwd)));
                e.insert(
                    "state".into(),
                    json!(if s.running { "running" } else { "idle" }),
                );
                e.insert(
                    "minutes_ago".into(),
                    json!(((now() - s.last_active).max(0.0) / 60.0) as i64),
                );
            }
            None => {
                e.insert("state".into(), json!("inactive"));
            }
        }
        e.insert("actions".into(), json!(["send"]));
        e.insert(
            "note".into(),
            json!("send reaches this thread's provider session inbox"),
        );
        e
    } else {
        let mut e = entry(id);
        if conversation {
            e.insert("kind".into(), json!("inbox"));
            e.insert("state".into(), json!("inactive"));
            if let Ok(Some(harness)) = crate::registry::inbox_owner(id, None) {
                e.insert("harness".into(), json!(harness));
                e.insert("actions".into(), json!(["send"]));
            } else {
                e.insert("actions".into(), json!([]));
                e.insert("note".into(), json!("sending requires a verified local inbox owner"));
            }
        } else {
            e.insert("kind".into(), json!("unknown"));
            e.insert("state".into(), json!("unknown"));
            e.insert("actions".into(), json!([]));
            e.insert("note".into(), json!(
                "no session, T3 thread or registered conversation has this exact ID; this connection's sends need a live session"
            ));
        }
        e
    };
    e.retain(|_, v| !v.is_null());
    Value::Object(e)
}

/// The entry for an allowlisted `id:DEVICE/HARNESS/SESSION` inbox on another of the
/// owner's devices. Nothing remote is looked up: the owner's allowlist is the source,
/// so naming it is up to an owner contact.
pub(crate) fn device_entry(id: &str) -> Option<Value> {
    let (device, harness, session) = crate::gateway::device_destination(id)?;
    Some(json!({
        "id": id,
        "host": "device",
        "device_id": device,
        "harness": harness,
        "session_id": session,
        "kind": "device_inbox",
        "state": "remote",
        "label": format!("{harness} inbox on device {device}"),
        "actions": ["send"],
        "note": "on another of the owner's devices; a send travels through the owner's encrypted device relay and waits in that inbox. Replies arrive in this connection's inbox while both devices run everett connect relay.",
    }))
}

/// One labeled entry per authorized ID, preserving the allowlist order.
pub(crate) fn resolve_all(ids: &[String], conversation: bool) -> Vec<Value> {
    let mut threads: BTreeMap<_, _> = ids.iter().map(|id| (id.as_str(), None)).collect();
    let sessions = crate::registry::scan_with(SCAN_HOURS, true, None, "", crate::cards::View::Brief, |id, s| {
        if let Some(entry) = threads.get_mut(id) {
            *entry = Some((s.harness.clone(), s.id.clone(), s.title.clone()));
        }
    });
    ids.iter()
        .map(|id| resolve_one(id, &sessions, conversation, threads[id.as_str()].as_ref()))
        .collect()
}

/// The readable name for one labeled entry, and where it came from: an
/// owner-declared contact, a named Hermes profile, else the entry's label.
fn display_name(entry: &Map<String, Value>, contact: Option<&Contact>) -> Option<(String, &'static str)> {
    if let Some(contact) = contact {
        return Some((contact.name.trim().to_string(), "owner"));
    }
    // Derived names obey the same bound as lookups, so every advertised name resolves.
    let text = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .map(|s| s.trim().chars().take(100).collect::<String>())
            .filter(|s| valid_name(s))
    };
    if entry.get("harness").and_then(Value::as_str) == Some("hermes") {
        if let Some(profile) = text("profile").filter(|p| p != "default") {
            return Some((profile, "hermes_profile"));
        }
    }
    text("label").map(|label| (label, "label"))
}

/// Local MCP address book over caller-supplied IDs. Local sends pick their own
/// delivery mode (ping by default), so entries carry no queue/wake `action`.
pub(crate) fn address_book(ids: &[String], query: Option<&str>) -> Map<String, Value> {
    book(resolve_all(ids, false), &BTreeMap::new(), query, false)
}

/// An address book over exactly the given labeled entries: each gains a human
/// `name` and its canonical `address` (the exact `to` for everett_send). For a
/// gateway (`gateway_queue`), sendable entries also state the `action` a send
/// takes, since gateway sends only queue. With `query`, only entries whose name
/// matches exactly (case-insensitively) return; duplicates are reported, never
/// picked. The gateway applies this to any backend's legacy directory result.
pub(crate) fn book(
    entries: Vec<Value>,
    contacts: &BTreeMap<String, Contact>,
    query: Option<&str>,
    gateway_queue: bool,
) -> Map<String, Value> {
    let mut entries: Vec<Map<String, Value>> = entries
        .into_iter()
        .filter_map(|e| match e {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .collect();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for entry in &mut entries {
        let id = entry.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        let contact = contacts.get(&id);
        if let Some((name, source)) = display_name(entry, contact) {
            *counts.entry(normalized(&name)).or_default() += 1;
            entry.insert("name".into(), json!(name));
            entry.insert("name_source".into(), json!(source));
        }
        entry.insert("address".into(), json!(id));
        let sendable = entry
            .get("actions")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|v| v == "send"));
        if sendable && gateway_queue {
            let wakes = contact.is_some_and(|c| c.wakes);
            entry.insert("action".into(), json!(if wakes { "queue_and_wake" } else { "queue" }));
        }
    }
    for entry in &mut entries {
        let duplicate = entry
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| counts.get(&normalized(n)).copied().unwrap_or(0) > 1);
        if duplicate {
            entry.insert("duplicate_name".into(), json!(true));
        }
    }
    let Some(query) = query else {
        return Map::from_iter([("destinations".into(), json!(entries))]);
    };
    let wanted = normalized(query);
    let matches: Vec<Map<String, Value>> = entries
        .into_iter()
        .filter(|e| e.get("name").and_then(Value::as_str).is_some_and(|n| normalized(n) == wanted))
        .collect();
    let sendable = |e: &Map<String, Value>| {
        e.get("actions")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|v| v == "send"))
    };
    let (status, next) = match matches.as_slice() {
        [] => ("none", "No inbox shared with this connection has that name. Do not guess an ID: ask the owner to share the inbox with this connection (add its exact ID to this binding's destinations, with a contact name)."),
        [one] if sendable(one) => ("unique", "Send with everett_send(to=<address>)."),
        [_] => ("unique", "This inbox is shared but cannot receive from this connection right now (see its note). Do not send; tell the user and ask the owner to check it."),
        _ => ("ambiguous", "Several shared inboxes have this name. Ask the user which one they mean, then send with that entry's exact address."),
    };
    Map::from_iter([
        ("query".into(), json!(query.trim())),
        ("match".into(), json!(status)),
        ("destinations".into(), json!(matches)),
        ("next_step".into(), json!(next)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, extra: Value) -> Value {
        let mut e = json!({"id": id, "host": "local", "kind": "session", "actions": ["send"]});
        e.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        e
    }

    fn contact(name: &str, wakes: bool) -> Contact {
        Contact { name: name.into(), wakes }
    }

    #[test]
    fn device_inbox_is_named_by_its_owner_contact() {
        let max = "id:agent-nuc/hermes/hermes-max";
        assert!(device_entry("agent-two").is_none());
        let contacts = BTreeMap::from([(max.to_string(), contact("Max", true))]);
        let out = book(vec![device_entry(max).unwrap()], &contacts, Some("max"), true);
        assert_eq!(out["match"], "unique");
        let hit = &out["destinations"][0];
        assert_eq!(hit["address"], max);
        assert_eq!(hit["kind"], "device_inbox");
        assert_eq!(hit["device_id"], "agent-nuc");
        assert_eq!(hit["action"], "queue_and_wake");
        assert_eq!(out["next_step"], "Send with everett_send(to=<address>).");
    }

    #[test]
    fn owner_contact_names_inbox_and_states_wake() {
        let contacts = BTreeMap::from([("inbox-max".to_string(), contact("Max", true))]);
        let out = book(
            vec![entry("inbox-max", json!({"kind":"inbox","state":"inactive"}))],
            &contacts,
            Some("  max "),
            true,
        );
        assert_eq!(out["match"], "unique");
        let hit = &out["destinations"][0];
        assert_eq!(hit["name"], "Max");
        assert_eq!(hit["name_source"], "owner");
        assert_eq!(hit["address"], "inbox-max");
        assert_eq!(hit["action"], "queue_and_wake");
    }

    #[test]
    fn hermes_profile_names_a_session_and_plain_sends_only_queue() {
        let out = book(
            vec![entry("s1", json!({"harness":"hermes","profile":"max","label":"Fix CI"}))],
            &BTreeMap::new(),
            Some("Max"),
            true,
        );
        assert_eq!(out["match"], "unique");
        assert_eq!(out["destinations"][0]["name_source"], "hermes_profile");
        assert_eq!(out["destinations"][0]["action"], "queue");
    }

    #[test]
    fn duplicate_names_are_ambiguous_and_never_picked() {
        let out = book(
            vec![
                entry("a", json!({"harness":"hermes","profile":"max"})),
                entry("b", json!({"harness":"hermes","profile":"Max"})),
                entry("c", json!({"harness":"codex","label":"other"})),
            ],
            &BTreeMap::new(),
            Some("max"),
            true,
        );
        assert_eq!(out["match"], "ambiguous");
        let hits = out["destinations"].as_array().unwrap();
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|h| h["duplicate_name"] == true));
        assert!(out["next_step"].as_str().unwrap().contains("Ask the user"));
    }

    #[test]
    fn unknown_name_reveals_nothing_beyond_the_allowlist() {
        let out = book(vec![entry("a", json!({"label":"Builder"}))], &BTreeMap::new(), Some("Max"), true);
        assert_eq!(out["match"], "none");
        assert_eq!(out["destinations"], json!([]));
        assert!(!Value::Object(out).to_string().contains("\"a\""));
    }

    #[test]
    fn unsendable_entries_get_no_action_and_full_listing_flags_duplicates() {
        let out = book(
            vec![
                entry("x", json!({"kind":"unknown","actions":[],"label":"Max"})),
                entry("y", json!({"label":"max"})),
            ],
            &BTreeMap::new(),
            None,
            true,
        );
        let all = out["destinations"].as_array().unwrap();
        assert!(all[0].get("action").is_none());
        assert_eq!(all[1]["action"], "queue");
        assert!(all.iter().all(|e| e["duplicate_name"] == true));
        assert!(out.get("match").is_none());
    }

    #[test]
    fn every_advertised_name_is_a_valid_lookup() {
        let long = "x".repeat(120);
        let out = book(vec![entry("a", json!({"label": long}))], &BTreeMap::new(), None, true);
        let name = out["destinations"][0]["name"].as_str().unwrap().to_string();
        assert_eq!(name.chars().count(), 100);
        assert!(valid_name(&name));
        let found = book(vec![entry("a", json!({"label": "x".repeat(120)}))], &BTreeMap::new(), Some(&name), true);
        assert_eq!(found["match"], "unique");
    }

    #[test]
    fn unique_unsendable_match_is_not_told_to_send() {
        let contacts = BTreeMap::from([("max".to_string(), contact("Max", true))]);
        let out = book(
            vec![entry("max", json!({"kind":"unknown","actions":[]}))],
            &contacts,
            Some("max"),
            true,
        );
        assert_eq!(out["match"], "unique");
        assert!(out["destinations"][0].get("action").is_none());
        let next = out["next_step"].as_str().unwrap();
        assert!(next.contains("Do not send"), "{next}");
    }

    #[test]
    fn local_entries_carry_no_gateway_action() {
        let out = book(vec![entry("s", json!({"label":"Builder"}))], &BTreeMap::new(), Some("builder"), false);
        assert_eq!(out["match"], "unique");
        assert!(out["destinations"][0].get("action").is_none());
        assert_eq!(out["destinations"][0]["address"], "s");
    }

    #[test]
    fn contact_names_are_bounded() {
        assert!(contact("Max", false).valid());
        assert!(!contact("  ", false).valid());
        assert!(!contact("a\nb", false).valid());
        assert!(!contact(&"x".repeat(101), false).valid());
    }
}
