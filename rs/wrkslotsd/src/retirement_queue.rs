//! Read-only `retirement-queue`: the generation-bound queue derived
//! from append-only handoff-read events (the Python
//! `_current_retirement_candidates` plus `_emit_retirement_queue`).
//! This command never changes a slot or sidecar.

use std::path::Path;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::active_state::{load_cfg, Cfg};
use crate::config_validate::load_config;
use crate::ensure_states::refuse_partial_state_allow_seals;
use crate::global_state::load_event_chain;
use crate::handoff_state::{load_sidecar_artifact, sidecar_path};
use crate::heartbeat_write::release_in_effect;
use crate::hold_state::parse_hold;
use crate::hold_write::{active_document, hold_from_events};
use crate::remove_write::liveness_answer;

type Result<T> = std::result::Result<T, String>;

pub(crate) struct HandoffRead {
    pub(crate) sha256: String,
    pub(crate) enqueued: bool,
    pub(crate) sequence: i64,
    recorded_at: String,
    source: Option<String>,
    source_path: Option<String>,
    source_identity: Option<Value>,
}

impl HandoffRead {
    pub(crate) fn provenance_complete(&self) -> bool {
        self.source.is_some()
    }
}

pub(crate) fn latest_handoff_read(
    events: &[Value],
    slot: &str,
    generation: i64,
) -> Result<Option<HandoffRead>> {
    let mut latest: Option<HandoffRead> = None;
    for event in events {
        if event.get("kind").and_then(Value::as_str) != Some("handoff-read") {
            continue;
        }
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        if payload.get("slot").and_then(Value::as_str) != Some(slot)
            || payload.get("generation").and_then(Value::as_i64) != Some(generation)
        {
            continue;
        }
        let digest = payload
            .get("sha256")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if digest.len() != 64 || !digest.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return Err("handoff-read event sha256 is not a SHA-256 digest".to_string());
        }
        let enqueued = match payload.get("retirement_enqueued") {
            None => false,
            Some(Value::Bool(flag)) => *flag,
            _ => return Err("handoff-read event retirement_enqueued must be boolean".to_string()),
        };
        let values = [
            payload.get("source"),
            payload.get("source_path"),
            payload.get("source_identity"),
        ];
        let (source, source_path, source_identity) = if values.iter().all(|v| v.is_none()) {
            (None, None, None)
        } else if values.iter().any(|v| v.is_none()) {
            return Err("handoff-read event has incomplete source provenance".to_string());
        } else {
            let source = values[0]
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !matches!(source.as_str(), "write-handoff" | "legacy-slot-file") {
                return Err("handoff-read event source is invalid".to_string());
            }
            (
                Some(source),
                Some(
                    values[1]
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                ),
                Some(values[2].cloned().unwrap_or(Value::Null)),
            )
        };
        latest = Some(HandoffRead {
            sha256: digest,
            enqueued,
            sequence: event.get("sequence").and_then(Value::as_i64).unwrap_or(0),
            recorded_at: event
                .get("recorded_at")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            source,
            source_path,
            source_identity,
        });
    }
    Ok(latest)
}

#[derive(Clone)]
struct Artifact {
    path: String,
    source: String,
    sha256: String,
    source_path: Option<String>,
    source_identity: Option<Value>,
    provenance_complete: bool,
    contents: String,
}

fn publication(events: &[Value], slot: &str, generation: i64) -> Option<(i64, bool)> {
    let mut intents: Vec<i64> = Vec::new();
    let mut completed: Vec<i64> = Vec::new();
    for event in events {
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        if payload.get("slot").and_then(Value::as_str) != Some(slot)
            || payload.get("generation").and_then(Value::as_i64) != Some(generation)
        {
            continue;
        }
        match event.get("kind").and_then(Value::as_str) {
            Some("handoff-write-intended") => {
                if let Some(sequence) = event.get("sequence").and_then(Value::as_i64) {
                    intents.push(sequence);
                }
            }
            Some("handoff-write-completed") => {
                if let Some(sequence) = payload.get("intent_sequence").and_then(Value::as_i64) {
                    completed.push(sequence);
                }
            }
            _ => {}
        }
    }
    let latest = intents.into_iter().max()?;
    Some((latest, completed.contains(&latest)))
}

