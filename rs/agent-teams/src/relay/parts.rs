//! Messages too large for one relay post, sent in parts (#2420 R12 relay-never-lossy).
//!
//! The sender's first post is the usual envelope with its body cut to part 1, plus
//! `body_parts: N` and `part_sha256: [h1..hN]`; `body_sha256` stays the whole body's hash, and
//! `relay.sig3` signs the parts list (see `envelope_material_parts`). Parts 2..N follow as their
//! own posts: `{schema: agent-teams-body-part/v1, id, index, of, text}`. Sending in parts is off
//! unless the relay route sets `chunk_posts: true`.
//!
//! The receiver keeps each message's parts in `relay/body-parts/<id>.json` until all have
//! arrived, checks each part against the signed list, and delivers the joined body once through
//! the ledger. Nothing is dropped:
//! - A part still missing 10 minutes after the first post: the verified parts are delivered,
//!   with `parts 1-2 of 4 verified; 3-4 missing; reconfirm before acting` on the first line.
//!   Parts that arrive after that are a SECOND delivery, carrying the late parts and the
//!   whole-body hash verdict.
//! - A part that does not match its signed hash, a second different text for one part, a part
//!   whose index or count does not fit the signed list, or an orphan part (no envelope within
//!   24 hours) is delivered on its own as UNVERIFIED: no proof, a first-line warning, and the
//!   tag names only the relay bot that posted it (anyone may post into a channel).
//! - Assembly state is bounded per poster and in total; a poster that hits a bound has ITS
//!   oldest assembly delivered at once as a partial, never another poster's.

use super::{
    deliver_raw_unverified, deliverer_for_envelope, is_confirmed_sender, load_declarations,
    lock_store, log_event, record_unparseable_stranger, relay_in_envelope, render_post_with_limit,
    restore_slack_bullets, result, route_team, sign_envelope_parts, strip_provider_notes,
    undo_slack_link_markup, unverified_deliverer, unverified_record, unverified_record_keys,
    verify_envelope_parts, OnRefusal, RelayInResult, NOT_RECORDED,
};
use crate::envelope::{sha256_hex, valid_message_id};
use crate::jsonfile::DataResult;
use crate::timeutil::{format_rfc3339_ms, now_unix_ms};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// The schema of a body-part post.
pub const BODY_PART_SCHEMA: &str = "agent-teams-body-part/v1";
/// The fence label of a body-part post.
pub const BODY_PART_FENCE: &str = "agent-teams-body-part";
/// Most parts one message may be sent in.
pub const MAX_PARTS: usize = 128;
/// The largest body a message sent in parts may carry.
pub const MAX_CHUNKED_BODY_BYTES: usize = 256 * 1024;
/// How long after the first post a missing part makes the receiver deliver what it has.
pub const PARTIAL_AFTER_MS: i64 = 10 * 60_000;
/// How long an assembly (or an orphan part) is kept.
pub const ASSEMBLY_KEEP_MS: i64 = 24 * 3_600_000;
/// The hard age cap (#2566 review round 14): an assembly still holding texts it could not
/// settle this long after its first post is parked (texts moved to `relay/parked-parts/`, the
/// team told) instead of being held forever.
pub const ASSEMBLY_PARK_MS: i64 = 7 * 24 * 3_600_000;
/// Most assemblies in flight for one poster.
pub const MAX_ASSEMBLIES_PER_SENDER: usize = 16;
/// Most bytes held in all assemblies together.
pub const MAX_ASSEMBLY_BYTES: usize = 8 * 1024 * 1024;
/// Largest text one part post may carry.
const MAX_PART_TEXT_BYTES: usize = 64 * 1024;
/// Smallest part a sender cuts a body into.
const MIN_PART_BYTES: usize = 200;
const ASSEMBLY_SCHEMA: &str = "agent-teams-body-parts/v1";

// ---------------------------------------------------------------------------------------------
// Sender

/// Cut `body` into parts of at most `max_part_bytes`, at a line end when one falls in the second
/// half of the part, else at a character boundary.
pub fn split_body(body: &str, max_part_bytes: usize) -> Vec<String> {
    let max_part_bytes = max_part_bytes.max(4);
    let mut parts = Vec::new();
    let mut rest = body;
    while rest.len() > max_part_bytes {
        let mut cut = max_part_bytes;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        if let Some(newline) = rest[..cut].rfind('\n') {
            if newline + 1 >= cut / 2 {
                cut = newline + 1;
            }
        }
        parts.push(rest[..cut].to_string());
        rest = &rest[cut..];
    }
    parts.push(rest.to_string());
    parts
}

/// One body-part post: a readable first line, then the part in its fence.
pub fn render_part_post(id: &str, index: usize, of: usize, text: &str) -> String {
    let part =
        json!({"schema": BODY_PART_SCHEMA, "id": id, "index": index, "of": of, "text": text});
    format!(
        "[agent-teams body part {index}/{of} of {id}]\n```{BODY_PART_FENCE}\n{}\n```\n",
        super::fence_json(&part)
    )
}

/// The posts that carry `envelope` in parts, each within `max_post_bytes` after the
/// publisher's escaping: the chunked envelope first (signed with `relay.sig3`), then parts 2..N.
pub fn chunked_posts(
    state: &Path,
    envelope: &Value,
    max_post_bytes: usize,
) -> Result<Vec<String>, String> {
    let body = envelope["body"].as_str().unwrap_or_default();
    if body.len() > MAX_CHUNKED_BODY_BYTES {
        return Err(format!(
            "body of {} bytes is over the {} bytes a message sent in parts may carry",
            body.len(),
            MAX_CHUNKED_BODY_BYTES
        ));
    }
    let id = envelope["id"].as_str().unwrap_or_default();
    let mut part_bytes = max_post_bytes / 2;
    while part_bytes >= MIN_PART_BYTES {
        let parts = split_body(body, part_bytes);
        if parts.len() > MAX_PARTS {
            break;
        }
        if parts.len() >= 2 {
            let mut chunked = envelope.clone();
            chunked["body"] = json!(parts[0]);
            chunked["body_parts"] = json!(parts.len());
            chunked["part_sha256"] = json!(parts
                .iter()
                .map(|part| sha256_hex(part.as_bytes()))
                .collect::<Vec<_>>());
            sign_envelope_parts(state, &mut chunked).map_err(|error| error.to_string())?;
            let mut posts = vec![render_post_with_limit(&chunked, max_post_bytes)];
            for (index, text) in parts.iter().enumerate().skip(1) {
                posts.push(render_part_post(id, index + 1, parts.len(), text));
            }
            if posts
                .iter()
                .all(|post| super::measured_post_bytes(post) <= max_post_bytes)
            {
                return Ok(posts);
            }
        }
        part_bytes /= 2;
    }
    Err(format!(
        "envelope does not fit {MAX_PARTS} posts of {max_post_bytes} bytes"
    ))
}

// ---------------------------------------------------------------------------------------------
// Receiver: assembly state

fn assembly_dir(state: &Path) -> PathBuf {
    state.join("relay").join("body-parts")
}

/// `relay/body-parts/<id>.json` for a renderable ID; any other ID is
/// keyed by its minted form (#2566 review), so a raw peer ID with `/`
/// or separators can never write outside the state directory.
fn assembly_path(state: &Path, id: &str) -> PathBuf {
    if crate::envelope::peer_id_is_renderable(id) {
        return assembly_dir(state).join(format!("{id}.json"));
    }
    // Minted assemblies carry a distinct non-ID prefix (#2566 review),
    // so they can never collide with a renderable ID's file.
    let digest = crate::envelope::sha256_hex(id.as_bytes());
    assembly_dir(state).join(format!("minted-{}.json", &digest[..16]))
}

fn load_assembly(state: &Path, id: &str) -> Option<Value> {
    std::fs::read_to_string(assembly_path(state, id))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|doc| doc.get("schema").and_then(Value::as_str) == Some(ASSEMBLY_SCHEMA))
}

fn save_assembly(state: &Path, id: &str, doc: &Value) -> DataResult<()> {
    crate::jsonfile::create_private_dir_all(&assembly_dir(state))?;
    write_private_json(&assembly_path(state, id), doc)
}

