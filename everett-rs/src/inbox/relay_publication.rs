use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::cloudflare_auth::{canonical_relay_origin, relay_aliases};
use crate::relay::origin_message_id;

use super::{
    append_inbox_line, inbox_read_error, inbox_write_error, inspect_inbox_line, open_inbox_append,
    repair_inbox_tail,
};
use crate::error::{EverettError, Result};
use crate::storage::FileVersion;

const CACHED_INBOXES: usize = 8;

thread_local! {
    static VALIDATED_INBOXES: RefCell<VecDeque<ValidatedInbox>> = const { RefCell::new(VecDeque::new()) };
}

struct ValidatedInbox {
    path: PathBuf,
    version: FileVersion,
    rows: RowIndex,
    aliases: Vec<String>,
}

#[derive(PartialEq, Eq)]
struct RowIdentity {
    content: [u8; 32],
    origin: Option<[u8; 32]>,
}

impl RowIdentity {
    fn of(row: &Map<String, Value>, aliases: &[String]) -> Self {
        Self {
            content: Sha256::digest(
                json!([
                    row.get("relay_digest"), row.get("to"), row.get("text"),
                    row.get("to_harness"), row.get("to_hermes_profile"),
                ]).to_string(),
            )
            .into(),
            origin: row.get("relay_origin").map(|origin| match origin.as_str() {
                Some(origin) => {
                    Sha256::digest(json!(canonical_relay_origin(origin, aliases)).to_string())
                        .into()
                }
                None => Sha256::digest(origin.to_string()).into(),
            }),
        }
    }

    fn foreign_to(&self, incoming: &Self) -> bool {
        self.origin
            .zip(incoming.origin)
            .is_some_and(|(saved, expected)| saved != expected)
    }
}

#[derive(Default)]
struct RowIndex(HashMap<String, Vec<RowIdentity>>);

impl RowIndex {
    fn read(file: &fs::File, session_id: &str, aliases: &[String]) -> Result<Self> {
        let mut rows = Self::default();
        let mut reader = BufReader::new(file);
        let mut bytes = Vec::new();
        for line_number in 1.. {
            if reader
                .read_until(b'\n', &mut bytes)
                .map_err(|error| inbox_read_error(session_id, error))?
                == 0
            {
                break;
            }
            #[cfg(test)]
            super::PUBLICATION_ROWS_PARSED.set(super::PUBLICATION_ROWS_PARSED.get() + 1);
            if let Some(row) = inspect_inbox_line(&bytes, session_id, line_number, false)? {
                rows.insert(inbox_row_id(&row), RowIdentity::of(&row, aliases));
            }
            bytes.clear();
        }
        Ok(rows)
    }

    fn insert(&mut self, id: &str, row: RowIdentity) {
        let entries = self.0.entry(id.to_owned()).or_default();
        if !entries.contains(&row) {
            entries.push(row);
        }
    }

    fn matched<'a>(
        &self,
        scoped_ids: impl IntoIterator<Item = &'a str>,
        legacy_id: Option<&'a str>,
        incoming: &RowIdentity,
    ) -> Result<Option<&'a str>> {
        for id in scoped_ids {
            if let Some(saved) = self.0.get(id) {
                if saved
                    .iter()
                    .all(|row| !row.foreign_to(incoming) && row.content == incoming.content)
                {
                    return Ok(Some(id));
                }
                return Err(conflicting_id());
            }
        }
        if let Some(legacy_id) = legacy_id {
            if let Some(saved) = self.0.get(legacy_id) {
                // Keep old IDs (and their acknowledgements) for matching legacy rows.
                // A known foreign origin gets a different, scoped ID.
                if saved.iter().any(|row| row.foreign_to(incoming)) {
                    return Ok(None);
                }
                if saved.iter().all(|row| row.content == incoming.content) {
                    return Ok(Some(legacy_id));
                }
                return Err(conflicting_id());
            }
        }
        Ok(None)
    }
}

fn conflicting_id() -> EverettError {
    EverettError::new(
        2,
        "duplicate relay message id has different content or origin",
    )
}

fn inbox_row_id(row: &Map<String, Value>) -> &str {
    row["id"]
        .as_str()
        .expect("validated inbox row has a string ID")
}