fn resolve_artifact(
    cfg: &Cfg,
    selected: &str,
    record: &Value,
    events: &[Value],
) -> std::result::Result<Option<Artifact>, String> {
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent");
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let slot_path = crate::active_state::record_value_slot_directory(cfg, slot, slot_type, record)?;
    let sidecar =
        load_sidecar_artifact(cfg, selected, slot, &slot_path, generation)?.map(|artifact| {
            let value = artifact.value;
            Artifact {
                path: sidecar_path(&cfg.control, selected, slot, generation)
                    .to_string_lossy()
                    .into_owned(),
                source: value
                    .get("source")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                sha256: value
                    .get("sha256")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                source_path: value
                    .get("source_path")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                source_identity: value.get("source_identity").cloned(),
                provenance_complete: true,
                contents: value
                    .get("contents_utf8")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            }
        });
    let published = publication(events, slot, generation);
    if sidecar.is_none() {
        if let Some((_sequence, done)) = published {
            let (state, remedy) = if done {
                ("completed", "restore the exact completed sidecar")
            } else {
                (
                    "outstanding",
                    "have the exact owner retry write-handoff or recover its authenticated temp",
                )
            };
            return Err(format!(
                "slot {slot} has a {state} owner-authenticated handoff write intent but no canonical sidecar; preserve the slot and {remedy}"
            ));
        }
    }
    let legacy_path = slot_path.join("HANDOFF.md");
    let legacy = if legacy_path.exists() || legacy_path.is_symlink() {
        let contents = std::fs::read(&legacy_path).unwrap_or_default();
        let text = String::from_utf8_lossy(&contents).into_owned();
        let digest = format!("{:x}", Sha256::digest(&contents));
        let metadata = std::fs::metadata(&legacy_path).ok();
        #[cfg(unix)]
        let (device, inode, size) = {
            use std::os::unix::fs::MetadataExt;
            metadata
                .as_ref()
                .map(|meta| (meta.dev(), meta.ino(), meta.size()))
                .unwrap_or((0, 0, contents.len() as u64))
        };
        #[cfg(not(unix))]
        let (device, inode, size) = (0u64, 0u64, contents.len() as u64);
        let _ = (device, inode);
        Some(Artifact {
            path: legacy_path.to_string_lossy().into_owned(),
            source: "legacy-slot-file".to_string(),
            sha256: digest.clone(),
            source_path: Some(legacy_path.to_string_lossy().into_owned()),
            source_identity: Some(json!({
                "identity": [device, inode],
                "size": size,
                "sha256": digest,
            })),
            provenance_complete: true,
            contents: text,
        })
    } else {
        None
    };
    if let (Some(sidecar), Some(legacy)) = (&sidecar, &legacy) {
        let (sidecar, legacy) = (sidecar.clone(), legacy);
        if sidecar.contents != legacy.contents || sidecar.sha256 != legacy.sha256 {
            return Err(format!(
                "slot {slot} contains an unread HANDOFF.md: its handoff sidecar disagrees with the legacy file; preserve both files and reconcile their exact contents"
            ));
        }
        if sidecar.source == "legacy-slot-file"
            && (sidecar.source_path != legacy.source_path
                || sidecar.source_identity != legacy.source_identity)
        {
            return Err(format!(
                "slot {slot} contains an unread HANDOFF.md: its legacy file identity changed even though its bytes are unchanged; preserve both files for manual recovery; published sidecars are immutable"
            ));
        }
        return Ok(Some(sidecar));
    }
    Ok(sidecar.or(legacy))
}

