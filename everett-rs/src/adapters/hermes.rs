use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, OptionalExtension};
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

/// Resolve the database addressed by Hermes's explicit `-p` flag in the child.
pub(crate) fn resume_database(
    profile: &str,
    cwd: &Path,
    env: &crate::execution::ChildEnv,
) -> PathBuf {
    let home = env.get("HOME").or_else(|| env.get("USERPROFILE")).map(Path::new)
        .unwrap_or_else(|| Path::new("."));
    let configured = match env.get("HERMES_HOME").map(|value| {
        value.to_str().map_or(value.as_os_str(), |value| std::ffi::OsStr::new(value.trim()))
    }).filter(|value| !value.is_empty()) {
        Some(value) => {
            let path = Path::new(value);
            path.strip_prefix("~").map_or_else(|_| cwd.join(path), |relative| home.join(relative))
        }
        None => home.join(".hermes"),
    };
    let root = named_profile_root(&configured).unwrap_or(&configured);
    let profile = profile.trim().to_ascii_lowercase();
    if profile == "default" { root.join("state.db") } else { root.join("profiles").join(profile).join("state.db") }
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
    let db = connect(path).map_err(|e| e.to_string())?;
    let con = db.unchecked_transaction().map_err(|e| e.to_string())?;
    let cols = columns(&con, "sessions");
    for required in ["id", "source", "started_at"] {
        if !cols.contains(required) {
            return Ok(Vec::new());
        }
    }
    // Bind the routing row to the same SQLite snapshot. Unstamped or
    // unverifiable profiles can still be listed, but cannot receive a send.
    let installation = generation(&con).ok().flatten().and_then(|stamp| {
        let database = path.canonicalize().ok()?;
        check_wal_generation(&database, &stamp).ok()?;
        Some(Installation::from_generation(&stamp))
    });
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
        s.hermes_installation = installation.clone();
        out.push(s);
    }
    Ok(out)
}

/// Session IDs the everett-hermes plugin remembers as wake targets for the profile that owns
/// `state_db`, with when each was last seen. After a restart the plugin restores and arms these
/// as soon as its host can start turns, so a ping queued for one meanwhile is woken then.
/// Written by the plugin at `<profile>/plugin-data/everett-hermes/wake-targets.json`.
pub fn remembered_wake_targets(state_db: &Path) -> std::collections::HashMap<String, f64> {
    let Some(dir) = state_db.parent() else { return Default::default() };
    let path = dir.join("plugin-data").join("everett-hermes").join("wake-targets.json");
    if fs::symlink_metadata(&path).map(|meta| !meta.is_file()).unwrap_or(true) {
        return Default::default();
    }
    let Ok(text) = fs::read_to_string(&path) else { return Default::default() };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else { return Default::default() };
    value
        .get("targets")
        .and_then(serde_json::Value::as_object)
        .map(|targets| {
            targets
                .iter()
                .filter_map(|(id, entry)| Some((id.clone(), entry.get("seen")?.as_f64()?)))
                .collect()
        })
        .unwrap_or_default()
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

/// Expected by the plugin's session-bound MCP child.
pub(crate) const INSTALLATION_ENV: &str = "EVERETT_HERMES_INSTALLATION";

// Hermes owns the database stamp. Everett derives an opaque delivery binding
// and can revoke it locally without modifying Hermes's state database.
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
        valid_binding(value, "v2-").then(|| Self(value.to_owned()))
    }

    pub(crate) fn is_legacy(value: &str) -> bool {
        valid_binding(value, "v1-")
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn route_token(&self, session: &str) -> String {
        let mut hash = Sha256::new();
        hash.update(b"everett-hermes-relay-route-v2");
        hash.update(self.as_str().as_bytes());
        hash.update(session.as_bytes());
        format!("v2-{:x}", hash.finalize())
    }

    fn from_generation(generation: &DatabaseGeneration) -> Self {
        let mut hash = Sha256::new();
        hash.update(b"everett-hermes-installation-v2");
        hash.update(generation.hermes.as_bytes());
        if let Some(epoch) = &generation.everett_epoch {
            hash.update(epoch.as_bytes());
        }
        Self(format!("v2-{:x}", hash.finalize()))
    }

    pub(crate) fn read_database(db: &Connection) -> rusqlite::Result<Option<Self>> {
        Ok(generation(db)?.as_ref().map(Self::from_generation))
    }
}

