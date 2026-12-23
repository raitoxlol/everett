//! A question lives in its original requests. There is no separate copy of
//! the text, list of participants, or reply cache to expire or reconcile.
use super::*;
use serde::{Deserialize, Serialize};

pub(crate) const LIMIT: usize = 16;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Stamp<'a> {
    pub id: &'a str,
    pub created_at: f64,
    pub index: usize,
    pub total: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Preview,
    Queued,
    PickedUp,
    Replied,
    Unknown,
    Failed,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Entry {
    pub to: String,
    pub harness: String,
    #[serde(skip)]
    pub installation: Option<Installation>,
    pub message_id: Option<String>,
    pub state: State,
    pub reply: Option<Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Board {
    pub question_id: Option<String>,
    pub text: String,
    pub total: usize,
    pub results: Vec<Entry>,
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub demo: bool,
}

impl Board {
    pub fn sent(&self) -> usize {
        self.results.iter().filter(|r| r.message_id.is_some()).count()
    }

    pub fn replied(&self) -> usize {
        self.results.iter().filter(|r| r.state == State::Replied).count()
    }

    pub fn pending(&self) -> bool {
        self.results.iter().any(|r| matches!(r.state, State::Queued | State::PickedUp))
    }

    pub fn incomplete_delivery(&self) -> bool {
        self.question_id.is_some()
            && (self.sent() != self.total || self.results.iter().any(|r| r.state == State::Unknown))
    }

    pub fn report(&self) -> Map<String, Value> {
        let mut out = serde_json::to_value(self).unwrap();
        out["dry_run"] = json!(self.question_id.is_none());
        out["sent"] = json!(self.sent());
        out["replied"] = json!(self.replied());
        out["complete"] = json!(self.replied() == self.total);
        out["missing"] = json!(self.total - self.results.len());
        match out {
            Value::Object(map) => map,
            _ => unreachable!(),
        }
    }

    /// Read the sender's inbox once per refresh. A reply can precede an
    /// acknowledgement. As with status, displaying a reply never consumes it.
    pub fn refresh(&mut self, sender: Recipient<'_>) -> Result<()> {
        sender.verify_current(true)?;
        let messages = reply_inbox(sender.id);
        let addressed = sender.matching();
        for entry in &mut self.results {
            let Some(id) = entry.message_id.as_deref() else { continue };
            if entry.state == State::Replied {
                continue;
            }
            let Ok(messages) = &messages else {
                entry.unavailable("Cannot read the reply inbox.");
                continue;
            };
            if let Some(reply) = sent_reply(messages, &addressed, entry.recipient(), id) {
                entry.reply = Some(consumption_message(reply.clone()));
                entry.state = State::Replied;
            } else {
                entry.state = match read_done_ids(&entry.to) {
                    Ok(done) if done.contains(id) => State::PickedUp,
                    Ok(_) => State::Queued,
                    Err(_) => {
                        entry.unavailable("Cannot read pickup acknowledgements.");
                        continue;
                    }
                };
            }
        }
        sender.verify_current(true)
    }

    /// Apply provenance to the already verified sender before returning text.
    /// A reply withheld for the MCP size limit has not been shown yet.
    pub fn reveal(&self, sender: Recipient<'_>, output: Option<&Map<String, Value>>) -> Result<()> {
        let replies = self
            .results
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                if output.is_some_and(|out| out["results"][index]["reply"].is_null()) {
                    return None;
                }
                row.reply.as_ref()
            })
            .collect::<Vec<_>>();
        sender.verify_current(true)?;
        persist_selected_context(sender, &replies)
    }
}

impl Entry {
    fn recipient(&self) -> Recipient<'_> {
        Recipient::new(&self.to, &self.harness).pinned(self.installation.as_ref())
    }

    fn unavailable(&mut self, reason: &str) {
        self.state = State::Unknown;
        self.warning = Some(reason.into());
    }
}

/// A writer may be halfway through appending the final line when we poll.
/// Only tolerate that incomplete suffix. A malformed complete row is an error.
fn reply_inbox(id: &str) -> Result<Vec<Map<String, Value>>> {
    match read_inbox_if_present(id, false)? {
        Some(InboxRead { corrupt_row: Some(error), .. }) => Err(error),
        Some(inbox) => Ok(inbox.rows),
        None => Ok(Vec::new()),
    }
}