fn release_obj(cfg: &Cfg, record: &Value, events: &[Value]) -> Result<Option<Map<String, Value>>> {
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mut latest: Option<Value> = None;
    for event in events {
        if event.get("kind").and_then(Value::as_str) != Some("owner-released") {
            continue;
        }
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        if payload.get("slot").and_then(Value::as_str) == Some(slot)
            && payload.get("generation").and_then(Value::as_i64) == Some(generation)
        {
            latest = Some(event.clone());
        }
    }
    let Some(event) = latest else {
        return Ok(None);
    };
    let payload = event.get("payload").cloned().unwrap_or(Value::Null);
    let recorded_at = event
        .get("recorded_at")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let in_effect = release_in_effect(cfg, record, events)?.is_some();
    let void_reason: Option<String> = if in_effect {
        None
    } else if payload.get("agent").and_then(Value::as_str)
        != record.get("agent").and_then(Value::as_str)
    {
        Some(format!(
            "the slot now belongs to agent {}, not {}",
            record
                .get("agent")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            payload
                .get("agent")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ))
    } else if payload.get("heartbeat_at").and_then(Value::as_str)
        != record.get("heartbeat_at").and_then(Value::as_str)
    {
        Some(format!(
            "the heartbeat was renewed after the release (released at heartbeat {}, now {})",
            payload
                .get("heartbeat_at")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            record
                .get("heartbeat_at")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ))
    } else {
        Some("the handoff publication changed after the release".to_string())
    };
    let mut object = Map::new();
    object.insert(
        "state".to_string(),
        json!(if in_effect { "released" } else { "void" }),
    );
    object.insert(
        "summary".to_string(),
        json!(if in_effect {
            format!("RELEASED by live owner at {recorded_at}")
        } else {
            format!(
                "release at {recorded_at} no longer applies: {}",
                void_reason.clone().unwrap_or_default()
            )
        }),
    );
    object.insert(
        "event_sequence".to_string(),
        event.get("sequence").cloned().unwrap_or(Value::Null),
    );
    object.insert("recorded_at".to_string(), json!(recorded_at));
    object.insert(
        "heartbeat_at".to_string(),
        payload.get("heartbeat_at").cloned().unwrap_or(Value::Null),
    );
    object.insert(
        "owner".to_string(),
        payload.get("owner").cloned().unwrap_or(Value::Null),
    );
    object.insert(
        "handoff_sha256".to_string(),
        payload
            .get("handoff")
            .and_then(|handoff| handoff.get("sha256"))
            .cloned()
            .unwrap_or(Value::Null),
    );
    object.insert(
        "void_reason".to_string(),
        void_reason.map(Value::String).unwrap_or(Value::Null),
    );
    Ok(Some(object))
}

/// The warm-slot sidecar reader (#3343 warm-slot-timer), mirroring
/// the Python `wrkslots.warm` strict reader field for field and
/// word for word. The queue is the one seam the sweep derives from,
/// so this edition has to block a cache entry inside its deadline in
/// exactly the words Python uses, and a record nobody can parse
/// blocks rather than exposing the slot, the way an unreadable hold
/// already does. Past the deadline the block lifts and nothing here
/// deletes anything; `warm request` and `warm report` stay in Python.
const WARM_SCHEMA: &str = "wrkslots/warm-slot/v1";
const WARM_MAX_DURATION_SECONDS: i64 = 7 * 86_400;

fn warm_name_ok(value: &str) -> bool {
    // Python NAME_RE: 1-64 of [A-Za-z0-9._-], starting alphanumeric.
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    value.len() <= 64
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

fn warm_agent_ok(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() => {}
        _ => return false,
    }
    value.len() <= 32
        && value != "archive"
        && value
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
}

fn warm_hex_ok(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .chars()
            .all(|ch| ch.is_ascii_digit() || matches!(ch, 'a'..='f'))
}