/// A new temp file (mode 0600) renamed over `path`, with no backup copy beside it (#2566
/// review): an assembly is rewritten at every mark, and a backup per write would keep message
/// text in the state directory long after the assembly is gone.
fn write_private_json(path: &Path, doc: &Value) -> DataResult<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("doc");
    let tmp = dir.join(format!(
        ".{name}.tmp-{}-{}-{}",
        std::process::id(),
        now_unix_ms(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let text = serde_json::to_string_pretty(doc)
        .map_err(|error| crate::jsonfile::DataError::new("io", error.to_string()))?;
    let written = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(written?)
}

/// `relay/body-parts/<assembly file name>.lock`: the per-assembly sweep lock.
fn lock_path(state: &Path, id: &str) -> PathBuf {
    assembly_dir(state).join(format!(
        "{}.lock",
        assembly_path(state, id)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("assembly")
    ))
}

fn remove_assembly(state: &Path, id: &str) {
    let _ = std::fs::remove_file(assembly_path(state, id));
}

/// Remove an assembly and its lock file; the caller holds that lock (#2566 review round 14: lock
/// files are never left behind). [`assembly_lock`] re-checks the path after locking, so unlinking
/// a held lock file can never let two sweeps in at once.
fn remove_assembly_locked(state: &Path, id: &str) {
    remove_assembly(state, id);
    let _ = std::fs::remove_file(lock_path(state, id));
}

fn all_assemblies(state: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(assembly_dir(state)) else {
        return Vec::new();
    };
    let mut out: Vec<Value> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .filter_map(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|doc| doc.get("schema").and_then(Value::as_str) == Some(ASSEMBLY_SCHEMA))
        .collect();
    out.sort_by_key(|doc| doc["first_at"].as_i64().unwrap_or(0));
    out
}

fn new_assembly(id: &str, route: &str, peer_sender: &str, channel: &str, now: i64) -> Value {
    json!({
        "schema": ASSEMBLY_SCHEMA, "id": id, "route": route, "peer_sender": peer_sender,
        "channel": channel, "thread": "", "to_team": null, "post_text": "",
        "first_at": now, "last_at": now, "envelope": null, "parts": {}, "orphans": [],
        "state": "assembling", "delivered_parts": [],
    })
}

/// Bytes an assembly holds (part and orphan texts).
fn held_bytes(doc: &Value) -> usize {
    let parts: usize = doc["parts"]
        .as_object()
        .map(|parts| parts.values().filter_map(Value::as_str).map(str::len).sum())
        .unwrap_or(0);
    let orphans: usize = doc["orphans"]
        .as_array()
        .map(|orphans| {
            orphans
                .iter()
                .filter_map(|orphan| orphan["text"].as_str())
                .map(str::len)
                .sum()
        })
        .unwrap_or(0);
    parts + orphans
}

fn part_count(doc: &Value) -> usize {
    doc["envelope"]["body_parts"].as_u64().unwrap_or(0) as usize
}

fn part_hash(doc: &Value, index: usize) -> Option<String> {
    doc["envelope"]["part_sha256"]
        .as_array()?
        .get(index.checked_sub(1)?)?
        .as_str()
        .map(str::to_string)
}

fn verified_parts(doc: &Value) -> Vec<usize> {
    let mut found: Vec<usize> = doc["parts"]
        .as_object()
        .map(|parts| parts.keys().filter_map(|key| key.parse().ok()).collect())
        .unwrap_or_default();
    found.sort_unstable();
    found
}

/// `text`, or its Slack link-markup and bullet restorations, when one hashes to `expected`.
fn restore_part(text: &str, expected: &str) -> Option<String> {
    if sha256_hex(text.as_bytes()) == expected {
        return Some(text.to_string());
    }
    let unlinked = undo_slack_link_markup(text);
    if unlinked != text && sha256_hex(unlinked.as_bytes()) == expected {
        return Some(unlinked);
    }
    restore_slack_bullets(text, expected).or_else(|| {
        (unlinked != text)
            .then(|| restore_slack_bullets(&unlinked, expected))
            .flatten()
    })
}

/// Index ranges as `1-2, 4`.
fn ranges(indices: &[usize]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut iter = indices.iter().copied().peekable();
    while let Some(start) = iter.next() {
        let mut end = start;
        while iter.peek() == Some(&(end + 1)) {
            end += 1;
            iter.next();
        }
        out.push(if start == end {
            start.to_string()
        } else {
            format!("{start}-{end}")
        });
    }
    out.join(", ")
}

/// Make room under the bounds for one more assembly or part from `peer_sender`: while that
/// poster would hold more than MAX_ASSEMBLIES_PER_SENDER assemblies, or the total would pass
/// MAX_ASSEMBLY_BYTES, ITS oldest assembly (never another poster's) makes way, naming the bound
/// (lead-014). One still assembling is marked to be delivered at once as a partial; one already
/// delivered as a partial holds its texts until every part is settled, so marking it would free
/// nothing (#2566 review round 14): it is parked instead (texts moved to a durable file, the team
/// told, the assembly removed) under its own lock, and skipped while a sweep holds that lock.
/// `keep` (the assembly being added to) is never set aside here; when nothing else of the
/// poster's is left to set aside and the total is still over, `keep` itself is named (the second
/// value) to be delivered early, since another poster's assembly must never make way for it.
/// Returns the IDs marked; the caller delivers them once the store lock is released. The caller
/// holds the store lock.
fn make_room(
    state: &Path,
    peer_sender: &str,
    keep: &str,
    adding: usize,
) -> (Vec<String>, Option<&'static str>) {
    let all = all_assemblies(state);
    let mine: Vec<&Value> = all
        .iter()
        .filter(|doc| doc["peer_sender"].as_str() == Some(peer_sender))
        .filter(|doc| doc["state"].as_str() != Some("complete"))
        .filter(|doc| doc["id"].as_str() != Some(keep))
        .collect();
    let mut count = mine.len() + 1;
    let mut total: usize = all.iter().map(held_bytes).sum::<usize>() + adding;
    let mut marked = Vec::new();
    for doc in mine {
        let bound = if count > MAX_ASSEMBLIES_PER_SENDER {
            "16 assemblies per poster"
        } else if total > MAX_ASSEMBLY_BYTES {
            "8 MiB of assemblies"
        } else {
            break;
        };
        let Some(id) = doc["id"].as_str().map(str::to_string) else {
            continue;
        };
        if matches!(
            doc["state"].as_str(),
            Some("partial") | Some("refused-kept")
        ) {
            let Ok(_held) = assembly_lock(state, &id) else {
                continue;
            };
            // Re-read under the assembly lock: the sweep that last held
            // it may have changed it (the store lock keeps marks out now).
            let Some(fresh) = load_assembly(state, &id) else {
                let _ = std::fs::remove_file(lock_path(state, &id));
                continue;
            };
            let holds = !ints_of(&fresh, "possibly_parts").is_empty()
                || !refused_parts(&fresh).is_empty()
                || !unsettled_parts(&fresh).is_empty()
                || fresh["orphans"]
                    .as_array()
                    .is_some_and(|list| !list.is_empty());
            if !holds {
                // Every verified part is delivered: nothing to tell or
                // keep (#2566 review round 16); a missing part that
                // arrives later is an orphan, delivered UNVERIFIED.
                crate::sender::log_event(
                    state,
                    &json!({"event": "assembly-set-aside", "id": id, "bound": bound, "reason": "a partial holding nothing undelivered made room for its poster"}),
                );
                remove_assembly_locked(state, &id);
                count -= 1;
                total = total.saturating_sub(held_bytes(&fresh));
                continue;
            }
            if park_assembly(
                state,
                &fresh,
                &format!("its poster reached the bound of {bound}"),
            ) {
                count -= 1;
                total = total.saturating_sub(held_bytes(&fresh));
            }
            continue;
        }
        let mut marked_doc = doc.clone();
        marked_doc["force_partial"] = json!(bound);
        if save_assembly(state, &id, &marked_doc).is_ok() {
            count -= 1;
            total = total.saturating_sub(held_bytes(doc));
            marked.push(id);
        }
    }
    // Still over the total with nothing else of this poster's to set aside: the assembly being
    // added to is this poster's oldest, so it is the one delivered early (lead-014: never
    // another poster's).
    let keep_bound = (total > MAX_ASSEMBLY_BYTES).then_some("8 MiB of assemblies");
    (marked, keep_bound)
}

/// Deliver an assembly a bound marked: a forced partial when its envelope is held, else its
/// orphan parts as UNVERIFIED and the record removed, under the assembly lock (skipped while a
/// sweep holds it; the next sweep finds the mark).
fn deliver_marked(state: &Path, this_host: &str, id: &str, now: i64) {
    let Some(doc) = load_assembly(state, id) else {
        return;
    };
    if doc["envelope"].is_null() {
        deliver_and_drop_orphans(
            state,
            this_host,
            id,
            "set aside early, its poster reached a bound",
        );
    } else {
        let _ = progress(state, this_host, id, now);
    }
}

/// Deliver a record's held orphans as UNVERIFIED, under its lock (skipped while a sweep holds
/// it): parts whose envelope never arrived, and parts an envelope's arrival found failing their
/// signed hash. Exactly the orphans handed on (delivered, known, possibly, or quarantined) then
/// leave the record under the store lock; an orphan that arrived meanwhile, or whose attempt
/// failed with an error before any hand-over, stays held, and a failure counts and backs off
/// (#2566 review rounds 15-17). An orphan-only record goes when none remain. Returns how many
/// orphans were handed on.
fn deliver_and_drop_orphans(state: &Path, this_host: &str, id: &str, why_prefix: &str) -> usize {
    let Ok(_held) = assembly_lock(state, id) else {
        return 0;
    };
    let Some(doc) = load_assembly(state, id) else {
        let _ = std::fs::remove_file(lock_path(state, id));
        return 0;
    };
    if doc["orphans"].as_array().is_none_or(Vec::is_empty) {
        return 0;
    }
    let results = deliver_orphans(state, this_host, &doc, why_prefix);
    let failed: Vec<usize> = results
        .iter()
        .filter(|(_, handed)| !handed)
        .filter_map(|(orphan, _)| orphan["index"].as_u64().map(|n| n as usize))
        .collect();
    let attempts = drop_delivered_orphans(state, id, &results);
    // An orphan whose hand-over keeps failing is never retried
    // silently forever (#2566 review round 16, owner rule: no lossy
    // transport): from the third failed attempt the team is told; the
    // 7-day cap parks it.
    if attempts.is_some_and(|attempts| attempts >= 3) {
        tell_parts(state, &doc, id, Tell::OrphanRefused, &failed);
    }
    results.iter().filter(|(_, handed)| *handed).count()
}

/// Backoff after failed attempt `attempts` (1-based): 2 minutes after the first, doubling up to
/// 32 minutes (60 s x 2^min(attempts, 5)).
fn retry_backoff_ms(attempts: u64) -> i64 {
    60_000i64.saturating_mul(1i64 << attempts.min(5))
}

/// Settle one delivery round of a record's orphans under the store lock: the orphans handed on
/// leave it, the failed ones stay with the reason they were tried under (so a retry uses the same
/// key), and a failure counts the attempt and backs off. An orphan-only record goes when none
/// remain; a record with an envelope keeps its parts and resets the counter. Returns the attempts
/// so far when some orphan failed. The caller holds the assembly lock.
fn drop_delivered_orphans(state: &Path, id: &str, results: &[(Value, bool)]) -> Option<u64> {
    let Ok(_store) = lock_store(state) else {
        return None;
    };
    let same = |a: &Value, b: &Value| a["index"] == b["index"] && a["text"] == b["text"];
    let Some(mut fresh) = load_assembly(state, id) else {
        let _ = std::fs::remove_file(lock_path(state, id));
        return None;
    };
    let remaining: Vec<Value> = fresh["orphans"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|orphan| {
            !results
                .iter()
                .any(|(done, handed)| *handed && same(done, orphan))
        })
        .map(|orphan| {
            results
                .iter()
                .find(|(tried, handed)| !handed && same(tried, &orphan))
                .map_or(orphan, |(tried, _)| tried.clone())
        })
        .collect();
    let failed = results.iter().any(|(_, handed)| !handed);
    if remaining.is_empty() {
        if fresh["envelope"].is_null() {
            remove_assembly_locked(state, id);
        } else {
            fresh["orphans"] = json!([]);
            fresh["orphan_attempts"] = json!(0);
            fresh["orphan_next_at"] = json!(0);
            let _ = save_assembly(state, id, &fresh);
        }
        return None;
    }
    fresh["orphans"] = json!(remaining);
    let attempts = failed.then(|| {
        let attempts = fresh["orphan_attempts"].as_u64().unwrap_or(0) + 1;
        fresh["orphan_attempts"] = json!(attempts);
        fresh["orphan_next_at"] = json!(now_unix_ms() + retry_backoff_ms(attempts));
        attempts
    });
    let _ = save_assembly(state, id, &fresh);
    attempts
}

/// Park a record still holding orphans 7 days after its first part (they could not be handed
/// over), under its lock and the store lock, with a notice (#2566 review rounds 16-17).
fn park_held_orphans(state: &Path, id: &str) {
    let Ok(_held) = assembly_lock(state, id) else {
        return;
    };
    let Ok(_store) = lock_store(state) else {
        return;
    };
    match load_assembly(state, id) {
        Some(doc)
            if doc["orphans"]
                .as_array()
                .is_some_and(|list| !list.is_empty()) =>
        {
            park_assembly(
                state,
                &doc,
                "held 7 days since its first part; parts delivered UNVERIFIED could not be handed over",
            );
        }
        Some(_) => {}
        None => {
            let _ = std::fs::remove_file(lock_path(state, id));
        }
    }
}

/// Deliver a record's held orphans, each on its own as UNVERIFIED, under the reason each was
/// first tried under (kept on the orphan, so a retry uses the same key). Returns each orphan
/// (with its reason) and whether it was handed on: delivered, already known, possibly delivered,
/// or quarantined (each then has another keeper). One whose attempt failed with an error before
/// any hand-over is not, so its record keeps it (#2566 review rounds 15-17).
fn deliver_orphans(
    state: &Path,
    this_host: &str,
    doc: &Value,
    why_prefix: &str,
) -> Vec<(Value, bool)> {
    let id = doc["id"].as_str().unwrap_or("?");
    let mut results = Vec::new();
    for mut orphan in doc["orphans"].as_array().cloned().unwrap_or_default() {
        let index = orphan["index"].as_u64().unwrap_or(0);
        let why = orphan["why"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| {
                if why_prefix.is_empty() {
                    format!("orphan body part {index} of {id}")
                } else {
                    format!("orphan body part {index} of {id}, {why_prefix}")
                }
            });
        orphan["why"] = json!(why);
        let attempt = unverified_part(
            state,
            this_host,
            doc["route"].as_str().unwrap_or_default(),
            doc["peer_sender"].as_str().unwrap_or_default(),
            doc["channel"].as_str().unwrap_or_default(),
            id,
            orphan["text"].as_str().unwrap_or_default(),
            &why,
            OnRefusal::Quarantine,
        );
        results.push((orphan, attempt.is_ok()));
    }
    results
}

// ---------------------------------------------------------------------------------------------
// Receiver: arrivals

/// A chunked envelope (its first post) arrived from an admitted poster.
#[allow(clippy::too_many_arguments)]
pub(super) fn chunk_envelope_in(
    state: &Path,
    this_host: &str,
    route: &str,
    peer_sender: &str,
    channel: &str,
    thread: &str,
    text: &str,
    envelope: &Value,
    declaration: &crate::model::Declaration,
) -> DataResult<RelayInResult> {
    // An unconfirmed poster's chunked post takes the usual stranger path, never assembly state.
    if !is_confirmed_sender(state, peer_sender, route, channel) {
        return relay_in_envelope(
            state,
            this_host,
            route,
            peer_sender,
            channel,
            thread,
            text,
            envelope,
            declaration,
            None,
        );
    }
    let id = envelope["id"].as_str().unwrap_or_default().to_string();
    let parts = envelope["body_parts"].as_u64().unwrap_or(0) as usize;
    let why = if !valid_message_id(&id) {
        Some("a message sent in parts with an invalid message ID".to_string())
    } else if !(2..=MAX_PARTS).contains(&parts) {
        Some(format!(
            "a message claiming {parts} parts (2 to {MAX_PARTS} allowed)"
        ))
    } else if !verify_envelope_parts(envelope) {
        Some("a message sent in parts whose parts list is not signed by its key".to_string())
    } else {
        None
    };
    if let Some(why) = why {
        return unverified(state, this_host, route, peer_sender, channel, text, &why);
    }
    let now = now_unix_ms();
    let held_unverified: bool;
    let mut set_aside = Vec::new();
    {
        let _lock = lock_store(state)?;
        let existing = load_assembly(state, &id);
        let mut keep_bound = None;
        if existing.is_none() {
            let adding = envelope["body"].as_str().map_or(0, str::len);
            (set_aside, keep_bound) = make_room(state, peer_sender, &id, adding);
        }
        let mut doc =
            existing.unwrap_or_else(|| new_assembly(&id, route, peer_sender, channel, now));
        if !doc["envelope"].is_null() {
            if doc["envelope"]["part_sha256"] != envelope["part_sha256"] {
                drop(_lock);
                return unverified(
                    state,
                    this_host,
                    route,
                    peer_sender,
                    channel,
                    text,
                    &format!("a second, different parts list for {id}"),
                );
            }
        } else {
            let mut stored = envelope.clone();
            stored["body"] = json!("");
            doc["envelope"] = stored;
            doc["to_team"] = json!(declaration.team);
            doc["thread"] = json!(thread);
            doc["post_text"] = json!(text);
            // Parts that arrived before their envelope are checked now. One
            // that fails its check stays in the record, with its reason,
            // until it is handed on UNVERIFIED (#2566 review round 17): the
            // record is never saved emptied of a text nothing else keeps.
            let orphans = doc["orphans"].as_array().cloned().unwrap_or_default();
            let mut kept: Vec<Value> = Vec::new();
            for orphan in orphans {
                let index = orphan["index"].as_u64().unwrap_or(0) as usize;
                let part_text = orphan["text"].as_str().unwrap_or_default().to_string();
                match check_part(
                    &doc,
                    index,
                    orphan["of"].as_u64().unwrap_or(0) as usize,
                    &part_text,
                ) {
                    PartCheck::Verified(restored) => {
                        doc["parts"][index.to_string()] = json!(restored);
                    }
                    PartCheck::Duplicate => {}
                    PartCheck::Unverified(why) => {
                        let mut item = orphan.clone();
                        item["why"] = json!(why);
                        kept.push(item);
                    }
                }
            }
            doc["orphans"] = json!(kept);
        }
        let first = envelope["body"].as_str().unwrap_or_default();
        if doc["parts"].get("1").is_none() {
            match part_hash(&doc, 1).and_then(|hash| restore_part(first, &hash)) {
                Some(restored) => doc["parts"]["1"] = json!(restored),
                None => {
                    let item = json!({
                        "index": 1, "of": parts, "text": first, "at": now,
                        "why": format!("part 1 of {id} does not match its signed hash"),
                    });
                    if !doc["orphans"].is_array() {
                        doc["orphans"] = json!([]);
                    }
                    if let Some(list) = doc["orphans"].as_array_mut() {
                        if !list.iter().any(|held| {
                            held["index"] == item["index"] && held["text"] == item["text"]
                        }) {
                            list.push(item);
                        }
                    }
                }
            }
        }
        held_unverified = doc["orphans"]
            .as_array()
            .is_some_and(|list| !list.is_empty())
            && now >= doc["orphan_next_at"].as_i64().unwrap_or(0);
        doc["last_at"] = json!(now);
        if let Some(bound) = keep_bound {
            doc["force_partial"] = json!(bound);
        }
        save_assembly(state, &id, &doc)?;
    }
    for aside in &set_aside {
        deliver_marked(state, this_host, aside, now);
    }
    if held_unverified {
        // First attempt now; a failure stays held for the sweep's retry.
        deliver_and_drop_orphans(state, this_host, &id, "");
    }
    log_event(
        state,
        &json!({"event": "relay-in", "outcome": "parts-envelope-held", "route": route, "id": id, "parts": parts}),
    );
    match progress(state, this_host, &id, now)? {
        Some(delivered) => Ok(delivered),
        None => Ok(result(
            "part-held",
            format!("part 1 of {parts} of {id} held until every part arrives"),
        )),
    }
}

/// A body-part post arrived from an admitted poster.
#[allow(clippy::too_many_arguments)]
pub(super) fn chunk_part_in(
    state: &Path,
    this_host: &str,
    route: &str,
    peer_sender: &str,
    channel: &str,
    text: &str,
    part: &Value,
) -> DataResult<RelayInResult> {
    if !is_confirmed_sender(state, peer_sender, route, channel) {
        let detail = "body-part post from an unconfirmed sender".to_string();
        record_unparseable_stranger(state, route, peer_sender, channel, text, &detail)?;
        return Ok(result(NOT_RECORDED, detail));
    }
    // Every field of a part post is untrusted until it matches a signed parts list.
    let id = part["id"].as_str().unwrap_or_default().to_string();
    let index = part["index"].as_u64().unwrap_or(0) as usize;
    let of = part["of"].as_u64().unwrap_or(0) as usize;
    let part_text = part["text"].as_str().unwrap_or_default().to_string();
    let why = if !valid_message_id(&id) {
        Some("a body part with an invalid message ID".to_string())
    } else if part["text"].as_str().is_none() || part_text.len() > MAX_PART_TEXT_BYTES {
        Some(format!(
            "a body part with no text or over {MAX_PART_TEXT_BYTES} bytes"
        ))
    } else if !(2..=MAX_PARTS).contains(&index) || !(2..=MAX_PARTS).contains(&of) || index > of {
        Some(format!("body part {index} of {of} is out of range"))
    } else {
        None
    };
    if let Some(why) = why {
        return unverified(state, this_host, route, peer_sender, channel, text, &why);
    }
    let now = now_unix_ms();
    let mut set_aside = Vec::new();
    let mut keep_bound = None;
    let outcome = {
        let _lock = lock_store(state)?;
        let existing = load_assembly(state, &id);
        if existing
            .as_ref()
            .is_none_or(|doc| doc["state"] != "complete")
        {
            (set_aside, keep_bound) = make_room(state, peer_sender, &id, part_text.len());
        }
        let mut doc =
            existing.unwrap_or_else(|| new_assembly(&id, route, peer_sender, channel, now));
        let outcome = if doc["envelope"].is_null() {
            let duplicate = doc["orphans"].as_array().is_some_and(|orphans| {
                orphans.iter().any(|orphan| {
                    orphan["index"].as_u64() == Some(index as u64)
                        && orphan["text"].as_str() == Some(part_text.as_str())
                })
            });
            if !duplicate {
                if let Some(orphans) = doc["orphans"].as_array_mut() {
                    orphans.push(json!({"index": index, "of": of, "text": part_text, "at": now}));
                }
            }
            PartCheck::Duplicate
        } else {
            let checked = check_part(&doc, index, of, &part_text);
            if let PartCheck::Verified(restored) = &checked {
                doc["parts"][index.to_string()] = json!(restored);
            }
            checked
        };
        doc["last_at"] = json!(now);
        if let Some(bound) = keep_bound {
            doc["force_partial"] = json!(bound);
        }
        save_assembly(state, &id, &doc)?;
        outcome
    };
    for aside in &set_aside {
        deliver_marked(state, this_host, aside, now);
    }
    if keep_bound.is_some() && !matches!(outcome, PartCheck::Unverified(_)) {
        deliver_marked(state, this_host, &id, now);
    }
    if let PartCheck::Unverified(why) = outcome {
        return unverified_part_kept(
            state,
            this_host,
            route,
            peer_sender,
            channel,
            &id,
            &part_text,
            &why,
        );
    }
    match progress(state, this_host, &id, now)? {
        Some(delivered) => Ok(delivered),
        None => Ok(result(
            "part-held",
            format!("part {index} of {of} of {id} held until every part arrives"),
        )),
    }
}

enum PartCheck {
    /// The part matches its signed hash (after any Slack restoration): its text.
    Verified(String),
    /// A copy of a part already held.
    Duplicate,
    /// Delivered on its own as UNVERIFIED, for this reason.
    Unverified(String),
}

fn check_part(doc: &Value, index: usize, of: usize, text: &str) -> PartCheck {
    let id = doc["id"].as_str().unwrap_or("?");
    let parts = part_count(doc);
    if of != parts || index < 2 || index > parts {
        return PartCheck::Unverified(format!(
            "body part {index} of {of} does not fit the signed list of {parts} parts for {id}"
        ));
    }
    let Some(expected) = part_hash(doc, index) else {
        return PartCheck::Unverified(format!("no signed hash for part {index} of {id}"));
    };
    match (
        restore_part(text, &expected),
        doc["parts"].get(index.to_string()),
    ) {
        (Some(_), Some(_)) => PartCheck::Duplicate,
        (Some(restored), None) => PartCheck::Verified(restored),
        (None, Some(_)) => {
            PartCheck::Unverified(format!("a second, different text for part {index} of {id}"))
        }
        (None, None) => PartCheck::Unverified(format!(
            "part {index} of {id} does not match its signed hash"
        )),
    }
}

// ---------------------------------------------------------------------------------------------
// Receiver: deliveries

/// Parts already handed over (delivered, possibly delivered, handed over with an outcome not
/// reconciled, or dismissed by the owner): excluded from every later late set (#2566 review
/// round 8).
fn recorded_parts(doc: &Value) -> Vec<usize> {
    union_of(
        doc,
        &[
            "delivered_parts",
            "possibly_parts",
            "intent_parts",
            "dismissed_parts",
        ],
    )
}

/// Delivered, possibly delivered and dismissed (never intent): what an intent field is reset to
/// when a set is settled (#2566 review round 11).
fn settled_parts(doc: &Value) -> Vec<usize> {
    union_of(
        doc,
        &["delivered_parts", "possibly_parts", "dismissed_parts"],
    )
}

/// The sorted union of the integer lists in `fields`.
fn union_of(doc: &Value, fields: &[&str]) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    for field in fields {
        for n in ints_of(doc, field) {
            if !out.contains(&n) {
                out.push(n);
            }
        }
    }
    out.sort_unstable();
    out
}

/// Parts handed toward the deliverer whose outcome is unreconciled: intent minus settled.
fn unsettled_parts(doc: &Value) -> Vec<usize> {
    let settled = settled_parts(doc);
    let mut out: Vec<usize> = ints_of(doc, "intent_parts")
        .into_iter()
        .filter(|n| !settled.contains(n))
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Verified parts never handed over (not delivered, possibly delivered, intended or dismissed):
/// refused before typing, or untried.
fn refused_parts(doc: &Value) -> Vec<usize> {
    let recorded = recorded_parts(doc);
    verified_parts(doc)
        .into_iter()
        .filter(|n| !recorded.contains(n))
        .collect()
}

/// The kinds of held late parts the receiving team is told about.
#[derive(Clone, Copy)]
enum Tell {
    /// Handed over with an unprovable outcome: may have been delivered.
    Possibly,
    /// Refused before typing: never typed, retried with backoff.
    Refused,
    /// Handed toward the deliverer, outcome unrecorded, and the deliverer cannot be asked yet.
    Unsettled,
    /// Held orphans (no envelope arrived, or failing their signed hash) whose UNVERIFIED
    /// hand-over keeps failing.
    OrphanRefused,
}

impl Tell {
    fn event(self) -> &'static str {
        match self {
            Tell::Possibly => "possibly-parts-notice",
            Tell::Refused => "late-parts-refused-notice",
            Tell::Unsettled => "late-parts-unsettled-notice",
            Tell::OrphanRefused => "orphan-parts-refused-notice",
        }
    }
    fn slug(self) -> &'static str {
        match self {
            Tell::Possibly => "possibly-parts",
            Tell::Refused => "late-refused",
            Tell::Unsettled => "late-unsettled",
            Tell::OrphanRefused => "orphan-refused",
        }
    }
    /// The assembly field listing the parts already told of this kind.
    fn told_field(self) -> &'static str {
        match self {
            Tell::Possibly => "told_possibly",
            Tell::Refused => "told_refused",
            Tell::Unsettled => "told_unsettled",
            Tell::OrphanRefused => "told_orphan_refused",
        }
    }
    fn reason(self) -> &'static str {
        match self {
            Tell::Possibly => "late body parts may have been delivered; their text is kept in the assembly for reconciliation, never retyped (see agent-teams relay possibly)",
            Tell::Refused => "late body parts were refused before typing (never typed) and are kept for retry with backoff (see agent-teams relay status)",
            Tell::Unsettled => "late body parts were handed toward the deliverer with no recorded outcome, and the deliverer cannot be asked yet; they are kept, never retyped blind, and reconciled once it can answer (see agent-teams relay status)",
            Tell::OrphanRefused => "body parts to be delivered UNVERIFIED (their envelope never arrived, or they fail their signed hash) could not be handed over (an error before delivery); they are kept and retried with backoff, and parked with a notice 7 days after the first part (see agent-teams relay status)",
        }
    }
}

/// Write one notice file into the team's `notices/` (rename into place, no backup copy), unless
/// that name is already there or in `notices-told/`; logs the notice only when it writes it.
/// Returns whether the notice now exists in either place.
pub(super) fn write_notice_file(state: &Path, team: &str, name: &str, notice: &Value) -> bool {
    if !crate::model::valid_team_name(team) {
        // No receiving team is known (an orphan on a route no team
        // serves): the log is the only place to tell.
        crate::sender::log_event(state, notice);
        return true;
    }
    let dir = state.join("teams.d").join(team).join("notices");
    let told_dir = state.join("teams.d").join(team).join("notices-told");
    if dir.join(name).exists() || told_dir.join(name).exists() {
        return true;
    }
    if crate::jsonfile::create_private_dir_all(&dir).is_err() {
        return false;
    }
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    if std::fs::write(&tmp, format!("{notice}\n")).is_ok()
        && std::fs::rename(&tmp, dir.join(name)).is_ok()
    {
        crate::sender::log_event(state, notice);
        return true;
    }
    let _ = std::fs::remove_file(&tmp);
    false
}

/// The team a record's notices go to: its message's team, else (an orphan-only record, whose
/// envelope never arrived) the team serving its route; empty when neither is known.
fn notice_team(state: &Path, doc: &Value) -> String {
    doc["to_team"]
        .as_str()
        .filter(|team| !team.is_empty())
        .map(str::to_string)
        .or_else(|| {
            route_team(
                state,
                doc["route"].as_str().unwrap_or_default(),
                doc["channel"].as_str().unwrap_or_default(),
            )
        })
        .unwrap_or_default()
}

/// Tell the receiving team about held late parts of one kind (#2566 review): each part is told
/// once per kind, whatever set it later appears in (the told parts are recorded in the assembly,
/// read fresh, under the assembly lock every caller holds), so a growing set never repeats a
/// notice for a part already told.
fn tell_parts(state: &Path, doc: &Value, id: &str, kind: Tell, parts: &[usize]) {
    let fresh = load_assembly(state, id);
    let base = fresh.as_ref().unwrap_or(doc);
    let told = ints_of(base, kind.told_field());
    let mut new: Vec<usize> = parts
        .iter()
        .copied()
        .filter(|n| !told.contains(n))
        .collect();
    new.sort_unstable();
    new.dedup();
    if new.is_empty() {
        return;
    }
    let team = notice_team(state, base);
    let team = team.as_str();
    let notice = json!({
        "event": kind.event(), "team": team, "id": id,
        "sender": base["peer_sender"].as_str().unwrap_or("?"),
        "parts": new,
        "reason": kind.reason(),
        "at": format_rfc3339_ms(now_unix_ms()),
    });
    let safe = crate::envelope::delivered_id(&json!({"id": id, "from": {"team": team}}));
    let set_hash = sha256_hex(
        new.iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(",")
            .as_bytes(),
    );
    let name = format!("{safe}-{}-{}.json", kind.slug(), &set_hash[..8]);
    if write_notice_file(state, team, &name, &notice) {
        let _ = mark(state, id, |doc| {
            let mut all = ints_of(doc, kind.told_field());
            for n in &new {
                if !all.contains(n) {
                    all.push(*n);
                }
            }
            all.sort_unstable();
            doc[kind.told_field()] = json!(all);
        });
    }
}

/// The unverified-post key a late-parts hand-over uses for `part_text` (and the unparseable
/// quarantine ID an older build gave the same text).
fn unverified_part_key(id: &str, why: &str, part_text: &str) -> String {
    format!(
        "unverified-{}",
        &sha256_hex(format!("{id}\n{why}\n{part_text}").as_bytes())[..12]
    )
}

