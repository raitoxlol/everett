//! Read-only projections from pingdotgg/t3code 43f8a8de17a7ac1baa7a3cf36d681856de2d8add.
//! V2 fields follow Migrations/055_OrchestrationV2.ts and contracts/src/orchestrationV2.ts.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::session::{home, now, warn, IndexedText, Session};
use crate::timefmt::epoch_from_iso;

pub const SOURCE: &str = "t3code";
pub type ThreadMap = HashMap<(String, String), (String, String)>;

pub(crate) fn data_home() -> PathBuf {
    let override_home = std::env::var("T3CODE_HOME").unwrap_or_default();
    let configured = override_home.trim();
    if configured.is_empty() {
        return home().join(".t3");
    }
    let home_suffix = configured.strip_prefix("~/")
        .or_else(|| configured.strip_prefix("~\\"))
        .or((configured == "~").then_some(""));
    let path = if let Some(rest) = home_suffix {
        match std::env::var_os("HOME").map(PathBuf::from).or_else(std::env::home_dir) {
            Some(os_home) if !os_home.as_os_str().is_empty() => os_home.join(rest.trim_start_matches('/')),
            Some(_) if rest.is_empty() => PathBuf::from("."),
            Some(_) => PathBuf::from(rest),
            None => PathBuf::from(configured),
        }
    } else {
        PathBuf::from(configured)
    };
    let Ok(absolute) = std::path::absolute(&path) else {
        return path;
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        if component == Component::ParentDir {
            normalized.pop();
        } else {
            normalized.push(component.as_os_str());
        }
    }
    normalized
}

pub fn db_path() -> PathBuf {
    db_path_in(&data_home())
}

pub(crate) fn db_path_in(data_home: &Path) -> PathBuf {
    let state = data_home.join("userdata");
    let current = state.join("statev2.sqlite");
    if current.is_file() {
        current
    } else {
        state.join("state.sqlite")
    }
}

fn cursor_key(provider: &str) -> Option<(&'static str, &'static str)> {
    match provider {
        "codex" => Some(("codex", "threadId")),
        "claudeAgent" => Some(("claude", "resume")),
        "grok" => Some(("grok", "sessionId")),
        _ => None,
    }
}

/// ACP registry agents share one driver; the provider instance names the agent.
/// Only agents whose native ID is the session ID of an Everett adapter are mapped.
fn acp_harness(driver: &str, payload: &Value) -> Option<(&'static str, &'static str)> {
    let instance = payload.get("providerInstanceId").and_then(Value::as_str);
    (driver == "acpRegistry" && instance == Some("devin")).then_some(("devin", ""))
}

struct Thread {
    id: String,
    session: Session,
}

#[derive(Default)]
struct Projection {
    active: HashMap<(String, String), Thread>,
    hidden: HashSet<(String, String)>,
}

struct PromptScope<'a> {
    cutoff: f64,
    harness: &'a str,
}

fn columns(con: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    let mut stmt = con.prepare(&format!("PRAGMA table_info({})", table))?;
    let rows = stmt.query_map([], |r| r.get(1))?;
    rows.collect()
}

