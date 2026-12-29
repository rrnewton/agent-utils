//! One bridge's short references, pushed to a reader it doesn't
//! share a disk with (#3196 chat-short-refs-push).
//!
//! `short-refs.json` stays the truth, exactly as a local reader
//! reads it. The running bridge's publisher offers that published
//! document to each sink that asked for `short_refs.snapshot`, one
//! record per channel, on its first check, whenever the file
//! changes, and again on a slow heartbeat. Whole is the point: the
//! sink queue drops records past its age and count bounds, and a
//! dropped snapshot is healed by the next change or heartbeat,
//! where an incremental record would leave a hole nothing fills.
//! The heartbeat earns its place the same way, since without it a
//! snapshot that aged out during an outage would stay stale until
//! the next admission.
//!
//! Privacy is by construction, not redaction. Each record is built
//! field by field from the known v1 fields, so no text, sender,
//! request key, token, path or unknown key can enter it however
//! the published file was edited. An id stands in the shape its
//! service mints — a canonical Slack `ts` or a Discord snowflake, by
//! the sink proof's own rule — because this publisher once demanded
//! Slack's shape of both and one Discord entry refused the whole
//! document (#3510 discord-short-links). A missing or damaged file offers
//! nothing and advances nothing: a consumer keeps the last whole
//! document it was given, never a guess at an empty one.

use super::*;

/// How often a turning owner loop looks at the published file. The
/// look is a dirty flush and one metadata read, and the file itself
/// is read only when its stamp moved or the heartbeat is due, so a
/// quiet bridge pays almost nothing for a two-second bound.
pub(crate) const SHORT_REFS_CHECK_INTERVAL: Duration = Duration::from_secs(2);
/// How long a turning owner loop may leave an unchanged document
/// unoffered. A round can block in delivery, so this bounds loop
/// progress, not wall time: a stalled loop offers nothing, which is
/// the stall signal standing. It's well inside the queue's default
/// age bound, so an outage that drops a snapshot is healed within
/// one heartbeat of the consumer returning.
pub(crate) const SHORT_REFS_HEARTBEAT: Duration = Duration::from_secs(300);
/// The most bytes the published file may hold and still be read
/// here. A bridge retaining its whole request bound publishes well
/// under this across every channel it serves.
const MAX_PUBLISHED_SHORT_REFS_BYTES: usize = 16 * 1024 * 1024;

/// One channel's snapshot, ready to queue.
struct Snapshot {
    channel: String,
    revision: String,
    document: Value,
}

/// The entries of one list, rebuilt from their known fields and
/// checked as they are. A refusal names the field and the rule,
/// never a value, so nothing the file held reaches a log.
fn entries(document: &Map<String, Value>, list: &str, timestamps: [&str; 2]) -> Result<Vec<Value>> {
    let held = document
        .get(list)
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ChatRuntimeError::invalid(format!("short references {list} is not one list"))
        })?;
    let mut seen = BTreeSet::new();
    let mut rebuilt = Vec::with_capacity(held.len());
    for entry in held {
        let entry = entry.as_object().ok_or_else(|| {
            ChatRuntimeError::invalid(format!(
                "short references {list} holds an entry that is not one object"
            ))
        })?;
        let number = entry
            .get("n")
            .and_then(Value::as_u64)
            .filter(|number| *number >= 1)
            .ok_or_else(|| {
                ChatRuntimeError::invalid(format!(
                    "short references {list} holds a number outside its bound"
                ))
            })?;
        let channel = entry
            .get("channel")
            .and_then(Value::as_str)
            .filter(|channel| {
                (1..=2048).contains(&channel.len()) && !channel.chars().any(char::is_control)
            })
            .ok_or_else(|| {
                ChatRuntimeError::invalid(format!(
                    "short references {list} holds a channel outside its bound"
                ))
            })?;
        if !seen.insert((channel.to_owned(), number)) {
            return Err(ChatRuntimeError::invalid(format!(
                "short references {list} holds one channel's number twice"
            )));
        }
        let mut value = Map::new();
        value.insert("n".to_owned(), json!(number));
        value.insert("channel".to_owned(), json!(channel));
        for field in timestamps {
            let timestamp = entry
                .get(field)
                .and_then(Value::as_str)
                .filter(|held| crate::chat_event_sink::short_ref_id_in_form(held));
            let Some(timestamp) = timestamp else {
                return Err(ChatRuntimeError::invalid(format!(
                    "short references {list} holds a {field} that is neither a canonical timestamp nor a snowflake"
                )));
            };
            value.insert(field.to_owned(), json!(timestamp));
        }
        rebuilt.push(Value::Object(value));
    }
    Ok(rebuilt)
}

/// The revision of one channel's document: a hash of the channel
/// and the document whole, each length-prefixed so no separator
/// inside an id can forge another pair. A consumer only ever
/// compares it, to skip rewriting what it already holds.
fn revision(channel: &str, document: &Value) -> String {
    let mut hashed = b"agentctl-short-refs/revision/v1\0".to_vec();
    for field in [channel, &document.to_string()] {
        hashed.extend_from_slice(&u64::try_from(field.len()).unwrap_or(u64::MAX).to_le_bytes());
        hashed.extend_from_slice(field.as_bytes());
    }
    format!("sha256:{}", bytes_sha256(&hashed))
}

