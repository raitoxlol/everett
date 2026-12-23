use std::collections::{HashMap, HashSet};
use std::path::Path;
use crate::adapters::{external, hermes, t3code};
use crate::error::{EverettError, Result};
use crate::proc::ps_commands;
use crate::session::{now, Session};
use crate::{cards, events};

pub const LIVE_WINDOW: f64 = 600.0;
pub const CAP: usize = 40;
pub const DEFAULT_HOURS: f64 = 72.0;
const LOCAL_TARGET_PREFIX: &str = "local:";

pub const AUTO_PREFIXES: &[&str] = &["You are ", "Automation:"];

/// An exact address that can safely be copied into a command.
pub(crate) fn local_target(harness: &str, id: &str) -> Option<String> {
    (crate::inbox::valid_id(harness) && crate::inbox::valid_id(id))
        .then(|| format!("{LOCAL_TARGET_PREFIX}{harness}/{id}"))
}

pub fn is_auto(s: &Session, spawned: &HashSet<String>) -> bool {
    if spawned.contains(&s.id) {
        return false;
    }
    s.auto || AUTO_PREFIXES.iter().any(|p| s.first_user.starts_with(p))
}

fn harness_commands(ps: &str) -> impl Iterator<Item = &str> {
    ps.lines().filter(|line| crate::harness::binary_pattern().is_match(line))
}

fn running<'a>(s: &Session, mut commands: impl Iterator<Item = &'a str>, at: f64) -> bool {
    !external::is_external(&s.harness)
        && (at - s.last_active < LIVE_WINDOW
            || (!s.id.is_empty() && commands.any(|line| line.contains(&s.id))))
}

/// True when a harness process names this session in its argv (`codex resume <id>`).
/// Unlike [`session_running`], recent activity alone does not count.
pub fn session_process(s: &Session, ps_out: Option<&str>) -> bool {
    if s.id.is_empty() || external::is_external(&s.harness) {
        return false;
    }
    let owned = if ps_out.is_none() { ps_commands() } else { String::new() };
    let found = harness_commands(ps_out.unwrap_or(&owned)).any(|line| line.contains(&s.id));
    found
}

pub fn mark_running(sessions: &mut [Session], ps_out: &str, at: f64) {
    let commands: Vec<_> = harness_commands(ps_out).collect();
    for s in sessions {
        s.running = s.running || running(s, commands.iter().copied(), at);
    }
}

/// Recheck one session's running state immediately before a send.
pub fn session_running(s: &Session, ps_out: Option<&str>, at: Option<f64>) -> bool {
    let at = at.unwrap_or_else(now);
    match ps_out {
        Some(ps) => running(s, harness_commands(ps), at),
        None if external::is_external(&s.harness) => false,
        None if at - s.last_active < LIVE_WINDOW => true,
        None => running(s, harness_commands(&ps_commands()), at),
    }
}

/// Recent local and durable external sessions; `harness` filters before the local cap.
pub fn scan(since_hours: f64, include_auto: bool, limit: Option<usize>, harness: &str) -> Vec<Session> {
    scan_with(since_hours, include_auto, limit, harness, cards::View::Brief, |_, _| {})
}

/// Unannotated store rows, including current T3 bindings. Exact destinations
/// need neither display cards nor estimates of process activity.
pub(crate) fn discover(
    since_hours: f64, harness: &str, visit_thread: impl FnMut(&str, &Session),
) -> Vec<Session> {
    let mut sessions: Vec<Session> = Vec::new();
    for name in crate::harness::NATIVE {
        if harness.is_empty() || name == &harness {
            sessions.extend(crate::adapters::scan(name, since_hours));
        }
    }
    if harness.is_empty() || external::is_external(harness) {
        sessions.extend(external::scan(harness));
    }
    t3code::overlay_with(&mut sessions, since_hours, harness, visit_thread);
    for s in sessions.iter_mut() {
        if s.first_user.is_empty() {
            s.first_user.clone_from(&s.last_user);
            s.indexed_first_user.clone_from(&s.indexed_last_user);
        }
    }
    sessions
}

fn annotate(sessions: &mut [Session], view: cards::View) {
    if sessions.is_empty() {
        return;
    }
    mark_running(sessions, &ps_commands(), now());
    cards::apply_view(sessions, view);
    events::apply(sessions);
}

pub(crate) fn scan_with(
    since_hours: f64, include_auto: bool, limit: Option<usize>, harness: &str, view: cards::View,
    visit_thread: impl FnMut(&str, &Session),
) -> Vec<Session> {
    let mut sessions = discover(since_hours, harness, visit_thread);
    if !include_auto {
        let spawned = crate::spawn_history::ids();
        sessions.retain(|s| !is_auto(s, &spawned));
    }
    sessions.sort_by(|a, b| b.last_active.partial_cmp(&a.last_active).unwrap_or(std::cmp::Ordering::Equal));
    if let Some(limit) = limit {
        let mut local_count = 0;
        sessions.retain(|s| {
            if external::is_external(&s.harness) {
                return true;
            }
            local_count += 1;
            local_count <= limit
        });
    }
    annotate(&mut sessions, view);
    sessions
}

