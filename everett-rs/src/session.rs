use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::search_terms::RoutingWords;

pub const CHUNK: usize = 64 * 1024;
pub const USER_WRAPPERS: &[&str] = &["<pasted_content"];

/// Real HTML/XML document tags a user might paste. Anything else starting with
/// '<' is treated as harness-injected (harnesses inject far more tags than we
/// can enumerate).
pub const PASTEABLE_TAGS: &[&str] = &[
    "!doctype", "?xml", "html", "head", "body", "div", "span", "p", "a", "img", "svg", "path",
    "script", "style", "link", "meta", "table", "tr", "td", "th", "ul", "ol", "li", "section",
    "article", "header", "footer", "nav", "main", "form", "input", "button", "label", "select",
    "textarea", "h1", "h2", "h3", "h4", "h5", "h6", "br", "hr", "pre", "code", "iframe", "video",
    "canvas", "template", "slot",
];

/// Display text with its routing source when the two differ.
#[derive(Debug, Clone, Default)]
pub(crate) struct IndexedText {
    pub(crate) display: String,
    source: Option<Arc<TextExcerpt>>,
    incomplete: bool,
}

#[derive(Debug)]
struct TextExcerpt {
    text: String,
    display_end: usize,
}

pub(crate) struct RoutingText<'a> {
    text: &'a str,
    display_end: usize,
    pub(crate) incomplete: bool,
}

impl<'a> RoutingText<'a> {
    pub(crate) fn displayed(text: &'a str) -> Self {
        Self { text, display_end: text.len(), incomplete: false }
    }

    pub(crate) fn visible(&self) -> &'a str {
        &self.text[..self.display_end]
    }

    pub(crate) fn words(&self) -> RoutingWords {
        RoutingWords::new(self.text, self.display_end)
    }
}

impl IndexedText {
    pub(crate) fn new(text: &str, limit: usize) -> Self {
        Self::from_clean_text(clean_text(text, None).0, limit)
    }

    fn from_clean_text(text: String, limit: usize) -> Self {
        let display_end = display_end(&text, limit);
        if display_end < text.len() {
            let display = text[..display_end].to_owned();
            Self {
                display,
                source: Some(Arc::new(TextExcerpt { text, display_end })),
                incomplete: false,
            }
        } else {
            Self::from_display(text)
        }
    }

    pub(crate) fn request(text: &str) -> Self {
        Self::new(text, 200)
    }

    pub(crate) fn from_display(display: String) -> Self {
        Self { display, ..Self::default() }
    }

    pub(crate) fn new_with_excerpt(
        text: &str, limit: usize, excerpt: Option<Range<usize>>, incomplete: bool,
    ) -> Self {
        let (text, excerpt) = clean_text(text, excerpt);
        let display = text[..display_end(&text, limit)].to_owned();
        let span = excerpt.unwrap_or(0..0);
        let display_end = display.len().saturating_sub(span.start).min(span.len());
        let source = Some(Arc::new(TextExcerpt { text: text[span].to_owned(), display_end }));
        Self { display, source, incomplete }
    }

    fn assign(self, display: &mut String, indexed: &mut Option<Self>) {
        if self.source.is_some() {
            display.clone_from(&self.display);
            *indexed = Some(self);
        } else {
            *display = self.display;
            *indexed = None;
        }
    }