fn warm_keys_exact(object: &Map<String, Value>, fields: &[&str]) -> bool {
    object.len() == fields.len() && fields.iter().all(|field| object.contains_key(*field))
}

/// The Python `repr` of the small JSON values identity errors name.
fn warm_repr(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => format!("'{text}'"),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::Bool(false)) => "False".to_string(),
        Some(Value::Null) | None => "None".to_string(),
        Some(other) => other.to_string(),
    }
}

fn warm_timestamp(value: Option<&Value>, label: &str) -> Result<i64> {
    // The writer's one spelling, so both editions judge the same
    // strings: UTC, second precision, an explicit +00:00.
    let text = value.and_then(Value::as_str).unwrap_or_default();
    let bytes = text.as_bytes();
    let shaped = bytes.len() == 25
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            10 => *byte == b'T',
            13 | 16 | 22 => *byte == b':',
            19 => *byte == b'+',
            20 | 21 | 23 | 24 => *byte == b'0',
            _ => byte.is_ascii_digit(),
        });
    if !shaped {
        return Err(format!(
            "the warm record's {label} isn't a UTC timestamp in the writer's spelling (YYYY-MM-DDTHH:MM:SS+00:00)"
        ));
    }
    crate::schema::parse_timestamp_instant(text, label)
        .map(|instant| instant.timestamp())
        .map_err(|_| format!("the warm record's {label} isn't a real time"))
}

fn warm_duration(value: Option<&Value>) -> Result<i64> {
    match value.and_then(Value::as_i64) {
        Some(seconds) if (1..=WARM_MAX_DURATION_SECONDS).contains(&seconds) => Ok(seconds),
        _ => Err(format!(
            "a warm duration runs between 1 and {WARM_MAX_DURATION_SECONDS} seconds (a week); there's no default, because nobody has measured a recycle hit rate yet"
        )),
    }
}

fn warm_reason(value: Option<&Value>) -> Result<String> {
    let Some(text) = value.and_then(Value::as_str) else {
        return Err("a warm reason is one non-empty line of text".to_string());
    };
    let reason = text.trim();
    if reason.is_empty()
        || reason.chars().count() > 500
        || reason
            .chars()
            .any(|ch| (ch as u32) < 32 || (ch as u32) == 127)
    {
        return Err(
            "a warm reason is one non-empty line of at most 500 characters, with no control characters"
                .to_string(),
        );
    }
    Ok(reason.to_string())
}

struct WarmTerm {
    requested_at: i64,
    expires_at: i64,
    duration_seconds: i64,
    reason: String,
}

fn warm_term(value: Option<&Value>, label: &str) -> Result<WarmTerm> {
    let Some(object) = value.and_then(Value::as_object) else {
        return Err(format!(
            "the warm record's {label} doesn't hold exactly requested_at, expires_at, duration_seconds, reason"
        ));
    };
    if !warm_keys_exact(
        object,
        &["requested_at", "expires_at", "duration_seconds", "reason"],
    ) {
        return Err(format!(
            "the warm record's {label} doesn't hold exactly requested_at, expires_at, duration_seconds, reason"
        ));
    }
    let term = WarmTerm {
        requested_at: warm_timestamp(object.get("requested_at"), &format!("{label}.requested_at"))?,
        expires_at: warm_timestamp(object.get("expires_at"), &format!("{label}.expires_at"))?,
        duration_seconds: warm_duration(object.get("duration_seconds"))?,
        reason: warm_reason(object.get("reason"))?,
    };
    if term.reason
        != object
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or_default()
    {
        return Err(format!(
            "the warm record's {label}.reason isn't stored trimmed"
        ));
    }
    if term.expires_at != term.requested_at + term.duration_seconds {
        return Err(format!(
            "the warm record's {label} deadline isn't its request plus its duration"
        ));
    }
    Ok(term)
}