fn read_prompts(con: &Connection, v2: bool, threads: Vec<&mut Thread>) -> rusqlite::Result<()> {
    let (table, field) = if v2 {
        ("orchestration_v2_projection_messages", "payload_json")
    } else {
        ("projection_thread_messages", "text")
    };
    let excerpt = |raw: String| {
        if v2 {
            serde_json::from_str::<Value>(&raw).ok()
                .and_then(|row| row["text"].as_str().map(IndexedText::request))
                .unwrap_or_default()
        } else {
            IndexedText::request(&raw)
        }
    };
    let indexed: bool = con.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM pragma_index_list(?1) AS idx JOIN pragma_index_info(idx.name) AS col
             WHERE idx.partial=0 AND col.seqno=0 AND col.name='thread_id'
         )",
        [table], |row| row.get(0),
    )?;
    if indexed {
        // Reuse two endpoint lookups per thread without reading the entire message history.
        let end = |order| format!(
            "SELECT {field} FROM {table} WHERE thread_id=?1 AND role='user'
             ORDER BY created_at {order}, message_id {order} LIMIT 1"
        );
        let mut stmt = con.prepare(&format!("SELECT ({}), ({})", end("ASC"), end("DESC")))?;
        for thread in threads {
            if let Ok((first, last)) = stmt.query_row([&thread.id], |row| {
                Ok((row.get(0).unwrap_or_default(), row.get(1).unwrap_or_default()))
            }) {
                thread.session.set_requests(excerpt(first), excerpt(last));
            }
        }
        return Ok(());
    }

    // Rank only matching threads in one scan. The JSON array uses one SQL parameter.
    let ids: Vec<_> = threads.iter().map(|thread| thread.id.as_str()).collect();
    let ids = serde_json::to_string(&ids).expect("thread IDs serialize as JSON strings");
    let mut stmt = con.prepare(&format!(
        "WITH ranked AS (
             SELECT thread_id, {field} AS content,
                    row_number() OVER (PARTITION BY thread_id ORDER BY created_at, message_id) AS position,
                    count(*) OVER (PARTITION BY thread_id) AS total
             FROM {table} WHERE role='user' AND thread_id IN (SELECT value FROM json_each(?1))
         )
         SELECT thread_id, position, total, content FROM ranked WHERE position=1 OR position=total"
    ))?;
    let mut rows = stmt.query([ids])?;
    let mut prompts = HashMap::<String, (IndexedText, IndexedText)>::new();
    while let Some(row) = rows.next()? {
        let (Ok(id), Ok(position), Ok(total)) = (row.get(0), row.get::<_, i64>(1), row.get::<_, i64>(2)) else {
            continue;
        };
        let text = excerpt(row.get(3).unwrap_or_default());
        let ends = prompts.entry(id).or_default();
        if position == 1 {
            ends.0.clone_from(&text);
        }
        if position == total {
            ends.1 = text;
        }
    }
    for thread in threads {
        if let Some((first, last)) = prompts.get(&thread.id) {
            thread.session.set_requests(first.clone(), last.clone());
        }
    }
    Ok(())
}

fn provider_links(select: &str, hidden: &str) -> String {
    format!(
        "{select} ON p.provider_thread_id=t.active_provider_thread_id
         UNION ALL
         {select} ON p.thread_id=t.thread_id
         WHERE ({hidden}) AND (p.provider_thread_id=t.active_provider_thread_id) IS NOT TRUE"
    )
}