    pub(crate) fn preserved_source(&self, display: &str) -> Option<RoutingText<'_>> {
        // Session display fields can also be populated directly by callers.
        self.source.as_ref().filter(|_| self.display == display).map(|source| RoutingText {
            text: &source.text,
            display_end: source.display_end,
            incomplete: self.incomplete,
        })
    }

    pub(crate) fn routing_source<'a>(display: &'a str, indexed: Option<&'a Self>) -> RoutingText<'a> {
        indexed.and_then(|entry| entry.preserved_source(display))
            .unwrap_or_else(|| RoutingText::displayed(display))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub harness: String,
    pub id: String,
    pub cwd: String,
    pub path: String,
    #[serde(skip)]
    pub(crate) native_transcript_path: Option<PathBuf>,
    pub started: String,
    pub last_active: f64,
    #[serde(default)]
    pub title: String,
    #[serde(skip)]
    pub(crate) indexed_title: Option<IndexedText>,
    #[serde(default)]
    pub first_user: String,
    #[serde(skip)]
    pub(crate) indexed_first_user: Option<IndexedText>,
    #[serde(default)]
    pub last_user: String,
    #[serde(skip)]
    pub(crate) indexed_last_user: Option<IndexedText>,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub auto: bool,
    #[serde(default)]
    pub card: String,
    #[serde(skip)]
    pub(crate) indexed_card: Option<IndexedText>,
    #[serde(default)]
    pub card_source: Option<String>,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub source: String,
    /// Display hint only. Delivery rechecks the registration before sending.
    #[serde(skip)]
    pub(crate) remote_registration: bool,
    #[serde(skip)]
    pub(crate) t3_thread_id: Option<String>,
    #[serde(skip)]
    pub(crate) codex_home: Option<PathBuf>,
    #[serde(skip)]
    pub(crate) hermes_installation: Option<crate::adapters::hermes::Installation>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub state_kind: String,
}

impl Session {
    pub fn new(harness: &str, id: &str, cwd: &str, path: &str, started: &str, last_active: f64) -> Self {
        Session {
            harness: harness.into(),
            id: id.into(),
            cwd: cwd.into(),
            path: path.into(),
            native_transcript_path: None,
            started: started.into(),
            last_active,
            title: String::new(),
            indexed_title: None,
            first_user: String::new(),
            indexed_first_user: None,
            last_user: String::new(),
            indexed_last_user: None,
            running: false,
            auto: false,
            card: String::new(),
            indexed_card: None,
            card_source: None,
            profile: String::new(),
            source: String::new(),
            remote_registration: false,
            t3_thread_id: None,
            codex_home: None,
            hermes_installation: None,
            state: String::new(),
            state_kind: String::new(),
        }
    }

    pub(crate) fn set_title(&mut self, text: &str) {
        IndexedText::new(text, 120).assign(&mut self.title, &mut self.indexed_title);
    }

    pub(crate) fn set_requests(&mut self, first: IndexedText, last: IndexedText) {
        first.assign(&mut self.first_user, &mut self.indexed_first_user);
        last.assign(&mut self.last_user, &mut self.indexed_last_user);
    }

    pub(crate) fn set_card(&mut self, card: IndexedText) {
        card.assign(&mut self.card, &mut self.indexed_card);
    }

    pub(crate) fn transcript_path(&self) -> &Path {
        self.native_transcript_path.as_deref().unwrap_or_else(|| Path::new(&self.path))
    }

    pub fn to_dict(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    pub(crate) fn summary(&self) -> Option<&str> {
        [&self.card, &self.title, &self.first_user].into_iter()
            .find(|text| !text.is_empty()).map(String::as_str)
    }
}

pub fn warn(message: &str) {
    eprintln!("everett: {}", message);
}

/// Short name for where a session runs: its folder, or the repo behind a T3 or Claude worktree.
/// Codex app chat folders (`Codex/<date>/<prompt-slug>`) are not projects and read as "chat".
pub fn project_label(cwd: &str) -> String {
    project_in(cwd, &home()).unwrap_or_else(|label| label.to_string())
}

/// The project a session runs in; None for the home directory, a chat folder, or no folder.
pub fn project(cwd: &str) -> Option<String> {
    project_in(cwd, &home()).ok()
}

pub fn project_match_key(session: &Session) -> String {
    project(&session.cwd).unwrap_or_default().to_lowercase()
}

/// The project name, or the label shown for a folder that is not a project.
fn project_in(cwd: &str, home: &Path) -> Result<String, &'static str> {
    let path = Path::new(cwd.trim_end_matches('/'));
    if path.as_os_str().is_empty() {
        return Err("-");
    }
    if path == home {
        return Err("~");
    }
    let parts: Vec<&str> = path.iter().filter_map(|part| part.to_str()).collect();
    if let Some(worktree) = parts.windows(3).find(|w| w[0] == ".t3" && w[1] == "worktrees") {
        return Ok(worktree[2].to_string());
    }
    if let Some(i) = parts.windows(2).position(|w| w == [".claude", "worktrees"]) {
        if i > 0 {
            return Ok(parts[i - 1].to_string());
        }
    }
    let dated = |s: &str| {
        s.len() == 10
            && s.char_indices()
                .all(|(i, c)| if i == 4 || i == 7 { c == '-' } else { c.is_ascii_digit() })
    };
    let n = parts.len();
    if n >= 3 && parts[n - 3].eq_ignore_ascii_case("codex") && dated(parts[n - 2]) {
        return Err("chat");
    }
    Ok(parts[n - 1].to_string())
}