/// Why a late-parts hand-over is UNVERIFIED (its first delivery was not accepted).
fn late_unverified_why(id: &str) -> String {
    format!("late parts of {id}, whose first delivery was not accepted")
}

/// The quarantine ID (and unparseable-post key) of `text`.
fn unparseable_key(text: &str) -> String {
    format!(
        "unparseable-{}",
        &sha256_hex(strip_provider_notes(text).as_bytes())[..12]
    )
}

/// Settle intent recorded before a handover whose outcome was never recorded (#2566 review):
/// present at the deliverer (or recorded delivered by the relay) marks delivered, every answer
/// absent releases it for a retry, unknown marks possibly and tells the team. Dismissed parts
/// are never outstanding (#2566 review round 14, MUST A). When the deliverer cannot be asked at
/// all (no declaration, deliverer error) the intent stays, unsettled: never retyped blind,
/// reconciled at a later sweep, and reported as unsettled by expiry and `relay status`.
fn reconcile_intent(state: &Path, doc: &Value, id: &str) -> Value {
    let delivered = ints_of(doc, "delivered_parts");
    let possibly = ints_of(doc, "possibly_parts");
    let dismissed = ints_of(doc, "dismissed_parts");
    let mut outstanding: Vec<usize> = ints_of(doc, "intent_parts")
        .into_iter()
        .filter(|n| !delivered.contains(n) && !possibly.contains(n) && !dismissed.contains(n))
        .collect();
    outstanding.sort_unstable();
    outstanding.dedup();
    if outstanding.is_empty() {
        return doc.clone();
    }
    let Some(declaration) = declaration_for_team(state, doc["to_team"].as_str().unwrap_or(""))
    else {
        return doc.clone();
    };
    let team_dir = state.join("teams.d").join(&declaration.team);
    let ledger_path = crate::ledger::entry_path(
        state,
        &declaration.team,
        &crate::ledger::resolve_local_id(state, &declaration.team, id),
    );
    // The queue the first delivery recorded (#3135): asking the
    // coordinator's queue about a speaker's late parts would answer
    // absent and retype them.
    let Ok((deliverer, _warning)) = deliverer_for_envelope(
        state,
        &declaration,
        &team_dir,
        &ledger_path,
        &doc["envelope"],
    ) else {
        return doc.clone();
    };
    // An UNVERIFIED hand-over went to the team serving the post's route
    // (#2566 review round 15): that deliverer is asked about its key.
    // When the first delivery was not accepted (the UNVERIFIED path) and
    // no such deliverer can be built, nobody can be asked: unsettled.
    let route_deliverer = unverified_deliverer(
        state,
        doc["route"].as_str().unwrap_or_default(),
        doc["channel"].as_str().unwrap_or_default(),
    );
    let first_delivered = crate::ledger::read_entry(
        state,
        &declaration.team,
        &crate::ledger::resolve_local_id(state, &declaration.team, id),
    )
    .is_some_and(|entry| {
        matches!(
            crate::ledger::entry_state(&entry),
            "accepted" | "claimed" | "typing" | "presented" | "delivered" | "possibly_submitted"
        )
    });
    let delivered_id = crate::envelope::delivered_id(&doc["envelope"]);
    let set_hash = sha256_hex(
        outstanding
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(",")
            .as_bytes(),
    );
    // Both key shapes a handover may have used (#2566 review): the
    // verified late-parts key, and the unverified-post key.
    let part_text = joined(doc, &outstanding, false);
    let keys = [
        format!("{delivered_id}-rest-{}", &set_hash[..12]),
        unverified_part_key(id, &late_unverified_why(id), &part_text),
    ];
    // Present when any record proves the hand-over: the deliverer has a
    // key, or the relay recorded the unverified post as delivered.
    // Unknown when the deliverer cannot answer, or the relay's record
    // says only possibly submitted (never promoted to delivered, #2566
    // review round 12). Absent only when every answer says absent.
    // An older build's quarantine entry for the same text, retried by
    // hand, is recorded under its unparseable key: present too.
    let peer = doc["peer_sender"].as_str().unwrap_or_default();
    let (mut present, mut unknown) = match (
        unverified_record(state, &keys[1], peer),
        unverified_record(state, &unparseable_key(&part_text), peer),
    ) {
        (Some(false), _) | (_, Some(false)) => (true, false),
        (Some(true), _) | (_, Some(true)) => (false, true),
        (None, None) => (false, false),
    };
    // The relay's own record answers first; with no record, an
    // UNVERIFIED-path hand-over whose deliverer cannot be built stays
    // unsettled (nobody can say whether it arrived).
    if !present && !unknown && !first_delivered && route_deliverer.is_none() {
        return doc.clone();
    }
    let mut answers = vec![deliverer.contains(&keys[0]), deliverer.contains(&keys[1])];
    if let Some(route_deliverer) = &route_deliverer {
        answers.push(route_deliverer.contains(&keys[1]));
    }
    for answer in answers {
        match answer {
            Some(true) => present = true,
            None => unknown = true,
            Some(false) => {}
        }
    }
    if present {
        let _ = mark(state, id, |doc| {
            let mut all = ints_of(doc, "delivered_parts");
            for n in &outstanding {
                if !all.contains(n) {
                    all.push(*n);
                }
            }
            all.sort_unstable();
            doc["delivered_parts"] = json!(all);
            doc["intent_parts"] = json!(settled_parts(doc));
            doc["rest_attempts"] = json!(0);
            doc["rest_next_at"] = json!(0);
            complete_if_covered(doc);
        });
    } else if unknown {
        let _ = mark(state, id, |doc| {
            let mut all = ints_of(doc, "possibly_parts");
            for n in &outstanding {
                if !all.contains(n) {
                    all.push(*n);
                }
            }
            all.sort_unstable();
            doc["possibly_parts"] = json!(all);
            doc["intent_parts"] = json!(settled_parts(doc));
            doc["rest_attempts"] = json!(0);
            doc["rest_next_at"] = json!(0);
        });
        tell_parts(state, doc, id, Tell::Possibly, &outstanding);
    } else {
        let _ = mark(state, id, |doc| {
            doc["intent_parts"] = json!(settled_parts(doc));
        });
    }
    load_assembly(state, id).unwrap_or_else(|| doc.clone())
}

/// Mark the assembly complete (and clear its texts) when delivered and dismissed parts cover
/// every part and none is possibly delivered (#2566 review round 12: completion by coverage,
/// never by text alone).
fn complete_if_covered(doc: &mut Value) {
    let covered = settled_parts(doc);
    if (1..=part_count(doc)).all(|n| covered.contains(&n))
        && ints_of(doc, "possibly_parts").is_empty()
    {
        doc["state"] = json!("complete");
        clear_texts(doc);
    }
}

/// Expiry and the hard age cap of a partial assembly, decided AFTER reconciliation and any
/// delivery attempt, on the freshly loaded doc, under the assembly lock its caller (progress)
/// holds (#2566 review rounds 12-14). An assembly still holding parts it could not settle
/// (possibly delivered, refused before typing, or unsettled intent) is parked once
/// ASSEMBLY_PARK_MS have passed since its first post: its texts move to a durable file and the
/// team is told. Otherwise, after ASSEMBLY_KEEP_MS idle, one holding nothing is removed, and one
/// still holding parts is kept with each kind told truthfully, once per part.
fn expire_if_due(state: &Path, id: &str, now: i64) {
    // The decision and any removal or park run under the store lock too
    // (#2566 review round 15): a part saved by an arriving post (which
    // holds only the store lock) is either seen here or arrives after
    // the removal, as a new record; it is never removed unseen.
    let held_doc = {
        let Ok(_store) = lock_store(state) else {
            return;
        };
        let Some(doc) = load_assembly(state, id) else {
            return;
        };
        if !matches!(
            doc["state"].as_str(),
            Some("partial") | Some("refused-kept")
        ) {
            return;
        }
        let held = !ints_of(&doc, "possibly_parts").is_empty()
            || !refused_parts(&doc).is_empty()
            || !unsettled_parts(&doc).is_empty()
            || doc["orphans"]
                .as_array()
                .is_some_and(|list| !list.is_empty());
        if held && now - doc["first_at"].as_i64().unwrap_or(now) >= ASSEMBLY_PARK_MS {
            park_assembly(state, &doc, "held 7 days since its first post");
            return;
        }
        if now - doc["last_at"].as_i64().unwrap_or(now) < ASSEMBLY_KEEP_MS {
            return;
        }
        if !held {
            crate::sender::log_event(
                state,
                &json!({"event": "assembly-expired", "id": id, "state": doc["state"]}),
            );
            remove_assembly_locked(state, id);
            return;
        }
        doc
    };
    // Kept: each held kind told truthfully, once per part (tell_parts
    // marks through the store lock, so outside it).
    let possibly = ints_of(&held_doc, "possibly_parts");
    let refused = refused_parts(&held_doc);
    let unsettled = unsettled_parts(&held_doc);
    if !possibly.is_empty() {
        tell_parts(state, &held_doc, id, Tell::Possibly, &possibly);
    }
    if !refused.is_empty() {
        tell_parts(state, &held_doc, id, Tell::Refused, &refused);
    }
    if !unsettled.is_empty() {
        tell_parts(state, &held_doc, id, Tell::Unsettled, &unsettled);
    }
}

/// `relay/parked-parts/`: assemblies parked at the hard age cap or by a poster's bound.
fn parked_dir(state: &Path) -> PathBuf {
    state.join("relay").join("parked-parts")
}

/// How long a parked file is kept, and the most bytes one poster's parked files may hold.
const PARKED_KEEP: std::time::Duration = std::time::Duration::from_secs(30 * 86_400);
const MAX_PARKED_BYTES_PER_POSTER: u64 = 16 * 1024 * 1024;

/// The parked-file name prefix of one poster: its files are pruned against its own cap only.
fn parked_prefix(peer_sender: &str) -> String {
    format!("p{}-", &sha256_hex(peer_sender.as_bytes())[..12])
}

/// Prune parked files (#2566 review rounds 15-16: bounded storage): any older than 30 days (every
/// sweep runs this with no poster, so the promised retention holds with no later park), then, at
/// a park, `peer_sender`'s own oldest while its files together pass 16 MiB, so one poster can
/// never push out another's. Every removal is logged and told to the receiving team.
fn prune_parked(state: &Path, peer_sender: Option<&str>) {
    let Ok(entries) = std::fs::read_dir(parked_dir(state)) else {
        return;
    };
    let prefix = peer_sender.map(parked_prefix);
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            Some((meta.modified().ok()?, meta.len(), entry.path()))
        })
        .collect();
    files.sort();
    let now = std::time::SystemTime::now();
    let mine = |path: &Path| {
        prefix.as_ref().is_some_and(|prefix| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix.as_str()))
        })
    };
    let mut total: u64 = files
        .iter()
        .filter(|(_, _, path)| mine(path))
        .map(|(_, len, _)| len)
        .sum();
    for (modified, len, path) in files {
        let old = now
            .duration_since(modified)
            .is_ok_and(|age| age >= PARKED_KEEP);
        let over = mine(&path) && total > MAX_PARKED_BYTES_PER_POSTER;
        if !old && !over {
            continue;
        }
        let parked: Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null);
        if std::fs::remove_file(&path).is_err() {
            continue;
        }
        if mine(&path) {
            total = total.saturating_sub(len);
        }
        let why = if old {
            "30 days old"
        } else {
            "its poster's parked texts passed 16 MiB"
        };
        // Its message's team, else (a parked orphan record) the team
        // serving its route (#2566 review round 17).
        let team = notice_team(state, &parked);
        let team = team.as_str();
        let id = parked["id"].as_str().unwrap_or("?");
        let notice = json!({
            "event": "parked-parts-pruned-notice", "team": team, "id": id,
            "sender": parked["peer_sender"].as_str().unwrap_or("?"),
            "path": path.to_string_lossy(),
            "reason": format!("the parked texts of a message sent in parts were removed ({why}): {}", path.display()),
            "at": format_rfc3339_ms(now_unix_ms()),
        });
        crate::sender::log_event(state, &notice);
        if crate::model::valid_team_name(team) {
            let name = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("parked");
            write_notice_file(state, team, &format!("{name}-pruned.json"), &notice);
        }
    }
}

/// Park an assembly (#2566 review round 14, SHOULD C): write it, texts included, to
/// `relay/parked-parts/<assembly file stem>-<first_at>.json` (mode 0600), tell the receiving team
/// which parts were delivered, possibly delivered, unsettled, never handed over or missing and
/// where the text is, then remove the assembly and its lock. The parked file is then the only
/// keeper of that text; nothing retries it. The caller holds the assembly lock; nothing here
/// takes the store lock (make_room calls this while holding it). Returns whether it was parked;
/// on any write failure the assembly stays as it was.
fn park_assembly(state: &Path, doc: &Value, why: &str) -> bool {
    let Some(id) = doc["id"].as_str() else {
        return false;
    };
    let stem = assembly_path(state, id)
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or("assembly")
        .to_string();
    let first_at = doc["first_at"].as_i64().unwrap_or(0);
    let peer = doc["peer_sender"].as_str().unwrap_or_default();
    let path = parked_dir(state).join(format!("{}{stem}-{first_at}.json", parked_prefix(peer)));
    prune_parked(state, Some(peer));
    let mut parked = doc.clone();
    parked["parked_at"] = json!(format_rfc3339_ms(now_unix_ms()));
    parked["parked_reason"] = json!(why);
    if crate::jsonfile::create_private_dir_all(&parked_dir(state)).is_err()
        || write_private_json(&path, &parked).is_err()
    {
        return false;
    }
    let verified = verified_parts(doc);
    let missing: Vec<usize> = (1..=part_count(doc))
        .filter(|n| !verified.contains(n))
        .collect();
    let orphans: Vec<u64> = doc["orphans"]
        .as_array()
        .map(|list| list.iter().filter_map(|o| o["index"].as_u64()).collect())
        .unwrap_or_default();
    let team = notice_team(state, doc);
    let team = team.as_str();
    let notice = json!({
        "event": "parts-parked-notice", "team": team, "id": id,
        "orphans": orphans,
        "sender": doc["peer_sender"].as_str().unwrap_or("?"),
        "delivered": ints_of(doc, "delivered_parts"),
        "possibly": ints_of(doc, "possibly_parts"),
        "unsettled": unsettled_parts(doc),
        "never_handed_over": refused_parts(doc),
        "missing": missing,
        "path": path.to_string_lossy(),
        // The reason names the file: the coordinator's watcher shows
        // only this line.
        "reason": format!("a message sent in parts was parked ({why}): every kept part text is in {}, kept 30 days (fewer if this poster's parked texts pass 16 MiB; you are told when it goes); nothing retries it, so read it and ask the sender for anything you still need", path.display()),
        "at": format_rfc3339_ms(now_unix_ms()),
    });
    let safe = crate::envelope::delivered_id(&json!({"id": id, "from": {"team": team}}));
    if !write_notice_file(
        state,
        team,
        &format!("{safe}-parked-{first_at}.json"),
        &notice,
    ) {
        // No notice, no park: the assembly keeps its text (owner rule: never silent).
        let _ = std::fs::remove_file(&path);
        return false;
    }
    remove_assembly_locked(state, id);
    true
}