/// The snapshots one published document offers: the configured
/// channels in their configured order, duplicates standing once,
/// then any channel the document still holds entries for. A channel
/// with no entries offers an empty document, because that's how a
/// consumer learns what to clear, and a channel the bridge no
/// longer serves still offers what it retained.
fn snapshots(configured: &[String], published: &Value) -> Result<Vec<Snapshot>> {
    let document = published
        .as_object()
        .ok_or_else(|| ChatRuntimeError::invalid("short references is not one object"))?;
    if document.get("schema").and_then(Value::as_str) != Some(SHORT_REFS_SCHEMA) {
        return Err(ChatRuntimeError::invalid(format!(
            "short references schema is not {SHORT_REFS_SCHEMA}"
        )));
    }
    let threads = entries(document, "threads", ["root_ts", "root_message"])?;
    let messages = entries(document, "messages", ["message", "thread_root_ts"])?;
    let mut channels: Vec<String> = Vec::new();
    for channel in configured {
        if !channels.contains(channel) {
            channels.push(channel.clone());
        }
    }
    let held: BTreeSet<&str> = threads
        .iter()
        .chain(&messages)
        .filter_map(|entry| entry["channel"].as_str())
        .collect();
    for channel in held {
        if !channels.iter().any(|known| known == channel) {
            channels.push(channel.to_owned());
        }
    }
    Ok(channels
        .into_iter()
        .map(|channel| {
            let of = |list: &[Value]| {
                list.iter()
                    .filter(|entry| entry["channel"] == channel)
                    .cloned()
                    .collect::<Vec<_>>()
            };
            let document = json!({
                "schema": SHORT_REFS_SCHEMA,
                "threads": of(&threads),
                "messages": of(&messages),
            });
            Snapshot {
                revision: revision(&channel, &document),
                channel,
                document,
            }
        })
        .collect())
}

/// The running bridge's short-reference publisher (#3196). Only it
/// queues a snapshot: no command, admission or CLI write does, and
/// a running bridge notices each within its check interval.
pub(crate) struct ShortRefsPublisher {
    checked: Option<Instant>,
    offered: Option<Instant>,
    stamp: Option<(SystemTime, u64)>,
    sink: Option<Arc<crate::chat_event_sink::EventSink>>,
}

impl ShortRefsPublisher {
    /// The publisher on the startup sink the worker serves, so a
    /// config edit alone offers nothing: kinds, names, URL, token
    /// path and caps change only at restart.
    pub(crate) fn new(sink: Option<Arc<crate::chat_event_sink::EventSink>>) -> Self {
        Self {
            checked: None,
            offered: None,
            stamp: None,
            sink,
        }
    }

    /// Offer when due; whether a check ran and succeeded, so a
    /// skipped check never clears a logged failure. With
    /// `final_check` the interval is waived, as at loop end, but
    /// only a changed or never-offered document goes, so stopping
    /// never queues a heartbeat.
    ///
    /// No sink asking for snapshots does no work at all. A missing
    /// published file is rebuilt once from retained state, as a
    /// stop between an admission and its rewrite would leave it;
    /// one still missing, damaged, or outside its bound is an
    /// error that advances no stamp, so the next check tries the
    /// same document again. An offer advances the stamp even where
    /// a sink refused a record for its size or an enqueue failed,
    /// because the heartbeat offers the whole document again and a
    /// broken sink shouldn't be retried on every beat.
    pub(crate) fn tick(
        &mut self,
        state: &BridgeState,
        now: Instant,
        final_check: bool,
    ) -> Result<bool> {
        let Some(sink) = self.sink.clone() else {
            return Ok(false);
        };
        if !sink.takes_short_refs() {
            return Ok(false);
        }
        if !final_check
            && self.checked.is_some_and(|checked| {
                now.saturating_duration_since(checked) < SHORT_REFS_CHECK_INTERVAL
            })
        {
            return Ok(false);
        }
        self.checked = Some(now);
        state.flush_short_refs();
        let path = state.root.join(SHORT_REFS_FILE);
        let stamp = |path: &Path| {
            fs::metadata(path)
                .ok()
                .and_then(|meta| meta.modified().ok().map(|mtime| (mtime, meta.len())))
        };
        if stamp(&path).is_none() {
            state.note_short_refs_changed();
            state.flush_short_refs();
        }
        let Some(current) = stamp(&path) else {
            return Err(ChatRuntimeError::invalid(
                "the published short references are missing and couldn't be rebuilt",
            ));
        };
        let heartbeat = !final_check
            && self.offered.is_some_and(|offered| {
                now.saturating_duration_since(offered) >= SHORT_REFS_HEARTBEAT
            });
        if self.stamp == Some(current) && !heartbeat {
            return Ok(true);
        }
        let bytes = read_artifact_bytes(&path, MAX_PUBLISHED_SHORT_REFS_BYTES)?;
        // The stamp belongs to the bytes below only where it still
        // stands: a writer's rename in between leaves the stamp
        // unadvanced, so the next check reads the newer file rather
        // than calling this copy current.
        let settled = stamp(&path) == Some(current);
        let published: Value = chat_subscription_plugin::decode_strict_json(&bytes)
            .map_err(|error| ChatRuntimeError::invalid(error.to_string()))?;
        let offered = snapshots(&state.config.channel_ids, &published)?;
        for snapshot in &offered {
            sink.record_short_refs_snapshot(
                &state.config.agent_name,
                &snapshot.channel,
                &snapshot.revision,
                &snapshot.document,
            );
        }
        if settled {
            self.stamp = Some(current);
        }
        self.offered = Some(now);
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