fn read(con: &Connection, path: &Path, prompt_scope: Option<PromptScope<'_>>) -> rusqlite::Result<Projection> {
    let v2 = !columns(con, "orchestration_v2_projection_threads")?.is_empty();
    let table = if v2 {
        "orchestration_v2_projection_threads"
    } else {
        "projection_threads"
    };
    let cols = columns(con, table)?;
    let projects = columns(con, "projection_projects")?;
    let workspace = if projects.contains("workspace_root") {
        "COALESCE(j.workspace_root, '')"
    } else {
        "''"
    };
    let project_join = if projects.is_empty() {
        ""
    } else {
        "LEFT JOIN projection_projects j ON j.project_id=t.project_id"
    };
    let project_hidden = if projects.contains("deleted_at") {
        "OR j.deleted_at IS NOT NULL"
    } else {
        ""
    };
    let archive_hidden = if cols.contains("archived_at") {
        "OR t.archived_at IS NOT NULL"
    } else {
        ""
    };
    let hidden = format!("t.deleted_at IS NOT NULL {} {}", archive_hidden, project_hidden);
    let sql = if v2 {
        // Two equijoins let SQLite use the provider ID and thread ID indexes.
        // The second half excludes pairs already selected by the first.
        let select = format!(
            "SELECT t.thread_id, p.driver, p.payload_json, t.title, t.created_at, t.updated_at, \
             t.payload_json, {workspace}, ({hidden}) FROM {table} t {project_join} \
             JOIN orchestration_v2_projection_provider_threads p"
        );
        format!("{} ORDER BY 6 DESC, 1", provider_links(&select, &hidden))
    } else {
        let worktree = if cols.contains("worktree_path") {
            "COALESCE(t.worktree_path, '')"
        } else {
            "''"
        };
        format!(
            "SELECT t.thread_id, r.provider_name, COALESCE(r.resume_cursor_json, '{{}}'), \
             t.title, t.created_at, t.updated_at, {}, {}, ({}) \
             FROM projection_threads t JOIN provider_session_runtime r ON r.thread_id=t.thread_id \
             {} ORDER BY t.updated_at DESC, t.thread_id",
            worktree, workspace, hidden, project_join
        )
    };
    let mut stmt = con.prepare(&sql)?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, bool>(8)?,
        ))
    })?;
    let mut out = Projection::default();
    for row in rows {
        let Ok((thread_id, provider, cursor, title, started, updated, worktree, workspace, hidden)) = row
        else {
            continue;
        };
        let data = serde_json::from_str::<Value>(&cursor).unwrap_or(Value::Null);
        let Some((harness, key)) = cursor_key(&provider).or_else(|| acp_harness(&provider, &data)) else {
            continue;
        };
        let sid = if v2 {
            let Some(reference) = data.get("nativeThreadRef") else {
                continue;
            };
            if reference.get("driver").and_then(Value::as_str) != Some(provider.as_str()) {
                continue;
            }
            reference.get("nativeId").and_then(Value::as_str)
        } else {
            data.get(key).and_then(Value::as_str)
        };
        let Some(sid) = sid.map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let native_key = (harness.to_string(), sid.to_string());
        if hidden {
            out.hidden.insert(native_key);
            continue;
        }
        let cwd = if v2 {
            serde_json::from_str::<Value>(&worktree)
                .ok()
                .and_then(|v| {
                    v.get("worktreePath")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .filter(|s| !s.is_empty())
                .unwrap_or(workspace)
        } else if worktree.is_empty() {
            workspace
        } else {
            worktree
        };
        let mut session = Session::new(
            harness,
            sid,
            &cwd,
            &path.to_string_lossy(),
            &started,
            epoch_from_iso(&updated).unwrap_or(0.0),
        );
        session.set_title(&title);
        session.source = SOURCE.into();
        out.active.entry(native_key)
            .or_insert(Thread {
                id: thread_id,
                session,
            });
    }
    if let Some(scope) = prompt_scope {
        let eligible: Vec<_> = out.active.values_mut().filter(|thread| {
            thread.session.last_active >= scope.cutoff
                && (scope.harness.is_empty() || thread.session.harness == scope.harness)
        }).collect();
        if !eligible.is_empty() {
            let _ = read_prompts(con, v2, eligible);
        }
    }
    Ok(out)
}

fn read_threads(path: &Path, prompt_scope: Option<PromptScope<'_>>) -> Projection {
    if !path.is_file() {
        return Projection::default();
    }
    let result = (|| {
        let con = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        con.busy_timeout(Duration::from_secs(1))?;
        read(&con, path, prompt_scope)
    })();
    result.unwrap_or_else(|e| {
        warn(&format!("skip {}: {}", path.display(), e));
        Projection::default()
    })
}

pub(crate) fn inbox_owners(id: &str) -> Vec<(String, String)> {
    let projection = read_threads(&db_path(), None);
    projection.active.keys().chain(&projection.hidden)
        .filter(|(_, session)| crate::inbox::same_name(id, session))
        .cloned()
        .collect()
}

/// Active T3 metadata keyed by harness/native ID, never by provider instance ID.
pub fn threads(path: &Path) -> ThreadMap {
    read_threads(path, None)
        .active
        .into_iter()
        .map(|(key, thread)| (key, (thread.id, thread.session.title)))
        .collect()
}

pub(crate) fn has_thread(id: &str) -> crate::error::Result<bool> {
    let path = db_path();
    let checked = |detail| crate::error::EverettError::new(2, format!(
        "cannot check exact T3 thread ID \"{id}\": {detail}"
    ));
    if !path.try_exists().map_err(|error| checked(error.to_string()))? {
        return Ok(false);
    }
    let lookup = || {
        let con = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        con.busy_timeout(Duration::from_secs(1))?;
        let v2 = !columns(&con, "orchestration_v2_projection_threads")?.is_empty();
        let sql = if v2 {
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id=?1)"
        } else {
            "SELECT EXISTS(SELECT 1 FROM projection_threads WHERE thread_id=?1)"
        };
        con.query_row(sql, [id], |row| row.get(0))
    };
    lookup().map_err(|error| checked(error.to_string()))
}

