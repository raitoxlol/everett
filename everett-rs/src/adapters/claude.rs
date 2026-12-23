//! Claude Code sessions, and which Claude config directory Everett follows.
//!
//! Exactly one directory is selected, so a session never has two inbox owners:
//! `CLAUDE_CONFIG_DIR`, else `claude_config_dir` in Everett's config, else
//! `~/.claude`. An install run under the variable saves it, because other
//! harnesses, schedules and services start Everett without it. Reading never
//! writes the setting, and no other directory is scanned.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::cards::card_path;
use crate::paths;
use crate::session::{clean, file_mtime, home, is_injected, read_edges, recent_files, request_ends, Session};

pub(crate) const DIR_ENV: &str = "CLAUDE_CONFIG_DIR";
const DIR_KEY: &str = "claude_config_dir";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DirSource {
    Environment,
    EverettConfig,
}

/// The variable, made absolute against this process's directory.
fn env_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os(DIR_ENV).filter(|dir| !dir.is_empty())?);
    Some(std::path::absolute(&dir).unwrap_or(dir))
}

/// The saved setting; `~/` and relative values are anchored at the home directory.
pub(crate) fn saved_dir() -> Option<PathBuf> {
    let saved = crate::config::get(DIR_KEY, None, "");
    (!saved.is_empty()).then(|| home().join(paths::expanduser(&saved)))
}

/// The selected directory when something moved it off the default. Claude Code
/// treats a set variable as relocated even if it names `~/.claude`.
pub(crate) fn relocated() -> Option<(PathBuf, DirSource)> {
    env_dir()
        .map(|dir| (dir, DirSource::Environment))
        .or_else(|| saved_dir().map(|dir| (dir, DirSource::EverettConfig)))
}

pub(crate) fn config_dir() -> PathBuf {
    relocated().map_or_else(|| home().join(".claude"), |(dir, _)| dir)
}

/// Refuse an install whose selected profile cannot be saved in UTF-8 TOML.
pub(crate) fn ensure_env_dir_representable() -> Result<(), String> {
    if let Some(dir) = env_dir() {
        if dir.to_str().is_none() {
            return Err(format!(
                "{DIR_ENV} {dir:?} is not valid UTF-8; Everett cannot save it in claude_config_dir"
            ));
        }
    }
    Ok(())
}

/// Refuse before harness writes when the Everett config cannot even be read
/// for the update that remembers this profile. This catches invalid UTF-8 and
/// unreadable config files instead of leaving a partial install behind.
pub(crate) fn ensure_profile_saveable() -> Result<(), String> {
    let Some(dir) = env_dir() else { return Ok(()) };
    if saved_dir().as_ref() == Some(&dir) {
        return Ok(());
    }
    crate::config::ensure_saveable()
        .map(|_| ())
        .map_err(|error| format!(
            "cannot save {DIR_KEY} in Everett's config at {}: {error}",
            crate::config::config_path().display()
        ))
}

/// `.claude.json` (user MCP servers) sits beside the default directory but
/// inside a relocated one.
pub(crate) fn state_file() -> PathBuf {
    relocated().map_or_else(home, |(dir, _)| dir).join(".claude.json")
}

/// Save the variable an install ran under. Returns a report line on change.
pub(crate) fn remember_env_dir() -> Result<Option<String>, String> {
    let Some(dir) = env_dir() else { return Ok(None) };
    if saved_dir().as_ref() == Some(&dir) {
        return Ok(None);
    }
    let text = dir.to_str().ok_or_else(|| format!("{DIR_ENV} {dir:?} is not valid UTF-8"))?;
    let previous = saved_dir();
    let path = crate::config::set_value(DIR_KEY, text)
        .map_err(|error| format!("cannot save {DIR_KEY} in Everett's config: {error}"))?;
    let change = match previous {
        Some(previous) => format!("{} -> {}", previous.display(), dir.display()),
        None => dir.display().to_string(),
    };
    Ok(Some(format!("saved {DIR_KEY} ({change}) in {}", path.display())))
}