pub fn home() -> PathBuf {
    if let Ok(v) = std::env::var("EVERETT_HOME") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    if let Ok(v) = std::env::var("HOME") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    #[cfg(windows)]
    if let Some(profile) = std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()) {
        return PathBuf::from(profile);
    }
    PathBuf::from(".")
}

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn file_mtime(path: &Path) -> f64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// The first usable request in the head and the last usable request in either window.
pub(crate) fn request_ends(
    head: &[Map<String, Value>],
    tail: &[Map<String, Value>],
    extract: impl Fn(&Map<String, Value>) -> String,
) -> (IndexedText, IndexedText) {
    let request = |row| IndexedText::request(&extract(row));
    let mut head_users = head.iter().map(request).filter(|t| !t.display.is_empty());
    let first = head_users.next().unwrap_or_default();
    let last = tail.iter().rev().map(request).find(|t| !t.display.is_empty())
        .or_else(|| head_users.next_back())
        .unwrap_or_else(|| first.clone());
    (first, last)
}

/// First-window rows, last-window rows.
pub type EdgeRows = (Vec<Map<String, Value>>, Vec<Map<String, Value>>);

pub fn read_edges(path: &Path) -> EdgeRows {
    let Ok(mut file) = fs::File::open(path) else { return EdgeRows::default() };
    let Ok(metadata) = file.metadata() else { return EdgeRows::default() };
    read_windows(&mut file, metadata.len(), CHUNK as u64).unwrap_or_default()
}

/// Whether the parts of a transcript that `read_edges` parses can name `id`.
/// Searching bytes is much cheaper than parsing every row.
pub(crate) fn edges_mention(path: &Path, id: &regex::bytes::Regex) -> bool {
    let window = CHUNK as u64;
    let read = || -> std::io::Result<bool> {
        let mut file = fs::File::open(path)?;
        let size = file.metadata()?.len();
        let mut bytes = Vec::new();
        file.by_ref().take(window.min(size)).read_to_end(&mut bytes)?;
        if id.is_match(&bytes) {
            return Ok(true);
        }
        if size <= window {
            return Ok(false);
        }
        bytes.clear();
        file.seek(SeekFrom::Start(window.max(size - window) - 1))?;
        file.take(window + 1).read_to_end(&mut bytes)?;
        Ok(id.is_match(&bytes))
    };
    // An unreadable file goes to the full parse, which decides as before.
    read().unwrap_or(true)
}

fn read_windows(file: &mut (impl Read + Seek), size: u64, window: u64) -> std::io::Result<EdgeRows> {
    let rows = |bytes: &[u8]| {
        String::from_utf8_lossy(bytes).split('\n')
            .filter_map(|line| serde_json::from_str::<Map<String, Value>>(line).ok())
            .collect()
    };
    let mut head = Vec::new();
    file.take(window.min(size)).read_to_end(&mut head)?;
    if size <= window {
        return Ok((rows(&head), Vec::new()));
    }
    if !head.ends_with(b"\n") {
        let mut boundary = [0; 1];
        if file.read(&mut boundary)? == 0 || boundary[0] != b'\n' {
            head.truncate(head.iter().rposition(|&byte| byte == b'\n').map_or(0, |i| i + 1));
        }
    }
    let offset = window.max(size - window);
    file.seek(SeekFrom::Start(offset - 1))?;
    let mut tail = Vec::new();
    file.take(size - offset + 1).read_to_end(&mut tail)?;
    let start = tail.iter().position(|&byte| byte == b'\n').map_or(tail.len(), |i| i + 1);
    Ok((rows(&head), rows(&tail[start..])))
}