fn valid_question_id(id: &str) -> bool {
    id.len() == 13 && id.starts_with('q') && id[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

struct Retained {
    text: String,
    total: usize,
    rows: BTreeMap<usize, Entry>,
    conflict: bool,
}

type Questions = BTreeMap<(std::time::Duration, String), Retained>;

/// Scan only retained copies owned by this sender. Limit by questions, not
/// messages: even the oldest copy of each selected question must be included.
fn retained(sender: Recipient<'_>, requested: Option<&str>, limit: usize) -> Result<Questions> {
    let mut groups = Questions::new();
    let at = now();
    for file in paths::glob(&inbox_dir(), "*.jsonl") {
        let Some(target) = file.file_stem().and_then(|s| s.to_str()).filter(|id| valid_id(id)) else { continue };
        let Ok(raw) = read_queue_bytes(&file) else { continue };
        for line in raw.split(|b| *b == b'\n') {
            let Ok(line) = std::str::from_utf8(line) else { continue };
            if !line.contains("\"ask\"") || requested.is_some_and(|id| !line.contains(id)) {
                continue;
            }
            let Ok(row) = serde_json::from_str::<Map<String, Value>>(line) else { continue };
            let Some(stamp) = row.get("ask").and_then(|v| Stamp::deserialize(v).ok()) else { continue };
            if !valid_question_id(stamp.id)
                || requested.is_some_and(|id| id != stamp.id)
                || stamp.index >= stamp.total
                || stamp.total > LIMIT
                || request_expired(&row)
                || at - stamp.created_at >= TTL
                || sent_target(&row, sender) != Some(target)
            {
                continue;
            }
            let Some(id) = row.get("id").and_then(Value::as_str).filter(|id| valid_id(id)) else { continue };
            let Some(harness) =
                row.get("to_harness").and_then(Value::as_str).filter(|h| crate::harness::NATIVE.contains(h))
            else {
                continue;
            };
            let Some(text) = row
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.len() <= crate::peer::BODY_CAP)
            else {
                continue;
            };
            let Ok(time) = std::time::Duration::try_from_secs_f64(stamp.created_at) else { continue };
            let key = (time, stamp.id.to_owned());
            if groups.len() == limit && groups.first_key_value().is_some_and(|(oldest, _)| key < *oldest) {
                continue;
            }
            let displayed;
            let text = if external(&row) {
                displayed = consumption_text(&row);
                &displayed
            } else {
                text
            };
            let group = groups.entry(key).or_insert_with(|| Retained {
                text: text.into(),
                total: stamp.total,
                rows: BTreeMap::new(),
                conflict: false,
            });
            if group.total != stamp.total
                || group.text != text
                || group.rows.contains_key(&stamp.index)
                || group.rows.values().any(|r| same_name(target, &r.to) || r.message_id.as_deref() == Some(id))
            {
                group.conflict = true;
            } else {
                group.rows.insert(
                    stamp.index,
                    Entry {
                        to: target.into(),
                        harness: harness.into(),
                        message_id: Some(id.into()),
                        state: State::Queued,
                        installation: row
                            .get("to_hermes_profile")
                            .and_then(Value::as_str)
                            .and_then(Installation::parse),
                        transport: None,
                        reply: None,
                        warning: None,
                    },
                );
            }
            if groups.len() > limit {
                groups.pop_first();
            }
        }
    }
    sender.verify_current(true)?;
    Ok(groups)
}

pub(crate) fn recover(sender: Recipient<'_>, requested: Option<&str>) -> Result<Board> {
    let missing = || {
        EverettError::new(
            2,
            "No retained question from this sender. Check the question ID or run everett answers --list.",
        )
    };
    if requested.is_some_and(|id| !valid_question_id(id)) {
        return Err(missing());
    }
    let mut groups = retained(sender, requested, 1)?;
    let ((_, id), group) = groups.pop_last().ok_or_else(missing)?;
    if group.conflict {
        return Err(EverettError::new(
            4,
            "Inconsistent question receipts. Check individual message IDs with everett sent.",
        ));
    }
    Ok(Board {
        question_id: Some(id),
        text: group.text,
        total: group.total,
        results: group.rows.into_values().collect(),
        timed_out: false,
        demo: false,
    })
}

#[derive(Serialize)]
pub(crate) struct Summary {
    pub question_id: String,
    pub preview: String,
    pub created_at: f64,
    pub sent: usize,
    pub replied: usize,
    pub total: usize,
}

/// Count replies without revealing their contents or altering unread state.
pub(crate) fn recent(sender: Recipient<'_>) -> Result<Vec<Summary>> {
    let groups = retained(sender, None, 20)?;
    if groups.is_empty() {
        return Ok(Vec::new());
    }
    let messages = reply_inbox(sender.id)?;
    let addressed = sender.matching();
    let mut summaries = Vec::new();
    for ((time, id), group) in groups.into_iter().rev() {
        if group.conflict {
            return Err(EverettError::new(
                4,
                format!("Inconsistent receipts for {id}. Check individual message IDs with everett sent."),
            ));
        }
        let replied = group
            .rows
            .values()
            .filter(|row| {
                row.message_id
                    .as_deref()
                    .is_some_and(|mid| sent_reply(&messages, &addressed, row.recipient(), mid).is_some())
            })
            .count();
        let mut chars = group.text.chars();
        let mut preview: String = chars.by_ref().take(120).collect();
        if chars.next().is_some() {
            preview.push('…');
        }
        summaries.push(Summary {
            question_id: id,
            preview,
            created_at: time.as_secs_f64(),
            sent: group.rows.len(),
            replied,
            total: group.total,
        });
    }
    sender.verify_current(true)?;
    Ok(summaries)
}