fn valid_binding(value: &str, version: &str) -> bool {
    value.strip_prefix(version).is_some_and(|digest| {
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

pub(crate) fn deserialize_stored_installation<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Installation>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::{de::Error, Deserialize};
    let Some(token) = Option::<String>::deserialize(deserializer)? else { return Ok(None) };
    if token.starts_with("v1-") {
        return Ok(None);
    }
    Installation::parse(&token).map(Some).ok_or_else(|| D::Error::custom("invalid Hermes installation"))
}

fn valid_generation(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(Clone, PartialEq, Eq)]
struct DatabaseGeneration {
    hermes: String,
    everett_epoch: Option<String>,
}

fn generation(db: &Connection) -> rusqlite::Result<Option<DatabaseGeneration>> {
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='state_meta')",
        [], |row| row.get::<_, bool>(0))? {
        return Ok(None);
    }
    let read_meta = |key| db.query_row("SELECT value FROM state_meta WHERE key=?1",
        [key], |row| row.get::<_, String>(0)).optional();
    let Some(hermes) = read_meta("db_file_generation")?.filter(|value| valid_generation(value)) else {
        return Ok(None);
    };
    let everett_epoch = read_meta("everett_delivery_epoch")?;
    if everett_epoch.as_ref().is_some_and(|value| !valid_generation(value)) {
        return Ok(None);
    }
    Ok(Some(DatabaseGeneration { hermes, everett_epoch }))
}

