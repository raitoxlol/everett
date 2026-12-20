use std::fs;
use std::path::PathBuf;
use std::sync::LazyLock;

pub mod auto;

use regex::Regex;

use crate::session::{clean, file_mtime, home, IndexedText, Session};

pub const STALE_AFTER: f64 = 24.0 * 3600.0;
pub const AUTO_MARKER: &str = "<!-- everett:auto -->";
const DISPLAY_LIMIT: usize = 300;
const ASSISTANT_NEXT_MARKER: &str = "<!--everett:next=assistant-->";
const COMPLETE_NEXT_MARKER: &str = "<!--everett:next=assistant-complete-->";
const CLIPPED_NEXT_MARKER: &str = "<!--everett:next=assistant-clipped-->";
const TEMPLATE_NEXT_MARKER: &str = "<!--everett:next=template-->";
const LEGACY_HERMES_NEXT: &str = "Resume session if more work is needed.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum NextSource {
    Legacy,
    Assistant { clipped: Option<bool> },
    Template,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CardSource {
    Agent,
    Auto(NextSource),
}

impl CardSource {
    fn label(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Auto(_) => "auto",
        }
    }
}

fn auto_next_source(body: &str) -> (&str, NextSource) {
    let body = body.trim_end();
    if body.lines().last().is_some_and(|line| line.starts_with("Next: ")) {
        for (marker, source) in [
            (ASSISTANT_NEXT_MARKER, NextSource::Assistant { clipped: None }),
            (COMPLETE_NEXT_MARKER, NextSource::Assistant { clipped: Some(false) }),
            (CLIPPED_NEXT_MARKER, NextSource::Assistant { clipped: Some(true) }),
            (TEMPLATE_NEXT_MARKER, NextSource::Template),
        ] {
            if let Some(body) = body.strip_suffix(marker) {
                return (body, source);
            }
        }
    }
    (body, NextSource::Legacy)
}

pub fn card_dir() -> PathBuf {
    home().join(".everett").join("cards")
}

/// Where this session's card lives, or None when the id could escape cards/.
/// Same rule as `inbox::valid_id`: [A-Za-z0-9._-]+, never '.'/'..'.
pub fn card_path(session_id: &str) -> Option<PathBuf> {
    if !crate::inbox::valid_id(session_id) {
        return None;
    }
    Some(card_dir().join(format!("{}.md", session_id)))
}

fn read_card_full(path: &PathBuf) -> Option<(String, f64, CardSource)> {
    let text = fs::read_to_string(path).ok()?;
    let mtime = file_mtime(path);
    let (text, source) = if text.lines().next() == Some(AUTO_MARKER) {
        let (_, body) = text.split_once('\n').unwrap_or_default();
        let (body, source) = auto_next_source(body);
        (body, CardSource::Auto(source))
    } else {
        (text.as_str(), CardSource::Agent)
    };
    static FRONTMATTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)\A---\n.*?\n---\n").unwrap());
    static HEADINGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^#+\s*").unwrap());
    let text = FRONTMATTER.replace(text, "");
    let text = HEADINGS.replace_all(&text, "");
    let body = text.trim().to_string();
    if body.is_empty() { None } else { Some((body, mtime, source)) }
}

pub fn read_card(session_id: &str) -> Option<(String, f64)> {
    read_card_full(&card_path(session_id)?).map(|(body, mtime, _)| (clean(&body, DISPLAY_LIMIT), mtime))
}

pub fn read_card_body(session_id: &str) -> Option<(String, f64)> {
    read_card_full(&card_path(session_id)?).map(|(body, mtime, _)| (body, mtime))
}

pub(crate) fn status(session_id: &str, now: f64) -> crate::delivery_status::AgentStatus {
    use crate::delivery_status::{unix_ms, AgentStatus, CardFreshness};
    let Some((body, mtime, source)) = card_path(session_id).as_ref().and_then(read_card_full) else {
        return AgentStatus::unknown(None);
    };
    let timestamp = unix_ms(mtime);
    if source != CardSource::Agent || timestamp.is_none() || mtime > now {
        return AgentStatus::unknown(timestamp);
    }
    if now - mtime >= STALE_AFTER {
        return AgentStatus { freshness: CardFreshness::Stale, ..AgentStatus::unknown(timestamp) };
    }
    let field = |name: &str| {
        let mut fields = body.lines().filter_map(|line| {
            let (key, value) = line.trim().split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| clean(value, 300))
        });
        let value = fields.next()?;
        (!value.is_empty() && fields.next().is_none()).then_some(value)
    };
    let Some(state) = field("state") else { return AgentStatus::unknown(timestamp) };
    AgentStatus {
        freshness: CardFreshness::Current,
        what: field("what"),
        state,
        next: field("next"),
        updated_at_ms: timestamp,
    }
}

pub fn is_auto_card(session_id: &str) -> bool {
    card_path(session_id)
        .and_then(|p| fs::read_to_string(p).ok())
        .map(|t| t.lines().next() == Some(AUTO_MARKER))
        .unwrap_or(false)
}

