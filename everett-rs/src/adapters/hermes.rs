use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};

use crate::error::EverettError;
use crate::paths;
use crate::session::{home, is_injected, now, warn, IndexedText, Session};
use crate::timefmt::iso_from_epoch;

pub const INTERACTIVE: &[&str] = &["cli", "tui", "desktop", "webui"];
pub const AUTOMATED: &[&str] = &["cron", "oneshot", "webhook", "kanban", "delegate", "subagent"];

/// Set by the native plugin to the Hermes profile running the calling session.
pub const PROFILE_ENV: &str = "EVERETT_HERMES_PROFILE";
/// Owner-only opt-in for cross-profile listing and resume. Never a tool argument.
pub const CROSS_PROFILE_ENV: &str = "EVERETT_HERMES_CROSS_PROFILE";

/// The Hermes profile that launched this process, as passed by the plugin.
///
/// `None` when the binary runs outside Hermes: listing then keeps its historical
/// all-profiles behaviour, because there is no calling profile to scope it to.
pub fn calling_profile() -> Option<String> {
    std::env::var(PROFILE_ENV)
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
}

/// Cross-profile access is an owner setting (`hermes.cross_profile` in the Everett
/// config, or the env override), so a model cannot opt itself out of the scope.
pub fn cross_profile() -> bool {
    matches!(
        crate::config::get("hermes.cross_profile", Some(CROSS_PROFILE_ENV), "false")
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// The profile to scope to: the caller's own, unless the owner allowed cross-profile.
fn scoped_profile() -> Option<String> {
    calling_profile().filter(|_| !cross_profile())
}

/// Refusal text when a resume would leave the calling profile, else `None`.
pub fn cross_profile_refusal(session: &Session) -> Option<String> {
    let calling = scoped_profile()?;
    let target = if session.profile.trim().is_empty() { "default" } else { session.profile.trim() };
    if target.eq_ignore_ascii_case(&calling) {
        return None;
    }
    Some(format!(
        "Hermes session {} belongs to profile `{}`, but this Hermes process is profile `{}`. \
         Listing and resume stay inside the calling profile by default. The owner can allow \
         cross-profile access with `hermes.cross_profile = true` in ~/.everett/config.toml or \
         {} = 1.",
        session.id, target, calling, CROSS_PROFILE_ENV
    ))
}

/// Hermes allows a standalone home or a selected named profile.
pub fn profile_home(default_home: &std::path::Path) -> PathBuf {
    std::env::var("HERMES_HOME").ok()
        .filter(|dir| !dir.is_empty())
        .map(|dir| paths::expanduser(&dir))
        .unwrap_or_else(|| default_home.join(".hermes"))
}

/// Every local profile's `state.db` (listing, search and route all read this).
///
/// Inside Hermes the plugin names the calling profile, so only that profile's DB
/// is visible; the owner's `hermes.cross_profile` opt-in restores every profile.
/// With no profile passed (the binary used outside Hermes) the historical
/// all-profiles view is kept, since there is no caller to scope it to.
pub fn databases() -> Vec<(String, PathBuf)> {
    let found = all_databases();
    match scoped_profile() {
        Some(calling) => found.into_iter().filter(|(name, _)| name == &calling).collect(),
        None => found,
    }
}

fn all_databases() -> Vec<(String, PathBuf)> {
    databases_at(&profile_home(&home()))
}

fn databases_at(root: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    if root.join("state.db").is_file() {
        let profile = if root.parent().and_then(|p| p.file_name()).is_some_and(|p| p == "profiles") {
            root.file_name().and_then(|p| p.to_str()).unwrap_or("default")
        } else {
            "default"
        };
        found.push((profile.to_owned(), root.join("state.db")));
    }
    let mut profiles = paths::glob(root, "profiles/*/state.db");
    profiles.sort();
    for p in profiles {
        if p.is_file() {
            let name = p
                .parent()
                .and_then(|d| d.file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            found.push((name, p));
        }
    }
    found
}

fn connect(path: &PathBuf) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

fn columns(con: &Connection, table: &str) -> HashSet<String> {
    let mut stmt = match con.prepare(&format!("PRAGMA table_info({})", table)) {
        Ok(s) => s,
        Err(_) => return HashSet::new(),
    };
    stmt.query_map([], |r| r.get::<_, String>(1))
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
}

use rusqlite::types::Value as SqlValue;

fn sql_text(v: &SqlValue) -> String {
    match v {
        SqlValue::Text(s) => s.clone(),
        SqlValue::Integer(i) => i.to_string(),
        _ => String::new(),
    }
}

fn sql_f64(v: &SqlValue) -> f64 {
    match v {
        SqlValue::Real(f) => *f,
        SqlValue::Integer(i) => *i as f64,
        _ => 0.0,
    }
}

fn text(content: &SqlValue) -> IndexedText {
    let s = sql_text(content);
    if s.is_empty() || is_injected(&s) {
        return IndexedText::default();
    }
    IndexedText::request(&s)
}

/// Last `limit` user/assistant messages of one session, oldest first.
pub fn messages(path: &PathBuf, session_id: &str, limit: usize) -> Result<Vec<(String, String)>, String> {
    let con = connect(path).map_err(|e| e.to_string())?;
    let mut stmt = con
        .prepare("SELECT role, content FROM messages WHERE session_id = ?1 AND role IN ('user','assistant') ORDER BY id DESC LIMIT ?2")
        .map_err(|e| e.to_string())?;
    let mut rows: Vec<(String, String)> = stmt
        .query_map(rusqlite::params![session_id, limit as i64], |r| {
            Ok((r.get::<_, String>(0)?, sql_text(&r.get::<_, SqlValue>(1)?)))
        })
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .collect();
    rows.reverse();
    Ok(rows)
}

pub fn read_db(profile: &str, path: &PathBuf, since_hours: f64) -> Result<Vec<Session>, String> {
    let con = connect(path).map_err(|e| e.to_string())?;
    let cols = columns(&con, "sessions");
    for required in ["id", "source", "started_at"] {
        if !cols.contains(required) {
            return Ok(Vec::new());
        }
    }
    let mut active: Vec<&str> = ["last_activity_at", "ended_at"]
        .into_iter()
        .filter(|c| cols.contains(*c))
        .collect();
    active.push("started_at");
    let last_expr = format!("COALESCE({})", active.join(", "));
    let wanted: Vec<&str> = ["id", "source", "started_at", "cwd", "title", "profile_name"]
        .into_iter()
        .filter(|c| cols.contains(*c))
        .collect();
    let mut where_clause = format!("{} >= ?1", last_expr);
    for flag in ["hidden", "archived"] {
        if cols.contains(flag) {
            where_clause += &format!(" AND COALESCE({}, 0) = 0", flag);
        }
    }
    if cols.contains("parent_session_id") {
        where_clause += " AND parent_session_id IS NULL";
    }
    let sql = format!(
        "SELECT {}, {} AS last_active FROM sessions WHERE {} ORDER BY last_active DESC LIMIT 200",
        wanted.join(", "),
        last_expr,
        where_clause
    );
    let cutoff = now() - since_hours * 3600.0;
    let mut stmt = con.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([cutoff], |row| {
            let mut map = std::collections::HashMap::new();
            for (i, name) in wanted.iter().enumerate() {
                map.insert(name.to_string(), row.get::<_, SqlValue>(i)?);
            }
            map.insert("last_active".to_string(), row.get::<_, SqlValue>(wanted.len())?);
            Ok(map)
        })
        .map_err(|e| e.to_string())?;
    // Some DBs have sessions but no messages table; list them without user text.
    let have_messages = {
        let mut st = con
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name='messages'")
            .map_err(|e| e.to_string())?;
        st.exists([]).unwrap_or(false)
    };
    let mut out = Vec::new();
    for row in rows.flatten() {
        let id = row.get("id").map(sql_text).unwrap_or_default();
        let get_text = |k: &str| -> String { row.get(k).map(sql_text).unwrap_or_default() };
        let first = if have_messages {
            con.prepare("SELECT content FROM messages WHERE session_id = ?1 AND role = 'user' ORDER BY id LIMIT 5")
                .and_then(|mut st| {
                    st.query_map([&id], |r| r.get::<_, SqlValue>(0))
                        .map(|rows| {
                            rows.filter_map(|r| r.ok())
                                .map(|v| text(&v))
                                .find(|t| !t.display.is_empty())
                                .unwrap_or_default()
                        })
                })
                .unwrap_or_default()
        } else {
            IndexedText::default()
        };
        let last = if have_messages {
            con.prepare("SELECT content FROM messages WHERE session_id = ?1 AND role = 'user' ORDER BY id DESC LIMIT 5")
                .and_then(|mut st| {
                    st.query_map([&id], |r| r.get::<_, SqlValue>(0))
                        .map(|rows| {
                            rows.filter_map(|r| r.ok())
                                .map(|v| text(&v))
                                .find(|t| !t.display.is_empty())
                                .unwrap_or_default()
                        })
                })
                .unwrap_or_default()
        } else {
            IndexedText::default()
        };
        let source = get_text("source");
        let started_at = row.get("started_at").map(sql_f64).unwrap_or(0.0);
        let last_active = row.get("last_active").map(sql_f64).unwrap_or(0.0);
        let mut s = Session::new(
            "hermes",
            &id,
            &get_text("cwd"),
            &path.to_string_lossy(),
            &if started_at != 0.0 { iso_from_epoch(started_at) } else { String::new() },
            last_active,
        );
        s.set_title(&get_text("title"));
        s.set_requests(first, last);
        s.auto = AUTOMATED.contains(&source.as_str());
        let prof = get_text("profile_name");
        s.profile = if prof.is_empty() { profile.to_string() } else { prof };
        s.source = source;
        out.push(s);
    }
    Ok(out)
}

pub fn scan(since_hours: f64) -> Vec<Session> {
    let mut out = Vec::new();
    for (profile, path) in databases() {
        match read_db(&profile, &path, since_hours) {
            Ok(sessions) => out.extend(sessions),
            Err(e) => warn(&format!("skip {}: {}", path.display(), e)),
        }
    }
    out
}

// The token names the database installation. Hashing keeps machine-local file
// identifiers and paths out of messages and preference files.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(try_from = "String")]
pub(crate) struct Installation(String);

impl TryFrom<String> for Installation {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value).ok_or("invalid Hermes installation")
    }
}

impl Installation {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let digest = value.strip_prefix("v1-")?;
        (digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
            .then(|| Self(value.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    fn for_database(path: &Path) -> io::Result<Self> {
        let file = crate::storage::open_regular_read(path)?;
        let metadata = file.metadata()?;
        let birth = metadata.created()?.duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?;
        #[cfg(unix)]
        let (volume, file_id) = {
            use std::os::unix::fs::MetadataExt;
            (metadata.dev(), metadata.ino())
        };
        #[cfg(windows)]
        let (volume, file_id) = {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
            };
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                return Err(io::Error::last_os_error());
            }
            (u64::from(info.dwVolumeSerialNumber), (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow))
        };
        if file_id == 0 {
            return Err(io::Error::other("database filesystem has no stable file identity"));
        }
        let mut hash = Sha256::new();
        hash.update(b"everett-hermes-installation-v1");
        hash.update(volume.to_be_bytes());
        hash.update(file_id.to_be_bytes());
        hash.update(birth.as_secs().to_be_bytes());
        hash.update(birth.subsec_nanos().to_be_bytes());
        Ok(Self(format!("v1-{:x}", hash.finalize())))
    }
}

pub(crate) struct InboxProfile {
    database: PathBuf,
    name: String,
    pub(crate) installation: Installation,
}

impl InboxProfile {
    pub(crate) fn permits_pickup(&self) -> bool {
        let configured = profile_home(&home());
        let Ok(resolved) = configured.canonicalize() else { return false; };
        if named_profile_root(&configured).is_some() || named_profile_root(&resolved).is_some() {
            return resolved.join("state.db").canonicalize().is_ok_and(|db| db == self.database);
        }
        calling_profile().is_none_or(|name| name == self.name)
    }
}

fn named_profile_root(home: &Path) -> Option<&Path> {
    home.parent().filter(|parent| parent.ends_with("profiles")).and_then(Path::parent)
}

fn ownership_unavailable(path: &Path, error: impl std::fmt::Display) -> EverettError {
    EverettError::new(4, format!(
        "Cannot verify Hermes inbox ownership at {}: {error}. Retry when the profile store is readable.",
        path.display()
    ))
}

/// Inspect the entire configured profile tree, including archived sessions
/// and siblings hidden from listing. A failed check cannot rule out an owner.
pub(crate) fn inbox_profile(id: &str) -> crate::error::Result<Option<InboxProfile>> {
    let configured = profile_home(&home());
    let resolved = match configured.canonicalize() {
        Ok(home) => home,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ownership_unavailable(&configured, error)),
    };
    let root = named_profile_root(&configured).or_else(|| named_profile_root(&resolved)).unwrap_or(&resolved);
    let mut paths = vec![("default".to_owned(), root.join("state.db"))];
    let profiles = root.join("profiles");
    match fs::read_dir(&profiles) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|error| ownership_unavailable(&profiles, error))?;
                let kind = entry.file_type().map_err(|error| ownership_unavailable(&entry.path(), error))?;
                if kind.is_dir() || kind.is_symlink() {
                    paths.push((entry.file_name().to_string_lossy().into_owned(), entry.path().join("state.db")));
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(ownership_unavailable(&profiles, error)),
    }

    let mut owner = None;
    for (name, path) in paths {
        let database = match path.canonicalize() {
            Ok(database) => database,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(ownership_unavailable(&path, error)),
        };
        let installation = Installation::for_database(&database);
        let count = connect(&database).and_then(|con| {
            con.busy_timeout(std::time::Duration::ZERO)?;
            con.query_row(
                "SELECT SUM(CASE WHEN id COLLATE BINARY = ?1 THEN 1 ELSE 2 END)
                 FROM sessions WHERE id COLLATE NOCASE = ?1",
                [id], |row| row.get::<_, Option<usize>>(0),
            )
        }).map_err(|error| ownership_unavailable(&database, error))?.unwrap_or(0);
        match count {
            0 => {}
            1 if owner.is_none() => {
                let installation = installation.map_err(|error| ownership_unavailable(&database, error))?;
                if Installation::for_database(&database)
                    .map_err(|error| ownership_unavailable(&database, error))? != installation
                {
                    return Err(ownership_unavailable(&database, "database changed during verification"));
                }
                owner = Some(InboxProfile { database, name, installation });
            }
            _ => return Err(crate::inbox::owner_conflict(id)),
        }
    }
    Ok(owner)
}