/// The caller holds the session lock across validation, append and cache update.
pub(super) fn publish(
    target: &Path,
    session_id: &str,
    mut message: Map<String, Value>,
    legacy_id: Option<&str>,
    require_existing: bool,
) -> Result<Map<String, Value>> {
    let aliases = relay_aliases();
    let mut alternate_ids = Vec::new();
    if let Some((origin, legacy_id)) = message
        .get("relay_origin")
        .and_then(Value::as_str)
        .zip(legacy_id)
    {
        if aliases.iter().any(|alias| alias == origin) {
            // Reuse rows and acknowledgements written through another current alias.
            alternate_ids.extend(
                aliases
                    .iter()
                    .filter(|alias| alias.as_str() != origin)
                    .map(|alias| origin_message_id(alias, legacy_id)),
            );
        }
        // The supplying origin keeps the ID stable across alias edits.
        let id = origin_message_id(origin, legacy_id);
        message.insert("id".into(), json!(id));
    }
    let row = RowIdentity::of(&message, &aliases);
    let id = inbox_row_id(&message);
    #[cfg(windows)]
    match target.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound && !require_existing => {
            // Publish a new inbox name with a write-through rename.
            let line = serde_json::to_string(&message).unwrap() + "\n";
            crate::storage::save_durable(target, line.as_bytes())?;
            let mut rows = RowIndex::default();
            rows.insert(id, row);
            remember(target, FileVersion::read(target).ok(), rows, aliases);
            return Ok(message);
        }
        Err(error) => return Err(inbox_write_error(target, error)),
        Ok(_) => {}
    }
    let mut file = if require_existing {
        crate::storage::open_regular_update(target)
            .map_err(|error| inbox_write_error(target, error))?
    } else {
        open_inbox_append(target)?
    };
    let before = FileVersion::from_file(&file).ok();
    let cached = VALIDATED_INBOXES.with_borrow_mut(|inboxes| {
        let index = inboxes.iter().position(|entry| entry.path == target)?;
        inboxes
            .remove(index)
            .filter(|entry| Some(entry.version) == before && entry.aliases == aliases)
    });
    let mut rows = if let Some(cached) = cached {
        cached.rows
    } else {
        RowIndex::read(&file, session_id, &aliases)
            .map_err(|error| EverettError::new(error.code, format!("{}: {error}", target.display())))?
    };
    if before.is_some() && FileVersion::from_file(&file).ok() != before {
        return Err(inbox_write_error(
            target,
            io::Error::other("inbox changed during validation"),
        ));
    }
    let scoped_ids = std::iter::once(id).chain(alternate_ids.iter().map(String::as_str));
    if let Some(matched) = rows.matched(scoped_ids, legacy_id, &row)? {
        repair_inbox_tail(&mut file).map_err(|error| inbox_write_error(target, error))?;
        message.insert("id".into(), json!(matched));
    } else {
        if require_existing {
            return Err(EverettError::new(2, "retained relay row changed before confirmation"));
        }
        let line = serde_json::to_string(&message).unwrap() + "\n";
        append_inbox_line(&mut file, target, &line, None)?;
        rows.insert(id, row);
    }
    file.sync_all()
        .map_err(|error| inbox_write_error(target, error))?;
    #[cfg(unix)]
    crate::storage::parent_directory(target)?
        .sync_all()
        .map_err(|error| inbox_write_error(target, error))?;
    let written = FileVersion::from_file(&file).ok();
    // Windows may finalize write timestamps when the append handle closes.
    drop(file);
    if let Some(written) = written {
        let published =
            FileVersion::read(target).map_err(|error| inbox_write_error(target, error))?;
        #[cfg(unix)]
        let same = written == published;
        #[cfg(windows)]
        let same = written.same_file_and_len(&published);
        if !same {
            return Err(inbox_write_error(
                target,
                io::Error::other("inbox changed during publication"),
            ));
        }
        remember(target, Some(published), rows, aliases);
    }
    Ok(message)
}

fn remember(target: &Path, version: Option<FileVersion>, rows: RowIndex, aliases: Vec<String>) {
    if let Some(version) = version {
        VALIDATED_INBOXES.with_borrow_mut(|inboxes| {
            inboxes.retain(|entry| entry.path != target);
            inboxes.push_front(ValidatedInbox {
                path: target.to_owned(),
                version,
                rows,
                aliases,
            });
            inboxes.truncate(CACHED_INBOXES);
        });
    }
}