// An in-place restore can leave an older WAL overlaying the physical file.
fn check_wal_generation(database: &Path, expected: &DatabaseGeneration) -> crate::error::Result<()> {
    let wal = database.with_extension("db-wal");
    match fs::symlink_metadata(&wal) {
        Ok(metadata) if metadata.is_file() && metadata.len() == 0 => return Ok(()),
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(ownership_unavailable(&wal, "WAL is not a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(ownership_unavailable(&wal, error)),
    }
    let mut uri = url::Url::from_file_path(database)
        .map_err(|_| ownership_unavailable(database, "cannot address the physical database"))?;
    // SQLite omits the WAL in immutable mode. Open an independent connection
    // and compare the complete checkpointed generation, including the epoch.
    uri.set_query(Some("immutable=1"));
    // SQLite's default URI parser expects UNC paths in the filename segment.
    let sqlite_uri = match uri.host_str() {
        Some(host) => format!("file:////{host}{}?immutable=1", uri.path()),
        None => uri.into(),
    };
    let physical = Connection::open_with_flags(sqlite_uri, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI)
        .map_err(|error| ownership_unavailable(database, error))?;
    let check = || -> rusqlite::Result<bool> {
        let app_id: u32 = physical.pragma_query_value(None, "application_id", |row| row.get(0))?;
        Ok(app_id == application_id(&expected.hermes) && generation(&physical)?.as_ref() == Some(expected))
    };
    if !check().map_err(|error| ownership_unavailable(database, error))? {
        return Err(ownership_unavailable(database, "database and WAL delivery generations differ or have not checkpointed"));
    }
    Ok(())
}

pub(crate) fn calling_installation() -> crate::error::Result<Installation> {
    let path = profile_home(&home()).join("state.db");
    let database = path.canonicalize().map_err(|error| ownership_unavailable(&path, error))?;
    crate::storage::open_regular_read(&database).map_err(|error| ownership_unavailable(&database, error))?;
    let inspect = || -> rusqlite::Result<Option<DatabaseGeneration>> {
        let db = connect(&database)?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        let tx = db.unchecked_transaction()?;
        generation(&tx)
    };
    let inspect = || inspect().map_err(|error| ownership_unavailable(&database, error));
    let stamp = inspect()?.ok_or_else(|| ownership_unavailable(&database, "Hermes has not stamped this database generation"))?;
    if path.canonicalize().as_ref().ok() != Some(&database) || inspect()?.as_ref() != Some(&stamp) {
        return Err(ownership_unavailable(&database, "database changed during verification"));
    }
    check_wal_generation(&database, &stamp)?;
    Ok(Installation::from_generation(&stamp))
}

pub(crate) fn application_id(generation: &str) -> u32 {
    (u32::from_str_radix(&generation[..8], 16).unwrap_or_default() & 0x7fff_ffff).max(1)
}

pub(crate) struct InboxProfile {
    database: PathBuf,
    generation: Option<DatabaseGeneration>,
}

impl InboxProfile {
    pub(crate) fn permits_pickup(&self) -> bool {
        let configured = profile_home(&home());
        let Ok(resolved) = configured.canonicalize() else { return false; };
        if calling_profile().is_some() || named_profile_root(&configured).is_some() || named_profile_root(&resolved).is_some() {
            return resolved.join("state.db").canonicalize().is_ok_and(|db| db == self.database);
        }
        true
    }

    pub(crate) fn installation(&self) -> crate::error::Result<Installation> {
        self.existing_installation().ok_or_else(|| ownership_unavailable(
            &self.database, "Hermes has not stamped this database generation",
        ))
    }

    pub(crate) fn existing_installation(&self) -> Option<Installation> {
        self.generation.as_ref().map(Installation::from_generation)
    }

    pub(crate) fn database(&self) -> &Path {
        &self.database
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
    let mut paths = vec![root.join("state.db")];
    let profiles = root.join("profiles");
    match fs::read_dir(&profiles) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|error| ownership_unavailable(&profiles, error))?;
                let kind = entry.file_type().map_err(|error| ownership_unavailable(&entry.path(), error))?;
                if kind.is_dir() || kind.is_symlink() {
                    paths.push(entry.path().join("state.db"));
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(ownership_unavailable(&profiles, error)),
    }

    let mut owner = None;
    for path in paths {
        if let Some(profile) = inbox_profile_at(&path, id)? {
            if owner.replace(profile).is_some() {
                return Err(crate::inbox::owner_conflict(id));
            }
        }
    }
    Ok(owner)
}

/// Verify the session and generation in one database.
pub(crate) fn inbox_profile_at(path: &Path, id: &str) -> crate::error::Result<Option<InboxProfile>> {
    let database = match path.canonicalize() {
        Ok(database) => database,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ownership_unavailable(path, error)),
    };
    let inspect = || -> rusqlite::Result<(usize, Option<DatabaseGeneration>)> {
        let mut db = connect(&database)?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        let tx = db.transaction()?;
        let count = tx.query_row(
            "SELECT SUM(CASE WHEN id COLLATE BINARY = ?1 THEN 1 ELSE 2 END)
             FROM sessions WHERE id COLLATE NOCASE = ?1",
            [id], |row| row.get::<_, Option<usize>>(0),
        )?.unwrap_or(0);
        let stamp = if count == 1 { generation(&tx)? } else { None };
        Ok((count, stamp))
    };
    crate::storage::open_regular_read(&database)
        .map_err(|error| ownership_unavailable(&database, error))?;
    let inspect = || inspect().map_err(|error| ownership_unavailable(&database, error));
    let (count, stamp) = inspect()?;
    match count {
        0 => return Ok(None),
        1 => {}
        _ => return Err(crate::inbox::owner_conflict(id)),
    }
    if path.canonicalize().as_ref().ok() != Some(&database) || inspect()? != (count, stamp.clone()) {
        return Err(ownership_unavailable(&database, "database changed during verification"));
    }
    if let Some(stamp) = &stamp {
        check_wal_generation(&database, stamp)?;
    }
    Ok(Some(InboxProfile { database, generation: stamp }))
}