/// One generation's warm block at `now_seconds`, or None when there's
/// no record or its deadline passed. The identity the caller knows
/// from the row is checked on every read, and error text carries no
/// path, so both editions block in the same words.
fn warm_block(
    control: &Path,
    machine: &str,
    slot: &str,
    generation: i64,
    agent: &str,
    now_seconds: i64,
) -> Option<String> {
    let path = control
        .join("warm")
        .join(machine)
        .join(slot)
        .join(format!("warm.{generation}.json"));
    let judged = (|| -> Result<Option<(i64, String, String)>> {
        let info = match std::fs::symlink_metadata(&path) {
            Ok(info) => info,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                // Python names the bare strerror; drop Rust's suffix.
                let text = error.to_string();
                let bare = text.split(" (os error ").next().unwrap_or(&text);
                return Err(format!("the warm record can't be inspected: {bare}"));
            }
        };
        if !info.is_file() || info.file_type().is_symlink() {
            return Err("the warm record isn't a regular file".to_string());
        }
        if info.len() > 1024 * 1024 {
            return Err(format!(
                "the warm record is {} bytes, over the record cap",
                info.len()
            ));
        }
        let bytes = std::fs::read(&path).map_err(|error| {
            let text = error.to_string();
            let bare = text.split(" (os error ").next().unwrap_or(&text);
            format!("the warm record can't be read: {bare}")
        })?;
        let text =
            String::from_utf8(bytes).map_err(|_| "the warm record isn't UTF-8".to_string())?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|_| "the warm record isn't valid JSON".to_string())?;
        let Some(document) = value.as_object() else {
            return Err("the warm record isn't a JSON object".to_string());
        };
        if !warm_keys_exact(
            document,
            &[
                "schema",
                "machine",
                "slot",
                "generation",
                "agent",
                "requested_at",
                "expires_at",
                "duration_seconds",
                "reason",
                "last_used_at",
                "renewals",
                "declaration_sha256",
                "handoff_sha256",
                "handoff_read_sequence",
                "checkouts",
            ],
        ) {
            return Err(format!(
                "the warm record doesn't hold exactly the {WARM_SCHEMA} fields"
            ));
        }
        for (key, want) in [
            ("schema", json!(WARM_SCHEMA)),
            ("machine", json!(machine)),
            ("slot", json!(slot)),
            ("generation", json!(generation)),
            ("agent", json!(agent)),
        ] {
            if document.get(key) != Some(&want) {
                return Err(format!(
                    "the warm record names {key} {}, not {}; a record from another slot, agent, or generation proves nothing about this one",
                    warm_repr(document.get(key)),
                    warm_repr(Some(&want))
                ));
            }
        }
        if !warm_agent_ok(agent) {
            return Err("the warm record names no usable agent".to_string());
        }
        let requested = warm_timestamp(document.get("requested_at"), "requested_at")?;
        let expires = warm_timestamp(document.get("expires_at"), "expires_at")?;
        let last_used = warm_timestamp(document.get("last_used_at"), "last_used_at")?;
        let duration = warm_duration(document.get("duration_seconds"))?;
        let reason = warm_reason(document.get("reason"))?;
        if reason
            != document
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or_default()
        {
            return Err("the warm record's reason isn't stored trimmed".to_string());
        }
        let Some(raw_renewals) = document.get("renewals").and_then(Value::as_array) else {
            return Err("the warm record's renewals isn't a list of at most 128".to_string());
        };
        if raw_renewals.len() > 128 {
            return Err("the warm record's renewals isn't a list of at most 128".to_string());
        }
        let mut renewals = Vec::new();
        for (index, entry) in raw_renewals.iter().enumerate() {
            renewals.push(warm_term(Some(entry), &format!("renewals[{index}]"))?);
        }
        // The top level is the current term, so it has to agree with
        // the last renewal when there is one and with the first
        // request when there isn't.
        if let Some(latest) = renewals.last() {
            if (expires, duration, reason.as_str())
                != (
                    latest.expires_at,
                    latest.duration_seconds,
                    latest.reason.as_str(),
                )
            {
                return Err(
                    "the warm record's deadline isn't the one its last renewal set".to_string(),
                );
            }
        } else if expires != requested + duration {
            return Err(
                "the warm record's deadline isn't its request plus its duration".to_string(),
            );
        }
        if last_used != requested {
            return Err(
                "the warm record's last_used_at isn't seeded at its first request; nothing records a real use yet"
                    .to_string(),
            );
        }
        let digest_ok = |key: &str| {
            document
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(|text| warm_hex_ok(text, 64))
        };
        if !digest_ok("declaration_sha256") || !digest_ok("handoff_sha256") {
            return Err("the warm record names no declaration and handoff digests".to_string());
        }
        match document
            .get("handoff_read_sequence")
            .and_then(Value::as_i64)
        {
            Some(sequence) if sequence >= 1 => {}
            _ => return Err("the warm record names no handoff read sequence".to_string()),
        }
        let Some(checkouts) = document.get("checkouts").and_then(Value::as_array) else {
            return Err("the warm record's checkouts isn't a list of 1 to 64".to_string());
        };
        if checkouts.is_empty() || checkouts.len() > 64 {
            return Err("the warm record's checkouts isn't a list of 1 to 64".to_string());
        }
        let mut names: Vec<String> = Vec::new();
        for (index, entry) in checkouts.iter().enumerate() {
            let Some(object) = entry.as_object() else {
                return Err(format!(
                    "the warm record's checkouts[{index}] doesn't hold exactly name, head, landed_ref, start_point"
                ));
            };
            if !warm_keys_exact(object, &["name", "head", "landed_ref", "start_point"]) {
                return Err(format!(
                    "the warm record's checkouts[{index}] doesn't hold exactly name, head, landed_ref, start_point"
                ));
            }
            let field = |key: &str| object.get(key).and_then(Value::as_str).unwrap_or_default();
            let (name, head, landed, start) = (
                field("name"),
                field("head"),
                field("landed_ref"),
                field("start_point"),
            );
            if !warm_name_ok(name)
                || !warm_hex_ok(head, 40)
                || !warm_hex_ok(start, 40)
                || landed.is_empty()
                || landed.chars().count() > 512
                || landed
                    .chars()
                    .any(|ch| (ch as u32) < 33 || (ch as u32) == 127)
            {
                return Err(format!(
                    "the warm record's checkouts[{index}] doesn't name a checkout, two commit ids, and a landed ref"
                ));
            }
            names.push(name.to_string());
        }
        names.sort();
        if names.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err("the warm record names one checkout twice".to_string());
        }
        Ok(Some((
            expires,
            document
                .get("expires_at")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            reason,
        )))
    })();
    match judged {
        Err(error) => Some(format!("slot has an unreadable warm record: {error}")),
        Ok(None) => None,
        Ok(Some((expires, _text, _reason))) if now_seconds >= expires => None,
        Ok(Some((_expires, text, reason))) => Some(format!("slot is warm until {text}: {reason}")),
    }
}

