use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::paths;
use crate::session::{clean, file_mtime, home, is_injected, read_edges, recent_files, request_ends, Session};

pub(crate) fn absolute_home(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

pub(crate) fn home_override() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .map(absolute_home)
}

pub(crate) fn data_home() -> PathBuf {
    home_override().unwrap_or_else(|| absolute_home(home().join(".codex")))
}

pub(crate) fn resolve_profile(path: &Path) -> std::io::Result<PathBuf> {
    #[cfg(windows)]
    {
        crate::windows_profile::resolve(path)
    }
    #[cfg(not(windows))]
    path.canonicalize()
}

fn payload(d: &Map<String, Value>) -> Option<&Map<String, Value>> {
    if d.get("type").and_then(|v| v.as_str()) != Some("response_item") {
        return None;
    }
    d.get("payload").and_then(|p| p.as_object())
}

fn message_text(d: &Map<String, Value>, role: &str, only_text_parts: bool) -> String {
    let Some(p) = payload(d) else { return String::new() };
    if p.get("type").and_then(|v| v.as_str()) != Some("message")
        || p.get("role").and_then(|v| v.as_str()) != Some(role)
    {
        return String::new();
    }
    p.get("content")
        .and_then(|c| c.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|c| c.as_object())
                .filter(|c| {
                    !only_text_parts
                        || c.get("type")
                            .and_then(|t| t.as_str())
                            .map(|t| t == "text" || t == "output_text")
                            .unwrap_or(false)
                })
                .map(|c| c.get("text").and_then(|t| t.as_str()).unwrap_or(""))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

pub fn user_text(d: &Map<String, Value>, raw: bool) -> String {
    let text = message_text(d, "user", false);
    if is_injected(&text) {
        return String::new();
    }
    if raw { text } else { clean(&text, 200) }
}

pub fn assistant_text(d: &Map<String, Value>, raw: bool) -> String {
    let text = message_text(d, "assistant", true);
    if raw { text } else { clean(&text, 200) }
}

/// Codex Desktop thread names from session_index.jsonl (later lines win).
pub fn thread_names() -> HashMap<String, String> {
    thread_names_in(&data_home())
}

fn thread_names_in(root: &Path) -> HashMap<String, String> {
    let mut names = HashMap::new();
    let Ok(text) = fs::read_to_string(root.join("session_index.jsonl")) else {
        return names;
    };
    for line in text.lines() {
        let Ok(Value::Object(d)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let (Some(id), Some(name)) = (
            d.get("id").and_then(|v| v.as_str()),
            d.get("thread_name").and_then(|v| v.as_str()),
        ) {
            names.insert(id.to_string(), name.trim_start_matches(['✅', ' ']).trim().to_string());
        }
    }
    names
}

fn session_id(path: &Path, meta: &Map<String, Value>) -> Option<String> {
    meta
        .get("id")
        .and_then(|v| v.as_str())
        .or_else(|| meta.get("session_id").and_then(|v| v.as_str()))
        .map(|s| s.to_string())
        .or_else(|| {
            // `codex exec resume` needs the uuid, not the rollout-<ts>-<uuid> filename.
            static RE: OnceLock<Regex> = OnceLock::new();
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            RE.get_or_init(|| {
                Regex::new(r"([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})$")
                    .unwrap()
            })
            .captures(&stem)
            .map(|c| c[1].to_string())
        })
}

// Most rollouts start with session_meta. Only trust a complete first row that
// read_edges would include in its head, including a newline exactly at CHUNK.
fn first_row_id(path: &Path) -> Option<String> {
    use std::io::{BufRead, BufReader, Read};
    let file = fs::File::open(path).ok()?;
    let limit = file.metadata().ok()?.len().min(crate::session::CHUNK as u64 + 1);
    let mut first = Vec::new();
    BufReader::with_capacity(2048, file.take(limit)).read_until(b'\n', &mut first).ok()?;
    if !first.ends_with(b"\n") {
        return None;
    }
    let row: Map<String, Value> = serde_json::from_slice(&first).ok()?;
    if row.get("type")?.as_str()? != "session_meta" {
        return None;
    }
    session_id(path, row.get("payload")?.as_object()?)
}

pub fn parse(path: &Path, names: &HashMap<String, String>) -> Option<Session> {
    let (head, tail) = read_edges(path);
    let meta = head
        .iter()
        .find(|d| d.get("type").and_then(|v| v.as_str()) == Some("session_meta"))
        .and_then(|d| d.get("payload").and_then(|p| p.as_object()))?;
    let (first, last) = request_ends(&head, &tail, |d| user_text(d, true));
    let src = meta.get("source");
    let auto = src.and_then(|v| v.as_str()) == Some("exec")
        || src.and_then(|v| v.as_object()).map(|o| o.contains_key("subagent")).unwrap_or(false);
    let sid = session_id(path, meta)?;
    let mut s = Session::new(
        "codex",
        &sid,
        meta.get("cwd").and_then(|v| v.as_str()).unwrap_or(""),
        &path.to_string_lossy(),
        meta.get("timestamp").and_then(|v| v.as_str()).unwrap_or(""),
        file_mtime(path),
    );
    s.native_transcript_path = Some(path.to_path_buf());
    s.set_requests(first, last);
    s.auto = auto;
    s.set_title(names.get(&sid).map(String::as_str).unwrap_or_default());
    if meta
        .get("originator")
        .and_then(|v| v.as_str())
        .map(|o| o.starts_with("t3code"))
        .unwrap_or(false)
    {
        s.source = "t3code".to_string();
    }
    Some(s)
}

pub(crate) fn inbox_owner_count(id: &str) -> usize {
    let Ok(root) = discovery_root() else { return 0 };
    let paths = paths::glob(&root.join("sessions"), "*/*/*/*.jsonl");
    let archived = paths::glob(&root.join("archived_sessions"), "*.jsonl");
    let names = HashMap::new();
    crate::inbox::owner_count(id, paths.into_iter().chain(archived).filter_map(|path| {
        first_row_id(&path).or_else(|| parse(&path, &names).map(|session| session.id))
    }))
}

fn discovery_root() -> std::io::Result<PathBuf> {
    let home = data_home();
    #[cfg(windows)]
    { crate::windows_profile::discovery_path(&home) }
    #[cfg(not(windows))]
    { resolve_profile(&home) }
}

pub fn scan(since_hours: f64) -> Vec<Session> {
    let Ok(root) = discovery_root() else {
        return Vec::new();
    };
    let names = thread_names_in(&root);
    let mut out = Vec::new();
    for p in recent_files(paths::glob(&root.join("sessions"), "*/*/*/*.jsonl"), since_hours) {
        if let Some(mut s) = parse(&p, &names) {
            s.codex_home = Some(root.clone());
            out.push(s);
        }
    }
    out
}

#[cfg(test)]
#[test]
fn owner_prefix_respects_metadata_precedence_and_head_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-01234567-89ab-cdef-0123-456789abcdef.jsonl");
    let meta = r#"{"type":"session_meta","payload":{"id":"target","session_id":"neighbor"}}"#;
    for (width, expected) in [(crate::session::CHUNK, Some("target")), (crate::session::CHUNK + 1, None)] {
        fs::write(&path, format!("{meta}{}\n", " ".repeat(width - meta.len()))).unwrap();
        assert_eq!(first_row_id(&path).as_deref(), expected);
        assert_eq!(parse(&path, &HashMap::new()).map(|s| s.id).as_deref(), expected);
    }
    fs::write(&path, format!("{{}}\n{meta}\n")).unwrap();
    assert_eq!(first_row_id(&path), None);
    assert_eq!(parse(&path, &HashMap::new()).unwrap().id, "target");
}