pub fn scan_full(path: &Path, limit_lines: usize) -> Vec<Map<String, Value>> {
    let mut rows = Vec::new();
    let Ok(text) = fs::read_to_string(path) else {
        return rows;
    };
    for line in text.lines().take(limit_lines) {
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) {
            rows.push(obj);
        }
    }
    rows
}

/// Blank out the `candidates` matches that read as markup, leaving comparisons such as
/// `a<b+1 && c>d` alone: a tag name ends at whitespace, `/` or the closing bracket.
pub(crate) fn strip_tags<'a>(candidates: &Regex, text: &'a str) -> std::borrow::Cow<'a, str> {
    strip_tags_tracking(candidates, text, |_| {})
}

fn strip_tags_tracking<'a>(
    candidates: &Regex, text: &'a str, mut on_strip: impl FnMut(Range<usize>),
) -> std::borrow::Cow<'a, str> {
    candidates.replace_all(text, |found: &regex::Captures| {
        let matched = found.get(0).unwrap();
        let inner = &found[0][1..found[0].len() - 1];
        let directive = inner.starts_with(['!', '?']);
        let inner = inner.strip_prefix('/').unwrap_or(inner);
        let rest = inner.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || "_:.-".contains(c));
        let tag = inner.starts_with(|c: char| c.is_ascii_alphabetic())
            && (rest.is_empty() || rest == "/" || rest.starts_with(char::is_whitespace));
        if directive || tag {
            on_strip(matched.range());
            " ".to_owned()
        } else {
            matched.as_str().to_owned()
        }
    })
}

// The optional excerpt is bounded by whitespace or the ends of the input.
fn clean_text(text: &str, excerpt: Option<Range<usize>>) -> (String, Option<Range<usize>>) {
    static TAG: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = TAG.get_or_init(|| Regex::new(r"<[A-Za-z/!?][^>]{0,79}>").unwrap());
    let mut stripped_span = excerpt.clone();
    let stripped = strip_tags_tracking(re, text, |tag| {
        let (Some(input), Some(output)) = (&excerpt, &mut stripped_span) else { return };
        let removed = tag.len() - 1;
        if tag.end <= input.start {
            output.start -= removed;
            output.end -= removed;
        } else if tag.start < input.end {
            if tag.start >= input.start && tag.end <= input.end {
                output.end -= removed;
            } else {
                // Markup crossing the source boundary can hide part of its identity.
                stripped_span = None;
            }
        }
    });
    let mut text = String::new();
    let mut append = |chunk: &str| {
        let mut start = text.len();
        for (index, word) in chunk.split_whitespace().enumerate() {
            if !text.is_empty() {
                text.push(' ');
            }
            if index == 0 {
                start = text.len();
            }
            text.push_str(word);
        }
        start..text.len()
    };
    let excerpt = if let Some(span) = stripped_span {
        append(&stripped[..span.start]);
        let excerpt = append(&stripped[span.clone()]);
        append(&stripped[span.end..]);
        Some(excerpt)
    } else {
        append(&stripped);
        None
    };
    (text, excerpt)
}

fn display_end(text: &str, limit: usize) -> usize {
    text.char_indices().nth(limit).map_or(text.len(), |(end, _)| end)
}

pub fn clean(text: &str, limit: usize) -> String {
    let mut display = clean_text(text, None).0;
    display.truncate(display_end(&display, limit));
    display
}