fn content_text(d: &Map<String, Value>, types: &[&str]) -> Option<String> {
    let content = d.get("message").and_then(|m| m.get("content"))?;
    if let Some(s) = content.as_str() {
        return Some(s.to_string());
    }
    let list = content.as_array()?;
    let parts: Vec<&str> = list
        .iter()
        .filter_map(|c| c.as_object())
        .filter(|c| c.get("type").and_then(|t| t.as_str()).map(|t| types.contains(&t)).unwrap_or(false))
        .map(|c| c.get("text").and_then(|t| t.as_str()).unwrap_or(""))
        .collect();
    Some(parts.join(" "))
}

pub fn user_text(d: &Map<String, Value>, raw: bool) -> String {
    if d.get("type").and_then(|v| v.as_str()) != Some("user") || d.get("isSidechain").and_then(|v| v.as_bool()).unwrap_or(false) {
        return String::new();
    }
    let Some(text) = content_text(d, &["text"]) else {
        return String::new();
    };
    if is_injected(&text) {
        return String::new();
    }
    if raw { text } else { clean(&text, 200) }
}

pub fn assistant_text(d: &Map<String, Value>, raw: bool) -> String {
    if d.get("type").and_then(|v| v.as_str()) != Some("assistant") || d.get("isSidechain").and_then(|v| v.as_bool()).unwrap_or(false) {
        return String::new();
    }
    let Some(text) = content_text(d, &["text", "output_text"]) else {
        return String::new();
    };
    if raw { text } else { clean(&text, 200) }
}

fn session_id<'a>(path: &Path, mut rows: impl Iterator<Item = &'a Map<String, Value>>) -> String {
    rows
        .find_map(|d| d.get("sessionId").and_then(|v| v.as_str()))
        .map(|s| s.to_string())
        .unwrap_or_else(|| path.file_stem().unwrap_or_default().to_string_lossy().to_string())
}

pub fn parse(path: &Path) -> Option<Session> {
    let (head, tail) = read_edges(path);
    let rows: Vec<&Map<String, Value>> = head.iter().chain(tail.iter()).collect();
    let cwd = rows.iter().find_map(|d| d.get("cwd").and_then(|v| v.as_str())).unwrap_or("").to_string();
    let sid = session_id(path, rows.iter().copied());
    let started = head.iter().find_map(|d| d.get("timestamp").and_then(|v| v.as_str())).unwrap_or("").to_string();
    let (first, last) = request_ends(&head, &tail, |d| user_text(d, true));
    let titles: Vec<&str> = rows
        .iter()
        .filter(|d| d.get("type").and_then(|v| v.as_str()) == Some("ai-title"))
        .filter_map(|d| d.get("aiTitle").and_then(|v| v.as_str()))
        .collect();
    if first.display.is_empty() && last.display.is_empty() && titles.is_empty() && card_path(&sid).is_none_or(|p| !p.exists()) {
        return None;
    }
    let auto = head.iter().any(|d| d.get("entrypoint").and_then(|v| v.as_str()) == Some("sdk-cli"));
    let mut s = Session::new("claude", &sid, &cwd, &path.to_string_lossy(), &started, file_mtime(path));
    s.set_requests(first, last);
    s.auto = auto;
    s.set_title(titles.last().copied().unwrap_or_default());
    Some(s)
}

pub fn scan(since_hours: f64) -> Vec<Session> {
    let root = config_dir().join("projects");
    let mut out = Vec::new();
    for p in recent_files(paths::glob(&root, "*/*.jsonl"), since_hours) {
        if let Some(s) = parse(&p) {
            out.push(s);
        }
    }
    out
}

pub(crate) fn inbox_owner_count(id: &str) -> usize {
    let root = config_dir().join("projects");
    // `session_id` can only return the file name or a value from the file's edges.
    let Ok(mention) = regex::bytes::Regex::new(&format!("(?i){}", regex::escape(id))) else { return 0 };
    let ids = paths::glob(&root, "*/*.jsonl").into_iter().filter(|path| {
        path.file_stem().is_some_and(|stem| crate::inbox::same_name(&stem.to_string_lossy(), id))
            || crate::session::edges_mention(path, &mention)
    }).map(|path| {
        let (head, tail) = read_edges(&path);
        session_id(&path, head.iter().chain(&tail))
    });
    crate::inbox::owner_count(id, ids)
}