/// Quarantine entries an older build wrote for this assembly's late parts (#2566 review rounds
/// 14-15, upgrade path), settled under the assembly lock so that one keeper owns each text. The
/// assembly's shape is recorded at its first sweep under this build (`legacy_shape`):
/// - `none` (no `intent_parts` field yet: written before #2566, or by this build): a build
///   before #2566 marked late parts delivered BEFORE handing them over, so the assembly never
///   retries them and the quarantine stays their only keeper, untouched.
/// - `earlier-2566` (`intent_parts` present): an earlier #2566 build, which quarantined text the
///   assembly also kept. At every sweep, each entry from this poster whose reason names this
///   message's late parts is removed and its alarm closed: for a partial assembly when its text
///   is exactly some set of the verified parts (the assembly keeps and retries that text); for a
///   completed one only when every part is recorded delivered or dismissed (otherwise the entry
///   may hold a part's only copy, and stays with the quarantine).
fn settle_legacy_quarantine(state: &Path, doc: &Value, id: &str) -> Value {
    let shape = match doc["legacy_shape"].as_str() {
        Some(shape) => shape.to_string(),
        None => {
            let shape = if doc.get("intent_parts").is_some() {
                "earlier-2566"
            } else {
                "none"
            };
            let _ = mark(state, id, |doc| doc["legacy_shape"] = json!(shape));
            shape.to_string()
        }
    };
    if shape != "earlier-2566" {
        return load_assembly(state, id).unwrap_or_else(|| doc.clone());
    }
    let complete = doc["state"].as_str() == Some("complete");
    // A completed record's texts are cleared, so an entry's text can't be
    // matched; it is settled only when every part is recorded delivered
    // or dismissed. Some earlier builds completed a record while a
    // refused part's only copy was its quarantine entry (the part sat in
    // intent, never delivered): that entry stays with the quarantine.
    let delivered_or_dismissed = union_of(doc, &["delivered_parts", "dismissed_parts"]);
    let every_part_settled = (1..=part_count(doc)).all(|n| delivered_or_dismissed.contains(&n));
    let peer = doc["peer_sender"].as_str().unwrap_or_default();
    let named = format!("late parts of {id},");
    for post in super::quarantined_posts(state) {
        if post["peer_sender"].as_str() != Some(peer)
            || !post["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains(&named))
        {
            continue;
        }
        let (Some(qid), Some(text)) = (post["id"].as_str(), post["post"].as_str()) else {
            continue;
        };
        if (complete && every_part_settled) || match_part_set(doc, text).is_some() {
            let _ = super::settle_quarantined(state, qid, peer, "settled-by-assembly");
        }
    }
    load_assembly(state, id).unwrap_or_else(|| doc.clone())
}

/// Parts of `set` an older build's quarantine entry already put in front of the team through a
/// hand retry (#2566 upgrade path): the relay recorded that text under its unparseable key for
/// this poster. Any assembly: the whole set. An `earlier-2566` assembly (the only shape whose
/// text was also quarantined): the subsets of `set` up to 12 parts, smallest first, else each
/// single part and the whole set, hashing at most 8 MiB of text (subsets past that are not
/// checked). Parts with identical texts join to identical subset texts, so such subsets can't be
/// told apart: a match marks every subset with that text.
fn hand_retried_parts(state: &Path, doc: &Value, set: &[usize]) -> Vec<usize> {
    let peer = doc["peer_sender"].as_str().unwrap_or_default();
    let keys = unverified_record_keys(state, peer);
    if !keys.keys().any(|key| key.starts_with("unparseable-")) {
        return Vec::new();
    }
    let mut candidates: Vec<Vec<usize>> = vec![set.to_vec()];
    if doc["legacy_shape"].as_str() == Some("earlier-2566") {
        if set.len() <= 12 {
            // Smallest subsets first: a hand retry of an older entry most
            // often covered one part, then two, so the hashing cap below
            // is spent where a match is likeliest.
            let mut masks: Vec<u32> = (1u32..(1u32 << set.len()))
                .filter(|mask| (mask.count_ones() as usize) < set.len())
                .collect();
            masks.sort_by_key(|mask| (mask.count_ones(), *mask));
            for mask in masks {
                candidates.push(
                    (0..set.len())
                        .filter(|bit| mask & (1 << bit) != 0)
                        .map(|bit| set[bit])
                        .collect(),
                );
            }
        } else {
            candidates.extend(set.iter().map(|n| vec![*n]));
        }
    }
    let mut found: Vec<usize> = Vec::new();
    let mut hashed = 0usize;
    for subset in candidates {
        let text = joined(doc, &subset, false);
        hashed += text.len();
        if hashed > 8 * 1024 * 1024 {
            break;
        }
        if keys.get(&unparseable_key(&text)) == Some(&false) {
            found.extend(subset);
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// The set of verified parts (in index order) whose texts joined are exactly `text`, if any.
/// Bounded search: gives up (None) after 100 000 steps.
fn match_part_set(doc: &Value, text: &str) -> Option<Vec<usize>> {
    let parts: Vec<(usize, String)> = verified_parts(doc)
        .into_iter()
        .filter_map(|n| {
            doc["parts"][n.to_string()]
                .as_str()
                .filter(|t| !t.is_empty())
                .map(|t| (n, t.to_string()))
        })
        .collect();
    fn walk(
        parts: &[(usize, String)],
        rest: &str,
        chosen: &mut Vec<usize>,
        steps: &mut usize,
    ) -> bool {
        if rest.is_empty() {
            return !chosen.is_empty();
        }
        for (index, (n, part)) in parts.iter().enumerate() {
            *steps += 1;
            if *steps > 100_000 {
                return false;
            }
            if let Some(after) = rest.strip_prefix(part.as_str()) {
                chosen.push(*n);
                if walk(&parts[index + 1..], after, chosen, steps) {
                    return true;
                }
                chosen.pop();
            }
        }
        false
    }
    let mut chosen = Vec::new();
    let mut steps = 0;
    walk(&parts, text, &mut chosen, &mut steps).then_some(chosen)
}

/// The per-assembly sweep lock (#2566 review), shared by progress, the possibly-dismiss
/// command, make_room's parking and the removals, so they can never interleave. The lock counts
/// only while its path still names the locked file: a holder that removed the file
/// ([`remove_assembly_locked`]) leaves the old inode behind, and a process that opened it before
/// the removal gets WouldBlock here instead of a second, private lock.
fn assembly_lock(state: &Path, id: &str) -> std::io::Result<agent_queue::fsio::HeldLock> {
    use std::os::unix::fs::MetadataExt as _;
    let lock_path = lock_path(state, id);
    crate::jsonfile::create_private_dir_all(&assembly_dir(state))?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    use fs2::FileExt as _;
    file.try_lock_exclusive()?;
    // Wrap at once (#2588): explicit unlock on drop, so a child forked
    // by another thread cannot keep this flock held after the sweep.
    // Unregistered, because a second description must still contend.
    let file = agent_queue::fsio::HeldLock::unregistered(file);
    let held = file.metadata()?;
    match std::fs::metadata(&lock_path) {
        Ok(named) if named.ino() == held.ino() && named.dev() == held.dev() => Ok(file),
        _ => Err(std::io::Error::from(std::io::ErrorKind::WouldBlock)),
    }
}

fn progress(
    state: &Path,
    this_host: &str,
    id: &str,
    now: i64,
) -> DataResult<Option<RelayInResult>> {
    // One sweep per assembly at a time (#2566 review): reconcile,
    // delivery and marking hold this file lock together, so a racing
    // relay-in and pump can never both hand a part over.
    let _assembly_lock = match assembly_lock(state, id) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let Some(doc) = load_assembly(state, id) else {
        // No assembly: drop the lock file this call may have created.
        let _ = std::fs::remove_file(lock_path(state, id));
        return Ok(None);
    };
    if doc["envelope"].is_null() {
        return Ok(None);
    }
    let parts = part_count(&doc);
    let verified = verified_parts(&doc);
    let all = verified.len() == parts;
    let forced = doc["force_partial"].as_str().map(str::to_string);
    match doc["state"].as_str().unwrap_or("assembling") {
        "assembling" if all => deliver_whole(state, this_host, doc).map(Some),
        "assembling"
            if forced.is_some()
                || now - doc["first_at"].as_i64().unwrap_or(now) >= PARTIAL_AFTER_MS =>
        {
            deliver_partial(state, this_host, doc, forced.as_deref()).map(Some)
        }
        // An earlier #2566 build's quarantine entries for a completed
        // message are settled too (its parts were all delivered or
        // dismissed by the assembly).
        "complete" => {
            settle_legacy_quarantine(state, &doc, id);
            Ok(None)
        }
        // A legacy refused-kept assembly retries as partial (#2566 round 12).
        "partial" | "refused-kept" => {
            // An older build's quarantine entry for these parts is
            // settled first, so one keeper owns each text.
            let doc = settle_legacy_quarantine(state, &doc, id);
            // Outstanding intent with no recorded result (#2566
            // review): ask the deliverer before anything is lost.
            let doc = reconcile_intent(state, &doc, id);
            if doc["state"].as_str() == Some("complete") {
                return Ok(None);
            }
            let late = refused_parts(&doc);
            let quiet = now - doc["last_at"].as_i64().unwrap_or(now) >= PARTIAL_AFTER_MS;
            let backoff_due = now >= doc["rest_next_at"].as_i64().unwrap_or(0);
            if !late.is_empty() && backoff_due && (all || quiet || forced.is_some()) {
                let attempted = deliver_rest(state, this_host, doc, &late);
                // Expiry follows the attempt, on the reloaded doc.
                expire_if_due(state, id, now);
                attempted.map(Some)
            } else {
                expire_if_due(state, id, now);
                Ok(None)
            }
        }
        _ => Ok(None),
    }
}

fn declaration_for_team(state: &Path, team: &str) -> Option<crate::model::Declaration> {
    load_declarations(state)
        .ok()?
        .into_iter()
        .find(|(name, _, _)| name == team)
        .map(|(_, _, declaration)| declaration)
}

fn joined(doc: &Value, indices: &[usize], missing_line: bool) -> String {
    let parts = part_count(doc);
    let mut body = String::new();
    for index in 1..=parts {
        match doc["parts"].get(index.to_string()).and_then(Value::as_str) {
            Some(text) if indices.contains(&index) => body.push_str(text),
            _ if missing_line => {
                if !body.is_empty() && !body.ends_with('\n') {
                    body.push('\n');
                }
                body.push_str(&format!("[part {index} of {parts} missing]\n"));
            }
            _ => {}
        }
    }
    body
}

fn mark(state: &Path, id: &str, update: impl FnOnce(&mut Value)) -> DataResult<()> {
    let _lock = lock_store(state)?;
    if let Some(mut doc) = load_assembly(state, id) {
        update(&mut doc);
        save_assembly(state, id, &doc)?;
    }
    Ok(())
}

/// Every part verified: the joined body through the usual relay path (signature, tag, ledger).
fn deliver_whole(state: &Path, this_host: &str, doc: Value) -> DataResult<RelayInResult> {
    let id = doc["id"].as_str().unwrap_or_default().to_string();
    let parts = part_count(&doc);
    let all: Vec<usize> = (1..=parts).collect();
    let mut full = doc["envelope"].clone();
    full["body"] = json!(joined(&doc, &all, false));
    strip_chunk_fields(&mut full);
    mark(state, &id, |doc| {
        doc["state"] = json!("complete");
        doc["delivered_parts"] = json!(all);
        clear_texts(doc);
    })?;
    let Some(declaration) = declaration_for_team(state, doc["to_team"].as_str().unwrap_or(""))
    else {
        return Ok(result(
            "ignored-other-team",
            "no local team for this message",
        ));
    };
    log_event(
        state,
        &json!({"event": "relay-in", "outcome": "parts-joined", "id": id, "parts": parts}),
    );
    relay_in_envelope(
        state,
        this_host,
        doc["route"].as_str().unwrap_or_default(),
        doc["peer_sender"].as_str().unwrap_or_default(),
        doc["channel"].as_str().unwrap_or_default(),
        doc["thread"].as_str().unwrap_or_default(),
        doc["post_text"].as_str().unwrap_or_default(),
        &full,
        &declaration,
        None,
    )
}

/// A part still missing: the verified parts through the usual relay path, the first line naming
/// which parts were verified and which are missing.
fn deliver_partial(
    state: &Path,
    this_host: &str,
    doc: Value,
    forced: Option<&str>,
) -> DataResult<RelayInResult> {
    let id = doc["id"].as_str().unwrap_or_default().to_string();
    let parts = part_count(&doc);
    let verified = verified_parts(&doc);
    let missing: Vec<usize> = (1..=parts)
        .filter(|index| !verified.contains(index))
        .collect();
    let mut head = format!(
        "parts {} of {parts} verified; {} missing; reconfirm before acting",
        if verified.is_empty() {
            "none".to_string()
        } else {
            ranges(&verified)
        },
        ranges(&missing)
    );
    if let Some(bound) = forced {
        head = format!("delivered early, its poster reached the bound of {bound}; {head}");
    }
    let mut partial = doc["envelope"].clone();
    partial["body"] = json!(joined(&doc, &verified, true));
    strip_chunk_fields(&mut partial);
    mark(state, &id, |doc| {
        doc["state"] = json!("partial");
        doc["delivered_parts"] = json!(verified);
        if let Some(object) = doc.as_object_mut() {
            object.remove("force_partial");
        }
    })?;
    let Some(declaration) = declaration_for_team(state, doc["to_team"].as_str().unwrap_or(""))
    else {
        return Ok(result(
            "ignored-other-team",
            "no local team for this message",
        ));
    };
    log_event(
        state,
        &json!({"event": "relay-in", "outcome": "parts-partial-delivered", "id": id, "verified": verified, "missing": missing}),
    );
    relay_in_envelope(
        state,
        this_host,
        doc["route"].as_str().unwrap_or_default(),
        doc["peer_sender"].as_str().unwrap_or_default(),
        doc["channel"].as_str().unwrap_or_default(),
        doc["thread"].as_str().unwrap_or_default(),
        doc["post_text"].as_str().unwrap_or_default(),
        &partial,
        &declaration,
        Some(&head),
    )
}

/// After a partial delivery, the parts that came late: a SECOND delivery under its own key,
/// carrying the late parts and the whole-body hash verdict. Proven like the first delivery only
/// when the ledger delivered that one; otherwise it is UNVERIFIED. The intent is recorded only
/// once a hand-over is about to run (a missing team or a deliverer error is a refusal: nothing
/// was handed over), and every refusal releases it, counts the attempt and backs off.
fn deliver_rest(
    state: &Path,
    this_host: &str,
    doc: Value,
    late: &[usize],
) -> DataResult<RelayInResult> {
    let id = doc["id"].as_str().unwrap_or_default().to_string();
    let parts = part_count(&doc);
    let verified = verified_parts(&doc);
    let route = doc["route"].as_str().unwrap_or_default().to_string();
    let peer_sender = doc["peer_sender"].as_str().unwrap_or_default().to_string();
    let channel = doc["channel"].as_str().unwrap_or_default().to_string();
    let verdict = if verified.len() == parts {
        let whole = joined(&doc, &verified, false);
        if Some(sha256_hex(whole.as_bytes()).as_str()) == doc["envelope"]["body_sha256"].as_str() {
            format!("all {parts} parts now verified; the whole body matches its signed hash")
        } else {
            format!("all {parts} parts now verified; the whole body differs from its signed hash")
        }
    } else {
        let missing: Vec<usize> = (1..=parts)
            .filter(|index| !verified.contains(index))
            .collect();
        format!("{} still missing", ranges(&missing))
    };
    let possibly_before = ints_of(&doc, "possibly_parts");
    let possibly_note = if possibly_before.is_empty() {
        String::new()
    } else {
        format!(
            "; part(s) {} possibly delivered (unreconciled)",
            ranges(&possibly_before)
        )
    };
    let head = format!(
        "late parts {} of {parts} of {id}; {verdict}{possibly_note}; reconfirm before acting",
        ranges(late)
    );
    let deferred = |detail: &str| {
        refuse_late(state, &doc, &id, late);
        result(
            "deferred",
            format!(
                "late parts {} of {parts} of {id} not handed over ({detail}); kept for retry",
                ranges(late)
            ),
        )
    };
    let Some(declaration) = declaration_for_team(state, doc["to_team"].as_str().unwrap_or(""))
    else {
        return Ok(deferred("no local team for this message"));
    };
    let first_delivered = crate::ledger::read_entry(
        state,
        &declaration.team,
        &crate::ledger::resolve_local_id(state, &declaration.team, &id),
    )
    .is_some_and(|entry| {
        matches!(
            crate::ledger::entry_state(&entry),
            "accepted" | "claimed" | "typing" | "presented" | "delivered" | "possibly_submitted"
        )
    });
    let body = joined(&doc, late, false);
    if !first_delivered {
        let why = late_unverified_why(&id);
        let key = unverified_part_key(&id, &why, &body);
        // An older build's quarantine entry for some of these parts,
        // retried by hand, already put them in front of the team: they
        // are marked delivered, never typed again; the rest goes at the
        // next sweep.
        let hand = hand_retried_parts(state, &doc, late);
        if !hand.is_empty() {
            mark_late_delivered(state, &id, &hand)?;
            return Ok(result(
                "known",
                format!(
                    "late parts {} of {parts} of {id} were already delivered by a quarantine retry",
                    ranges(&hand)
                ),
            ));
        }
        // Already handed over under this hand-over's own key (a crash
        // after the hand-over, before its mark): settled from the
        // record, never typed again. Possibly submitted stays possibly.
        let recorded = unverified_record(state, &key, &peer_sender);
        match recorded {
            Some(false) => {
                mark_late_delivered(state, &id, late)?;
                return Ok(result(
                    "known",
                    format!(
                        "late parts {} of {parts} of {id} were already delivered as UNVERIFIED",
                        ranges(late)
                    ),
                ));
            }
            Some(true) => {
                mark_late_possibly(state, &doc, &id, late)?;
                return Ok(result(
                    "possibly-delivered",
                    format!(
                        "late parts {} of {parts} of {id} may already have been delivered; recorded as possibly delivered, never retyped",
                        ranges(late)
                    ),
                ));
            }
            None => {}
        }
        mark_intent(state, &id, late)?;
        // The assembly keeps this text and retries it (#2566 review
        // round 14): a refused hand-over is reported, never quarantined,
        // so the text has one keeper. An error keeps the intent: it may
        // come after the hand-over, so the next sweep reconciles it.
        let outcome = unverified_part(
            state,
            this_host,
            &route,
            &peer_sender,
            &channel,
            &id,
            &body,
            &why,
            OnRefusal::Report,
        )?;
        match outcome.outcome.as_str() {
            "accepted" => mark_late_delivered(state, &id, late)?,
            "known" if unverified_record(state, &key, &peer_sender) == Some(true) => {
                mark_late_possibly(state, &doc, &id, late)?
            }
            "known" => mark_late_delivered(state, &id, late)?,
            "possibly-delivered" => mark_late_possibly(state, &doc, &id, late)?,
            outcome if outcome == NOT_RECORDED => refuse_late(state, &doc, &id, late),
            // Any other answer leaves the intent for reconciliation.
            _ => {}
        }
        return Ok(outcome);
    }
    let mut rest = doc["envelope"].clone();
    rest["body"] = json!(body);
    // The reply line and the queue key name the ID this host recorded
    // (#2566 review): a raw peer ID is refused by queue validation.
    let delivered = crate::envelope::delivered_id(&rest);
    // Key from the whole late set (#2566 review): two different sets
    // never share a queue key, so one can never swallow the other.
    let set_hash = sha256_hex(
        late.iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(",")
            .as_bytes(),
    );
    let key = format!("{delivered}-rest-{}", &set_hash[..12]);
    rest["id"] = json!(delivered);
    strip_chunk_fields(&mut rest);
    let team_dir = state.join("teams.d").join(&declaration.team);
    let ledger_path = crate::ledger::entry_path(
        state,
        &declaration.team,
        &crate::ledger::resolve_local_id(state, &declaration.team, &id),
    );
    // Late parts follow the first delivery's recorded queue (#3135),
    // so a speaker's message is finished in the speaker's queue even
    // after a revocation.
    let (deliverer, routing_warning) =
        match deliverer_for_envelope(state, &declaration, &team_dir, &ledger_path, &rest) {
            Ok(routed) => routed,
            Err(error) => return Ok(deferred(format!("no deliverer: {error}").as_str())),
        };
    let rendered = crate::envelope::render_with_headers(
        &rest,
        &format!("relay:{route}"),
        "parts verified against the sender's signed parts list",
        Some(&head),
        routing_warning.as_deref(),
    );
    // A content hash of the rendered text, so the queue's duplicate
    // check can tell this notice from a different set's (#2566 review).
    let notice = json!({
        "id": key, "not_after": format_rfc3339_ms(now_unix_ms() + 86_400_000),
        "topic": "late-body-parts",
        "body_sha256": sha256_hex(rendered.text.as_bytes()),
    });
    // Intent recorded before the hand-over: a crash between the
    // hand-over and its mark never retypes a part (reconcile asks).
    mark_intent(state, &id, late)?;
    let outcome = crate::deliver::handover_sanitized(
        deliverer.as_ref(),
        &key,
        &notice,
        &rendered.text,
        rendered.header_lines,
    );
    log_event(
        state,
        &json!({ "event": "relay-in", "outcome": "parts-rest-delivered", "id": id, "late": late, "handover": format!("{outcome:?}") }),
    );
    match &outcome {
        crate::deliver::Handover::Accepted => {
            mark_late_delivered(state, &id, late)?;
            Ok(result(
                "accepted",
                format!("late parts {} of {parts} of {id} delivered", ranges(late)),
            ))
        }
        // Possibly delivered (#2566 review): recorded as possibly
        // delivered (never retried blind, never in a later late set);
        // the assembly keeps its texts for a human to reconcile.
        crate::deliver::Handover::PossiblySubmitted(_) => {
            mark_late_possibly(state, &doc, &id, late)?;
            Ok(result(
                "possibly-delivered",
                format!(
                    "late parts {} of {parts} of {id} may have been delivered ({outcome:?}); not marked, not retried — reconfirm before acting",
                    ranges(late)
                ),
            ))
        }
        crate::deliver::Handover::Refused(detail) => Ok(deferred(detail.as_str())),
    }
}

/// Record the intent to hand `late` over: settled parts plus `late`.
fn mark_intent(state: &Path, id: &str, late: &[usize]) -> DataResult<()> {
    mark(state, id, |doc| {
        let mut intent = settled_parts(doc);
        for n in late {
            if !intent.contains(n) {
                intent.push(*n);
            }
        }
        intent.sort_unstable();
        doc["intent_parts"] = json!(intent);
    })
}

/// `late` was handed over: delivered, intent settled, the attempt counter and backoff reset
/// (#2566 review round 12), complete when every part is covered.
fn mark_late_delivered(state: &Path, id: &str, late: &[usize]) -> DataResult<()> {
    mark(state, id, |doc| {
        let mut all = ints_of(doc, "delivered_parts");
        for n in late {
            if !all.contains(n) {
                all.push(*n);
            }
        }
        all.sort_unstable();
        doc["delivered_parts"] = json!(all);
        doc["intent_parts"] = json!(settled_parts(doc));
        doc["rest_attempts"] = json!(0);
        doc["rest_next_at"] = json!(0);
        complete_if_covered(doc);
    })
}

/// `late` may have been delivered: possibly (never promoted to delivered, never retyped),
/// intent settled, counter and backoff reset, the team told once per part.
fn mark_late_possibly(state: &Path, doc: &Value, id: &str, late: &[usize]) -> DataResult<()> {
    mark(state, id, |doc| {
        let mut all = ints_of(doc, "possibly_parts");
        for n in late {
            if !all.contains(n) {
                all.push(*n);
            }
        }
        all.sort_unstable();
        doc["possibly_parts"] = json!(all);
        doc["intent_parts"] = json!(settled_parts(doc));
        doc["rest_attempts"] = json!(0);
        doc["rest_next_at"] = json!(0);
    })?;
    tell_parts(state, doc, id, Tell::Possibly, late);
    Ok(())
}

/// `late` was refused before anything was handed over: release the intent, count the attempt,
/// back off (60 s x 2^min(n,5)), and from the third attempt on tell the team once per part
/// (#2566 review rounds 12-14). Never a permanent hold: the retry continues, and the hard age
/// cap parks what is still held.
fn refuse_late(state: &Path, doc: &Value, id: &str, late: &[usize]) {
    let attempts = doc["rest_attempts"].as_u64().unwrap_or(0) + 1;
    let backoff_ms = retry_backoff_ms(attempts);
    let _ = mark(state, id, |doc| {
        doc["intent_parts"] = json!(settled_parts(doc));
        doc["rest_attempts"] = json!(attempts);
        doc["rest_next_at"] = json!(now_unix_ms() + backoff_ms);
    });
    if attempts >= 3 {
        tell_parts(state, doc, id, Tell::Refused, late);
    }
}

/// A completed assembly keeps each part's key (a copy re-offered by a rescan is then a known
/// duplicate) but not its text, so it holds no bytes against the bound.
fn clear_texts(doc: &mut Value) {
    if let Some(parts) = doc["parts"].as_object_mut() {
        for text in parts.values_mut() {
            *text = json!("");
        }
    }
}

fn strip_chunk_fields(envelope: &mut Value) {
    if let Some(object) = envelope.as_object_mut() {
        object.remove("body_parts");
        object.remove("part_sha256");
    }
    if let Some(relay) = envelope.get_mut("relay").and_then(Value::as_object_mut) {
        relay.remove("sig3");
    }
}

/// A post delivered on its own as UNVERIFIED.
fn unverified(
    state: &Path,
    this_host: &str,
    route: &str,
    peer_sender: &str,
    channel: &str,
    text: &str,
    why: &str,
) -> DataResult<RelayInResult> {
    let stripped = strip_provider_notes(text);
    let key = format!("unverified-{}", &sha256_hex(stripped.as_bytes())[..12]);
    deliver_raw_unverified(
        state,
        this_host,
        route,
        peer_sender,
        channel,
        &key,
        why,
        &stripped,
        OnRefusal::Quarantine,
    )
}

/// One part's text with no other keeper, delivered on its own as UNVERIFIED (#2566 review round
/// 16, owner rule: no lossy transport): when the attempt fails with an error before anything was
/// handed over or quarantined, the text is quarantined here (with its alarm), so it is never
/// dropped; only when that also fails is the error returned, after a log line naming it.
#[allow(clippy::too_many_arguments)]
fn unverified_part_kept(
    state: &Path,
    this_host: &str,
    route: &str,
    peer_sender: &str,
    channel: &str,
    id: &str,
    part_text: &str,
    why: &str,
) -> DataResult<RelayInResult> {
    match unverified_part(
        state,
        this_host,
        route,
        peer_sender,
        channel,
        id,
        part_text,
        why,
        OnRefusal::Quarantine,
    ) {
        Ok(outcome) => Ok(outcome),
        Err(error) => {
            let detail = format!("UNVERIFIED relay post ({why}) not handed over: {error}");
            match super::record_unparseable_confirmed(
                state,
                route,
                peer_sender,
                channel,
                part_text,
                &detail,
            ) {
                Ok(qid) => Ok(result(
                    NOT_RECORDED,
                    format!("{detail}; quarantined as {qid} — dismiss with: agent-teams relay quarantine dismiss {qid}"),
                )),
                Err(second) => {
                    log_event(
                        state,
                        &json!({"event": "relay-in", "outcome": "unverified-part-not-kept", "id": id, "why": why, "error": format!("{error}; quarantine: {second}")}),
                    );
                    Err(error)
                }
            }
        }
    }
}

/// One part's text delivered on its own as UNVERIFIED; `on_refusal` says whether a refused
/// hand-over quarantines it (no other keeper) or is only reported (its assembly keeps it).
#[allow(clippy::too_many_arguments)]
fn unverified_part(
    state: &Path,
    this_host: &str,
    route: &str,
    peer_sender: &str,
    channel: &str,
    id: &str,
    part_text: &str,
    why: &str,
    on_refusal: OnRefusal,
) -> DataResult<RelayInResult> {
    let key = unverified_part_key(id, why, part_text);
    deliver_raw_unverified(
        state,
        this_host,
        route,
        peer_sender,
        channel,
        &key,
        why,
        part_text,
        on_refusal,
    )
}

/// Deliver what is due in every assembly (from `relay in` and `pump`): partials of messages
/// with a part PARTIAL_AFTER_MS late, late parts, orphan parts held ASSEMBLY_KEEP_MS with no
/// envelope (as UNVERIFIED), and drop records ASSEMBLY_KEEP_MS past their last activity. Returns
/// how many deliveries ran (a deferral or a refusal is not one).
pub fn deliver_due_assemblies(state: &Path, this_host: &str) -> usize {
    let now = now_unix_ms();
    let mut delivered = 0;
    prune_parked(state, None);
    for doc in all_assemblies(state) {
        let Some(id) = doc["id"].as_str().map(str::to_string) else {
            continue;
        };
        if !valid_message_id(&id) {
            continue;
        }
        if doc["envelope"].is_null() {
            let age = now - doc["first_at"].as_i64().unwrap_or(now);
            let due = now >= doc["orphan_next_at"].as_i64().unwrap_or(0);
            if age >= ASSEMBLY_KEEP_MS && (due || age >= ASSEMBLY_PARK_MS) {
                delivered += deliver_and_drop_orphans(
                    state,
                    this_host,
                    &id,
                    "no signed envelope arrived within 24 hours",
                );
            }
            if age >= ASSEMBLY_PARK_MS {
                park_held_orphans(state, &id);
            }
            continue;
        }
        // Progress decides delivery and (for partials) expiry on its
        // own fresh load under the assembly lock; an error there never
        // falls through to any expiry here (#2566 review).
        // Parts an envelope's arrival found failing their signed hash, whose
        // UNVERIFIED hand-over failed: retried with backoff, parked at the
        // cap (#2566 review round 17).
        if doc["orphans"]
            .as_array()
            .is_some_and(|list| !list.is_empty())
        {
            let age = now - doc["first_at"].as_i64().unwrap_or(now);
            let due = now >= doc["orphan_next_at"].as_i64().unwrap_or(0);
            if due || age >= ASSEMBLY_PARK_MS {
                delivered += deliver_and_drop_orphans(state, this_host, &id, "");
            }
            if age >= ASSEMBLY_PARK_MS {
                park_held_orphans(state, &id);
            }
        }
        match progress(state, this_host, &id, now) {
            Ok(Some(done)) => {
                if done.outcome != "deferred" && done.outcome != NOT_RECORDED {
                    delivered += 1;
                }
                continue;
            }
            Ok(None) => {}
            Err(_) => continue,
        }
        if doc["state"] == "complete"
            && now - doc["last_at"].as_i64().unwrap_or(now) >= ASSEMBLY_KEEP_MS
        {
            let Ok(_held) = assembly_lock(state, &id) else {
                continue;
            };
            // Decided under the store lock too: a re-offered copy saved
            // meanwhile keeps it.
            let Ok(_store) = lock_store(state) else {
                continue;
            };
            match load_assembly(state, &id) {
                Some(fresh)
                    if fresh["state"] == "complete"
                        && now - fresh["last_at"].as_i64().unwrap_or(now) >= ASSEMBLY_KEEP_MS
                        && fresh["orphans"].as_array().is_none_or(Vec::is_empty) =>
                {
                    remove_assembly_locked(state, &id);
                }
                Some(_) => {}
                None => {
                    let _ = std::fs::remove_file(lock_path(state, &id));
                }
            }
        }
    }
    delivered
}

/// Assemblies whose late parts were refused before typing and are in retry backoff (#2566
/// review rounds 12-15), for `relay status`: the message ID, the attempts so far, and the parts
/// never handed over (parts with an unrecorded outcome are listed as unsettled instead).
pub fn refused_parts_summary(state: &Path) -> Vec<(String, u64, Vec<usize>)> {
    all_assemblies(state)
        .iter()
        .filter(|doc| !doc["envelope"].is_null())
        .filter_map(|doc| {
            let attempts = doc["rest_attempts"].as_u64().unwrap_or(0);
            let refused = refused_parts(doc);
            if attempts == 0 || refused.is_empty() || doc["state"].as_str() == Some("complete") {
                None
            } else {
                Some((
                    doc["envelope"]["id"].as_str().unwrap_or("?").to_string(),
                    attempts,
                    refused,
                ))
            }
        })
        .collect()
}

/// Records holding orphans whose UNVERIFIED hand-over failed with an error and is in retry
/// backoff (#2566 review rounds 16-17), for `relay status`: the record's ID, the attempts so far,
/// and the held part numbers. Their envelope never arrived, or they fail their signed hash.
pub fn held_orphans_summary(state: &Path) -> Vec<(String, u64, Vec<usize>)> {
    all_assemblies(state)
        .iter()
        .filter_map(|doc| {
            let attempts = doc["orphan_attempts"].as_u64().unwrap_or(0);
            let orphans: Vec<usize> = doc["orphans"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .filter_map(|orphan| orphan["index"].as_u64().map(|n| n as usize))
                        .collect()
                })
                .unwrap_or_default();
            (attempts > 0 && !orphans.is_empty()).then(|| {
                (
                    doc["id"].as_str().unwrap_or("?").to_string(),
                    attempts,
                    orphans,
                )
            })
        })
        .collect()
}

/// Assemblies holding parts handed toward the deliverer with no recorded outcome (#2566 review
/// round 14, SHOULD D), for `relay status`: kept, never retyped blind, reconciled once the
/// deliverer can be asked.
pub fn unsettled_parts_summary(state: &Path) -> Vec<(String, Vec<usize>)> {
    all_assemblies(state)
        .iter()
        .filter(|doc| doc["state"].as_str() != Some("complete"))
        .filter_map(|doc| {
            let parts = unsettled_parts(doc);
            (!parts.is_empty()).then(|| {
                (
                    doc["envelope"]["id"].as_str().unwrap_or("?").to_string(),
                    parts,
                )
            })
        })
        .collect()
}

/// How many assemblies are parked in `relay/parked-parts/` (for `relay status`).
pub fn parked_assembly_count(state: &Path) -> usize {
    std::fs::read_dir(parked_dir(state))
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
                .count()
        })
        .unwrap_or(0)
}

/// How many assemblies are held, and how many bytes (for `relay status`).
pub fn assembly_summary(state: &Path) -> (usize, usize) {
    let all = all_assemblies(state);
    let bytes = all.iter().map(held_bytes).sum();
    (all.len(), bytes)
}

/// What `relay possibly dismiss` did.
#[derive(Debug, PartialEq, Eq)]
pub enum DismissOutcome {
    /// The possibly-delivered parts are now recorded as dismissed (settled by the owner, never
    /// retyped); their kept texts, by part.
    Dismissed(Vec<(usize, String)>),
    /// The assembly holds no possibly-delivered parts, or there is no assembly for the ID.
    NoneHeld,
    /// A relay sweep holds this assembly at this moment; nothing was changed.
    Busy,
}

/// Resolve one assembly's possibly-delivered parts (#2566 review): return their kept texts for
/// the operator and move them to the dismissed record, which counts as settled (never late,
/// never outstanding, never re-marked), completing the assembly when every part is covered.
/// Takes the sweep lock, and never creates a lock file for an ID with no assembly.
pub fn dismiss_possibly(state: &Path, id: &str) -> DataResult<DismissOutcome> {
    if load_assembly(state, id).is_none() {
        return Ok(DismissOutcome::NoneHeld);
    }
    let _lock = match assembly_lock(state, id) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            return Ok(DismissOutcome::Busy)
        }
        Err(error) => return Err(error.into()),
    };
    let Some(doc) = load_assembly(state, id) else {
        let _ = std::fs::remove_file(lock_path(state, id));
        return Ok(DismissOutcome::NoneHeld);
    };
    let possibly = ints_of(&doc, "possibly_parts");
    if possibly.is_empty() {
        return Ok(DismissOutcome::NoneHeld);
    }
    let texts: Vec<(usize, String)> = possibly
        .iter()
        .map(|index| {
            (
                *index,
                doc["parts"][index.to_string()]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            )
        })
        .collect();
    mark(state, id, |doc| {
        let mut dismissed = ints_of(doc, "dismissed_parts");
        for n in &possibly {
            if !dismissed.contains(n) {
                dismissed.push(*n);
            }
        }
        dismissed.sort_unstable();
        doc["dismissed_parts"] = json!(dismissed);
        doc["possibly_parts"] = json!([]);
        doc["intent_parts"] = json!(settled_parts(doc));
        complete_if_covered(doc);
    })?;
    crate::sender::log_event(
        state,
        &json!({"event": "possibly-parts-dismissed", "id": id, "parts": possibly}),
    );
    Ok(DismissOutcome::Dismissed(texts))
}

