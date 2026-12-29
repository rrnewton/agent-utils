//! One bridge's short references, received over HTTP (`#3196`).
//!
//! A bridge on another host can't share its state directory, so it pushes the
//! whole v1 document of one channel under the ingest credential. Whole is
//! what makes a droppable queue safe: a lost snapshot heals at the next
//! change or heartbeat, and retirements come along for free.
//!
//! Validation is strict and a refusal names the field and the rule, never a
//! value. The document lands atomically beside its destination and is renamed
//! over it, so the existing reader only ever sees a whole file, and an
//! unchanged document isn't rewritten at all: a five-minute heartbeat mustn't
//! invalidate renders every few minutes.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// The most bytes one snapshot record may hold, as the producer bounds it.
pub const MAX_SNAPSHOT_BYTES: usize = 1024 * 1024;
/// The most entries one list may hold, as the producer bounds it.
const MAX_ENTRIES: usize = 8192;
const SCHEMA: &str = "agentctl.chat-event.v1";
const KIND: &str = "short_refs.snapshot";

fn bounded(value: &str, max: usize) -> bool {
    (1..=max).contains(&value.len()) && !value.chars().any(char::is_control)
}

fn canonical_ts(value: &str) -> bool {
    let Some((secs, frac)) = value.split_once('.') else {
        return false;
    };
    !secs.is_empty()
        && secs.len() <= 12
        && frac.len() == 6
        && secs.bytes().all(|b| b.is_ascii_digit())
        && frac.bytes().all(|b| b.is_ascii_digit())
}

fn entries(
    document: &Map<String, Value>,
    list: &str,
    channel: &str,
    stamps: [&str; 2],
) -> Result<Vec<Value>, String> {
    let held = document
        .get(list)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("its document {list} is not one list"))?;
    if held.len() > MAX_ENTRIES {
        return Err(format!("its document {list} is outside its bound"));
    }
    let mut numbers = BTreeSet::new();
    let mut rebuilt = Vec::with_capacity(held.len());
    for entry in held {
        let entry = entry
            .as_object()
            .ok_or_else(|| format!("its document {list} holds an entry that is not one object"))?;
        let number = entry
            .get("n")
            .and_then(Value::as_u64)
            .filter(|n| *n >= 1)
            .ok_or_else(|| format!("its document {list} holds a number outside its bound"))?;
        if !numbers.insert(number) {
            return Err(format!("its document {list} holds one number twice"));
        }
        if entry.get("channel").and_then(Value::as_str) != Some(channel) {
            return Err(format!(
                "its document {list} holds an entry of another channel"
            ));
        }
        // Rebuilt field by field, as the producer builds it, so nothing
        // unknown can reach the reader's file however a body was edited.
        let mut value = Map::new();
        value.insert("n".into(), serde_json::json!(number));
        value.insert("channel".into(), serde_json::json!(channel));
        for field in stamps {
            let stamp = entry
                .get(field)
                .and_then(Value::as_str)
                .filter(|v| canonical_ts(v) || crate::upstream_url::is_snowflake(v))
                .ok_or_else(|| {
                    format!("its document {list} holds a {field} that is neither a canonical timestamp nor a snowflake")
                })?;
            value.insert(field.into(), serde_json::json!(stamp));
        }
        rebuilt.push(Value::Object(value));
    }
    Ok(rebuilt)
}

/// One proved snapshot: its channel and the document to write.
pub struct Snapshot {
    /// The one channel it covers.
    pub channel: String,
    /// The rebuilt v1 document, ready to write.
    pub document: Vec<u8>,
}

/// Prove one snapshot record whole. The channel allowlist is the caller's,
/// because only it knows what this server reads.
pub fn prove(body: &[u8]) -> Result<Snapshot, String> {
    if body.len() > MAX_SNAPSHOT_BYTES {
        return Err("the record is past its byte bound".into());
    }
    let value: Value =
        serde_json::from_slice(body).map_err(|_| "the record is not valid JSON".to_owned())?;
    let object = value.as_object().ok_or("it is not one JSON object")?;
    let text = |key: &str| object.get(key).and_then(Value::as_str);
    if text("schema") != Some(SCHEMA) || text("kind") != Some(KIND) {
        return Err("its schema or kind is not a short-reference snapshot".into());
    }
    let uuid = text("event_id")
        .and_then(|e| e.strip_prefix("short_refs.snapshot:"))
        .unwrap_or("");
    let uuid_ok = uuid.len() == 36
        && uuid.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
            }
        });
    if !uuid_ok {
        return Err("its event_id does not name one short_refs.snapshot operation".into());
    }
    if !text("at").is_some_and(|v| bounded(v, 64))
        || !text("bridge").is_some_and(|v| bounded(v, 128))
    {
        return Err("its at or bridge is outside its bound".into());
    }
    let channel = text("channel_id")
        .filter(|v| bounded(v, 2048))
        .ok_or("its channel_id is outside its bound")?
        .to_owned();
    let revision = text("revision")
        .and_then(|v| v.strip_prefix("sha256:"))
        .unwrap_or("");
    if revision.len() != 64
        || !revision
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("its revision is not a short-reference revision".into());
    }
    let document = object
        .get("document")
        .and_then(Value::as_object)
        .ok_or("its document is not one object")?;
    if document.get("schema").and_then(Value::as_str) != Some(crate::short_refs::SCHEMA) {
        return Err(format!(
            "its document schema is not {}",
            crate::short_refs::SCHEMA
        ));
    }
    let clean = serde_json::json!({
        "schema": crate::short_refs::SCHEMA,
        "threads": entries(document, "threads", &channel, ["root_ts", "root_message"])?,
        "messages": entries(document, "messages", &channel, ["message", "thread_root_ts"])?,
    });
    let mut bytes =
        serde_json::to_vec(&clean).map_err(|_| "its document could not be written".to_owned())?;
    bytes.push(b'\n');
    Ok(Snapshot {
        channel,
        document: bytes,
    })
}