pub fn is_injected(text: &str) -> bool {
    let stripped = text.trim_start();
    if stripped.is_empty() {
        return true;
    }
    if USER_WRAPPERS.iter().any(|w| stripped.starts_with(w)) {
        return false;
    }
    let Some(rest) = stripped.strip_prefix('<') else { return false };
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(rest.len());
    if end == 0 {
        return true;
    }
    !PASTEABLE_TAGS.contains(&rest[..end].to_lowercase().as_str())
}

pub fn recent_files(paths: Vec<PathBuf>, since_hours: f64) -> Vec<PathBuf> {
    let cutoff = now() - since_hours * 3600.0;
    paths
        .into_iter()
        .filter(|p| file_mtime(p) >= cutoff)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_excerpt_uses_the_same_cleanup_and_unicode_cutoff_as_the_display() {
        let before = "What: <a> é</a>\nState: ready\nNext: ";
        let next = "α <b data-x='after'>zirconium</b> <code>beta</code>";
        let after = "\nOther: omega <a>";
        let body = format!("{before}{next}{after}");
        let start = before.len();
        for (limit, visible) in [(10, ""), (32, "α zir"), (100, "α zirconium beta")] {
            let indexed = IndexedText::new_with_excerpt(&body, limit, Some(start..start + next.len()), false);
            assert_eq!(indexed.display, clean(&body, limit));
            let source = indexed.preserved_source(&indexed.display).unwrap();
            assert_eq!(source.text, "α zirconium beta");
            assert_eq!(source.visible(), visible);
        }
    }

    #[test]
    fn project_label_names_the_project_not_the_path() {
        let home = Path::new("/Users/w");
        for (cwd, want) in [
            ("", "-"),
            ("/", "-"),
            ("/Users/w", "~"),
            ("/Users/w/", "~"),
            ("/Users/w/Projects/everett", "everett"),
            ("/Users/w/.t3/worktrees/everett/t3-dcb3322b", "everett"),
            ("/Users/w/src/api/.claude/worktrees/fix-retry", "api"),
            (
                "/Users/w/Documents/Codex/2026-10-19/yo-my-hermes-agent-on-mynuc",
                "chat",
            ),
            ("/Users/w/notes/2026-10-19/standup", "standup"),
        ] {
            assert_eq!(project_in(cwd, home).unwrap_or_else(|label| label.to_string()), want, "{cwd}");
        }
    }

    #[test]
    fn every_record_fully_inside_an_edge_window_is_read_once() {
        use std::io::Cursor;

        let lines = ["", "junk", "[]", "null", "{}", r#"{"x":"é"}"#, r#"{"id":1}"#];
        for a in lines {
            for b in lines {
                for c in lines {
                    for trailing_newline in ["", "\n"] {
                        let document = format!("{a}\n{b}\n{c}{trailing_newline}");
                        let size = document.len();
                        for window in 1..=size + 1 {
                            let (mut head, mut tail) = (Vec::new(), Vec::new());
                            let mut start = 0;
                            for line in document.split('\n') {
                                let end = start + line.len();
                                if let Ok(record) = serde_json::from_str::<Map<String, Value>>(line) {
                                    if end <= window {
                                        head.push(record);
                                    } else if size > window && start >= window.max(size - window) {
                                        tail.push(record);
                                    }
                                }
                                start = end + 1;
                            }
                            let actual = read_windows(&mut Cursor::new(document.as_bytes()), size as u64, window as u64).unwrap();
                            assert_eq!(actual, (head, tail), "document={document:?}, window={window}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn read_edges_does_not_consume_bytes_appended_after_the_size_snapshot() {
        use std::io::Cursor;

        let snapshot = "{\"id\":1}\n{\"id\":2}\n";
        let grown = format!("{snapshot}{{\"id\":3}}\n");
        let (head, tail) = read_windows(&mut Cursor::new(grown.as_bytes()), snapshot.len() as u64, 9).unwrap();
        assert_eq!(head[0]["id"], 1);
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0]["id"], 2);
    }

}