fn local_parts(local: &str) -> Option<(&str, &str)> {
    local.split_once('/').filter(|(h, id)| !h.is_empty() && !id.is_empty() && !id.contains('/'))
}

/// Only an exact address can skip unrelated stores and cards. Keep duplicate
/// rows for ambiguity checks. Inbox delivery still checks every owner below.
pub(crate) fn candidates(target: &str, hours: f64) -> Vec<Session> {
    let Some(local) = target.trim().strip_prefix(LOCAL_TARGET_PREFIX) else {
        return scan(hours, true, None, "");
    };
    let Some((harness, id)) = local_parts(local) else { return Vec::new() };
    let mut sessions = discover(hours, harness, |_, _| {});
    sessions.retain(|s| s.id == id);
    annotate(&mut sessions, cards::View::Brief);
    sessions
}

/// Resolve an inbox across every owner source, including sessions outside the
/// send window. Live and T3 records corroborate ownership by harness and ID.
pub(crate) fn inbox_owner(id: &str, claimed: Option<&str>) -> Result<Option<String>> {
    inbox_binding(id, claimed).map(|owner| owner.map(|owner| owner.harness))
}

pub(crate) fn discovered_inbox_owner(id: &str) -> Result<Option<String>> {
    resolve_inbox_owner(id, None, false).map(|owner| owner.map(|owner| owner.harness))
}

pub(crate) struct InboxOwner {
    pub(crate) harness: String,
    pub(crate) hermes_profile: Option<hermes::InboxProfile>,
}

pub(crate) fn inbox_binding(id: &str, claimed: Option<&str>) -> Result<Option<InboxOwner>> {
    resolve_inbox_owner(id, claimed, true)
}

#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_INBOX_OWNER_SCAN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = std::cell::RefCell::default();
}

fn resolve_inbox_owner(id: &str, claimed: Option<&str>, include_live: bool) -> Result<Option<InboxOwner>> {
    use crate::inbox::{self, same_name};

    let conflict = || inbox::owner_conflict(id);
    let mut owner = claimed.map(str::to_owned);
    let mut add = |harness: &str, session: &str| {
        if session != id || owner.as_deref().is_some_and(|current| current != harness) {
            return Err(conflict());
        }
        if owner.is_none() {
            owner = Some(harness.into());
        }
        Ok(())
    };

    if include_live {
        for path in crate::paths::glob(&inbox::inbox_dir().join("live"), "*.json") {
            if let Some(session) = path.file_stem().and_then(|stem| stem.to_str()).filter(|session| same_name(session, id)) {
                if let Some(record) = inbox::live(session) {
                    if let Some(harness) = record.get("harness").and_then(serde_json::Value::as_str).filter(|harness| !harness.is_empty()) {
                        add(harness, session)?;
                    }
                }
            }
        }
    }
    for (harness, session) in t3code::inbox_owners(id) {
        add(&harness, &session)?;
    }
    let registrations = external::records();
    let mut registered = registrations.iter().filter(|session| same_name(&session.id, id));
    if let Some(session) = registered.next() {
        add(&session.harness, &session.id)?;
        if registered.next().is_some() {
            return Err(conflict());
        }
    }
    let mut hermes_profile = None;
    for name in crate::harness::NATIVE {
        if *name == "hermes" {
            hermes_profile = hermes::inbox_profile(id)?;
            if hermes_profile.is_some() {
                add(name, id)?;
            }
            continue;
        }
        match crate::adapters::inbox_owner_count(name, id)? {
            0 => {}
            1 => add(name, id)?,
            _ => return Err(conflict()),
        }
    }
    #[cfg(test)]
    if let Some(after_scan) = AFTER_INBOX_OWNER_SCAN.with(|hook| hook.take()) {
        after_scan();
    }
    Ok(owner.map(|harness| InboxOwner { harness, hermes_profile }))
}

pub(crate) fn validate_inbox_owner(harness: &str, id: &str) -> Result<()> {
    inbox_owner(id, Some(harness)).map(|_| ())
}

/// Resolve an explicit local inbox ID for a terminal caller outside a harness.
pub(crate) fn inbox_harness(id: &str) -> Option<String> {
    inbox_owner(id, None).ok().flatten()
}

fn name(s: &Session) -> String {
    let text = if s.card.is_empty() { &s.title } else { &s.card };
    text.rsplit("What:").next().unwrap_or_default().trim()
        .split_once(':').filter(|(head, _)| head.chars().count() < 40)
        .map(|(head, _)| head.trim().to_lowercase()).unwrap_or_default()
}

/// Resolve an exact ID or T3 thread ID, ID prefix, title, card or project.
pub fn find(target: &str, sessions: &[Session]) -> Result<Session> {
    find_target(target, sessions, false)
}