/// Print the current retirement queue in the Python `human` or
/// `json` form.
pub(crate) fn retirement_queue(
    root: Option<&Path>,
    machine_override: Option<&str>,
    json_format: bool,
) -> Result<String> {
    let config = load_config(root, machine_override)?;
    let (cfg, selected) = load_cfg(root, machine_override)?;
    crate::config_validate::validate_name(&selected, "machine")?;
    refuse_partial_state_allow_seals(&cfg.control)?;
    let active = active_document(root, &cfg, &selected)?;
    let directory = cfg.control.join(format!("EVENTS.{selected}"));
    let events = if directory.is_dir() {
        load_event_chain(&directory, &selected)?
    } else {
        Vec::new()
    };
    let slots: Vec<Value> = active
        .get("slots")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // Last retirement-attempt sequence per (slot, generation, digest, read).
    let mut last_attempts: Vec<((String, i64, String, i64), i64)> = Vec::new();
    for event in &events {
        if event.get("kind").and_then(Value::as_str) != Some("retirement-attempted") {
            continue;
        }
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        let key = (
            payload
                .get("slot")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            payload
                .get("generation")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            payload
                .get("sha256")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            payload
                .get("handoff_read_sequence")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        );
        if let Some(sequence) = event.get("sequence").and_then(Value::as_i64) {
            last_attempts.push((key, sequence));
        }
    }
    struct Candidate {
        machine: String,
        slot: String,
        generation: i64,
        sha256: String,
        event_sequence: i64,
        enqueued_at: String,
        last_attempt_sequence: Option<i64>,
        artifact_path: Option<String>,
        artifact_source: Option<String>,
        blocked_reason: Option<String>,
        owner_release: Option<Map<String, Value>>,
        record: Value,
    }
    let mut candidates: Vec<Candidate> = Vec::new();
    // One clock for the whole derivation, as in Python, so two slots
    // in one queue can't be judged on opposite sides of a deadline
    // they share.
    let now_seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    for record in &slots {
        if record.get("slot_type").and_then(Value::as_str) != Some("agent") {
            continue;
        }
        let slot = record
            .get("slot")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let generation = record
            .get("generation")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let Some(latest) = latest_handoff_read(&events, &slot, generation)? else {
            continue;
        };
        if !latest.enqueued || !latest.provenance_complete() {
            continue;
        }
        let mut artifact_path: Option<String> = None;
        let mut artifact_source: Option<String> = None;
        let mut blocked_reason: Option<String> = None;
        match resolve_artifact(&cfg, &selected, record, &events) {
            Ok(None) => blocked_reason = Some("the exact handoff artifact is missing".to_string()),
            Ok(Some(artifact)) => {
                let matches = latest.provenance_complete()
                    && artifact.provenance_complete
                    && latest.sha256 == artifact.sha256
                    && latest.source == Some(artifact.source.clone())
                    && latest.source_path == artifact.source_path
                    && latest.source_identity == artifact.source_identity;
                if matches {
                    artifact_path = Some(artifact.path.clone());
                    artifact_source = Some(artifact.source.clone());
                } else {
                    blocked_reason = Some(
                        "the current handoff provenance differs from the enqueued read".to_string(),
                    );
                }
            }
            Err(error) => blocked_reason = Some(error),
        }
        // Holds: replayed from events when the log exists, else snapshots.
        let hold: Option<Value> = if !events.is_empty() {
            let held = hold_from_events(&events, &selected, &slot);
            if held.is_null() {
                None
            } else {
                Some(held)
            }
        } else {
            match parse_hold(root, Some(&selected), &slot) {
                Ok(value) if !value.is_null() => Some(value),
                Ok(_) => None,
                Err(_) => Some(json!({})),
            }
        };
        // A warm deadline blocks here (#3343), replacing a handoff
        // artifact reason the way a hold already does; holds keep
        // precedence when both apply, because a hold has no deadline
        // of its own and naming the timer would promise a release the
        // hold won't allow. Direct remove stays ungated in Python.
        if let Some(reason) = warm_block(
            &cfg.control,
            record
                .get("machine")
                .and_then(Value::as_str)
                .unwrap_or(&selected),
            &slot,
            generation,
            record
                .get("agent")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            now_seconds,
        ) {
            blocked_reason = Some(reason);
        }
        if let Some(hold) = &hold {
            let reason = hold.get("reason").and_then(Value::as_str);
            blocked_reason = Some(match reason {
                Some(text) if !text.trim().is_empty() => format!("slot is held: {text}"),
                _ => "slot is held: hold record is unreadable".to_string(),
            });
        }
        let owner_release = release_obj(&cfg, record, &events)?;
        let last_attempt = last_attempts
            .iter()
            .rev()
            .find(|(key, _)| {
                key.0 == slot
                    && key.1 == generation
                    && key.2 == latest.sha256
                    && key.3 == latest.sequence
            })
            .map(|(_, sequence)| *sequence);
        candidates.push(Candidate {
            machine: selected.clone(),
            slot,
            generation,
            sha256: latest.sha256.clone(),
            event_sequence: latest.sequence,
            enqueued_at: latest.recorded_at.clone(),
            last_attempt_sequence: last_attempt,
            artifact_path,
            artifact_source,
            blocked_reason,
            owner_release,
            record: record.clone(),
        });
    }
    // A live owner reported by the registered liveness authority is
    // never attempted; only an affirmative "alive" blocks.
    for candidate in candidates.iter_mut() {
        if candidate.blocked_reason.is_some() {
            continue;
        }
        let released = candidate
            .owner_release
            .as_ref()
            .map(|release| release.get("void_reason").is_some_and(|v| v.is_null()))
            .unwrap_or(false);
        if released {
            continue;
        }
        if let Ok(answer) = liveness_answer(&cfg, &config, &candidate.record) {
            if answer.state == "alive" {
                candidate.blocked_reason =
                    Some("registered liveness authority reports owner alive".to_string());
            }
        }
    }
    candidates.sort_by(|left, right| {
        let left_key = (
            left.last_attempt_sequence.is_some(),
            left.last_attempt_sequence.unwrap_or(left.event_sequence),
            left.event_sequence,
            left.slot.clone(),
        );
        let right_key = (
            right.last_attempt_sequence.is_some(),
            right.last_attempt_sequence.unwrap_or(right.event_sequence),
            right.event_sequence,
            right.slot.clone(),
        );
        left_key.cmp(&right_key)
    });
    if json_format {
        let pending: Vec<Value> = candidates
            .iter()
            .map(|candidate| {
                let mut object = Map::new();
                object.insert("machine".to_string(), json!(candidate.machine));
                object.insert("slot".to_string(), json!(candidate.slot));
                object.insert("generation".to_string(), json!(candidate.generation));
                object.insert("sha256".to_string(), json!(candidate.sha256));
                object.insert(
                    "event_sequence".to_string(),
                    json!(candidate.event_sequence),
                );
                object.insert("enqueued_at".to_string(), json!(candidate.enqueued_at));
                object.insert(
                    "last_attempt_sequence".to_string(),
                    candidate
                        .last_attempt_sequence
                        .map(|value| json!(value))
                        .unwrap_or(Value::Null),
                );
                object.insert(
                    "artifact_path".to_string(),
                    candidate
                        .artifact_path
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                );
                object.insert(
                    "artifact_source".to_string(),
                    candidate
                        .artifact_source
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                );
                object.insert(
                    "blocked_reason".to_string(),
                    candidate
                        .blocked_reason
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                );
                if let Some(release) = &candidate.owner_release {
                    object.insert("owner_release".to_string(), Value::Object(release.clone()));
                }
                Value::Object(object)
            })
            .collect();
        let payload = json!({"schema": 1, "pending": pending});
        return Ok(format!(
            "{}\n",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        ));
    }
    let mut out = format!("pending={}\n", candidates.len());
    for candidate in &candidates {
        let state = if candidate.blocked_reason.is_some() {
            "BLOCKED"
        } else {
            "PENDING"
        };
        let mut suffix = String::new();
        if let Some(reason) = &candidate.blocked_reason {
            suffix.push_str(&format!(" reason={reason}"));
        }
        if let Some(release) = &candidate.owner_release {
            if let Some(summary) = release.get("summary").and_then(Value::as_str) {
                suffix.push_str(&format!(" owner={summary}"));
            }
        }
        out.push_str(&format!(
            "{state}: {}/{} generation={} sha256={}{suffix}\n",
            candidate.machine, candidate.slot, candidate.generation, candidate.sha256
        ));
    }
    Ok(out)
}