/// The T3 thread that drives this provider session, if any.
pub fn thread_id(session: &Session) -> Option<String> {
    thread_id_in(session, &db_path())
}

pub(crate) fn thread_id_in(session: &Session, db_path: &Path) -> Option<String> {
    threads(db_path)
        .get(&(session.harness.clone(), session.id.clone()))
        .map(|(thread, _)| thread.clone())
        .filter(|t| !t.is_empty() && session.t3_thread_id.as_ref().is_none_or(|expected| expected == t))
}

pub fn overlay(sessions: &mut Vec<Session>, since_hours: f64, harness: &str) {
    overlay_with(sessions, since_hours, harness, |_, _| {});
}

pub(crate) fn overlay_with(
    sessions: &mut Vec<Session>, since_hours: f64, harness: &str, mut visit: impl FnMut(&str, &Session),
) {
    let cutoff = now() - since_hours * 3600.0;
    let projection = read_threads(&db_path(), Some(PromptScope { cutoff, harness }));
    sessions.retain(|s| {
        let key = (s.harness.clone(), s.id.clone());
        !projection.hidden.contains(&key) || projection.active.contains_key(&key)
    });
    let mut indexes = HashMap::with_capacity(sessions.len());
    for (i, session) in sessions.iter().enumerate() {
        indexes.entry((session.harness.clone(), session.id.clone())).or_insert(i);
    }
    for (key, thread) in projection.active {
        let mut t = thread.session;
        if !harness.is_empty() && t.harness != harness {
            continue;
        }
        // A directory can label older threads even when their sessions are outside the list window.
        visit(&thread.id, &t);
        t.t3_thread_id = Some(thread.id);
        if let Some(&i) = indexes.get(&key) {
            let s = &mut sessions[i];
            s.source = SOURCE.into();
            s.t3_thread_id = t.t3_thread_id;
            if s.title.is_empty() {
                s.title = t.title;
                s.indexed_title = t.indexed_title;
            }
            if t.last_active >= cutoff {
                s.last_active = s.last_active.max(t.last_active);
                if s.cwd.is_empty() {
                    s.cwd = t.cwd
                }
                if s.first_user.is_empty() {
                    s.first_user = t.first_user;
                    s.indexed_first_user = t.indexed_first_user;
                }
                if s.last_user.is_empty() {
                    s.last_user = t.last_user;
                    s.indexed_last_user = t.indexed_last_user;
                }
            }
        } else if t.last_active >= cutoff {
            sessions.push(t)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_join_preserves_each_pair_for_all_null_and_link_combinations() {
        let con = Connection::open_in_memory().unwrap();
        con.execute_batch(
            "CREATE TABLE t (thread_id TEXT, active_provider_thread_id TEXT, hidden INTEGER);
             CREATE TABLE p (provider_thread_id TEXT, thread_id TEXT);",
        ).unwrap();
        let ids = [None, Some("a"), Some("b")];
        for scope in [None, Some(0), Some(1)] {
            for thread_id in ids {
                for provider_id in ids {
                    con.execute("INSERT INTO t VALUES (?1,?2,?3)", rusqlite::params![thread_id, provider_id, scope]).unwrap();
                }
            }
        }
        for thread_id in ids {
            for provider_id in ids {
                con.execute("INSERT INTO p VALUES (?1,?2)", rusqlite::params![provider_id, thread_id]).unwrap();
            }
        }
        let select = "SELECT t.rowid,p.rowid FROM t JOIN p";
        let pairs = |sql: &str| {
            let mut statement = con.prepare(sql).unwrap();
            let mut rows = statement.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
                .unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
            rows.sort_unstable();
            rows
        };
        assert_eq!(
            pairs(&provider_links(select, "t.hidden")),
            pairs(&format!("{select} ON p.provider_thread_id=t.active_provider_thread_id OR (p.thread_id=t.thread_id AND t.hidden)")),
        );
    }
}