/// Resolve a local CLI target, including qualified exact IDs and unique Hermes profile names.
pub fn find_cli_target(target: &str, sessions: &[Session]) -> Result<Session> {
    find_target(target, sessions, true)
}

fn find_qualified(target: &str, local: &str, sessions: &[Session]) -> Result<Session> {
    let (harness, id) = local_parts(local)
        .ok_or_else(|| EverettError::new(2, "Use local:HARNESS/SESSION for an exact local target."))?;
    let mut matches = sessions.iter().filter(|s| s.harness == harness && s.id == id);
    match (matches.next(), matches.next()) {
        (Some(session), None) => Ok(session.clone()),
        (Some(_), Some(_)) => Err(EverettError::new(2, format!(
            "Local target {target:?} matches multiple sessions."
        ))),
        _ => Err(EverettError::new(2, format!(
            "No session matches {target:?} in the look-back window (try --hours)."
        ))),
    }
}

/// The session a Hermes profile name should reach: armed first, then remembered.
fn hermes_profile_wake_target<'a>(profile: &str, sessions: &'a [Session]) -> Option<&'a Session> {
    let in_profile = || sessions.iter().filter(move |s| s.harness == "hermes" && s.profile.trim().to_lowercase() == profile);
    if let Some(armed) = in_profile()
        .filter(|s| crate::inbox::wake_armed(&s.id, "hermes"))
        .max_by(|a, b| a.last_active.total_cmp(&b.last_active))
    {
        return Some(armed);
    }
    let mut remembered: HashMap<&str, HashMap<String, f64>> = HashMap::new();
    in_profile()
        .filter_map(|s| {
            let targets = remembered
                .entry(s.path.as_str())
                .or_insert_with(|| hermes::remembered_wake_targets(Path::new(&s.path)));
            targets.get(&s.id).map(|seen| (s, *seen))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(session, _)| session)
}

fn find_target(target: &str, sessions: &[Session], cli: bool) -> Result<Session> {
    let target = target.trim();
    if target.is_empty() {
        return Err(EverettError::new(2, "--to needs a session id prefix or name."));
    }
    if let Some(local) = target.strip_prefix(LOCAL_TARGET_PREFIX) {
        return find_qualified(target, local, sessions);
    }
    let mut exact = sessions.iter().filter(|s| s.id == target);
    if let Some(s) = exact.next() {
        if exact.next().is_some() {
            return Err(EverettError::new(2, format!(
                "Session ID {target:?} matches multiple sessions and cannot identify a unique recipient."
            )));
        }
        return Ok(s.clone());
    }
    let mut hits: Vec<_> = sessions.iter().filter(|s| s.t3_thread_id.as_deref() == Some(target)).collect();
    if hits.is_empty() && t3code::has_thread(target)? {
        return Err(EverettError::new(2, format!(
            "no session matches T3 thread \"{target}\" because it has no eligible provider session in the look-back window."
        )));
    }
    // Stop at the first matching kind, including an ambiguous match. Lower-priority
    // choices can involve profile state, project paths and spawn history.
    if hits.is_empty() {
        hits.extend(sessions.iter().filter(|s| s.id.starts_with(target)));
    }
    let folded = target.to_lowercase();
    if hits.is_empty() {
        hits.extend(sessions.iter().filter(|s| s.title.trim().to_lowercase() == folded));
    }
    if hits.is_empty() {
        hits.extend(sessions.iter().filter(|s| name(s) == folded));
        // One card repeating its project name must not hide other sessions in that project.
        if hits.len() == 1 && crate::session::project_match_key(hits[0]) == folded {
            hits.clear();
        }
    }
    if hits.is_empty() {
        hits.extend(hermes_profile_wake_target(&folded, sessions));
    }
    if hits.is_empty() {
        hits.extend(sessions.iter().filter(|s| crate::session::project_match_key(s) == folded));
    }
    if hits.is_empty() && cli {
        let spawned = crate::spawn_history::ids();
        hits.extend(sessions.iter().filter(|s| s.harness == "hermes" && s.source != "external"
            && !is_auto(s, &spawned) && s.profile.trim().to_lowercase() == folded));
    }
    match hits.as_slice() {
        [] => Err(EverettError::new(2, format!("no session matches \"{target}\" in the look-back window (try --hours)."))),
        [session] => Ok((*session).clone()),
        _ => {
            let lines: Vec<_> = hits.iter().take(10).map(|s| {
                let address = match local_target(&s.harness, &s.id) {
                    Some(target) if cli => format!("--to {target}"),
                    Some(target) => target,
                    None => "[invalid session ID]".into(),
                };
                let work = s.summary().unwrap_or_default();
                format!("  {address}  {} — {work:.70}", s.cwd)
            }).collect();
            Err(EverettError::new(2, format!(
                "\"{target}\" matches {} sessions. Choose an exact destination.\n{}", hits.len(), lines.join("\n")
            )))
        }
    }
}