fn ints_of(doc: &Value, field: &str) -> Vec<usize> {
    doc[field]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(Value::as_u64)
                .map(|n| n as usize)
                .collect()
        })
        .unwrap_or_default()
}

/// Assemblies holding possibly-delivered parts (#2566 review): the
/// CLI surface for reconciling them (their texts are kept in the
/// assembly until a human resolves them).
pub fn possibly_parts_summary(state: &Path) -> Vec<(String, Vec<usize>)> {
    all_assemblies(state)
        .iter()
        .filter_map(|doc| {
            let parts = ints_of(doc, "possibly_parts");
            if parts.is_empty() {
                None
            } else {
                Some((
                    doc["envelope"]["id"].as_str().unwrap_or("?").to_string(),
                    parts,
                ))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assembly_paths_stay_inside_the_state_dir() {
        // #2566 review SHOULD 5: a raw peer ID with separators can never
        // name a file outside relay/body-parts.
        let state = Path::new("/state");
        for hostile in [
            "../escape",
            "tm-x/../../escape-0123456789abcdef",
            "/abs/path",
        ] {
            let path = assembly_path(state, hostile);
            assert!(
                path.starts_with(assembly_dir(state)),
                "{hostile} -> {path:?}"
            );
            assert!(!path.to_string_lossy().contains(".."), "{path:?}");
        }
        let normal = assembly_path(state, "tm-sim-0123456789abcdef");
        assert!(
            normal.ends_with("tm-sim-0123456789abcdef.json"),
            "{normal:?}"
        );
    }
}

#[cfg(test)]
mod recorded_tests {
    use super::*;

    #[test]
    fn delivered_and_possibly_parts_leave_later_sets() {
        // #2566 round 8: a part handed over in one sweep (delivered or
        // possibly delivered) is never in a later late set.
        let doc = json!({
            "delivered_parts": [3],
            "possibly_parts": [4],
        });
        assert_eq!(recorded_parts(&doc), vec![3, 4]);
        let verified = [3, 4, 5];
        let late: Vec<usize> = verified
            .iter()
            .copied()
            .filter(|index| !recorded_parts(&doc).contains(index))
            .collect();
        assert_eq!(late, vec![5]);
    }
}

/// Shared test fixtures: a state directory with one team (`tools`) and one partial assembly.
#[cfg(test)]
mod fixtures {
    use super::*;

    /// A test state directory, removed when dropped (also after a failed assertion).
    pub(super) struct StateDir(pub(super) PathBuf);

    impl Drop for StateDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl std::ops::Deref for StateDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl AsRef<Path> for StateDir {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    /// `$TMPDIR`, else `test-state/` beside the test binary's profile directory, inside whatever
    /// target directory Cargo uses (never the source tree).
    fn base_dir() -> PathBuf {
        if let Some(dir) = std::env::var_os("TMPDIR") {
            return PathBuf::from(dir);
        }
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent()?.parent().map(|dir| dir.join("test-state")))
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-state"))
    }

    pub(super) const TEXTS: [&str; 3] = ["part-one", "part-two", "part-three"];
    pub(super) const ID: &str = "tm-sim-0123456789abcdef";

    /// Fixture options.
    pub(super) struct Opts {
        /// `hook-inbox` (works), `refused` (its inbox path is a file), `command` (cannot
        /// prove presence), or `broken` (its deliverer cannot be built).
        pub(super) deliverer: &'static str,
        /// Parts in the signed list (2 or 3); parts 1 and 2 are held verified.
        pub(super) parts: usize,
        /// The ledger recorded the first delivery as accepted (else late parts go UNVERIFIED).
        pub(super) first_delivered: bool,
        /// The declaration serves route `relay-x` channel `C1` with poster `UBOT`.
        pub(super) relay_channel: bool,
    }

    impl Default for Opts {
        fn default() -> Self {
            Opts {
                deliverer: "hook-inbox",
                parts: 2,
                first_delivered: true,
                relay_channel: false,
            }
        }
    }

    pub(super) fn fixture(deliverer: &'static str) -> (StateDir, String, Value) {
        fixture_with(Opts {
            deliverer,
            ..Opts::default()
        })
    }

    pub(super) fn fixture_with(opts: Opts) -> (StateDir, String, Value) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static FIXTURE_COUNTER: AtomicU64 = AtomicU64::new(0);
        let state = StateDir(base_dir().join(format!(
            "at-intent-{}-{}-{}",
            std::process::id(),
            now_unix_ms(),
            FIXTURE_COUNTER.fetch_add(1, Ordering::SeqCst)
        )));
        let _ = std::fs::remove_dir_all(&state);
        std::fs::create_dir_all(state.join("teams.d/tools")).unwrap();
        write_declaration(&state, opts.deliverer, "inbox-as-file", opts.relay_channel);
        let id = ID.to_string();
        let body: String = TEXTS[..opts.parts].concat();
        let mut envelope = crate::envelope::build_envelope(
            &id,
            "k",
            "sim",
            "host-a",
            1,
            "harness-ancestry",
            "tools",
            "host-a",
            "info",
            None,
            &[],
            false,
            0,
            4_102_444_800_000,
            None,
            &body,
        );
        envelope["body_parts"] = json!(opts.parts);
        envelope["part_sha256"] = json!(TEXTS[..opts.parts]
            .iter()
            .map(|text| sha256_hex(text.as_bytes()))
            .collect::<Vec<_>>());
        let mut doc = new_assembly(&id, "relay-x", "UBOT", "C1", now_unix_ms());
        doc["to_team"] = json!("tools");
        doc["envelope"] = envelope;
        doc["state"] = json!("partial");
        doc["parts"] = json!({"1": TEXTS[0], "2": TEXTS[1]});
        doc["delivered_parts"] = json!([1]);
        doc["intent_parts"] = json!([1, 2]);
        save_assembly(&state, &id, &doc).unwrap();
        if opts.first_delivered {
            let ledger_dir = state.join("teams.d/tools/ledger");
            std::fs::create_dir_all(&ledger_dir).unwrap();
            std::fs::write(
                ledger_dir.join(format!("{id}.json")),
                serde_json::to_string(&json!({"id": id, "state": "accepted", "body_sha256": doc["envelope"]["body_sha256"]})).unwrap(),
            )
            .unwrap();
        }
        (state, id, doc)
    }

    /// (Re)write the `tools` declaration; a `refused` deliverer's inbox is the FILE `inbox`.
    pub(super) fn write_declaration(
        state: &Path,
        deliverer: &str,
        inbox: &str,
        relay_channel: bool,
    ) {
        let deliverer = match deliverer {
            "hook-inbox" => json!({"kind": "hook-inbox"}),
            "refused" => {
                let file = state.join(inbox);
                std::fs::write(&file, "not a directory").unwrap();
                json!({"kind": "hook-inbox", "inbox_dir": file.to_string_lossy()})
            }
            // An agentctl-queue deliverer with no registry cannot be built.
            "broken" => json!({"kind": "agentctl-queue"}),
            _ => json!({"kind": "command", "argv": ["/nonexistent-parts-deliverer"]}),
        };
        let mut declaration = json!({
            "schema": "agent-teams-declaration/v1",
            "team": "tools",
            "deliverer": deliverer,
            "coordinator": {"designation": "pinned", "harness_identity": {"boot_id": "x", "pid": 1, "starttime_ticks": 1}},
            "accepts_from": [{"sender": "sim", "kinds": ["info"]}],
            "limits": {"max_bytes": 8192, "max_ttl_seconds": 604800},
            "default_ttl_seconds": 7200,
        });
        if relay_channel {
            declaration["relay_channels"] =
                json!([{"route": "relay-x", "channel": "C1", "peers": {"UBOT": "sim@host-a"}}]);
        }
        std::fs::write(
            state.join("teams.d/tools/declaration.json"),
            serde_json::to_string(&declaration).unwrap(),
        )
        .unwrap();
    }

    /// The `refused` fixture's inbox starts accepting: its file is replaced by a directory.
    pub(super) fn fix_inbox(state: &Path) {
        let path = state.join("inbox-as-file");
        let _ = std::fs::remove_file(&path);
        std::fs::create_dir_all(&path).unwrap();
    }

    /// File names in a directory (empty when it does not exist).
    pub(super) fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    /// Items in the default hook inbox.
    pub(super) fn hook_items(state: &Path) -> Vec<String> {
        names_in(&state.join("teams.d/tools/hook-inbox"))
    }

    /// Texts of the items in `dir` (a hook inbox) that contain `needle`.
    pub(super) fn items_with(dir: &Path, needle: &str) -> usize {
        names_in(dir)
            .iter()
            .filter(|name| name.ends_with(".json"))
            .filter(|name| {
                std::fs::read_to_string(dir.join(name)).is_ok_and(|text| text.contains(needle))
            })
            .count()
    }

    /// Notice file names of the `tools` team containing `slug`.
    pub(super) fn notices_with(state: &Path, team: &str, slug: &str) -> Vec<String> {
        names_in(&state.join("teams.d").join(team).join("notices"))
            .into_iter()
            .filter(|name| name.contains(slug) && name.ends_with(".json"))
            .collect()
    }

    /// Open relay alarms.
    pub(super) fn open_alarms(state: &Path) -> usize {
        super::super::alarms(state)
            .iter()
            .filter(|alarm| alarm["state"].as_str() == Some("open"))
            .count()
    }

    /// The UNVERIFIED key a late-parts hand-over of `text` uses (written out, not taken from the
    /// code under test).
    pub(super) fn late_key(text: &str) -> String {
        let why = format!("late parts of {ID}, whose first delivery was not accepted");
        format!(
            "unverified-{}",
            &sha256_hex(format!("{ID}\n{why}\n{text}").as_bytes())[..12]
        )
    }

    /// The quarantine entry an older build wrote for a refused late-parts hand-over of `text`.
    pub(super) fn old_build_quarantine(state: &Path, text: &str) -> String {
        let why = format!("late parts of {ID}, whose first delivery was not accepted");
        super::super::record_unparseable_confirmed(
            state,
            "relay-x",
            "UBOT",
            "C1",
            text,
            &format!("UNVERIFIED relay post ({why}) whose hand-over failed"),
        )
        .unwrap()
    }

    pub(super) fn reload(state: &Path) -> Value {
        load_assembly(state, ID).expect("assembly held")
    }

    pub(super) fn edit(state: &Path, update: impl FnOnce(&mut Value)) {
        let mut doc = reload(state);
        update(&mut doc);
        save_assembly(state, ID, &doc).unwrap();
    }
}

#[cfg(test)]
mod intent_tests {
    use super::fixtures::*;
    use super::*;

    #[test]
    fn kill_after_intent_redelivers_exactly_once() {
        // Intent recorded, nothing handed over: the next sweep hands
        // part 2 over once; the sweep after that hands nothing.
        let (state, id, _doc) = fixture("hook-inbox");
        let now = now_unix_ms();
        progress(&state, "host-a", &id, now).unwrap();
        let items = hook_items(&state);
        assert_eq!(items.len(), 1, "{items:?}");
        let after = load_assembly(&state, &id).unwrap();
        assert_eq!(after["delivered_parts"], json!([1, 2]));
        progress(&state, "host-a", &id, now).unwrap();
        assert_eq!(hook_items(&state).len(), 1, "never twice");
    }

    #[test]
    fn kill_after_handover_marks_present_without_duplicate() {
        // The -rest- item is already in the hook inbox: reconcile marks
        // it delivered and hands nothing new over.
        let (state, id, doc) = fixture("hook-inbox");
        let delivered = crate::envelope::delivered_id(&doc["envelope"]);
        let set_hash = sha256_hex("2".as_bytes());
        let key = format!("{delivered}-rest-{}", &set_hash[..12]);
        let inbox = state.join("teams.d/tools/hook-inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(inbox.join(format!("{key}.json")), "{\"text\":\"x\"}").unwrap();
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        let after = load_assembly(&state, &id).unwrap();
        assert_eq!(after["delivered_parts"], json!([1, 2]));
        assert_eq!(
            after["state"],
            json!("complete"),
            "reconcile completes the assembly: {after}"
        );
        assert_eq!(hook_items(&state).len(), 1, "no duplicate handover");
    }

    #[test]
    fn expiry_with_only_delivered_parts_removes_the_assembly() {
        // MUST1a: proven-delivered parts never keep an assembly alive.
        let (state, id, mut doc) = fixture("hook-inbox");
        doc["intent_parts"] = json!([1, 2]);
        doc["delivered_parts"] = json!([1, 2]);
        doc["possibly_parts"] = json!([]);
        doc["last_at"] = json!(0);
        save_assembly(&state, &id, &doc).unwrap();
        deliver_due_assemblies(&state, "host-a");
        assert!(
            load_assembly(&state, &id).is_none(),
            "expired as an ordinary partial"
        );
    }

    #[test]
    fn status_lists_possibly_and_refused_parts() {
        let (state, id, mut doc) = fixture_with(Opts {
            deliverer: "command",
            parts: 3,
            ..Opts::default()
        });
        doc["parts"]["3"] = json!(TEXTS[2]);
        doc["possibly_parts"] = json!([2]);
        doc["rest_attempts"] = json!(2);
        save_assembly(&state, &id, &doc).unwrap();
        let possibly = possibly_parts_summary(&state);
        assert_eq!(possibly.len(), 1, "{possibly:?}");
        assert_eq!(possibly[0].1, vec![2]);
        let refused = refused_parts_summary(&state);
        assert_eq!(refused, vec![(id.clone(), 2, vec![3])]);
    }

    #[test]
    fn unknown_contains_marks_possibly_and_tells_the_team() {
        // A command deliverer cannot prove presence: possibly + notice.
        let (state, id, _doc) = fixture("command");
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        let after = load_assembly(&state, &id).unwrap();
        assert_eq!(after["possibly_parts"], json!([2]), "{after}");
        let told = notices_with(&state, "tools", "possibly-parts");
        assert_eq!(told.len(), 1, "{told:?}");
        // Expiry with possibly outstanding keeps the assembly.
        let mut aged = after.clone();
        aged["last_at"] = json!(0);
        save_assembly(&state, &id, &aged).unwrap();
        deliver_due_assemblies(&state, "host-a");
        assert!(
            load_assembly(&state, &id).is_some(),
            "kept for reconciliation"
        );
    }

    #[test]
    fn expiry_inside_a_backoff_window_keeps_and_never_delivers() {
        // Inside rest_next_at's window an aged assembly is kept and no
        // attempt runs (the fixture's intent [1,2] is first settled as
        // absent by reconcile). This guards the window only; it passed
        // on the older tips too and does not prove the aged retry
        // (that is aged_assembly_with_backoff_due_retries_and_delivers).
        let (state, id, mut doc) = fixture("refused");
        doc["rest_attempts"] = json!(3);
        doc["rest_next_at"] = json!(now_unix_ms() + 3_600_000);
        doc["last_at"] = json!(0);
        save_assembly(&state, &id, &doc).unwrap();
        deliver_due_assemblies(&state, "host-a");
        let after = load_assembly(&state, &id).expect("kept inside backoff");
        assert_eq!(
            after["rest_attempts"],
            json!(3),
            "no attempt inside the window: {after}"
        );
    }

    #[test]
    fn dismiss_settles_possibly_and_never_retypes() {
        // Dismissed parts count as settled; a later sweep types nothing,
        // and completion clears the texts.
        let (state, id, _doc) = fixture("command");
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        let after = load_assembly(&state, &id).unwrap();
        assert_eq!(after["possibly_parts"], json!([2]), "{after}");
        let texts = match dismiss_possibly(&state, &id).unwrap() {
            DismissOutcome::Dismissed(texts) => texts,
            other => panic!("{other:?}"),
        };
        assert_eq!(texts, vec![(2, "part-two".to_string())]);
        let after = load_assembly(&state, &id).unwrap();
        assert_eq!(after["possibly_parts"], json!([]));
        assert_eq!(after["dismissed_parts"], json!([2]));
        assert_eq!(after["state"], json!("complete"), "{after}");
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        let after = load_assembly(&state, &id).unwrap();
        assert_eq!(
            after["state"],
            json!("complete"),
            "never re-handed: {after}"
        );
    }

    #[test]
    fn refused_attempt_counts_and_backs_off() {
        // A refused sweep counts the attempt and sets a future retry
        // time (the reset after a success is tested in round14_tests).
        let (state, id, _doc) = fixture("refused");
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        let after = load_assembly(&state, &id).unwrap();
        assert_eq!(after["rest_attempts"], json!(1), "{after}");
        assert!(after["rest_next_at"].as_i64().unwrap_or(0) > now_unix_ms());
    }

    #[test]
    fn reconcile_never_completes_an_uncovered_assembly() {
        // 3 parts; {2} was handed over under intent, part 3 arrived
        // later. Reconcile marks {2} only; part 3 is then delivered,
        // never an empty completed body.
        let (state, id, _doc) = fixture_with(Opts {
            parts: 3,
            ..Opts::default()
        });
        edit(&state, |doc| doc["parts"]["3"] = json!(TEXTS[2]));
        let doc = reload(&state);
        let delivered = crate::envelope::delivered_id(&doc["envelope"]);
        let set_hash = sha256_hex("2".as_bytes());
        let key = format!("{delivered}-rest-{}", &set_hash[..12]);
        let inbox = state.join("teams.d/tools/hook-inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(inbox.join(format!("{key}.json")), "{\"text\":\"x\"}").unwrap();
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        let after = load_assembly(&state, &id).unwrap();
        assert_eq!(after["delivered_parts"], json!([1, 2, 3]), "{after}");
        assert_eq!(items_with(&inbox, "part-three"), 1, "part 3 with its text");
    }
}

/// Round-14 review items (#2566 agent-teams-escape-visible), one test per claim.
#[cfg(test)]
mod round14_tests {
    use super::fixtures::*;
    use super::*;

    const HOUR: i64 = 3_600_000;

    fn unverified_refused() -> (StateDir, String, Value) {
        let made = fixture_with(Opts {
            deliverer: "refused",
            first_delivered: false,
            relay_channel: true,
            ..Opts::default()
        });
        edit(&made.0, |doc| {
            doc["intent_parts"] = json!([1]);
            doc["last_at"] = json!(now_unix_ms() - 20 * 60_000);
        });
        made
    }

    /// Count of kept texts dismissed, None when nothing was dismissed.
    fn dismiss_count(state: &Path, id: &str) -> Option<usize> {
        match dismiss_possibly(state, id).unwrap() {
            DismissOutcome::Dismissed(texts) => Some(texts.len()),
            _ => None,
        }
    }

    // MUST A ------------------------------------------------------------------------------

    #[test]
    fn dismissed_part_of_an_incomplete_message_stays_settled() {
        // 3 parts, part 3 never arrives; part 2 possibly delivered, then
        // dismissed. No later sweep may re-mark it, and the aged
        // assembly then holds nothing and is removed.
        let (state, id, _doc) = fixture_with(Opts {
            deliverer: "command",
            parts: 3,
            ..Opts::default()
        });
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        assert_eq!(reload(&state)["possibly_parts"], json!([2]));
        assert_eq!(dismiss_count(&state, &id), Some(1));
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        let after = reload(&state);
        assert_eq!(after["possibly_parts"], json!([]), "re-marked: {after}");
        assert_eq!(after["dismissed_parts"], json!([2]), "{after}");
        assert_eq!(notices_with(&state, "tools", "possibly-parts").len(), 1);
        edit(&state, |doc| doc["last_at"] = json!(0));
        deliver_due_assemblies(&state, "host-a");
        assert!(load_assembly(&state, &id).is_none(), "kept forever");
    }

    // MUST B ------------------------------------------------------------------------------

    #[test]
    fn retried_unverified_late_part_leaves_no_open_alarm() {
        let (state, id, _doc) = unverified_refused();
        let now = now_unix_ms();
        progress(&state, "host-a", &id, now).unwrap();
        fix_inbox(&state);
        progress(&state, "host-a", &id, now + HOUR).unwrap();
        assert_eq!(reload(&state)["delivered_parts"], json!([1, 2]));
        assert_eq!(open_alarms(&state), 0, "{:?}", super::super::alarms(&state));
        assert!(super::super::quarantined_posts(&state).is_empty());
        assert_eq!(items_with(&state.join("inbox-as-file"), "part-two"), 1);
    }

    // MUST A2 -----------------------------------------------------------------------------

    #[test]
    fn manual_quarantine_retry_cannot_type_a_kept_part_twice() {
        let (state, id, _doc) = unverified_refused();
        let now = now_unix_ms();
        progress(&state, "host-a", &id, now).unwrap();
        // The refused text stays with its assembly only.
        assert!(super::super::quarantined_posts(&state).is_empty());
        fix_inbox(&state);
        let _ = super::super::retry_quarantine(&state, "host-a", None).unwrap();
        progress(&state, "host-a", &id, now + HOUR).unwrap();
        let inbox = state.join("inbox-as-file");
        assert_eq!(items_with(&inbox, "part-two"), 1, "{:?}", names_in(&inbox));
    }

    #[test]
    fn growing_late_sets_never_type_a_part_twice() {
        // {2} refused, then {2,3} refused, then {2,3} accepted, then a
        // manual retry of everything: part 2 is typed exactly once.
        let (state, id, _doc) = fixture_with(Opts {
            deliverer: "refused",
            parts: 3,
            first_delivered: false,
            relay_channel: true,
        });
        edit(&state, |doc| {
            doc["intent_parts"] = json!([1]);
            doc["last_at"] = json!(now_unix_ms() - 20 * 60_000);
        });
        let now = now_unix_ms();
        progress(&state, "host-a", &id, now).unwrap();
        edit(&state, |doc| doc["parts"]["3"] = json!(TEXTS[2]));
        progress(&state, "host-a", &id, now + HOUR).unwrap();
        assert_eq!(reload(&state)["rest_attempts"], json!(2));
        fix_inbox(&state);
        // The refused texts stayed with the assembly only.
        assert!(super::super::quarantined_posts(&state).is_empty());
        progress(&state, "host-a", &id, now + 3 * HOUR).unwrap();
        let _ = super::super::retry_quarantine(&state, "host-a", None).unwrap();
        let inbox = state.join("inbox-as-file");
        assert_eq!(items_with(&inbox, "part-two"), 1, "{:?}", names_in(&inbox));
    }

    // MUST1 test ---------------------------------------------------------------------------

    #[test]
    fn aged_assembly_with_backoff_due_retries_and_delivers() {
        // 24 h idle, three refusals behind it, backoff due: the sweep
        // retries part 2 and delivers it once, then completes.
        let (state, _id, _doc) = fixture("hook-inbox");
        edit(&state, |doc| {
            doc["intent_parts"] = json!([1]);
            doc["rest_attempts"] = json!(3);
            doc["rest_next_at"] = json!(now_unix_ms() - 1);
            doc["last_at"] = json!(0);
        });
        deliver_due_assemblies(&state, "host-a");
        let after = reload(&state);
        assert_eq!(after["delivered_parts"], json!([1, 2]), "{after}");
        assert_eq!(after["state"], json!("complete"), "{after}");
        assert_eq!(
            items_with(&state.join("teams.d/tools/hook-inbox"), "part-two"),
            1
        );
    }

    // MUST3 tests --------------------------------------------------------------------------

    #[test]
    fn verified_success_resets_the_attempt_counter() {
        let (state, id, _doc) = fixture("refused");
        edit(&state, |doc| doc["intent_parts"] = json!([1]));
        let now = now_unix_ms();
        progress(&state, "host-a", &id, now).unwrap();
        progress(&state, "host-a", &id, now + HOUR).unwrap();
        assert_eq!(reload(&state)["rest_attempts"], json!(2));
        fix_inbox(&state);
        progress(&state, "host-a", &id, now + 2 * HOUR).unwrap();
        let after = reload(&state);
        assert_eq!(after["delivered_parts"], json!([1, 2]), "{after}");
        assert_eq!(after["rest_attempts"], json!(0), "{after}");
        assert_eq!(after["rest_next_at"], json!(0), "{after}");
    }

    #[test]
    fn unverified_success_resets_the_attempt_counter() {
        let (state, id, _doc) = unverified_refused();
        let now = now_unix_ms();
        progress(&state, "host-a", &id, now).unwrap();
        progress(&state, "host-a", &id, now + HOUR).unwrap();
        assert_eq!(reload(&state)["rest_attempts"], json!(2));
        fix_inbox(&state);
        progress(&state, "host-a", &id, now + 2 * HOUR).unwrap();
        let after = reload(&state);
        assert_eq!(after["delivered_parts"], json!([1, 2]), "{after}");
        assert_eq!(after["rest_attempts"], json!(0), "{after}");
        assert_eq!(after["rest_next_at"], json!(0), "{after}");
    }

    #[test]
    fn reconcile_present_resets_the_attempt_counter() {
        let (state, id, doc) = fixture("hook-inbox");
        edit(&state, |doc| {
            doc["rest_attempts"] = json!(2);
            doc["rest_next_at"] = json!(now_unix_ms() + HOUR);
        });
        let delivered = crate::envelope::delivered_id(&doc["envelope"]);
        let key = format!("{delivered}-rest-{}", &sha256_hex(b"2")[..12]);
        let inbox = state.join("teams.d/tools/hook-inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(inbox.join(format!("{key}.json")), "{\"text\":\"x\"}").unwrap();
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        let after = reload(&state);
        assert_eq!(after["delivered_parts"], json!([1, 2]), "{after}");
        assert_eq!(after["rest_attempts"], json!(0), "{after}");
        assert_eq!(after["rest_next_at"], json!(0), "{after}");
    }

    #[test]
    fn reconcile_possibly_resets_the_attempt_counter() {
        let (state, id, _doc) = fixture("command");
        edit(&state, |doc| {
            doc["rest_attempts"] = json!(2);
            doc["rest_next_at"] = json!(now_unix_ms() + HOUR);
        });
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        let after = reload(&state);
        assert_eq!(after["possibly_parts"], json!([2]), "{after}");
        assert_eq!(after["rest_attempts"], json!(0), "{after}");
        assert_eq!(after["rest_next_at"], json!(0), "{after}");
    }

    #[test]
    fn a_second_refused_set_is_told_after_a_success() {
        // {2} refused three times (told), then delivered; part 3 then
        // arrives and {3} is refused three times: told again, for {3}.
        let (state, id, _doc) = fixture_with(Opts {
            deliverer: "refused",
            parts: 3,
            ..Opts::default()
        });
        edit(&state, |doc| {
            doc["intent_parts"] = json!([1]);
            doc["last_at"] = json!(now_unix_ms() - 20 * 60_000);
        });
        let now = now_unix_ms();
        for hour in 0..3 {
            progress(&state, "host-a", &id, now + hour * HOUR).unwrap();
        }
        assert_eq!(notices_with(&state, "tools", "late-refused").len(), 1);
        fix_inbox(&state);
        progress(&state, "host-a", &id, now + 3 * HOUR).unwrap();
        assert_eq!(reload(&state)["delivered_parts"], json!([1, 2]));
        assert_eq!(reload(&state)["rest_attempts"], json!(0));
        // The deliverer refuses again, from a fresh refusing path.
        write_declaration(&state, "refused", "inbox-as-file-2", false);
        edit(&state, |doc| doc["parts"]["3"] = json!(TEXTS[2]));
        for hour in 4..7 {
            progress(&state, "host-a", &id, now + hour * HOUR).unwrap();
        }
        let told = notices_with(&state, "tools", "late-refused");
        assert_eq!(told.len(), 2, "{told:?}");
        let texts: Vec<String> = told
            .iter()
            .map(|name| {
                std::fs::read_to_string(state.join("teams.d/tools/notices").join(name)).unwrap()
            })
            .collect();
        assert!(
            texts.iter().any(|text| text.contains("\"parts\":[3]")),
            "{texts:?}"
        );
    }

    #[test]
    fn not_recorded_unverified_refusal_backs_off_and_releases_intent() {
        let (state, id, _doc) = unverified_refused();
        let now = now_unix_ms();
        let first = progress(&state, "host-a", &id, now)
            .unwrap()
            .expect("attempted");
        assert_eq!(first.outcome, NOT_RECORDED, "{}", first.detail);
        let after = reload(&state);
        assert_eq!(after["rest_attempts"], json!(1), "{after}");
        assert!(after["rest_next_at"].as_i64().unwrap_or(0) > now, "{after}");
        assert_eq!(
            after["intent_parts"],
            json!([1]),
            "intent released: {after}"
        );
        // Inside the window: no second attempt.
        progress(&state, "host-a", &id, now).unwrap();
        assert_eq!(reload(&state)["rest_attempts"], json!(1));
    }

    #[test]
    fn a_possibly_submitted_record_is_unknown_never_delivered() {
        // The relay recorded the UNVERIFIED hand-over of {2} only as
        // possibly submitted, and the mark was lost: reconcile marks it
        // possibly; nothing is typed and it is never marked delivered.
        let (state, id, _doc) = fixture_with(Opts {
            first_delivered: false,
            ..Opts::default()
        });
        std::fs::create_dir_all(state.join("relay")).unwrap();
        std::fs::write(
            state.join("relay/unparseable-delivered.json"),
            json!({"schema": "agent-teams-unparseable-delivered/v1", "posts": [
                {"key": late_key("part-two"), "peer_sender": "UBOT", "route": "relay-x",
                 "local_team": "tools", "at": format_rfc3339_ms(now_unix_ms()),
                 "possibly_submitted": true}
            ]})
            .to_string(),
        )
        .unwrap();
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        let after = reload(&state);
        assert_eq!(after["possibly_parts"], json!([2]), "{after}");
        assert_eq!(after["delivered_parts"], json!([1]), "{after}");
        assert!(hook_items(&state).is_empty(), "{:?}", hook_items(&state));
    }

    // SHOULD C ------------------------------------------------------------------------------

    #[test]
    fn hard_age_cap_parks_held_texts_with_a_notice() {
        let (state, id, _doc) = fixture("command");
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        assert_eq!(reload(&state)["possibly_parts"], json!([2]));
        edit(&state, |doc| {
            doc["first_at"] = json!(now_unix_ms() - 8 * 24 * HOUR);
            doc["last_at"] = json!(0);
        });
        deliver_due_assemblies(&state, "host-a");
        assert!(load_assembly(&state, &id).is_none(), "held forever");
        let parked = names_in(&state.join("relay/parked-parts"));
        assert_eq!(parked.len(), 1, "{parked:?}");
        let text =
            std::fs::read_to_string(state.join("relay/parked-parts").join(&parked[0])).unwrap();
        assert!(text.contains("part-two"), "{text}");
        let told = notices_with(&state, "tools", "parked");
        assert_eq!(told.len(), 1, "{told:?}");
        let notice =
            std::fs::read_to_string(state.join("teams.d/tools/notices").join(&told[0])).unwrap();
        assert!(notice.contains(&parked[0]), "{notice}");
        assert!(
            !names_in(&state.join("relay/body-parts"))
                .iter()
                .any(|name| name.ends_with(".lock")),
            "{:?}",
            names_in(&state.join("relay/body-parts"))
        );
    }

    #[test]
    fn a_posters_bound_parks_its_oldest_partial() {
        let (state, _id, doc) = fixture("command");
        let base = now_unix_ms() - HOUR;
        let ids: Vec<String> = (0..16)
            .map(|n| format!("tm-sim-{:016x}", 0xaa00 + n))
            .collect();
        for (n, other) in ids.iter().enumerate() {
            let mut copy = doc.clone();
            copy["id"] = json!(other);
            copy["envelope"]["id"] = json!(other);
            copy["first_at"] = json!(base + n as i64);
            save_assembly(&state, other, &copy).unwrap();
        }
        // Exactly 16 partials of this poster are held; a new arrival
        // makes 17, so its oldest must make way.
        remove_assembly(&state, ID);
        let _ = make_room(&state, "UBOT", "tm-sim-ffffffffffffffff", 10);
        assert!(load_assembly(&state, &ids[0]).is_none(), "oldest kept");
        assert!(load_assembly(&state, &ids[1]).is_some(), "only the oldest");
        assert_eq!(names_in(&state.join("relay/parked-parts")).len(), 1);
        assert_eq!(notices_with(&state, "tools", "parked").len(), 1);
    }

    // SHOULD D ------------------------------------------------------------------------------

    #[test]
    fn unsettled_intent_is_told_as_unsettled_never_as_refused() {
        // The declaration is gone, so reconcile cannot ask anyone about
        // intent {2}: after 24 h the team is told it is unsettled.
        let (state, id, _doc) = fixture("hook-inbox");
        edit(&state, |doc| doc["last_at"] = json!(0));
        std::fs::remove_file(state.join("teams.d/tools/declaration.json")).unwrap();
        deliver_due_assemblies(&state, "host-a");
        assert!(load_assembly(&state, &id).is_some(), "kept");
        assert!(
            notices_with(&state, "tools", "late-refused").is_empty(),
            "{:?}",
            names_in(&state.join("teams.d/tools/notices"))
        );
        assert_eq!(notices_with(&state, "tools", "late-unsettled").len(), 1);
        assert_eq!(unsettled_parts_summary(&state), vec![(id.clone(), vec![2])]);
    }

    #[test]
    fn dismiss_while_a_sweep_holds_the_lock_says_busy() {
        let (state, id, _doc) = fixture("command");
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        let held = assembly_lock(&state, &id).unwrap();
        assert_eq!(dismiss_possibly(&state, &id).unwrap(), DismissOutcome::Busy);
        drop(held);
        assert_eq!(reload(&state)["possibly_parts"], json!([2]), "unchanged");
    }

    // NITs ------------------------------------------------------------------------------------

    #[test]
    fn lock_files_never_outlive_their_assembly() {
        let (state, id, _doc) = fixture("hook-inbox");
        // Dismiss of an unknown ID creates no lock file.
        let _ = dismiss_possibly(&state, "tm-sim-fedcba9876543210");
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        edit(&state, |doc| doc["last_at"] = json!(0));
        deliver_due_assemblies(&state, "host-a");
        deliver_due_assemblies(&state, "host-a");
        assert!(load_assembly(&state, &id).is_none());
        let left = names_in(&state.join("relay/body-parts"));
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn a_possibly_part_is_told_once_whatever_set_it_is_in() {
        let (state, id, _doc) = fixture_with(Opts {
            deliverer: "command",
            parts: 3,
            ..Opts::default()
        });
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        edit(&state, |doc| {
            doc["parts"]["3"] = json!(TEXTS[2]);
            doc["intent_parts"] = json!([1, 2, 3]);
        });
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        assert_eq!(reload(&state)["possibly_parts"], json!([2, 3]));
        edit(&state, |doc| doc["last_at"] = json!(0));
        deliver_due_assemblies(&state, "host-a");
        let told = notices_with(&state, "tools", "possibly-parts");
        assert_eq!(told.len(), 2, "part 2 told twice: {told:?}");
        let mut parts: Vec<u64> = Vec::new();
        for name in &told {
            let notice: Value = serde_json::from_str(
                &std::fs::read_to_string(state.join("teams.d/tools/notices").join(name)).unwrap(),
            )
            .unwrap();
            parts.extend(
                notice["parts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(Value::as_u64),
            );
        }
        parts.sort_unstable();
        assert_eq!(parts, vec![2, 3], "each part named once: {told:?}");
    }

    #[test]
    fn a_deferred_retry_is_not_counted_as_a_delivery() {
        let (state, _id, _doc) = fixture("refused");
        edit(&state, |doc| doc["intent_parts"] = json!([1]));
        assert_eq!(deliver_due_assemblies(&state, "host-a"), 0);
        assert_eq!(reload(&state)["rest_attempts"], json!(1));
    }

    #[test]
    fn assembly_saves_leave_no_backup_copies() {
        let (state, id, _doc) = fixture("refused");
        let now = now_unix_ms();
        for hour in 0..3 {
            progress(&state, "host-a", &id, now + hour * HOUR).unwrap();
        }
        let left: Vec<String> = names_in(&state.join("relay/body-parts"))
            .into_iter()
            .filter(|name| !name.ends_with(".json") && !name.ends_with(".lock"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn the_unverified_record_keeps_recent_entries_past_1024() {
        let (state, _id, _doc) = fixture_with(Opts {
            relay_channel: true,
            ..Opts::default()
        });
        let at = format_rfc3339_ms(now_unix_ms());
        let posts: Vec<Value> = (0..1100)
            .map(|n| json!({"key": format!("unverified-k{n}"), "peer_sender": "UBOT", "at": at}))
            .collect();
        std::fs::create_dir_all(state.join("relay")).unwrap();
        std::fs::write(
            state.join("relay/unparseable-delivered.json"),
            json!({"schema": "agent-teams-unparseable-delivered/v1", "posts": posts}).to_string(),
        )
        .unwrap();
        let out = unverified(
            &state,
            "host-a",
            "relay-x",
            "UBOT",
            "C1",
            "a fresh post",
            "test",
        )
        .unwrap();
        assert_eq!(out.outcome, "accepted", "{}", out.detail);
        let doc: Value = serde_json::from_str(
            &std::fs::read_to_string(state.join("relay/unparseable-delivered.json")).unwrap(),
        )
        .unwrap();
        let keys: Vec<&str> = doc["posts"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|post| post["key"].as_str())
            .collect();
        assert!(
            keys.contains(&"unverified-k0"),
            "a recent record was pruned"
        );
        assert_eq!(keys.len(), 1101);
    }

    // Upgrade path (coordb condition 2) ----------------------------------------------------

    #[test]
    fn a_pre_2566_quarantine_entry_stays_owned_by_the_quarantine() {
        // The old shape: part 2 marked delivered BEFORE its refused
        // hand-over, the text quarantined with an open alarm, no intent
        // field. The sweep never types it; the owner's retry types it
        // once and closes the alarm.
        let (state, id, _doc) = fixture_with(Opts {
            first_delivered: false,
            relay_channel: true,
            ..Opts::default()
        });
        edit(&state, |doc| {
            doc["delivered_parts"] = json!([1, 2]);
            if let Some(object) = doc.as_object_mut() {
                object.remove("intent_parts");
            }
            doc["last_at"] = json!(now_unix_ms() - 20 * 60_000);
        });
        old_build_quarantine(&state, "part-two");
        assert_eq!(open_alarms(&state), 1);
        progress(&state, "host-a", &id, now_unix_ms() + HOUR).unwrap();
        let inbox = state.join("teams.d/tools/hook-inbox");
        assert_eq!(items_with(&inbox, "part-two"), 0, "the sweep typed it");
        assert_eq!(super::super::quarantined_posts(&state).len(), 1);
        let _ = super::super::retry_quarantine(&state, "host-a", None).unwrap();
        assert_eq!(items_with(&inbox, "part-two"), 1);
        assert_eq!(open_alarms(&state), 0, "{:?}", super::super::alarms(&state));
        progress(&state, "host-a", &id, now_unix_ms() + 2 * HOUR).unwrap();
        assert_eq!(items_with(&inbox, "part-two"), 1);
    }

    #[test]
    fn an_earlier_2566_quarantine_entry_is_settled_by_the_first_sweep() {
        // The earlier-branch shape: the assembly still keeps part 2 for
        // retry AND a quarantine entry holds it with an open alarm.
        let (state, id, _doc) = fixture_with(Opts {
            first_delivered: false,
            relay_channel: true,
            ..Opts::default()
        });
        edit(&state, |doc| {
            doc["intent_parts"] = json!([1]);
            doc["rest_attempts"] = json!(1);
            doc["rest_next_at"] = json!(0);
            doc["last_at"] = json!(now_unix_ms() - 20 * 60_000);
        });
        old_build_quarantine(&state, "part-two");
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        let _ = super::super::retry_quarantine(&state, "host-a", None).unwrap();
        let inbox = state.join("teams.d/tools/hook-inbox");
        assert_eq!(items_with(&inbox, "part-two"), 1, "{:?}", names_in(&inbox));
        assert_eq!(open_alarms(&state), 0, "{:?}", super::super::alarms(&state));
        assert!(super::super::quarantined_posts(&state).is_empty());
        assert_eq!(reload(&state)["delivered_parts"], json!([1, 2]));
    }

    #[test]
    fn earlier_2566_entries_for_growing_sets_never_type_a_part_twice() {
        let (state, id, _doc) = fixture_with(Opts {
            parts: 3,
            first_delivered: false,
            relay_channel: true,
            ..Opts::default()
        });
        edit(&state, |doc| {
            doc["parts"]["3"] = json!(TEXTS[2]);
            doc["intent_parts"] = json!([1]);
            doc["rest_attempts"] = json!(2);
            doc["rest_next_at"] = json!(0);
        });
        old_build_quarantine(&state, "part-two");
        old_build_quarantine(&state, "part-twopart-three");
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        let _ = super::super::retry_quarantine(&state, "host-a", None).unwrap();
        let inbox = state.join("teams.d/tools/hook-inbox");
        assert_eq!(items_with(&inbox, "part-two"), 1, "{:?}", names_in(&inbox));
        assert_eq!(open_alarms(&state), 0);
    }

    #[test]
    fn a_kept_set_already_retried_by_hand_is_never_typed_again() {
        // An older build's entry for {2} was retried by hand before this
        // build ran (the relay recorded its unparseable key, the entry
        // is gone): the sweep marks {2} delivered without typing it.
        let (state, id, _doc) = fixture_with(Opts {
            first_delivered: false,
            relay_channel: true,
            ..Opts::default()
        });
        edit(&state, |doc| {
            doc["intent_parts"] = json!([1]);
            doc["last_at"] = json!(now_unix_ms() - 20 * 60_000);
        });
        let key = format!(
            "unparseable-{}",
            &sha256_hex(strip_provider_notes("part-two").as_bytes())[..12]
        );
        std::fs::create_dir_all(state.join("relay")).unwrap();
        std::fs::write(
            state.join("relay/unparseable-delivered.json"),
            json!({"schema": "agent-teams-unparseable-delivered/v1", "posts": [
                {"key": key, "peer_sender": "UBOT", "route": "relay-x", "local_team": "tools",
                 "at": format_rfc3339_ms(now_unix_ms())}
            ]})
            .to_string(),
        )
        .unwrap();
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        assert!(hook_items(&state).is_empty(), "{:?}", hook_items(&state));
        assert_eq!(reload(&state)["delivered_parts"], json!([1, 2]));
    }

    // Round 15 (cold review of c2e6a0040) -------------------------------------------------

    #[test]
    fn a_manual_retry_right_after_the_upgrade_types_each_part_once() {
        // An earlier #2566 build left Q("part-two") with an open alarm
        // while the assembly also keeps part 2; the owner's first
        // action under this build is a manual retry (no sweep before).
        let (state, _id, _doc) = fixture_with(Opts {
            first_delivered: false,
            relay_channel: true,
            ..Opts::default()
        });
        edit(&state, |doc| {
            doc["intent_parts"] = json!([1]);
            doc["rest_attempts"] = json!(1);
            doc["rest_next_at"] = json!(0);
            doc["last_at"] = json!(now_unix_ms() - 20 * 60_000);
        });
        old_build_quarantine(&state, "part-two");
        let _ = super::super::retry_quarantine(&state, "host-a", None).unwrap();
        let inbox = state.join("teams.d/tools/hook-inbox");
        assert_eq!(items_with(&inbox, "part-two"), 1, "{:?}", names_in(&inbox));
        assert_eq!(open_alarms(&state), 0, "{:?}", super::super::alarms(&state));
        assert!(super::super::quarantined_posts(&state).is_empty());
    }

    #[test]
    fn a_smaller_set_retried_by_hand_before_the_upgrade_is_not_retyped() {
        // An earlier #2566 build quarantined {2}; it was retried by hand
        // (recorded under its unparseable key, entry gone); the
        // assembly now holds {2,3} late: only part 3 is typed.
        let (state, id, _doc) = fixture_with(Opts {
            parts: 3,
            first_delivered: false,
            relay_channel: true,
            ..Opts::default()
        });
        edit(&state, |doc| {
            doc["parts"]["3"] = json!(TEXTS[2]);
            doc["intent_parts"] = json!([1]);
        });
        let key = format!(
            "unparseable-{}",
            &sha256_hex(strip_provider_notes("part-two").as_bytes())[..12]
        );
        std::fs::create_dir_all(state.join("relay")).unwrap();
        std::fs::write(
            state.join("relay/unparseable-delivered.json"),
            json!({"schema": "agent-teams-unparseable-delivered/v1", "posts": [
                {"key": key, "peer_sender": "UBOT", "route": "relay-x", "local_team": "tools",
                 "at": format_rfc3339_ms(now_unix_ms())}
            ]})
            .to_string(),
        )
        .unwrap();
        let now = now_unix_ms();
        progress(&state, "host-a", &id, now).unwrap();
        progress(&state, "host-a", &id, now + HOUR).unwrap();
        let inbox = state.join("teams.d/tools/hook-inbox");
        assert_eq!(items_with(&inbox, "part-two"), 0, "{:?}", names_in(&inbox));
        assert_eq!(
            items_with(&inbox, "part-three"),
            1,
            "{:?}",
            names_in(&inbox)
        );
        assert_eq!(reload(&state)["delivered_parts"], json!([1, 2, 3]));
    }

    #[test]
    fn an_older_builds_entry_for_a_completed_message_is_settled() {
        // Under an earlier #2566 build: {2} refused and quarantined, then
        // {2,3} delivered and the message completed. The leftover entry
        // must not stay alarmed or be typed again by a retry.
        let (state, id, _doc) = fixture_with(Opts {
            parts: 3,
            first_delivered: false,
            relay_channel: true,
            ..Opts::default()
        });
        old_build_quarantine(&state, "part-two");
        edit(&state, |doc| {
            doc["state"] = json!("complete");
            doc["delivered_parts"] = json!([1, 2, 3]);
            doc["intent_parts"] = json!([1, 2, 3]);
            doc["parts"] = json!({"1": "", "2": "", "3": ""});
        });
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        assert_eq!(open_alarms(&state), 0, "{:?}", super::super::alarms(&state));
        let _ = super::super::retry_quarantine(&state, "host-a", None).unwrap();
        let inbox = state.join("teams.d/tools/hook-inbox");
        assert_eq!(items_with(&inbox, "part-two"), 0, "{:?}", names_in(&inbox));
    }

    #[test]
    fn a_missing_deliverer_on_the_unverified_path_is_a_refusal() {
        // The deliverer cannot be built: nothing is handed over, so the
        // intent is released, the attempt counted and backed off.
        let (state, id, _doc) = fixture_with(Opts {
            deliverer: "broken",
            first_delivered: false,
            relay_channel: true,
            ..Opts::default()
        });
        edit(&state, |doc| {
            doc["intent_parts"] = json!([1]);
            doc["last_at"] = json!(now_unix_ms() - 20 * 60_000);
        });
        let now = now_unix_ms();
        let first = progress(&state, "host-a", &id, now);
        assert!(first.is_ok(), "{:?}", first.err());
        let after = reload(&state);
        assert_eq!(after["intent_parts"], json!([1]), "{after}");
        assert_eq!(after["rest_attempts"], json!(1), "{after}");
        assert!(after["rest_next_at"].as_i64().unwrap_or(0) > now, "{after}");
    }

    #[test]
    fn status_never_calls_unsettled_parts_refused() {
        // Two refusals, then a hand-over whose outcome was never
        // recorded: status lists it as unsettled, not refused.
        let (state, _id, _doc) = fixture("hook-inbox");
        edit(&state, |doc| doc["rest_attempts"] = json!(2));
        std::fs::remove_file(state.join("teams.d/tools/declaration.json")).unwrap();
        assert!(
            refused_parts_summary(&state).is_empty(),
            "{:?}",
            refused_parts_summary(&state)
        );
        assert_eq!(
            unsettled_parts_summary(&state),
            vec![(ID.to_string(), vec![2])]
        );
    }

    #[test]
    fn an_orphan_arriving_during_orphan_delivery_is_kept() {
        // Orphan {2} is delivered after 24 h; orphan {3} was saved after
        // that sweep read the record: {3} stays held, never removed.
        let (state, _id, _doc) = fixture_with(Opts {
            parts: 3,
            relay_channel: true,
            ..Opts::default()
        });
        let id = "tm-sim-00000000000000aa";
        let mut orphan = new_assembly(id, "relay-x", "UBOT", "C1", now_unix_ms() - 25 * HOUR);
        orphan["orphans"] = json!([{"index": 2, "of": 3, "text": "late-two", "at": 0}]);
        save_assembly(&state, id, &orphan).unwrap();
        // The window between deliver_orphans and the removal: an
        // arriving post saves orphan {3} (under the store lock only).
        let held = assembly_lock(&state, id).unwrap();
        let doc = load_assembly(&state, id).unwrap();
        let results = deliver_orphans(&state, "host-a", &doc, "test");
        assert_eq!(results.iter().filter(|(_, handed)| *handed).count(), 1);
        {
            let _store = lock_store(&state).unwrap();
            let mut arrived = load_assembly(&state, id).unwrap();
            arrived["orphans"]
                .as_array_mut()
                .unwrap()
                .push(json!({"index": 3, "of": 3, "text": "late-three", "at": 0}));
            save_assembly(&state, id, &arrived).unwrap();
        }
        drop_delivered_orphans(&state, id, &results);
        drop(held);
        let kept = load_assembly(&state, id).expect("the newer orphan keeps the record");
        assert_eq!(
            kept["orphans"],
            json!([{"index": 3, "of": 3, "text": "late-three", "at": 0}])
        );
    }

    #[test]
    fn old_parked_files_are_pruned_when_another_is_parked() {
        let (state, id, _doc) = fixture("command");
        let dir = state.join("relay/parked-parts");
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("tm-sim-1111111111111111-1.json");
        std::fs::write(&old, "{}").unwrap();
        let file = std::fs::File::options().write(true).open(&old).unwrap();
        file.set_modified(
            std::time::SystemTime::now() - std::time::Duration::from_secs(31 * 86_400),
        )
        .unwrap();
        drop(file);
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        edit(&state, |doc| {
            doc["first_at"] = json!(now_unix_ms() - 8 * 24 * HOUR);
        });
        deliver_due_assemblies(&state, "host-a");
        let left = names_in(&dir);
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(!old.exists(), "{left:?}");
    }

    #[test]
    fn a_completed_record_never_settles_an_entry_holding_an_undelivered_part() {
        // An earlier build completed the record while part 3 was refused
        // (still in intent, never delivered) and its only copy is the
        // quarantine entry: the entry and its alarm stay; the owner's
        // retry types part 3 once and closes the alarm.
        let (state, id, _doc) = fixture_with(Opts {
            parts: 3,
            first_delivered: false,
            relay_channel: true,
            ..Opts::default()
        });
        old_build_quarantine(&state, "part-three");
        edit(&state, |doc| {
            doc["state"] = json!("complete");
            doc["delivered_parts"] = json!([1, 2]);
            doc["intent_parts"] = json!([1, 2, 3]);
            doc["parts"] = json!({"1": "", "2": "", "3": ""});
        });
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        assert_eq!(super::super::quarantined_posts(&state).len(), 1, "removed");
        assert_eq!(open_alarms(&state), 1);
        let _ = super::super::retry_quarantine(&state, "host-a", None).unwrap();
        let inbox = state.join("teams.d/tools/hook-inbox");
        assert_eq!(
            items_with(&inbox, "part-three"),
            1,
            "{:?}",
            names_in(&inbox)
        );
        assert_eq!(open_alarms(&state), 0);
    }

    #[test]
    fn one_posters_parked_files_never_push_out_anothers() {
        let (state, id, _doc) = fixture("command");
        let dir = state.join("relay/parked-parts");
        std::fs::create_dir_all(&dir).unwrap();
        let prefix = |peer: &str| format!("p{}-", &sha256_hex(peer.as_bytes())[..12]);
        // Another poster's file, the oldest of all.
        let other = dir.join(format!(
            "{}tm-other-1111111111111111-1.json",
            prefix("UOTHER")
        ));
        std::fs::write(&other, "{}").unwrap();
        let file = std::fs::File::options().write(true).open(&other).unwrap();
        file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(86_400))
            .unwrap();
        drop(file);
        // This poster's own parked texts, past every cap (sparse).
        let mine = dir.join(format!("{}tm-sim-2222222222222222-2.json", prefix("UBOT")));
        let file = std::fs::File::create(&mine).unwrap();
        file.set_len(65 * 1024 * 1024).unwrap();
        drop(file);
        progress(&state, "host-a", &id, now_unix_ms()).unwrap();
        edit(&state, |doc| {
            doc["first_at"] = json!(now_unix_ms() - 8 * 24 * HOUR);
        });
        deliver_due_assemblies(&state, "host-a");
        assert!(
            other.exists(),
            "another poster's parked file was pushed out"
        );
        assert!(!mine.exists(), "{:?}", names_in(&dir));
        // Its content names no team (a sparse test file), so the removal
        // is told in the log only.
        let log = std::fs::read_to_string(state.join("team-log.jsonl")).unwrap_or_default();
        assert!(
            log.lines()
                .any(|line| line.contains("parked-parts-pruned-notice")
                    && line.contains("tm-sim-2222222222222222-2.json")),
            "{log}"
        );
    }

    /// An orphan-only record on route `relay-x` (no envelope), first part `age_ms` ago.
    fn orphan_record(state: &Path, id: &str, age_ms: i64) {
        let mut orphan = new_assembly(id, "relay-x", "UBOT", "C1", now_unix_ms() - age_ms);
        orphan["orphans"] = json!([{"index": 2, "of": 3, "text": "late-two", "at": 0}]);
        save_assembly(state, id, &orphan).unwrap();
    }

    #[test]
    fn an_orphan_whose_delivery_fails_backs_off_then_tells() {
        // MUST 3 (round 16): the deliverer cannot be built, so the orphan
        // is neither delivered nor quarantined. It stays held, the
        // attempt is counted and backed off, and the third failed
        // attempt tells the route's team.
        let (state, _id, _doc) = fixture_with(Opts {
            deliverer: "broken",
            relay_channel: true,
            ..Opts::default()
        });
        let id = "tm-sim-00000000000000bb";
        orphan_record(&state, id, 25 * HOUR);
        deliver_due_assemblies(&state, "host-a");
        let kept = load_assembly(&state, id).expect("an undelivered orphan was dropped");
        assert_eq!(kept["orphans"].as_array().map(Vec::len), Some(1));
        assert_eq!(kept["orphan_attempts"], json!(1), "{kept}");
        assert!(kept["orphan_next_at"].as_i64().unwrap_or(0) > now_unix_ms());
        // Inside the backoff window (set explicitly, so a slow host cannot
        // outrun it): no attempt.
        let mut doc = load_assembly(&state, id).unwrap();
        doc["orphan_next_at"] = json!(now_unix_ms() + HOUR);
        save_assembly(&state, id, &doc).unwrap();
        deliver_due_assemblies(&state, "host-a");
        assert_eq!(
            load_assembly(&state, id).unwrap()["orphan_attempts"],
            json!(1),
            "retried inside its backoff"
        );
        assert!(notices_with(&state, "tools", "orphan-refused").is_empty());
        for _ in 0..2 {
            let mut doc = load_assembly(&state, id).unwrap();
            doc["orphan_next_at"] = json!(0);
            save_assembly(&state, id, &doc).unwrap();
            deliver_due_assemblies(&state, "host-a");
        }
        assert_eq!(
            load_assembly(&state, id).unwrap()["orphan_attempts"],
            json!(3)
        );
        let told = notices_with(&state, "tools", "orphan-refused");
        assert_eq!(
            told.len(),
            1,
            "{:?}",
            names_in(&state.join("teams.d/tools/notices"))
        );
        assert!(super::super::quarantined_posts(&state).is_empty());
    }

    #[test]
    fn an_orphan_held_7_days_is_parked_with_a_notice() {
        // MUST 3 (round 16): at the cap the orphan's text moves to a
        // parked file and the route's team is told; nothing is dropped.
        let (state, _id, _doc) = fixture_with(Opts {
            deliverer: "broken",
            relay_channel: true,
            ..Opts::default()
        });
        let id = "tm-sim-00000000000000dd";
        orphan_record(&state, id, 8 * 24 * HOUR);
        deliver_due_assemblies(&state, "host-a");
        assert!(load_assembly(&state, id).is_none(), "held forever");
        let parked = names_in(&state.join("relay/parked-parts"));
        assert_eq!(parked.len(), 1, "{parked:?}");
        let text =
            std::fs::read_to_string(state.join("relay/parked-parts").join(&parked[0])).unwrap();
        assert!(text.contains("late-two"), "{text}");
        assert_eq!(notices_with(&state, "tools", "parked").len(), 1);
    }

    /// A chunked envelope for `id` ("part-onepart-two" in 2 parts), signed with the sender key
    /// kept in `state`, and the `tools` declaration.
    fn signed_envelope(state: &Path, id: &str) -> (Value, crate::model::Declaration) {
        let mut envelope = crate::envelope::build_envelope(
            id,
            "k",
            "sim",
            "host-a",
            1,
            "harness-ancestry",
            "tools",
            "host-a",
            "info",
            None,
            &[],
            false,
            0,
            4_102_444_800_000,
            None,
            "part-onepart-two",
        );
        super::super::sign_envelope(state, &mut envelope).unwrap();
        envelope["body"] = json!("part-one");
        envelope["body_parts"] = json!(2);
        envelope["part_sha256"] = json!([sha256_hex(b"part-one"), sha256_hex(b"part-two")]);
        super::super::sign_envelope_parts(state, &mut envelope).unwrap();
        let declaration = crate::proof::load_declarations(state)
            .unwrap()
            .into_iter()
            .find(|(team, _, _)| team == "tools")
            .map(|(_, _, declaration)| declaration)
            .unwrap();
        (envelope, declaration)
    }

    #[test]
    fn an_envelopes_unverified_orphan_survives_a_double_failure() {
        // MUST B (round 17): when the envelope arrives, a held orphan that
        // fails its signed hash must be handed on UNVERIFIED; with the
        // deliverer unbuildable AND the quarantine unwritable, its text
        // stays in the record (never saved emptied), and once the
        // deliverer works a sweep types it exactly once.
        let (state, _id, _doc) = fixture_with(Opts {
            deliverer: "broken",
            relay_channel: true,
            ..Opts::default()
        });
        let id = "tm-sim-00000000000000cc";
        let (envelope, declaration) = signed_envelope(&state, id);
        let mut held = new_assembly(id, "relay-x", "UBOT", "C1", now_unix_ms());
        held["orphans"] = json!([{"index": 2, "of": 2, "text": "forged-two", "at": 0}]);
        save_assembly(&state, id, &held).unwrap();
        // The quarantine cannot be written: its file is a directory.
        std::fs::create_dir_all(state.join("relay/quarantine.json")).unwrap();
        let _ = chunk_envelope_in(
            &state,
            "host-a",
            "relay-x",
            "UBOT",
            "C1",
            "",
            "the first post",
            &envelope,
            &declaration,
        );
        let kept = load_assembly(&state, id).expect("record");
        assert!(
            kept["orphans"]
                .as_array()
                .is_some_and(|list| list.iter().any(|o| o["text"] == "forged-two")),
            "the orphan's text was dropped: {kept}"
        );
        // The deliverer works again; the retry types it once.
        write_declaration(&state, "hook-inbox", "unused", true);
        let mut doc = load_assembly(&state, id).unwrap();
        doc["orphan_next_at"] = json!(0);
        save_assembly(&state, id, &doc).unwrap();
        deliver_due_assemblies(&state, "host-a");
        deliver_due_assemblies(&state, "host-a");
        let inbox = state.join("teams.d/tools/hook-inbox");
        assert_eq!(
            items_with(&inbox, "forged-two"),
            1,
            "{:?}",
            names_in(&inbox)
        );
        let after = load_assembly(&state, id).expect("record");
        assert_eq!(after["orphans"], json!([]), "{after}");
    }

    #[test]
    fn parked_files_age_out_without_a_later_park() {
        // Item 2 (round 16): the promised 30 days hold on a host where
        // nothing else is ever parked: every sweep prunes by age.
        let (state, _id, _doc) = fixture("command");
        let dir = state.join("relay/parked-parts");
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("p000000000000-tm-sim-3333333333333333-3.json");
        std::fs::write(
            &old,
            json!({"id": "tm-sim-3333333333333333", "to_team": "tools", "peer_sender": "UBOT"})
                .to_string(),
        )
        .unwrap();
        let file = std::fs::File::options().write(true).open(&old).unwrap();
        file.set_modified(
            std::time::SystemTime::now() - std::time::Duration::from_secs(31 * 86_400),
        )
        .unwrap();
        drop(file);
        deliver_due_assemblies(&state, "host-a");
        assert!(!old.exists(), "kept past 30 days");
        assert_eq!(notices_with(&state, "tools", "pruned").len(), 1);
    }

    #[test]
    fn a_partial_holding_nothing_makes_room_without_an_alarm() {
        // NIT (round 16): a partial whose verified parts are all delivered
        // holds nothing to tell; making room removes it with a log line,
        // never a parked file and an alarm.
        let (state, _id, doc) = fixture_with(Opts {
            deliverer: "command",
            parts: 3,
            ..Opts::default()
        });
        let base = now_unix_ms() - HOUR;
        let ids: Vec<String> = (0..16)
            .map(|n| format!("tm-sim-{:016x}", 0xbb00 + n))
            .collect();
        for (n, other) in ids.iter().enumerate() {
            let mut copy = doc.clone();
            copy["id"] = json!(other);
            copy["envelope"]["id"] = json!(other);
            copy["first_at"] = json!(base + n as i64);
            copy["delivered_parts"] = json!([1, 2]);
            copy["intent_parts"] = json!([1, 2]);
            save_assembly(&state, other, &copy).unwrap();
        }
        remove_assembly(&state, ID);
        let _ = make_room(&state, "UBOT", "tm-sim-ffffffffffffffff", 10);
        assert!(load_assembly(&state, &ids[0]).is_none(), "oldest kept");
        assert!(names_in(&state.join("relay/parked-parts")).is_empty());
        assert!(notices_with(&state, "tools", "parked").is_empty());
    }

    #[test]
    fn a_fresh_partial_runs_this_builds_record_shape() {
        // NIT (round 16): a record as this build writes it after a partial
        // delivery (no intent_parts yet): recorded as shape "none", a
        // refused UNVERIFIED hand-over leaves no quarantine entry, and the
        // retry delivers part 2 once.
        let (state, id, _doc) = fixture_with(Opts {
            deliverer: "refused",
            first_delivered: false,
            relay_channel: true,
            ..Opts::default()
        });
        edit(&state, |doc| {
            if let Some(object) = doc.as_object_mut() {
                object.remove("intent_parts");
            }
            doc["last_at"] = json!(now_unix_ms() - 20 * 60_000);
        });
        let now = now_unix_ms();
        progress(&state, "host-a", &id, now).unwrap();
        assert_eq!(reload(&state)["legacy_shape"], json!("none"));
        assert!(super::super::quarantined_posts(&state).is_empty());
        fix_inbox(&state);
        progress(&state, "host-a", &id, now + HOUR).unwrap();
        assert_eq!(reload(&state)["delivered_parts"], json!([1, 2]));
        assert_eq!(items_with(&state.join("inbox-as-file"), "part-two"), 1);
        assert_eq!(open_alarms(&state), 0);
    }

    #[test]
    fn a_parked_orphans_removal_is_told_to_the_routes_team() {
        // SHOULD A (round 17): a parked orphan record has no message team;
        // its 30-day removal is told to the team serving its route.
        let (state, _id, _doc) = fixture_with(Opts {
            relay_channel: true,
            ..Opts::default()
        });
        let dir = state.join("relay/parked-parts");
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("p000000000000-tm-sim-4444444444444444-4.json");
        std::fs::write(
            &old,
            json!({"id": "tm-sim-4444444444444444", "to_team": null, "route": "relay-x",
                   "channel": "C1", "peer_sender": "UBOT", "envelope": null,
                   "orphans": [{"index": 2, "of": 3, "text": "late-two"}]})
            .to_string(),
        )
        .unwrap();
        let file = std::fs::File::options().write(true).open(&old).unwrap();
        file.set_modified(
            std::time::SystemTime::now() - std::time::Duration::from_secs(31 * 86_400),
        )
        .unwrap();
        drop(file);
        deliver_due_assemblies(&state, "host-a");
        assert!(!old.exists(), "kept past 30 days");
        assert_eq!(
            notices_with(&state, "tools", "pruned").len(),
            1,
            "{:?}",
            names_in(&state.join("teams.d/tools/notices"))
        );
    }

    #[test]
    fn a_record_write_failure_after_hand_over_never_retypes_an_orphan() {
        // MUST C (round 17): the orphan is handed over, then the relay's
        // record write fails. It was typed: the record must not keep it
        // for a retry that would type it again.
        let (state, _id, _doc) = fixture_with(Opts {
            relay_channel: true,
            ..Opts::default()
        });
        let id = "tm-sim-00000000000000ee";
        orphan_record(&state, id, 25 * HOUR);
        std::fs::create_dir_all(state.join("relay/unparseable-delivered.json")).unwrap();
        deliver_due_assemblies(&state, "host-a");
        if let Some(mut doc) = load_assembly(&state, id) {
            doc["orphan_next_at"] = json!(0);
            save_assembly(&state, id, &doc).unwrap();
        }
        deliver_due_assemblies(&state, "host-a");
        let inbox = state.join("teams.d/tools/hook-inbox");
        assert_eq!(items_with(&inbox, "late-two"), 1, "{:?}", names_in(&inbox));
        assert!(load_assembly(&state, id).is_none(), "kept after hand-over");
    }

    #[test]
    fn a_record_write_failure_after_hand_over_is_never_quarantined() {
        // MUST C (round 17): a part post delivered UNVERIFIED on arrival is
        // handed over, then the record write fails: never quarantined with
        // an alarm that invites a second typing.
        let (state, _id, _doc) = fixture_with(Opts {
            relay_channel: true,
            ..Opts::default()
        });
        std::fs::create_dir_all(state.join("relay/unparseable-delivered.json")).unwrap();
        let part = json!({"schema": BODY_PART_SCHEMA, "id": ID, "index": 2, "of": 2,
                          "text": "a different part two"});
        let out = chunk_part_in(&state, "host-a", "relay-x", "UBOT", "C1", "post", &part);
        assert!(out.is_ok(), "{:?}", out.err());
        let inbox = state.join("teams.d/tools/hook-inbox");
        assert_eq!(items_with(&inbox, "a different part two"), 1);
        assert!(
            super::super::quarantined_posts(&state).is_empty(),
            "{:?}",
            super::super::quarantined_posts(&state)
        );
        assert_eq!(open_alarms(&state), 0);
    }

    #[test]
    fn relay_status_lists_held_orphans_on_their_own_line() {
        // SHOULD D (round 17): orphans in retry backoff are not "late parts
        // refused before typing".
        let (state, _id, _doc) = fixture_with(Opts {
            relay_channel: true,
            ..Opts::default()
        });
        let id = "tm-sim-00000000000000ff";
        orphan_record(&state, id, 25 * HOUR);
        let mut doc = load_assembly(&state, id).unwrap();
        doc["orphan_attempts"] = json!(2);
        save_assembly(&state, id, &doc).unwrap();
        assert!(
            refused_parts_summary(&state)
                .iter()
                .all(|(row, _, _)| row != id),
            "{:?}",
            refused_parts_summary(&state)
        );
        assert_eq!(
            held_orphans_summary(&state),
            vec![(id.to_string(), 2, vec![2])]
        );
    }

    #[test]
    fn a_quarantine_whose_alarm_fails_is_the_only_keeper() {
        // NIT (round 17): the hand-over is refused, the orphan is
        // quarantined, but the alarm cannot be written: the quarantine
        // keeps the text, and the record must not keep it too.
        let (state, _id, _doc) = fixture_with(Opts {
            deliverer: "refused",
            relay_channel: true,
            ..Opts::default()
        });
        let id = "tm-sim-0000000000000a0a";
        orphan_record(&state, id, 25 * HOUR);
        std::fs::create_dir_all(state.join("relay/alarms.json")).unwrap();
        deliver_due_assemblies(&state, "host-a");
        let quarantined = super::super::quarantined_posts(&state).len();
        let held = load_assembly(&state, id).is_some();
        assert_eq!((quarantined, held), (1, false), "two keepers or none");
    }

    #[test]
    fn a_quarantine_whose_alarm_fails_tells_the_team() {
        // SHOULD 1 (round 18): the orphan is quarantined but the alarm
        // cannot be written; the receiving team gets a notice instead of
        // a log line only.
        let (state, _id, _doc) = fixture_with(Opts {
            deliverer: "refused",
            relay_channel: true,
            ..Opts::default()
        });
        let id = "tm-sim-0000000000000b0b";
        orphan_record(&state, id, 25 * HOUR);
        std::fs::create_dir_all(state.join("relay/alarms.json")).unwrap();
        deliver_due_assemblies(&state, "host-a");
        assert_eq!(super::super::quarantined_posts(&state).len(), 1);
        let told = notices_with(&state, "tools", "quarantined");
        assert_eq!(
            told.len(),
            1,
            "{:?}",
            names_in(&state.join("teams.d/tools/notices"))
        );
    }

    #[test]
    fn a_part_whose_unverified_delivery_errors_is_quarantined() {
        // SHOULD 3 (round 18): a part post that fails its check on arrival
        // is delivered UNVERIFIED; when that errors before any hand-over
        // (no deliverer), the text is quarantined, never dropped.
        let (state, _id, _doc) = fixture_with(Opts {
            deliverer: "broken",
            relay_channel: true,
            ..Opts::default()
        });
        let part = json!({"schema": BODY_PART_SCHEMA, "id": ID, "index": 2, "of": 2,
                          "text": "a forged part two"});
        let out = chunk_part_in(&state, "host-a", "relay-x", "UBOT", "C1", "post", &part)
            .expect("kept, not an error");
        assert_eq!(out.outcome, NOT_RECORDED, "{}", out.detail);
        let kept: Vec<String> = super::super::quarantined_posts(&state)
            .iter()
            .filter_map(|post| post["post"].as_str().map(str::to_string))
            .collect();
        assert_eq!(kept, vec!["a forged part two".to_string()]);
    }
}