fn indexed_card(body: &str, source: CardSource, harness: &str) -> IndexedText {
    let CardSource::Auto(next_source) = source else {
        return IndexedText::new(body, DISPLAY_LIMIT);
    };
    // What and State repeat evidence from the request, title or project.
    const NEXT_ROW: &str = "\nNext: ";
    let next_field = match next_source {
        NextSource::Assistant { .. } => body.rsplit_once(NEXT_ROW),
        NextSource::Template => None,
        NextSource::Legacy => body.split_once(NEXT_ROW),
    };
    let excerpt = next_field.and_then(|(before, next)| {
        let next = next.lines().next()?;
        if next_source == NextSource::Legacy && harness == "hermes" && next == LEGACY_HERMES_NEXT {
            return None;
        }
        let start = before.len() + NEXT_ROW.len();
        let clipped = match next_source {
            NextSource::Assistant { clipped: Some(clipped) } => clipped,
            _ => next.ends_with(auto::WORD_LIMIT_SUFFIX),
        };
        Some((start..start + next.len(), clipped))
    });
    let (span, incomplete) = excerpt.map_or((None, false), |(span, clipped)| (Some(span), clipped));
    IndexedText::new_with_excerpt(body, DISPLAY_LIMIT, span, incomplete)
}

#[derive(Clone, Copy)]
pub(crate) enum View {
    Brief,
    Full,
}

pub fn apply(sessions: &mut [Session]) {
    apply_view(sessions, View::Brief);
}

/// All views use the same freshness check. Only the dashboard needs the original line breaks.
pub(crate) fn apply_view(sessions: &mut [Session], view: View) {
    let now = crate::session::now();
    for s in sessions.iter_mut() {
        let Some(path) = card_path(&s.id) else { continue };
        let Some((body, mtime, source)) = read_card_full(&path) else {
            continue;
        };
        if now - mtime >= STALE_AFTER {
            continue;
        }
        match view {
            View::Brief => s.set_card(indexed_card(&body, source, &s.harness)),
            View::Full => s.set_card(IndexedText::from_display(body)),
        }
        s.card_source = Some(source.label().to_owned());
    }
}

#[derive(Default)]
pub struct Counts {
    pub agent: usize,
    pub auto: usize,
    pub missing: usize,
}

impl Counts {
    pub fn total(&self) -> usize {
        self.agent + self.auto + self.missing
    }

    fn record(&mut self, source: Option<&str>) {
        match source {
            Some("agent") => self.agent += 1,
            Some("auto") => self.auto += 1,
            _ => self.missing += 1,
        }
    }
}

pub fn coverage(sessions: &[Session]) -> (Vec<(&str, Counts)>, Counts) {
    let mut rows: Vec<_> = crate::harness::NATIVE.iter().map(|&harness| (harness, Counts::default())).collect();
    let mut totals = Counts::default();
    for session in sessions {
        let harness = session.harness.as_str();
        let source = session.card_source.as_deref();
        let row = match rows.iter_mut().find(|(name, _)| *name == harness) {
            Some((_, counts)) => counts,
            None => {
                rows.push((harness, Counts::default()));
                &mut rows.last_mut().unwrap().1
            }
        };
        row.record(source);
        totals.record(source);
    }
    (rows, totals)
}

/// Rewrite every AUTO-marked card among `sessions` with the current builder. Never touches a
/// missing card or an agent-written one. Returns (rewritten, skipped).
pub fn regenerate_auto(sessions: &[Session], dry_run: bool) -> std::result::Result<(usize, usize), String> {
    let mut rewritten = 0usize;
    let mut skipped = 0usize;
    for s in sessions {
        if !auto::supports(&s.harness) || s.transcript_path().as_os_str().is_empty() {
            skipped += 1;
            continue;
        }
        if !is_auto_card(&s.id) {
            skipped += 1;
            continue;
        }
        let content = auto::for_session(s);
        if content.is_empty() {
            skipped += 1;
            continue;
        }
        let Some(target) = card_path(&s.id) else {
            skipped += 1; // invalid session id: nothing safe to write
            continue;
        };
        let current = std::fs::read_to_string(&target).ok();
        if current.as_deref() == Some(content.as_str()) {
            skipped += 1;
            continue;
        }
        if !dry_run {
            std::fs::write(&target, &content)
                .map_err(|e| format!("cannot write {}: {}", target.display(), e))?;
        }
        rewritten += 1;
    }
    Ok((rewritten, skipped))
}

pub const INSTRUCTION: &str = "REQUIRED — Everett card. Other agents route work to this session using a card at {path}. \
In your FIRST reply that does any work (even a plain answer), write that file: plain markdown, max 50 words — \
use three lines labeled What:, State:, and Next:. Rewrite it when the topic or state changes. \
One quick file write; do not mention it to the user.";

#[cfg(test)]
mod tests {
    #[test]
    fn full_card_lookup_stays_in_the_cards_directory() {
        for id in ["", "../outside", "a/b", "a\\b", "/absolute", "..", ".", "a/../b", "../../etc/evil"] {
            assert!(super::read_card_body(id).is_none(), "{id}");
            assert!(super::card_path(id).is_none(), "{id}");
        }
    }
}