/// Where one channel's received document lives. A channel id isn't a file
/// name, so anything a file name can't carry plainly is percent-encoded.
#[must_use]
pub fn path_for(dir: &Path, channel: &str) -> PathBuf {
    let mut name = String::new();
    for byte in channel.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            name.push(char::from(byte));
        } else {
            name.push_str(&format!("%{byte:02X}"));
        }
    }
    dir.join(format!("{name}.json"))
}

/// Write `snapshot` atomically, unless the file already holds it whole.
/// Answers whether anything changed.
pub fn write(dir: &Path, snapshot: &Snapshot) -> std::io::Result<bool> {
    std::fs::create_dir_all(dir)?;
    let path = path_for(dir, &snapshot.channel);
    if std::fs::read(&path).is_ok_and(|held| held == snapshot.document) {
        return Ok(false);
    }
    let beside = path.with_extension(format!("json.{}", std::process::id()));
    {
        let mut file = std::fs::File::create(&beside)?;
        file.write_all(&snapshot.document)?;
        file.sync_all()?;
    }
    std::fs::rename(&beside, &path)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(channel: &str, document: &str) -> Vec<u8> {
        format!(r#"{{"schema":"agentctl.chat-event.v1","event_id":"short_refs.snapshot:123e4567-e89b-42d3-a456-426614174000","kind":"short_refs.snapshot","at":"2026-12-16T10:00:00.000Z","bridge":"lane-a","channel_id":"{channel}","revision":"sha256:{}","document":{document}}}"#, "a".repeat(64)).into_bytes()
    }
    const DOC: &str = r#"{"schema":"agentctl-short-refs/v1","threads":[{"n":60,"channel":"C1","root_ts":"1793377304.077519","root_message":"1793377304.077519","text":"secret"}],"messages":[{"n":120,"channel":"C1","message":"1793377517.953000","thread_root_ts":"1793377304.077519"}]}"#;

    #[test]
    fn a_whole_snapshot_proves_and_an_unchanged_one_is_not_rewritten() {
        let dir = std::env::temp_dir().join(format!("vt-short-refs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let snapshot = prove(&body("C1", DOC)).expect("the contract example proves");
        assert!(
            !String::from_utf8_lossy(&snapshot.document).contains("secret"),
            "an unknown key reached the file"
        );
        assert!(write(&dir, &snapshot).expect("write"));
        let stamp = std::fs::metadata(path_for(&dir, "C1"))
            .expect("file")
            .modified()
            .expect("mtime");
        assert!(!write(&dir, &prove(&body("C1", DOC)).expect("again")).expect("rewrite"));
        assert_eq!(
            stamp,
            std::fs::metadata(path_for(&dir, "C1"))
                .expect("file")
                .modified()
                .expect("mtime")
        );
        let refs = crate::short_refs::ShortRefs::parse(
            &std::fs::read_to_string(path_for(&dir, "C1")).expect("read"),
        )
        .expect("reader");
        assert!(refs.thread_in("C1", 60).is_some() && refs.message_in("C1", 120).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `#694`: a Discord bridge's snapshot holds snowflakes where Slack's holds timestamps.
    #[test]
    fn a_discord_snapshot_proves_by_its_snowflakes() {
        let document = DOC
            .replace("1793377304.077519", "1581805555037638708")
            .replace("1793377517.953000", "1581807588520099933");
        let snapshot = prove(&body("C1", &document)).expect("proves");
        assert!(String::from_utf8_lossy(&snapshot.document).contains("1581807588520099933"));
        let short = document.replace("1581807588520099933", "15818075");
        assert!(prove(&body("C1", &short)).is_err());
    }

    #[test]
    fn a_damaged_snapshot_names_the_field_never_a_value() {
        for (document, why) in [
            (DOC.replace("1793377304.077519", "yesterday"), "root_ts"),
            (
                DOC.replace(r#""n":120"#, r#""n":60"#)
                    .replace("messages", "threads2"),
                "messages",
            ),
            (
                DOC.replace(r#""channel":"C1","message""#, r#""channel":"C2","message""#),
                "another channel",
            ),
            (DOC.replace("agentctl-short-refs/v1", "v2"), "schema"),
        ] {
            let error = prove(&body("C1", &document)).err().expect("refused");
            assert!(error.contains(why), "{error} lacks {why}");
            assert!(!error.contains("yesterday"), "{error} carries a value");
        }
        let dup = r#"{"schema":"agentctl-short-refs/v1","threads":[{"n":60,"channel":"C1","root_ts":"1793377304.077519","root_message":"1793377304.077519"},{"n":60,"channel":"C1","root_ts":"1793377304.077519","root_message":"1793377304.077519"}],"messages":[]}"#;
        assert!(prove(&body("C1", dup))
            .err()
            .expect("dup")
            .contains("twice"));
        assert!(prove(&vec![b'x'; MAX_SNAPSHOT_BYTES + 1]).is_err());
        assert!(
            prove(&body(
                "C1",
                r#"{"schema":"agentctl-short-refs/v1","threads":[],"messages":[]}"#
            ))
            .is_ok(),
            "an empty channel names what it clears"
        );
    }
}
