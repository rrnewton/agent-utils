//! Once-per-entry digest of a queue's `failed/` entries (#903 queue-failed-digest).
//!
//! A delivery cancelled before it was typed, or one whose submission could
//! not be proved, lands in `failed/` as `possibly_submitted` and is never
//! retried. Before this module nothing told the recipient: the message was
//! silently parked. The digest tells the agent, once per entry, that such an
//! entry exists — it never re-delivers the message itself, which could
//! duplicate a submission that did in fact arrive.
//!
//! Composer-evidence false failures (`left the composer without visible
//! submission evidence`, #896) are included but labelled `may have arrived`:
//! for those, the prompt demonstrably left the composer, so the agent very
//! likely saw it. Every other failed entry is labelled
//! `may not have reached you`.
//!
//! One check-and-record works from one snapshot and one plan (#3034
//! failed-digest-state-failures): the entries a digest records shown are
//! exactly the itemised entries its whole lines name, plus the older
//! entries only when their summary line is in the text. Shown state is
//! judged by filing, not by identifier alone, so an identifier filed
//! again after it was shown digests again, and an entry that ages past
//! the window while no digest runs is summarised rather than dropped by
//! a global flag. A present state file a mutator cannot trust is refused
//! with its bytes alone; a damaged failed item stays listed by its
//! filename identifier, because skipping it would hide a failure.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// File (in the queue root, beside the phase directories) recording which
/// failed entries a digest has already named. Keeping it outside `failed/`
/// keeps the digest bookkeeping itself out of the failed listing.
pub const SHOWN_FILE: &str = "failed-digest-shown.json";
/// Prefix of an acknowledgement archive beside `failed/`, dated
/// `failed-archive-<YYYY-MM-DD>/`.
pub const ARCHIVE_PREFIX: &str = "failed-archive-";
/// The digest lock in the queue root.
pub const DIGEST_LOCK: &str = ".failed-digest.lock";
/// Default age window: only filings newer than this are itemised.
/// Older unshown filings are summarised in one line (#3034).
pub const WINDOW_HOURS: f64 = 24.0;
/// Default minimum minutes between two digests for one queue.
pub const MIN_INTERVAL_MINUTES: f64 = 30.0;
/// Identifier prefix of a digest item itself, so it is recognised (and
/// never digested or listed as a failed message) even if a drain rewrote
/// its file without the [`DIGEST_FLAG`] field, unless its record is a raw
/// slash command a caller named that way (#3034).
pub const DIGEST_ID_PREFIX: &str = "failed-digest-";
/// Queue-item flag marking an item that is itself a digest, so a digest that
/// fails is never digested in turn.
pub const DIGEST_FLAG: &str = "failed_digest";
/// How many entries one digest itemises at most before it counts the rest.
pub const MAX_NAMED: usize = 5;
/// Longest first line, in characters, that one digest line carries.
pub const FIRST_LINE_CHARS: usize = 80;
/// Hard bound on one digest's length, in characters.
pub const DIGEST_CHARS: usize = 1_000;
/// The first line a digest is typed under: agentctl's own framing, so a digest typed into a
/// composer is attributable there and flushable with one Enter.
pub const DIGEST_HEADER: &str = "[agentctl failed-digest]";
/// The labels a digest line opens with, as [`FailedEntry::label`] spells them.
const LABELS: [&str; 2] = ["may have arrived", "may not have reached you"];
/// Schema of [`SHOWN_FILE`].
const STATE_SCHEMA: &str = "agentctl-failed-digest/v1";
/// Largest state file read or written (#3034). Generous, because shown
/// identifiers grow legitimately for as long as a queue lives; one bound
/// all the same, so a write can never leave state the reader refuses.
const MAX_STATE_BYTES: u64 = 64 << 20;
/// Largest failed item quoted: a typed prompt caps far below this, and a
/// digest item's own `failed_ids` is the large legitimate case.
const MAX_ITEM_BYTES: u64 = 4 << 20;
/// Largest `.error` sidecar quoted.
const MAX_SIDECAR_BYTES: u64 = 1 << 20;
/// Latest sane Unix time, the end of 9999: finite times are judged
/// against this and zero, never against `now`, so a clock step and a
/// fixed-clock caller still load.
const MAX_SANE_TIME: f64 = 253_402_300_799.0;
/// Longest sender a listing or digest line shows, in characters.
const SENDER_CHARS: usize = 64;
/// Longest failure detail a listing shows, in characters.
const ERROR_CHARS: usize = 512;

/// One `failed/` entry as a digest or listing names it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FailedEntry {
    /// Message identifier (file name without `.json`).
    pub id: String,
    /// Who sent it: a queue sender field, else the sender header stamped on
    /// the text, else `unknown`; shown on one bounded line under the
    /// queue's text rule, so sender text can carry neither a raw escape
    /// nor a line of its own into a listing or a digest (#3034).
    pub sender: String,
    /// First meaningful line of the message, bounded to [`FIRST_LINE_CHARS`].
    pub first_line: String,
    /// `may have arrived` for composer-evidence failures, else
    /// `may not have reached you`.
    pub label: String,
    /// The recorded failure detail, when a sidecar or the item carries one,
    /// on one bounded line under the text rule; for an item that cannot be
    /// trusted, the bounded reason it cannot, with no text quoted.
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub error: String,
    /// When the entry failed (Unix seconds), newest first in listings.
    #[serde(default)]
    pub failed_at: i64,
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Whether `at` is a time this tool could have stamped: finite, and
/// between the epoch and the end of 9999.
fn sane_time(at: f64) -> bool {
    at.is_finite() && (0.0..=MAX_SANE_TIME).contains(&at)
}

/// The sane time a JSON value carries, when it carries one.
fn sane_time_of(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|at| sane_time(*at))
}

/// Refuse a `now` no state write could stamp, before anything is created.
fn require_sane_now(now: f64) -> Result<(), String> {
    if sane_time(now) {
        Ok(())
    } else {
        Err(format!(
            "failed digest time {now} is not a finite time between the epoch and the end of 9999"
        ))
    }
}

/// The first line of `text` with anything on it, under the queue's text
/// rule and bounded to `limit` characters.
fn one_shown_line(text: &str, limit: usize) -> String {
    let shown = agent_queue::text::show_controls(text);
    shown
        .text
        .lines()
        .map(|line| line.trim().replace('\t', " "))
        .find(|line| !line.is_empty())
        .map_or_else(String::new, |line| truncate_chars(&line, limit))
}

/// A sender as a listing shows it, else `unknown`.
fn shown_sender(text: &str) -> String {
    let sender = one_shown_line(text, SENDER_CHARS);
    if sender.is_empty() {
        "unknown".to_owned()
    } else {
        sender
    }
}

/// A failure detail as a listing shows it: every line joined onto one,
/// under the text rule and bounded.
fn shown_error(text: &str) -> String {
    let shown = agent_queue::text::show_controls(text);
    let line = shown
        .text
        .lines()
        .map(|line| line.trim().replace('\t', " "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    truncate_chars(&line, ERROR_CHARS)
}

/// One checked file's bytes and the metadata of the description opened.
struct CheckedFile {
    bytes: Vec<u8>,
    metadata: fs::Metadata,
}

/// Read one bounded regular file of this account, or say why not (#3034);
/// a missing file alone is `None`. No link is followed, and `O_NONBLOCK`
/// means a pipe where the file belongs is refused by its type instead of
/// holding a listing, or a writer under the digest lock, for ever; it
/// changes nothing for a regular file. No links left means a writer
/// renamed a replacement over the file after it was opened, so what was
/// opened is a complete earlier copy; more than one link is a hard link,
/// and is refused. The cap is refused from the opened length, naming the
/// size and the cap, before any byte is read, and a file that changes
/// length while it is read is refused rather than returned in part.
/// `private` is the state writer's own contract; queue items carry no
/// private-mode rule, so the other edition's queue files still read.
fn read_checked(
    path: &Path,
    cap: u64,
    private: bool,
    what: &str,
) -> Result<Option<CheckedFile>, String> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read {what} {}: {error}", path.display())),
    };
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot read {what} {}: {error}", path.display()))?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() > 1
        || private && metadata.mode() & 0o077 != 0
    {
        return Err(format!(
            "{what} {} is not {} owner regular file",
            path.display(),
            if private { "a private" } else { "an" }
        ));
    }
    if metadata.len() > cap {
        return Err(format!(
            "{what} {} is {} bytes, over the {cap}-byte limit",
            path.display(),
            metadata.len()
        ));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read {what} {}: {error}", path.display()))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != metadata.len() {
        return Err(format!(
            "{what} {} changed while it was read",
            path.display()
        ));
    }
    Ok(Some(CheckedFile { bytes, metadata }))
}

/// Whether `error` is a composer-evidence false failure (#896): the prompt
/// left the composer, but no visible submission evidence was found.
#[must_use]
pub fn may_have_arrived(error: &str) -> bool {
    error.contains("without visible submission evidence") || error.contains("left the composer")
}

pub(crate) fn sender_of(document: &serde_json::Map<String, Value>, text: &str) -> String {
    for key in ["sender_agent", "sender", "from"] {
        if let Some(sender) = document.get(key).and_then(Value::as_str) {
            if !sender.trim().is_empty() {
                return sender.to_owned();
            }
        }
    }
    if let Some(first) = text.lines().next() {
        if let Some(header) = crate::sender_header::parse(first.trim()) {
            return header.sender;
        }
    }
    "unknown".to_owned()
}

/// Whether `line` is envelope furniture rather than body: the sender
/// header (`[from ... via ...]`), the agent-teams envelope line
/// (`[team message: kind ...; expires ...]`) or its reply footer
/// (`[reply: ...]`). The digest's first line is the first BODY line.
fn is_header_line(line: &str) -> bool {
    crate::sender_header::parse(line).is_some()
        || line.starts_with("[from ")
        || line.starts_with("[team message:")
        || line.starts_with("[reply:")
}

pub(crate) fn first_line_of(text: &str) -> String {
    // Shown under the queue's text rule: every listing and digest prints this line, and a raw
    // control character must never reach a terminal from it (#2804).
    let shown = agent_queue::text::show_controls(text);
    for line in shown.text.lines() {
        let line = line.trim();
        if line.is_empty() || is_header_line(line) {
            continue;
        }
        return truncate_chars(line, FIRST_LINE_CHARS);
    }
    String::new()
}

/// One failed filing: the entry a listing names, and the precise time it
/// was filed beside the public whole seconds. Shown state is judged
/// against the precise time (#3034), so a refiling inside the second a
/// digest was recorded is still a new filing.
#[derive(Clone)]
struct Filing {
    entry: FailedEntry,
    filed_at: f64,
}

/// The sane modification time of `metadata`, else the epoch.
fn modified_at(metadata: &fs::Metadata) -> f64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs_f64())
        .filter(|at| sane_time(*at))
        .unwrap_or(0.0)
}

/// When a filing was filed: the first sane of the sidecar's `failed_at`,
/// the item's `delivery_failed_at` and its `queued_at`, then the item's
/// modification time. A `1e100` stamp no longer saturates to the newest
/// entry for ever; it is no stamp at all.
fn filing_time(
    sidecar: Option<&serde_json::Map<String, Value>>,
    document: Option<&serde_json::Map<String, Value>>,
    modified: f64,
) -> f64 {
    sane_time_of(sidecar.and_then(|doc| doc.get("failed_at")))
        .or_else(|| sane_time_of(document.and_then(|doc| doc.get("delivery_failed_at"))))
        .or_else(|| sane_time_of(document.and_then(|doc| doc.get("queued_at"))))
        .unwrap_or(modified)
}

/// A filing that cannot be trusted, listed by its filename identifier
/// with the bounded reason and no quoted text.
fn damaged_filing(id: &str, reason: &str, filed_at: f64) -> Filing {
    Filing {
        entry: FailedEntry {
            id: id.to_owned(),
            sender: "unknown".to_owned(),
            first_line: String::new(),
            label: LABELS[1].to_owned(),
            error: shown_error(reason),
            failed_at: filed_at as i64,
        },
        filed_at,
    }
}

/// Every digestible entry in `root/failed`, newest first. Digest items
/// themselves and `.error` sidecars are skipped; an item whose JSON
/// cannot be read still appears, named from its raw text, and a damaged
/// item under a valid identifier appears by that identifier with the
/// reason (#3034). A `failed/` this scan cannot read is an empty listing
/// here, because this signature cannot name it; every mutator refuses it.
#[must_use]
pub fn failed_entries(root: &Path) -> Vec<FailedEntry> {
    scan_failed(root).map_or_else(
        |_| Vec::new(),
        |scan| {
            scan.filings
                .into_iter()
                .map(|filing| filing.entry)
                .collect()
        },
    )
}

/// One scan of `failed/`: its filings, newest first, and the `.json`
/// names no message identifier could carry, which only an acknowledgement
/// of every entry has to answer for.
struct Scan {
    filings: Vec<Filing>,
    invalid_names: Vec<String>,
}

/// Scan `root/failed` once (#3034). A missing directory is an empty scan;
/// one that cannot be read, or an entry of it that cannot, is an error
/// rather than an entry flattened away. Sidecars are `<id>.json.error`,
/// so a legal identifier ending `.error` is an entry like any other.
fn scan_failed(root: &Path) -> Result<Scan, String> {
    let failed = root.join(agent_queue::queue::FAILED);
    let read = match fs::read_dir(&failed) {
        Ok(read) => read,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Scan {
                filings: Vec::new(),
                invalid_names: Vec::new(),
            });
        }
        Err(error) => {
            return Err(format!(
                "cannot read failed entries in {}: {error}",
                failed.display()
            ));
        }
    };
    let mut items = Vec::new();
    let mut invalid_names = Vec::new();
    for entry in read {
        let entry = entry.map_err(|error| {
            format!(
                "cannot read failed entries in {}: {error}",
                failed.display()
            )
        })?;
        let name = entry.file_name();
        if !name.as_bytes().ends_with(b".json") {
            continue;
        }
        match name.to_str().and_then(|name| name.strip_suffix(".json")) {
            Some(id) if agent_queue::queue::validate_message_id(id).is_ok() => {
                items.push((id.to_owned(), entry.path()));
            }
            _ => invalid_names.push(format!("{name:?}")),
        }
    }
    items.sort();
    invalid_names.sort();
    let mut filings: Vec<Filing> = items
        .iter()
        .filter_map(|(id, path)| filing_at(path, id))
        .collect();
    filings.sort_by(|a, b| {
        b.filed_at
            .total_cmp(&a.filed_at)
            .then_with(|| b.entry.id.cmp(&a.entry.id))
    });
    Ok(Scan {
        filings,
        invalid_names,
    })
}

/// The filing the record at `path` is, with its `.error` sidecar beside
/// it; `None` for a digest item or a record that left while it was read
/// (#3034). A digest is its flag, or its prefix without a `raw_slash`
/// record, mirroring the drain that keeps a raw slash command under a
/// caller-chosen digest-shaped identifier filed failed. Both files are
/// checked bounded reads: a damaged, oversize, linked, pipe or unreadable
/// item stays listed by its filename identifier with a bounded reason and
/// no quoted text, never blocking the scan and never quoting outside
/// text under the link's identifier, and a document whose `id` is present
/// and differs from the filename is distrusted the same way. Corrupt
/// regular JSON keeps its raw-first-line listing within the cap. A
/// sidecar that cannot be trusted quotes nothing, and names its reason
/// only when the item carries no failure detail of its own.
fn filing_at(path: &Path, id: &str) -> Option<Filing> {
    let mut sidecar_path = path.as_os_str().to_owned();
    sidecar_path.push(".error");
    let (sidecar, sidecar_reason) = match read_checked(
        &PathBuf::from(sidecar_path),
        MAX_SIDECAR_BYTES,
        false,
        "failed entry sidecar",
    ) {
        Ok(Some(file)) => match serde_json::from_slice::<Value>(&file.bytes)
            .ok()
            .and_then(|value| value.as_object().cloned())
        {
            Some(document) => (Some(document), None),
            None => (
                None,
                Some("its .error sidecar is not a JSON object".to_owned()),
            ),
        },
        Ok(None) => (None, None),
        Err(reason) => (None, Some(reason)),
    };
    let file = match read_checked(path, MAX_ITEM_BYTES, false, "failed entry") {
        Ok(Some(file)) => file,
        Ok(None) => return None,
        Err(reason) => {
            // Nothing proves a digest-shaped record that cannot be read
            // is a raw slash command, so it is the digest it is named for.
            if id.starts_with(DIGEST_ID_PREFIX) {
                return None;
            }
            let modified =
                fs::symlink_metadata(path).map_or(0.0, |metadata| modified_at(&metadata));
            let filed_at = filing_time(sidecar.as_ref(), None, modified);
            return Some(damaged_filing(id, &reason, filed_at));
        }
    };
    let raw = String::from_utf8_lossy(&file.bytes).into_owned();
    let document = serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|value| value.as_object().cloned());
    if let Some(document) = &document {
        if document
            .get("id")
            .is_some_and(|named| named.as_str() != Some(id))
        {
            let filed_at = filing_time(sidecar.as_ref(), None, modified_at(&file.metadata));
            return Some(damaged_filing(
                id,
                &format!(
                    "failed entry {} names a different message id",
                    path.display()
                ),
                filed_at,
            ));
        }
        if document.get(DIGEST_FLAG) == Some(&Value::Bool(true)) {
            return None;
        }
    }
    if id.starts_with(DIGEST_ID_PREFIX)
        && !document
            .as_ref()
            .is_some_and(|doc| doc.contains_key("raw_slash"))
    {
        return None;
    }
    let filed_at = filing_time(
        sidecar.as_ref(),
        document.as_ref(),
        modified_at(&file.metadata),
    );
    let (sender, first_line) = match &document {
        Some(doc) => {
            let text = doc.get("text").and_then(Value::as_str).unwrap_or("");
            (shown_sender(&sender_of(doc, text)), first_line_of(text))
        }
        None => ("unknown".to_owned(), first_line_of(&raw)),
    };
    let detail = sidecar
        .as_ref()
        .and_then(|doc| doc.get("error"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            document.as_ref().and_then(|doc| {
                doc.get("delivery_error")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
        });
    // The label is judged on the whole recorded detail, before it is
    // bounded for showing.
    let label = if detail.as_deref().is_some_and(may_have_arrived) {
        LABELS[0].to_owned()
    } else {
        LABELS[1].to_owned()
    };
    Some(Filing {
        entry: FailedEntry {
            id: id.to_owned(),
            sender,
            first_line,
            label,
            error: shown_error(&detail.or(sidecar_reason).unwrap_or_default()),
            failed_at: filed_at as i64,
        },
        filed_at,
    })
}

/// The failed entry the record at `path` is; `None` for a digest item or a
/// path whose name is no message identifier.
fn entry_at(path: &Path) -> Option<FailedEntry> {
    let id = path.file_name()?.to_str()?.strip_suffix(".json")?;
    agent_queue::queue::validate_message_id(id).ok()?;
    filing_at(path, id).map(|filing| filing.entry)
}

/// The record of failed message `id`: in `failed/`, or in a `failed-archive-<date>/` an
/// acknowledgement moved it to. The identifier comes from shown state,
/// where it was validated, so it is a filename and never a path (#3034);
/// presence is by `symlink_metadata`, and the checked reader judges what
/// is there.
fn failed_record(root: &Path, id: &str) -> Option<PathBuf> {
    let name = format!("{id}.json");
    let failed = root.join(agent_queue::queue::FAILED).join(&name);
    if fs::symlink_metadata(&failed).is_ok() {
        return Some(failed);
    }
    let mut archives: Vec<PathBuf> = fs::read_dir(root)
        .ok()?
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(ARCHIVE_PREFIX)
        })
        .map(|entry| entry.path().join(&name))
        .collect();
    archives.sort();
    archives
        .into_iter()
        .find(|path| fs::symlink_metadata(path).is_ok())
}

/// How a digest trailer stands at the end of a composer draft: cut where
/// the composer stopped drawing it, or whole, in bytes.
enum Trailer {
    Cut,
    Whole(usize),
}

/// The compact tails of a numbered trailer line, singular and plural,
/// after its `prefix` and number.
fn trailer_tails(line: fn(usize) -> String, prefix: &str) -> (String, String) {
    let tail = |count: usize| {
        crate::submission::compact(&line(count))
            .strip_prefix(&format!("{prefix}{count}"))
            .expect("a trailer line opens with its prefix and count")
            .to_owned()
    };
    (tail(1), tail(2))
}

/// The trailer `rest` opens with, when it opens with exactly one the plan
/// can write, whole or cut short: a count of at least one, spelled as the
/// plan spells it, with the singular tail for one alone.
fn numbered_trailer(rest: &str, prefix: &str, singular: &str, plural: &str) -> Option<Trailer> {
    let Some(after) = rest.strip_prefix(prefix) else {
        return prefix.starts_with(rest).then_some(Trailer::Cut);
    };
    let digits = after.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return after.is_empty().then_some(Trailer::Cut);
    }
    let (number, tail) = after.split_at(digits);
    if number.starts_with('0') {
        return None;
    }
    if tail.is_empty() {
        return Some(Trailer::Cut);
    }
    let wanted = if number == "1" { singular } else { plural };
    if wanted.starts_with(tail) {
        Some(Trailer::Cut)
    } else if tail.starts_with(wanted) {
        Some(Trailer::Whole(prefix.len() + digits + wanted.len()))
    } else {
        None
    }
}

/// Whether `rest` is an older-summary trailer and nothing else, whole or
/// cut short.
fn summary_trailer(rest: &str) -> bool {
    if rest.is_empty() {
        return true;
    }
    let (singular, plural) = trailer_tails(summary_line, "");
    match numbered_trailer(rest, "", &singular, &plural) {
        Some(Trailer::Cut) => true,
        Some(Trailer::Whole(bytes)) => bytes == rest.len(),
        None => false,
    }
}

/// Whether `rest`, what a draft carries after the digest lines its records
/// give, is exactly the trailers the plan can write there (#3034): a count
/// of the rest, an older summary, both in that order, or either cut where
/// the composer stopped drawing it. Anything else is another voice in the
/// composer, a person's extra line included.
fn digest_trailers(rest: &str) -> bool {
    if rest.is_empty() {
        return true;
    }
    let (singular, plural) = trailer_tails(count_line, "+");
    match numbered_trailer(rest, "+", &singular, &plural) {
        Some(Trailer::Cut) => true,
        Some(Trailer::Whole(bytes)) => summary_trailer(&rest[bytes..]),
        None => summary_trailer(rest),
    }
}

/// The failed messages a composer draft names, when the draft is a digest agentctl typed (#989
/// agentctl-own-draft-submit). A pass that could not confirm a digest withdraws its record, so a
/// digest a busy pane left in its composer can outlive the only record of its own text. The
/// messages it names keep theirs: the draft is that digest when every message it names is one a
/// digest was recorded as naming ([`SHOWN_FILE`]) and the draft, its header aside, is the start
/// of the digest lines those messages' records give, label for label or with the other label,
/// followed by nothing but the exact count and older-summary trailers the plan can write, whole
/// or cut where the composer stopped drawing them (#3034: a summary riding along used to wedge
/// the pane as foreign text). Each named message's ID and record path, in the order named;
/// `None` for any other draft, a person's included, and for a summary alone, which names no
/// record that could vouch for it.
pub(crate) fn digest_draft_entries(root: &Path, draft: &str) -> Option<Vec<(String, PathBuf)>> {
    let shown = shown_ids(root);
    let mut named = Vec::new();
    let mut lines = Vec::new();
    for row in draft.lines() {
        let Some(rest) = LABELS
            .iter()
            .find_map(|label| row.trim().strip_prefix(label)?.strip_prefix(": "))
        else {
            continue;
        };
        let id = rest.split_whitespace().next()?;
        if !shown.contains_key(id) {
            return None;
        }
        let path = failed_record(root, id)?;
        lines.push(digest_line(&entry_at(&path)?));
        named.push((id.to_owned(), path));
    }
    if named.is_empty() {
        return None;
    }
    let comparable = |text: &str| {
        LABELS
            .iter()
            .fold(crate::submission::compact(text), |text, label| {
                text.replace(&crate::submission::compact(label), "\u{0}")
            })
    };
    let mut wanted = comparable(draft);
    if let Some(rest) = wanted.strip_prefix(&crate::submission::compact(DIGEST_HEADER)) {
        wanted = rest.to_owned();
    }
    // The lines are known whole, so what follows them is judged exactly:
    // a trailer's number can never be read into an entry line ending in
    // digits, and a draft cut inside the lines carries no trailer yet.
    let lines = comparable(&lines.join("\n"));
    (lines.starts_with(&wanted) || wanted.strip_prefix(&lines).is_some_and(digest_trailers))
        .then_some(named)
}

fn shown_path(root: &Path) -> PathBuf {
    root.join(SHOWN_FILE)
}

/// The state a queue with no state file starts from.
fn default_state() -> Value {
    json!({"schema": STATE_SCHEMA, "shown": {}})
}

/// Whether `state` is one this tool could have written (#3034): the schema
/// exactly, `shown` an object of valid message identifiers to sane times,
/// `enabled_at` and `last_digest_at` sane when present, and
/// `backlog_summarised` a boolean when present. Unknown keys are kept, as
/// they always were, for forward compatibility. [`load_state`] and every
/// write share it, so no mutator can write what the reader refuses.
fn validate_state(path: &Path, state: &Value) -> Result<(), String> {
    let refuse = |why: String| Err(format!("{} {why}", path.display()));
    let Some(state) = state.as_object() else {
        return refuse("is not a failed digest state object".to_owned());
    };
    if state.get("schema").and_then(Value::as_str) != Some(STATE_SCHEMA) {
        return refuse(format!(
            "has schema {:?}, expected {STATE_SCHEMA}",
            state.get("schema")
        ));
    }
    let Some(shown) = state.get("shown").and_then(Value::as_object) else {
        return refuse("does not carry shown as an object".to_owned());
    };
    for (id, at) in shown {
        if agent_queue::queue::validate_message_id(id).is_err() {
            return refuse(format!("shows {id:?}, which is not a message id"));
        }
        if sane_time_of(Some(at)).is_none() {
            return refuse(format!("gives {id} a shown time that is not a sane time"));
        }
    }
    for key in ["enabled_at", "last_digest_at"] {
        if let Some(at) = state.get(key) {
            if sane_time_of(Some(at)).is_none() {
                return refuse(format!("gives {key} a time that is not a sane time"));
            }
        }
    }
    if state
        .get("backlog_summarised")
        .is_some_and(|flag| !flag.is_boolean())
    {
        return refuse("does not carry backlog_summarised as a boolean".to_owned());
    }
    Ok(())
}

/// The whole digest state file: shown filings, when the feature was first
/// enabled for this queue, when the last digest was queued, and whether a
/// backlog has been summarised. A missing file alone is `None` (#3034): a
/// present one is a checked private read, duplicate JSON keys refused
/// instead of last-wins, revalidated whole, and its bytes are left alone
/// whatever is wrong. Defaulting a corrupt file emptied shown state and
/// overwrote it, a `shown: []` recorded nothing and returned success, an
/// array panicked after an acknowledgement had moved its entry, and a
/// `1e100` stamp stopped digests for ever.
fn load_state(root: &Path) -> Result<Option<Value>, String> {
    let path = shown_path(root);
    let Some(file) = read_checked(&path, MAX_STATE_BYTES, true, "failed digest state")? else {
        return Ok(None);
    };
    let state: Value = chat_subscription_plugin::decode_strict_json(&file.bytes)
        .map_err(|error| format!("{} is not failed digest state: {error}", path.display()))?;
    validate_state(&path, &state)?;
    Ok(Some(state))
}

/// Refuse the exact document a state write would leave, past the reader's
/// cap, before anything is queued or moved.
fn check_state(root: &Path, state: &Value) -> Result<(), String> {
    let path = shown_path(root);
    validate_state(&path, state)?;
    // What `atomic_json` writes: the pretty document and its newline.
    let encoded = serde_json::to_vec_pretty(state)
        .map_err(|error| error.to_string())?
        .len()
        + 1;
    if u64::try_from(encoded).unwrap_or(u64::MAX) > MAX_STATE_BYTES {
        return Err(format!(
            "{} would be {encoded} bytes, over the {MAX_STATE_BYTES}-byte limit",
            path.display()
        ));
    }
    Ok(())
}

fn write_state(root: &Path, state: &Value) -> Result<(), String> {
    check_state(root, state)?;
    agent_queue::fsio::atomic_json(&shown_path(root), state).map_err(|error| error.to_string())
}

/// The shown filings a validated state carries.
fn shown_map(state: &Value) -> BTreeMap<String, f64> {
    state
        .get("shown")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(id, at)| Some((id.clone(), sane_time_of(Some(at))?)))
                .collect()
        })
        .unwrap_or_default()
}

/// Record `filings` shown at their times in a validated state, updating a
/// key that is already there and never moving one backwards.
fn record_into<'a>(state: &mut Value, filings: impl IntoIterator<Item = (&'a str, f64)>) {
    if let Some(shown) = state
        .as_object_mut()
        .and_then(|state| state.get_mut("shown"))
        .and_then(Value::as_object_mut)
    {
        for (id, at) in filings {
            let at = sane_time_of(shown.get(id)).map_or(at, |shown_at| shown_at.max(at));
            shown.insert(id.to_owned(), json!(at));
        }
    }
}

/// Take the queue's digest lock (#3034): the existing
/// `.failed-digest.lock` through the queue library, read-write so a pipe
/// there is refused by its type instead of waited on, the plain flock
/// unchanged. Once it is held, the path must still name that file, with
/// its one link, or the work is refused by name instead of excluding
/// nobody who opens the replacement. Internal locked variants do the
/// work under it, because a second description on one thread would wait
/// on itself.
pub(crate) fn digest_lock(root: &Path) -> Result<fs::File, String> {
    let lock_path = root.join(DIGEST_LOCK);
    let lock = agent_queue::fsio::open_private_lock(&lock_path, "failed digest lock")
        .map_err(|error| error.to_string())?;
    agent_queue::fsio::lock_exclusive(
        &lock,
        &lock_path,
        "failed digest",
        &agent_queue::fsio::Blocking,
    )
    .map_err(|error| error.to_string())?;
    let replaced = || {
        format!(
            "the failed digest lock {} was replaced or linked while it was \
             waited on; refusing to write under it",
            lock_path.display()
        )
    };
    let held = lock
        .metadata()
        .map_err(|error| format!("cannot inspect {}: {error}", lock_path.display()))?;
    let current = match fs::symlink_metadata(&lock_path) {
        Ok(current) => current,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(replaced()),
        Err(error) => return Err(format!("cannot inspect {}: {error}", lock_path.display())),
    };
    if held.nlink() != 1 || current.dev() != held.dev() || current.ino() != held.ino() {
        return Err(replaced());
    }
    Ok(lock)
}

/// Identifiers a digest has already named, from [`SHOWN_FILE`], each at
/// the time its filing was shown. State a reader cannot trust is an empty
/// map here, because this signature cannot name it, and is never
/// overwritten; every mutator refuses it (#3034).
#[must_use]
pub fn shown_ids(root: &Path) -> BTreeMap<String, f64> {
    load_state(root)
        .ok()
        .flatten()
        .map_or_else(BTreeMap::new, |state| shown_map(&state))
}

/// When a validated state says the digest was enabled: a positive stamp,
/// since zero is the stamp of no baseline yet.
fn enabled_of(state: &Value) -> Option<f64> {
    sane_time_of(state.get("enabled_at")).filter(|at| *at > 0.0)
}

/// Record the baseline under the digest lock, best effort for a reader:
/// state re-read under the lock, so establishing it can never clobber a
/// digest a mutator recorded meanwhile, and damaged state left alone.
fn establish_baseline(root: &Path, now: f64) {
    let Ok(_lock) = digest_lock(root) else {
        return;
    };
    let Ok(state) = load_state(root) else {
        return;
    };
    let mut state = state.unwrap_or_else(default_state);
    if enabled_of(&state).is_none() {
        state["enabled_at"] = json!(now.floor());
        let _ = write_state(root, &state);
    }
}

/// When the digest was first enabled for this queue, recorded the first
/// time any digest function runs: entries older than this are the
/// pre-existing backlog and are summarised, never itemised. Damaged state
/// is left alone and answers now, because this signature cannot name it.
pub fn enabled_at(root: &Path) -> f64 {
    // Second granularity: an entry that failed in the same second the
    // feature was enabled counts as new, not as pre-existing backlog.
    let now = agent_queue::queue::unix_seconds().floor();
    match load_state(root) {
        Err(_) => now,
        Ok(state) => match state.as_ref().and_then(enabled_of) {
            Some(at) => at,
            None => {
                establish_baseline(root, now);
                load_state(root)
                    .ok()
                    .flatten()
                    .as_ref()
                    .and_then(enabled_of)
                    .unwrap_or(now)
            }
        },
    }
}

/// An environment interval: a finite positive number, else the default.
/// `inf` passes a positive filter and stops digests for ever (#3034).
fn parse_interval(value: Option<&str>, default: f64) -> f64 {
    value
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(default)
}

fn env_hours(name: &str, default: f64) -> f64 {
    parse_interval(std::env::var(name).ok().as_deref(), default)
}

/// The itemising window in seconds: `AGENTCTL_FAILED_DIGEST_WINDOW_HOURS`,
/// else [`WINDOW_HOURS`].
#[must_use]
pub fn window_seconds() -> f64 {
    env_hours("AGENTCTL_FAILED_DIGEST_WINDOW_HOURS", WINDOW_HOURS) * 3600.0
}

/// The minimum seconds between digests: `AGENTCTL_FAILED_DIGEST_MIN_MINUTES`,
/// else [`MIN_INTERVAL_MINUTES`].
#[must_use]
pub fn min_interval_seconds() -> f64 {
    env_hours("AGENTCTL_FAILED_DIGEST_MIN_MINUTES", MIN_INTERVAL_MINUTES) * 60.0
}

/// One snapshot of a queue's digest world (#3034): its validated state,
/// with the baseline this call judges by, and one scan of `failed/`. Three
/// scans gave three answers, and an entry arriving between them could set
/// the backlog flag without being summarised or shown.
struct Snapshot {
    state: Value,
    enabled_at: f64,
    baseline_dirty: bool,
    scan: Scan,
}

/// The snapshot at `now`; present-but-invalid state and an unreadable
/// `failed/` are errors, for a mutator to refuse.
fn snapshot(root: &Path, now: f64) -> Result<Snapshot, String> {
    let mut state = load_state(root)?.unwrap_or_else(default_state);
    let (enabled_at, baseline_dirty) = match enabled_of(&state) {
        Some(at) => (at, false),
        None => {
            // Second granularity, as [`enabled_at`] has always stamped it.
            let at = now.floor();
            state["enabled_at"] = json!(at);
            (at, true)
        }
    };
    Ok(Snapshot {
        state,
        enabled_at,
        baseline_dirty,
        scan: scan_failed(root)?,
    })
}

/// The snapshot an infallible reader judges by: the baseline established
/// under the lock first when none is recorded, and damaged state, an
/// unreadable `failed/` or an insane `now` degraded to nothing, with
/// every byte left alone.
fn reader_snapshot(root: &Path, now: f64) -> Option<Snapshot> {
    if !sane_time(now) {
        return None;
    }
    match load_state(root) {
        Err(_) => return None,
        Ok(state) if state.as_ref().and_then(enabled_of).is_none() => {
            establish_baseline(root, now);
        }
        Ok(_) => {}
    }
    snapshot(root, now).ok()
}

/// A snapshot's unshown filings at `now`, in-window and older, each newest
/// first. Unshown is by filing (#3034): no shown key, or a filing later
/// than its shown time, so a proven-not resend that fails again under its
/// same identifier, and an identifier reused after an acknowledgement,
/// digest again. Shown filings are the truth; `backlog_summarised` is
/// written for compatibility and decides nothing, so an entry that ages
/// past the window while no digest runs, or overflow past one interval,
/// is summarised rather than dropped by one global boolean.
fn unshown(snapshot: &Snapshot, now: f64) -> (Vec<&Filing>, Vec<&Filing>) {
    let shown = shown_map(&snapshot.state);
    let cutoff = snapshot.enabled_at.max(now - window_seconds());
    snapshot
        .scan
        .filings
        .iter()
        .filter(|filing| {
            shown
                .get(&filing.entry.id)
                .is_none_or(|shown_at| filing.filed_at > *shown_at)
        })
        .partition(|filing| filing.filed_at >= cutoff)
}

/// Failed entries no digest has named yet and new enough to itemise
/// (newer than the cutoff), newest first. A filing later than the time
/// its identifier was shown is undigested again (#3034).
#[must_use]
pub fn undigested_entries(root: &Path) -> Vec<FailedEntry> {
    undigested_entries_at(root, agent_queue::queue::unix_seconds())
}

/// [`undigested_entries`] at an explicit `now` (tests).
#[must_use]
pub fn undigested_entries_at(root: &Path, now: f64) -> Vec<FailedEntry> {
    reader_snapshot(root, now).map_or_else(Vec::new, |snapshot| {
        unshown(&snapshot, now)
            .0
            .into_iter()
            .map(|filing| filing.entry.clone())
            .collect()
    })
}

/// Record that a digest named `ids` now, so no later digest names those
/// filings again. An existing key is updated (#3034), never moved
/// backwards, and the whole read-modify-write runs under the digest lock,
/// so it can lose no concurrent digest's update.
///
/// # Errors
///
/// An identifier is not a message identifier, present state cannot be
/// trusted, or the queue root cannot be written.
pub fn record_shown(root: &Path, ids: &[String]) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    for id in ids {
        agent_queue::queue::validate_message_id(id)
            .map_err(|error| format!("invalid failed id {id:?}: {error}"))?;
    }
    let now = agent_queue::queue::unix_seconds();
    require_sane_now(now)?;
    let _lock = digest_lock(root)?;
    let mut state = load_state(root)?.unwrap_or_else(default_state);
    record_into(&mut state, ids.iter().map(|id| (id.as_str(), now)));
    write_state(root, &state)
}

/// One digest line for `entry`: `<label>: <id> <sender> <first line>`.
/// The label is one of the two a digest writes and the sender and first
/// line are shown bounded on that one line (#3034), so an entry built by
/// any caller has a line whose length a plan can judge whole.
#[must_use]
pub fn digest_line(entry: &FailedEntry) -> String {
    let label = if entry.label == LABELS[0] {
        LABELS[0]
    } else {
        LABELS[1]
    };
    let mut line = format!("{}: {} {}", label, entry.id, shown_sender(&entry.sender));
    let first_line = one_shown_line(&entry.first_line, FIRST_LINE_CHARS);
    if !first_line.is_empty() {
        line.push(' ');
        line.push_str(&first_line);
    }
    line
}

/// The count of the in-window entries a digest could not itemise.
fn count_line(count: usize) -> String {
    format!(
        "+{count} more failed {} in this queue; see `agentctl status`",
        if count == 1 { "entry" } else { "entries" }
    )
}

/// The one line older unshown entries are summarised in, never itemised.
fn summary_line(count: usize) -> String {
    format!(
        "{count} older failed {} in this queue {} the digest and are summarised once, not itemised; clear them with `agentctl failed ack NAME --all`",
        if count == 1 { "entry" } else { "entries" },
        if count == 1 { "predates" } else { "predate" }
    )
}

/// One digest judged whole (#3034): its text, and the filings it records
/// shown, itemised first and summarised older filings after them.
struct Plan {
    text: String,
    named: Vec<Filing>,
    summarised_older: bool,
}

/// The plan for unshown `in_window` and `older` filings, each newest
/// first, whose named set is its text. The count and older-summary lines
/// are reserved first, then the longest prefix of at most [`MAX_NAMED`]
/// whole item lines that fits [`DIGEST_CHARS`] beside them is taken, with
/// the count judged from what actually fit. Dropping whole lines past the
/// bound while recording the first five used to record three entries a
/// delivered digest never named, count line included, and truncating the
/// whole text could cut a summary whose identifiers were already named.
/// `named` is exactly the itemised filings, plus the older filings only
/// when their summary line is in the text; a legal filing's bounded line
/// always fits beside both trailers, so nothing to say is the only
/// `None` a queue can reach.
fn plan(in_window: &[&Filing], older: &[&Filing]) -> Option<Plan> {
    if in_window.is_empty() && older.is_empty() {
        return None;
    }
    let summary = (!older.is_empty()).then(|| summary_line(older.len()));
    for named_count in (0..=in_window.len().min(MAX_NAMED)).rev() {
        let mut lines: Vec<String> = in_window[..named_count]
            .iter()
            .map(|filing| digest_line(&filing.entry))
            .collect();
        if in_window.len() > named_count {
            lines.push(count_line(in_window.len() - named_count));
        }
        if let Some(summary) = &summary {
            lines.push(summary.clone());
        }
        let text = lines.join("\n");
        if text.chars().count() > DIGEST_CHARS {
            continue;
        }
        let mut named: Vec<Filing> = in_window[..named_count]
            .iter()
            .map(|filing| (*filing).clone())
            .collect();
        if summary.is_some() {
            named.extend(older.iter().map(|filing| (*filing).clone()));
        }
        if named.is_empty() {
            return None;
        }
        return Some(Plan {
            text,
            named,
            summarised_older: summary.is_some(),
        });
    }
    None
}

/// The digest text for `entries` (already newest first): at most
/// [`MAX_NAMED`] whole item lines, a count of every entry that could not
/// be itemised, and at most [`DIGEST_CHARS`] characters in total (#3034).
/// `None` when there is nothing to say.
#[must_use]
pub fn digest_text(entries: &[FailedEntry]) -> Option<String> {
    let filings: Vec<Filing> = entries
        .iter()
        .map(|entry| Filing {
            entry: entry.clone(),
            filed_at: entry.failed_at as f64,
        })
        .collect();
    plan(&filings.iter().collect::<Vec<_>>(), &[]).map(|plan| plan.text)
}

/// The digest an idle agent should see next, without recording it: the
/// newest in-window filings itemised whole (at most [`MAX_NAMED`] plus a
/// count of the rest), and every older unshown filing summarised in one
/// line, never itemised (#3034). The identifiers returned are exactly
/// the filings that text names or summarises. Damaged state or an
/// unreadable `failed/` is `None` here, with every byte alone.
#[must_use]
pub fn pending_digest(root: &Path) -> Option<(String, Vec<String>)> {
    pending_digest_at(root, agent_queue::queue::unix_seconds())
}

/// [`pending_digest`] at an explicit `now` (tests).
#[must_use]
pub fn pending_digest_at(root: &Path, now: f64) -> Option<(String, Vec<String>)> {
    let snapshot = reader_snapshot(root, now)?;
    let (in_window, older) = unshown(&snapshot, now);
    let plan = plan(&in_window, &older)?;
    Some((
        plan.text,
        plan.named
            .into_iter()
            .map(|filing| filing.entry.id)
            .collect(),
    ))
}

/// Queue one digest prompt for the agent that owns `root`, and record the
/// entries it names as shown. At most one digest per
/// [`min_interval_seconds`] per queue (and one per idle window: a second
/// call inside the interval queues nothing). The digest item's identifier
/// carries [`DIGEST_ID_PREFIX`] and the item carries [`DIGEST_FLAG`], so a
/// digest that itself lands in `failed/` is never digested or listed.
/// Returns the queued identifier, or `None` when there is nothing to say
/// yet or the last digest was too recent. Present state is judged and the
/// exact outgoing state checked before anything is queued (#3034), the
/// digest is queued once and shown, the interval and the backlog flag are
/// written once at the same `now`, and a write that still fails withdraws
/// the unrecorded digest best-effort and answers the error, never an
/// identifier the caller cannot discard and never silent success.
///
/// # Errors
///
/// Present state cannot be trusted, `failed/` cannot be read, or the
/// queue cannot be written.
pub fn queue_digest(root: &Path) -> Result<Option<String>, String> {
    queue_digest_at(root, agent_queue::queue::unix_seconds())
}

/// [`queue_digest`] at an explicit `now` (tests).
pub fn queue_digest_at(root: &Path, now: f64) -> Result<Option<String>, String> {
    require_sane_now(now)?;
    // Claim before typing, atomically, shared across drainers: the whole
    // check-and-record runs under the queue's digest lock, so two
    // drainers (the watcher and an agent's own send path, say) can never
    // both generate a digest naming the same entry. The shown record is
    // written before the digest item is ever typed.
    let _lock = digest_lock(root)?;
    queue_digest_locked(root, now, &write_state)
}

/// [`queue_digest_at`] with the digest lock held (see there); `write` is
/// the one state write, seamed so a test can fail it after the enqueue
/// without a sleep, the shape and cap having been prechecked.
fn queue_digest_locked(
    root: &Path,
    now: f64,
    write: &dyn Fn(&Path, &Value) -> Result<(), String>,
) -> Result<Option<String>, String> {
    let snapshot = snapshot(root, now)?;
    // A baseline first recorded by this call stands even when no digest
    // follows, as it always has.
    let baseline = |snapshot: &Snapshot| -> Result<(), String> {
        if snapshot.baseline_dirty {
            write(root, &snapshot.state)
        } else {
            Ok(())
        }
    };
    if let Some(last) = sane_time_of(snapshot.state.get("last_digest_at")) {
        if now - last < min_interval_seconds() {
            baseline(&snapshot)?;
            return Ok(None);
        }
    }
    let (in_window, older) = unshown(&snapshot, now);
    let Some(plan) = plan(&in_window, &older) else {
        baseline(&snapshot)?;
        return Ok(None);
    };
    let mut state = snapshot.state.clone();
    record_into(
        &mut state,
        plan.named
            .iter()
            .map(|filing| (filing.entry.id.as_str(), now.max(filing.filed_at))),
    );
    state["last_digest_at"] = json!(now);
    if plan.summarised_older {
        state["backlog_summarised"] = json!(true);
    }
    check_state(root, &state)?;
    let text = plan.text;
    let named: Vec<String> = plan
        .named
        .into_iter()
        .map(|filing| filing.entry.id)
        .collect();
    let digest_id = format!(
        "{DIGEST_ID_PREFIX}{}",
        agent_queue::queue::generated_message_id()
    );
    // #1157: a digest is a periodic automated notice - it expires by the next
    // one (its own cadence) and replaces any still-pending digest, so an
    // agent that was unreachable for hours is not flooded with stale digests.
    let not_after =
        agent_queue::queue::now_millis().saturating_add((min_interval_seconds() * 1000.0) as u64);
    let identifier = agent_queue::queue::enqueue_into_outcome(
        root,
        agent_queue::queue::Lane::InboxV2,
        Some(&digest_id),
        true,
        &agent_queue::fsio::Blocking,
        |id| {
            json!({
                "id": id,
                "text": format!("{DIGEST_HEADER}\n{text}"),
                DIGEST_FLAG: true,
                "failed_ids": named,
                "queued_at": now,
                "delivery_attempts": 0,
                agent_queue::queue::NOT_AFTER: not_after,
                agent_queue::queue::SUPERSEDE_KEY: "failed-digest",
            })
        },
    )
    .map_err(|error| error.to_string())?
    .id;
    if let Err(error) = write(root, &state) {
        // The digest is live but unrecorded, and the caller never learns
        // its identifier from an error: take it back best-effort, under
        // the delivery lock the serialized enqueue already took inside
        // the digest lock, and answer the write's error either way.
        let _ = agent_queue::queue::withdraw(root, &identifier, &agent_queue::fsio::Blocking);
        return Err(error);
    }
    Ok(Some(identifier))
}

/// Best-effort delivery, at most once: take an unconfirmed digest item
/// out of circulation after its one attempt. A pending digest is
/// withdrawn — unless it is stranded, meaning its paste was typed and may
/// still show: then it stays pending so a later pass flushes it with one
/// Enter (never retyped) instead of deleting its only record. One a drain
/// filed to `failed/` is set aside in `cancelled/` instead (a digest is
/// never a failed message). An in-flight digest is left for the drain's
/// recovery, which sets digest items aside the same way. Returns whether
/// it acted.
///
/// # Errors
///
/// The queue cannot be read or written.
pub fn discard_unconfirmed(root: &Path, id: &str) -> Result<bool, String> {
    use agent_queue::queue::MessageState;
    match agent_queue::queue::message_state(root, id).map_err(|e| e.to_string())? {
        Some(MessageState::Pending) => {
            // A pending digest that was typed, stranded or with its paste
            // started, is left pending so the stranded path can flush it
            // Enter-only. Withdrawing would delete the only record that can
            // attribute its draft (#989 agentctl-own-draft-submit).
            for lane in [agent_queue::queue::INBOX, agent_queue::queue::INBOX_V2] {
                let path = root.join(lane).join(format!("{id}.json"));
                if fs::symlink_metadata(&path)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                {
                    continue;
                }
                // Through the queue library, never a plain read a pipe or
                // a link could hold or answer (#3034), and only a numeric
                // stamp is typing: a null `stranded_at` typed nothing.
                let document =
                    agent_queue::queue::load_message(&path).map_err(|e| e.to_string())?;
                let typed = ["stranded_at", "paste_started_at"]
                    .iter()
                    .any(|key| document.get(*key).is_some_and(Value::is_number));
                if typed {
                    return Ok(false);
                }
                break;
            }
            agent_queue::queue::withdraw(root, id, &agent_queue::fsio::Blocking)
                .map_err(|e| e.to_string())
        }
        Some(MessageState::Failed) => {
            let failed = root.join(agent_queue::queue::FAILED);
            let cancelled = root.join(agent_queue::queue::CANCELLED);
            // Private (0700) like every queue directory, and repairs an
            // existing non-private one: a 0755 queue state directory makes
            // the whole queue refuse every later operation.
            // Both destinations judged before a byte moves, and the
            // library's transition, which refuses replacement and syncs
            // both directories, with a sidecar failure named (#3034).
            refuse_existing(&cancelled.join(format!("{id}.json")))?;
            refuse_existing(&cancelled.join(format!("{id}.json.error")))?;
            queue_subdir(root, &cancelled)?;
            agent_queue::fsio::transition(
                &failed.join(format!("{id}.json")),
                &cancelled.join(format!("{id}.json")),
            )
            .map_err(|e| format!("cannot set digest {id} aside: {e}"))?;
            let sidecar = failed.join(format!("{id}.json.error"));
            if fs::symlink_metadata(&sidecar).is_ok() {
                agent_queue::fsio::transition(
                    &sidecar,
                    &cancelled.join(format!("{id}.json.error")),
                )
                .map_err(|e| format!("cannot set digest {id} sidecar aside: {e}"))?;
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// The one way digest code creates a directory under a queue: private
/// (0700) like every queue directory, repairing an existing user-owned
/// non-private one. A plain `create_dir_all` would leave 0755 and make
/// the whole queue refuse every later operation.
fn queue_subdir(root: &Path, path: &Path) -> Result<(), String> {
    agent_queue::queue::prepare_lane(root, path).map_err(|error| error.to_string())
}

/// Refuse a destination anything already stands at, a dangling link
/// included, before a byte moves.
fn refuse_existing(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(format!(
            "refusing to replace what already stands at {}",
            path.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("cannot inspect {}: {error}", path.display())),
    }
}

/// One acknowledgement, judged whole before anything is created or moved.
struct AckPlan {
    targets: Vec<Filing>,
    archive: PathBuf,
    state: Value,
}

/// Judge an acknowledgement (#3034): validated state, one scan, identifiers
/// deduplicated in order, an invalid, missing or digest identifier and an
/// invalid filename under `--all` refused by name, every archive item and
/// sidecar destination free, and the exact outgoing shown state, stamped
/// at the later of `now` and each filing, inside the reader's cap. A plain
/// rename used to overwrite a same-day archived filing, a duplicated
/// identifier archived first and then errored with shown never recorded,
/// and a nonexistent digest-prefixed identifier answered success and
/// created the archive, against the help's exit 1.
fn ack_plan(root: &Path, ids: &[String], all: bool, now: f64) -> Result<AckPlan, String> {
    let mut state = load_state(root)?.unwrap_or_else(default_state);
    let scan = scan_failed(root)?;
    let failed = root.join(agent_queue::queue::FAILED);
    let targets: Vec<Filing> = if all {
        if let Some(name) = scan.invalid_names.first() {
            return Err(format!(
                "cannot ack every failed entry: {name} in {} is not a message id filename",
                failed.display()
            ));
        }
        scan.filings
    } else {
        let mut wanted: Vec<&String> = Vec::new();
        for id in ids {
            if !wanted.contains(&id) {
                wanted.push(id);
            }
        }
        let mut targets = Vec::new();
        for id in wanted {
            agent_queue::queue::validate_message_id(id)
                .map_err(|error| format!("invalid failed id {id:?}: {error}"))?;
            match scan.filings.iter().find(|filing| &filing.entry.id == id) {
                Some(filing) => targets.push(filing.clone()),
                None if fs::symlink_metadata(failed.join(format!("{id}.json"))).is_ok() => {
                    return Err(format!("{id} is a digest item, not a failed entry"));
                }
                None => {
                    return Err(format!("no failed entry {id} in {}", failed.display()));
                }
            }
        }
        targets
    };
    if targets.is_empty() {
        return Err("nothing to ack: name at least one failed id or --all".to_owned());
    }
    let archive = root.join(format!("{ARCHIVE_PREFIX}{}", archive_date(now)));
    for filing in &targets {
        refuse_existing(&archive.join(format!("{}.json", filing.entry.id)))?;
        refuse_existing(&archive.join(format!("{}.json.error", filing.entry.id)))?;
    }
    record_into(
        &mut state,
        targets
            .iter()
            .map(|filing| (filing.entry.id.as_str(), now.max(filing.filed_at))),
    );
    check_state(root, &state)?;
    Ok(AckPlan {
        targets,
        archive,
        state,
    })
}

/// Move failed entries to `failed-archive-<YYYY-MM-DD>/` beside `failed/`
/// (what operators already do by hand), and record them shown so no digest
/// names those filings again. With `all`, every current failed entry;
/// otherwise exactly `ids`, deduplicated in order. Returns the
/// identifiers archived. Everything is judged before anything is created
/// or moved (#3034), then judged again under the digest lock and the
/// delivery lock, in the digest-then-delivery order a serialized enqueue
/// already uses, so an acknowledgement can lose no concurrent digest's
/// shown or interval update and no drain moves an entry under it; its only
/// caller holds neither lock. Moves are the queue library's transitions,
/// sidecar failures named, and shown is written once.
///
/// # Errors
///
/// An identifier names no failed entry, present state cannot be trusted,
/// a destination already stands, or a move cannot be done.
pub fn ack_failed(root: &Path, ids: &[String], all: bool) -> Result<Vec<String>, String> {
    let now = agent_queue::queue::unix_seconds();
    require_sane_now(now)?;
    // Judged before the locks, so a missing queue or entry, a digest
    // identifier and damaged state are refused before even a lock file is
    // created (and an unregistered agent is refused earlier, in the
    // manager, before its queue is ever touched).
    let _ = ack_plan(root, ids, all, now)?;
    let _digest = digest_lock(root)?;
    let _delivery = agent_queue::queue::lock_delivery(
        root,
        agent_queue::queue::directory_identity(root).map_err(|error| error.to_string())?,
        &agent_queue::fsio::Blocking,
    )
    .map_err(|error| error.to_string())?;
    let plan = ack_plan(root, ids, all, now)?;
    queue_subdir(root, &plan.archive)?;
    let failed = root.join(agent_queue::queue::FAILED);
    let mut moved = Vec::new();
    for filing in &plan.targets {
        let id = &filing.entry.id;
        agent_queue::fsio::transition(
            &failed.join(format!("{id}.json")),
            &plan.archive.join(format!("{id}.json")),
        )
        .map_err(|error| format!("cannot archive {id}: {error}"))?;
        let sidecar = failed.join(format!("{id}.json.error"));
        if fs::symlink_metadata(&sidecar).is_ok() {
            agent_queue::fsio::transition(&sidecar, &plan.archive.join(format!("{id}.json.error")))
                .map_err(|error| format!("cannot archive {id} sidecar: {error}"))?;
        }
        moved.push(id.clone());
    }
    write_state(root, &plan.state)?;
    Ok(moved)
}

/// The date of `now` as `YYYY-MM-DD` (UTC) for the archive directory name.
fn archive_date(now: f64) -> String {
    let days = (now / 86_400.0).floor() as i64;
    // Civil-from-days algorithm (Howard Hinnant's, public domain).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_failed_listing_never_prints_a_raw_control_character() {
        // #2804: `failed list`, `requests` and `status` print this line; a colour escape or NUL
        // in the message must reach the terminal shown, never raw.
        let root = temp_root("listing-2804");
        agent_queue::queue::prepare(&root).unwrap();
        write_failed(
            &root,
            "msg-esc",
            "\u{1b}[31mFAILED\u{1b}[0m tests\u{0} in suite\u{202e}x",
            "undeliverable: the prompt text is blank; nothing was typed",
            100,
        );
        let entries = failed_entries(&root);
        assert_eq!(entries.len(), 1, "{entries:?}");
        let line = &entries[0].first_line;
        assert!(
            !line
                .chars()
                .any(|c| c.is_control() || ('\u{202a}'..='\u{202e}').contains(&c)),
            "{line:?}"
        );
        assert!(line.contains(r"\u{1b}[31mFAILED"), "{line}");
        let _ = fs::remove_dir_all(&root);
    }
    use super::*;
    use std::io::Write as _;

    fn write_failed(root: &Path, id: &str, text: &str, error: &str, failed_at: i64) {
        let failed = root.join("failed");
        fs::create_dir_all(&failed).unwrap();
        let mut file = fs::File::create(failed.join(format!("{id}.json"))).unwrap();
        write!(
            file,
            "{}",
            json!({"id": id, "text": text, "queued_at": failed_at - 10})
        )
        .unwrap();
        fs::write(
            failed.join(format!("{id}.json.error")),
            json!({"artifact": format!("{id}.json"), "outcome": "possibly_submitted", "error": error, "failed_at": failed_at}).to_string(),
        )
        .unwrap();
    }

    fn enable_since(root: &Path, at: i64) {
        write_state_file(
            root,
            &json!({"schema": "agentctl-failed-digest/v1", "shown": {}, "enabled_at": at})
                .to_string(),
        );
    }

    /// State as its writer leaves it: private, whatever the umask says.
    fn write_state_file(root: &Path, bytes: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = root.join(SHOWN_FILE);
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn temp_root_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("failed-digest-{name}-{}", std::process::id()))
    }

    fn temp_root(name: &str) -> PathBuf {
        let root = temp_root_path(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    /// File one document failed at a precise time, as a drain leaves it.
    fn file_doc(root: &Path, id: &str, document: &Value, error: &str, failed_at: f64) {
        let failed = root.join("failed");
        fs::create_dir_all(&failed).unwrap();
        fs::write(failed.join(format!("{id}.json")), document.to_string()).unwrap();
        fs::write(
            failed.join(format!("{id}.json.error")),
            json!({"artifact": format!("{id}.json"), "outcome": "possibly_submitted",
                   "error": error, "failed_at": failed_at})
            .to_string(),
        )
        .unwrap();
    }

    fn file_at(root: &Path, id: &str, text: &str, failed_at: f64) {
        file_doc(
            root,
            id,
            &json!({"id": id, "text": text, "sender_agent": "lead",
                    "queued_at": failed_at - 10.0}),
            "cancelled",
            failed_at,
        );
    }

    fn fifo(path: &Path) {
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL-terminated path and a mode.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "{path:?}");
    }

    /// What stands in a directory, by name, a missing one holding nothing.
    fn names_in(path: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(path)
            .map(|read| {
                read.flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    #[test]
    fn a_cancelled_before_typing_entry_is_named_once_per_entry() {
        let root = temp_root("once");
        // Simulates #884: cancelled before typing, parked in failed/ as
        // possibly_submitted with nothing telling the recipient.
        write_failed(
            &root,
            "msg-1",
            "[from coordb via agentctl · reply: agentctl send coordb]\nland the parser fix today",
            "control command was cancelled",
            200,
        );
        write_failed(
            &root,
            "msg-2",
            "plain prompt with no header\nsecond line",
            "prompt left the composer without visible submission evidence",
            300,
        );
        let entries = failed_entries(&root);
        assert_eq!(entries.len(), 2);
        // Newest first.
        assert_eq!(entries[0].id, "msg-2");
        assert_eq!(entries[0].label, "may have arrived");
        assert_eq!(entries[1].id, "msg-1");
        assert_eq!(entries[1].label, "may not have reached you");
        assert_eq!(entries[1].sender, "coordb");
        assert_eq!(entries[1].first_line, "land the parser fix today");

        enable_since(&root, 1);
        let (text, named) = pending_digest_at(&root, 400.0).expect("digest");
        assert!(
            text.contains("may not have reached you: msg-1 coordb land the parser fix today"),
            "{text}"
        );
        assert!(text.contains("may have arrived: msg-2"), "{text}");
        // The original message is never re-delivered: only its first line.
        assert!(!text.contains("second line"), "{text}");

        record_shown(&root, &named).unwrap();
        assert!(
            pending_digest_at(&root, 400.0).is_none(),
            "digest is once per entry"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_digest_is_bounded_and_counts_the_rest() {
        let root = temp_root("bounded");
        for index in 0..9 {
            write_failed(
                &root,
                &format!("msg-{index}"),
                &format!("line {index} {}", "x".repeat(200)),
                "cancelled",
                100 + index as i64,
            );
        }
        enable_since(&root, 1);
        let (text, _named) = pending_digest_at(&root, 1_000.0).expect("digest");
        assert!(text.chars().count() <= DIGEST_CHARS, "{}", text.len());
        assert!(text.contains("+4 more failed entries"), "{text}");
        for line in text.lines() {
            assert!(line.chars().count() <= 200, "{line}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn queue_digest_queues_once_and_never_digests_itself() {
        let root = temp_root("queue");
        agent_queue::queue::prepare(&root).unwrap();
        write_failed(&root, "msg-1", "hello world", "cancelled", 100);
        enable_since(&root, 1);
        let first = queue_digest_at(&root, 1_000.0).unwrap().expect("queued");
        assert!(first.starts_with(DIGEST_ID_PREFIX), "{first}");
        assert!(root
            .join("inbox.v2")
            .join(format!("{first}.json"))
            .is_file());
        let queued: Value = serde_json::from_str(
            &fs::read_to_string(root.join("inbox.v2").join(format!("{first}.json"))).unwrap(),
        )
        .unwrap();
        assert!(
            queued["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("[agentctl failed-digest]\n")),
            "{queued}"
        );
        // #1157: the digest expires by its own cadence and supersedes a
        // still-pending earlier digest.
        assert_eq!(queued["supersede_key"], "failed-digest", "{queued}");
        assert!(queued["not_after"].as_u64().is_some(), "{queued}");
        assert!(
            queue_digest_at(&root, 1_000.0).unwrap().is_none(),
            "once per entry"
        );
        // Even if the digest item itself lands in failed/, it is excluded.
        let item = fs::read_to_string(root.join("inbox.v2").join(format!("{first}.json"))).unwrap();
        fs::create_dir_all(root.join("failed")).unwrap();
        fs::write(root.join("failed").join(format!("{first}.json")), item).unwrap();
        assert_eq!(failed_entries(&root).len(), 1, "only the real entry");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_pre_existing_backlog_is_summarised_once_never_itemised() {
        let root = temp_root("backlog");
        agent_queue::queue::prepare(&root).unwrap();
        for index in 0..79 {
            write_failed(&root, &format!("old-{index}"), "old news", "cancelled", 100);
        }
        // First run records the baseline now: every entry predates it.
        let now = agent_queue::queue::unix_seconds();
        let (text, named) = pending_digest_at(&root, now).expect("summary digest");
        assert!(text.contains("79 older failed entries"), "{text}");
        assert!(!text.contains("old-0"), "backlog is not itemised: {text}");
        assert_eq!(named.len(), 79, "the summary records them all shown");
        let _ = queue_digest_at(&root, now).unwrap().expect("queued once");
        assert!(
            pending_digest_at(&root, now + 7_200.0).is_none(),
            "summarised once only"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn at_most_one_digest_per_min_interval() {
        let root = temp_root("rate");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 1);
        write_failed(&root, "msg-1", "first", "cancelled", 900);
        assert!(queue_digest_at(&root, 1_000.0).unwrap().is_some());
        write_failed(&root, "msg-2", "second", "cancelled", 1_001);
        assert!(
            queue_digest_at(&root, 1_060.0).unwrap().is_none(),
            "no second digest inside the interval"
        );
        assert!(
            queue_digest_at(&root, 1_000.0 + min_interval_seconds() + 1.0)
                .unwrap()
                .is_some(),
            "one more after the interval"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ack_archives_entries_so_they_stop_appearing() {
        let root = temp_root("ack");
        agent_queue::queue::prepare(&root).unwrap();
        write_failed(&root, "msg-1", "one", "cancelled", 100);
        write_failed(&root, "msg-2", "two", "cancelled", 200);
        let moved = ack_failed(&root, &["msg-1".to_owned()], false).unwrap();
        assert_eq!(moved, ["msg-1"]);
        assert_eq!(failed_entries(&root).len(), 1);
        let archives: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(ARCHIVE_PREFIX))
            .collect();
        assert_eq!(archives.len(), 1);
        assert!(archives[0].path().join("msg-1.json").is_file());
        assert!(ack_failed(&root, &["msg-1".to_owned()], false).is_err());
        let moved = ack_failed(&root, &[], true).unwrap();
        assert_eq!(moved, ["msg-2"]);
        assert!(failed_entries(&root).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_first_line_is_the_first_body_line() {
        let root = temp_root("bodyline");
        write_failed(
            &root,
            "tm-1",
            "[from sim@host-b via agent-teams \u{b7} to: recv@host-a \u{b7} id: tm-1]\n[team message: kind info; expires 2026-01-01; sender proved on host-b]\nthe actual body line\n[reply: agent-teams reply tm-1 --file FILE]",
            "cancelled",
            100,
        );
        let entries = failed_entries(&root);
        assert_eq!(entries[0].first_line, "the actual body line");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn two_concurrent_drainers_show_each_entry_once() {
        // The watcher and an agent's own send path can both reach the
        // digest at the same idle moment: the claim lock means exactly
        // one digest item is queued and each entry is shown once.
        let root = temp_root("concurrent");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 1);
        write_failed(&root, "msg-1", "shown once", "cancelled", 900);
        let root_a = root.clone();
        let root_b = root.clone();
        let (a, b) = std::thread::scope(|scope| {
            let first = scope.spawn(move || queue_digest_at(&root_a, 1_000.0));
            let second = scope.spawn(move || queue_digest_at(&root_b, 1_000.0));
            (first.join().unwrap(), second.join().unwrap())
        });
        let queued: Vec<_> = [a, b].into_iter().filter_map(|r| r.unwrap()).collect();
        assert_eq!(queued.len(), 1, "exactly one drainer queues a digest");
        let inbox_count = fs::read_dir(root.join("inbox.v2")).unwrap().count();
        assert_eq!(inbox_count, 1, "one digest item in the second inbox");
        assert_eq!(
            shown_ids(&root).len(),
            1,
            "shown recorded once, before typing"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unconfirmed_digest_is_discarded_never_retried_or_failed() {
        let root = temp_root("discard");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 1);
        write_failed(&root, "msg-1", "real one", "cancelled", 900);
        let id = queue_digest_at(&root, 1_000.0).unwrap().expect("digest");
        // Its one attempt did not confirm: it is withdrawn, not retried.
        assert!(discard_unconfirmed(&root, &id).unwrap());
        assert!(
            agent_queue::queue::message_state(&root, &id)
                .unwrap()
                .is_none(),
            "digest is gone"
        );
        // Even if a drain filed it to failed/, it is set aside in
        // cancelled/ instead and never appears as a failed entry.
        write_failed(
            &root,
            &id,
            "may not have reached you: msg-1",
            "late_paste_lost",
            950,
        );
        assert!(discard_unconfirmed(&root, &id).unwrap());
        assert!(failed_entries(&root).iter().all(|e| e.id != id));
        assert!(root.join("cancelled").join(format!("{id}.json")).is_file());
        // The set-aside path leaves the queue reachable: cancelled/ is
        // private (0700) like every queue directory, so the queue's own
        // privacy check still passes.
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(root.join("failed"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "cancelled/ must be private");
        }
        assert!(
            agent_queue::queue::validate_existing_queue(&root).is_ok(),
            "queue stays reachable after a set-aside"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_stranded_pending_digest_is_not_withdrawn() {
        // Its paste was typed and may still show: deleting the record
        // would leave the draft unattributable in the composer forever.
        let root = temp_root("stranded-discard");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 1);
        write_failed(&root, "msg-1", "real one", "cancelled", 900);
        let id = queue_digest_at(&root, 1_000.0).unwrap().expect("digest");
        let path = root.join("inbox.v2").join(format!("{id}.json"));
        let mut item: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        item["stranded_at"] = json!(1_000.0);
        fs::write(&path, item.to_string()).unwrap();
        assert!(!discard_unconfirmed(&root, &id).unwrap(), "left pending");
        assert_eq!(
            agent_queue::queue::message_state(&root, &id).unwrap(),
            Some(agent_queue::queue::MessageState::Pending)
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn every_directory_under_a_queue_is_private_after_digest_set_aside_and_ack() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("modes");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 1);
        write_failed(&root, "msg-1", "one", "cancelled", 900);
        write_failed(&root, "msg-2", "two", "cancelled", 950);
        // Digest + set-aside paths.
        let id = queue_digest_at(&root, 1_000.0).unwrap().expect("digest");
        assert!(discard_unconfirmed(&root, &id).unwrap());
        // Ack path (creates failed-archive-<date>/).
        assert_eq!(
            ack_failed(&root, &["msg-2".to_owned()], false).unwrap(),
            ["msg-2"]
        );
        // Walk the whole queue tree: every directory is 0700.
        fn walk(dir: &Path, bad: &mut Vec<String>) {
            let mode = fs::metadata(dir).unwrap().permissions().mode() & 0o777;
            if mode != 0o700 {
                bad.push(format!("{} {mode:04o}", dir.display()));
            }
            for entry in fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, bad);
                }
            }
        }
        let mut bad = Vec::new();
        walk(&root, &mut bad);
        assert!(bad.is_empty(), "non-private queue dirs: {bad:?}");
        assert!(agent_queue::queue::validate_existing_queue(&root).is_ok());
        // A pre-existing 0755 queue subdir (from the old careless create)
        // is reported by the pure queue check, then repaired by the next
        // writer open (`prepare`), so the queue is reachable again.
        fs::set_permissions(root.join("failed"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(agent_queue::queue::validate_existing_queue(&root).is_err());
        agent_queue::queue::prepare(&root).unwrap();
        assert!(agent_queue::queue::validate_existing_queue(&root).is_ok());
        let mode = fs::metadata(root.join("failed"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "repaired by the writer open");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_digest_item_in_failed_is_never_digested_even_without_its_flag() {
        let root = temp_root("selfdigest");
        agent_queue::queue::prepare(&root).unwrap();
        write_failed(
            &root,
            "failed-digest-123",
            "may not have reached you: msg-9 somebody hello",
            "cancelled",
            100,
        );
        write_failed(&root, "msg-1", "real one", "cancelled", 200);
        let entries = failed_entries(&root);
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].id, "msg-1");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_digest_records_exactly_what_its_text_names() {
        // #3034, no damage at all: nine legal 233-byte identifiers named
        // five, showed two and lost the count line, so a delivered digest
        // recorded three entries it never named.
        let root = temp_root("long-ids");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 50);
        let mut ids = Vec::new();
        for index in 0..9 {
            let id = format!("msg-{index}-{}", "a".repeat(227));
            assert_eq!(id.len(), 233);
            file_doc(
                &root,
                &id,
                &json!({"id": id, "text": "x".repeat(200),
                        "sender_agent": "s".repeat(100), "queued_at": 90.0}),
                "cancelled",
                100.0 + f64::from(index),
            );
            ids.push(id);
        }
        let (text, named) = pending_digest_at(&root, 1_000.0).expect("digest");
        assert!(text.chars().count() <= DIGEST_CHARS, "{text}");
        assert!(!named.is_empty() && named.len() < 5, "{named:?}");
        for id in &ids {
            assert_eq!(text.contains(id), named.contains(id), "{id} in {text}");
        }
        assert!(
            text.lines().last() == Some(count_line(9 - named.len()).as_str()),
            "the count is what could not be itemised: {text}"
        );
        // An older summary riding along is reserved, never cut after its
        // identifiers were named, and the count still says the rest.
        file_at(&root, "old-1", "old news", 10.0);
        let (text, named) = pending_digest_at(&root, 1_000.0).expect("digest");
        let itemised = named.len() - 1;
        assert!(text.chars().count() <= DIGEST_CHARS, "{text}");
        assert!(named.contains(&"old-1".to_owned()), "{named:?}");
        for id in &ids {
            assert_eq!(text.contains(id), named.contains(id), "{id} in {text}");
        }
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[lines.len() - 2], count_line(9 - itemised), "{text}");
        assert_eq!(lines[lines.len() - 1], summary_line(1), "{text}");
        // The bound itself: a line that fills it whole stands, and one
        // character past it is no line at all, never truncated into one.
        let entry = |bytes: usize| FailedEntry {
            id: "a".repeat(bytes),
            sender: "s".to_owned(),
            first_line: String::new(),
            label: LABELS[1].to_owned(),
            error: String::new(),
            failed_at: 100,
        };
        assert_eq!(
            digest_text(&[entry(972)])
                .expect("at the cap")
                .chars()
                .count(),
            DIGEST_CHARS
        );
        assert!(digest_text(&[entry(973)]).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn aged_and_repeated_filings_are_digested_by_filing() {
        // #3034: one global boolean dropped an entry that aged past the
        // window while no digest ran, and key presence suppressed a
        // proven-not resend that failed again under its same identifier.
        let root = temp_root("aged");
        agent_queue::queue::prepare(&root).unwrap();
        write_state_file(
            &root,
            &json!({"schema": STATE_SCHEMA, "shown": {}, "enabled_at": 1,
                    "backlog_summarised": true})
            .to_string(),
        );
        file_at(&root, "msg-1", "filed after enablement", 100.0);
        let later = 100.0 + 25.0 * 3600.0;
        let (text, named) = pending_digest_at(&root, later).expect("aged summary");
        assert_eq!(text, summary_line(1));
        assert_eq!(named, ["msg-1"]);
        assert!(queue_digest_at(&root, later).unwrap().is_some());
        assert!(pending_digest_at(&root, later + 3600.0).is_none(), "once");
        // Overflow past one interval ages the same way, and is summarised.
        let root = temp_root("overflow");
        agent_queue::queue::prepare(&root).unwrap();
        write_state_file(
            &root,
            &json!({"schema": STATE_SCHEMA, "shown": {}, "enabled_at": 1,
                    "backlog_summarised": true})
            .to_string(),
        );
        for index in 0..7 {
            file_at(
                &root,
                &format!("msg-{index}"),
                "one of seven",
                100.0 + f64::from(index),
            );
        }
        assert!(queue_digest_at(&root, 200.0).unwrap().is_some());
        assert_eq!(shown_ids(&root).len(), 5);
        let (text, named) =
            pending_digest_at(&root, 200.0 + 25.0 * 3600.0).expect("overflow summary");
        assert_eq!(text, summary_line(2));
        assert_eq!(named.len(), 2, "{named:?}");
        // A refiling later than its shown time digests again; the same
        // instant does not, and a future filing is shown once.
        let root = temp_root("refiled");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 1);
        file_at(&root, "msg-1", "first filing", 100.5);
        assert!(queue_digest_at(&root, 200.0).unwrap().is_some());
        file_at(&root, "msg-1", "same instant", 200.0);
        assert!(pending_digest_at(&root, 300.0).is_none(), "same instant");
        file_at(&root, "msg-1", "failed again", 200.5);
        let (text, named) = pending_digest_at(&root, 300.0).expect("refiling");
        assert!(text.contains("failed again"), "{text}");
        assert_eq!(named, ["msg-1"]);
        let root = temp_root("future");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 1);
        file_at(&root, "msg-1", "future stamped", 5_000.0);
        assert!(queue_digest_at(&root, 1_000.0).unwrap().is_some());
        assert_eq!(shown_ids(&root)["msg-1"], 5_000.0);
        assert!(pending_digest_at(&root, 1_000.0).is_none(), "once");
        // An identifier reused after an acknowledgement is a new filing.
        let root = temp_root("reused");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 1);
        file_at(&root, "msg-1", "first filing", 100.0);
        assert_eq!(
            ack_failed(&root, &["msg-1".to_owned()], false).unwrap(),
            ["msg-1"]
        );
        let shown_at = shown_ids(&root)["msg-1"];
        file_at(&root, "msg-1", "reused and failed", shown_at + 60.0);
        let (text, _) = pending_digest_at(&root, shown_at + 120.0).expect("reused");
        assert!(text.contains("reused and failed"), "{text}");
        for name in ["aged", "overflow", "refiled", "future", "reused"] {
            let _ = fs::remove_dir_all(temp_root_path(name));
        }
    }

    #[test]
    fn legal_identifiers_are_visible_and_digests_are_not() {
        // #3034: `review.error` was dropped as a sidecar that is really
        // `<id>.json.error`, and a raw slash command under a digest-shaped
        // identifier, which the drain keeps filed failed, could not be
        // listed, digested or acknowledged.
        let root = temp_root("legal-ids");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 1);
        file_at(&root, "review.error", "the review failed", 100.0);
        file_doc(
            &root,
            "failed-digest-raw",
            &json!({"id": "failed-digest-raw", "text": "/goal ship it",
                    "sender_agent": "lead", "queued_at": 100.0,
                    "raw_slash": {"sender": "lead"}}),
            "cancelled",
            110.0,
        );
        file_doc(
            &root,
            "flagged-1",
            &json!({"id": "flagged-1", "text": "a digest", "failed_digest": true}),
            "cancelled",
            120.0,
        );
        file_at(&root, "failed-digest-old", "an unflagged digest", 130.0);
        let ids: Vec<String> = failed_entries(&root).into_iter().map(|e| e.id).collect();
        assert_eq!(ids, ["failed-digest-raw", "review.error"]);
        let (_, named) = pending_digest_at(&root, 200.0).expect("digest");
        assert_eq!(named, ["failed-digest-raw", "review.error"]);
        assert_eq!(
            ack_failed(
                &root,
                &["review.error".to_owned(), "failed-digest-raw".to_owned()],
                false
            )
            .unwrap(),
            ["review.error", "failed-digest-raw"]
        );
        assert!(failed_entries(&root).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_summary_digest_in_a_composer_is_agentctls_own_draft() {
        // #3034: the plain control was recognised and the same digest with
        // an older summary riding along was not, so it could wedge the
        // pane as foreign text.
        let root = temp_root("draft-summary");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 50);
        file_at(&root, "msg-1", "memory at 64", 100.0);
        file_at(&root, "old-1", "old news", 10.0);
        let id = queue_digest_at(&root, 200.0).unwrap().expect("queued");
        let item: Value = serde_json::from_str(
            &fs::read_to_string(root.join("inbox.v2").join(format!("{id}.json"))).unwrap(),
        )
        .unwrap();
        let draft = item["text"].as_str().unwrap().to_owned();
        assert!(draft.contains("older failed entry"), "{draft}");
        let named = digest_draft_entries(&root, &draft).expect("own draft");
        assert_eq!(named.len(), 1);
        assert_eq!(named[0].0, "msg-1");
        // Cut where the composer stopped drawing the summary, it is still
        // that digest; one line of another voice is not.
        assert!(digest_draft_entries(&root, &draft[..draft.len() - 10]).is_some());
        assert!(digest_draft_entries(&root, &format!("{draft}\nlet me check first")).is_none());
        assert!(
            digest_draft_entries(&root, &draft.replace("summarised once", "summarised twice"))
                .is_none()
        );
        // A count trailer, and both trailers in the order the plan writes
        // them, are judged the same way.
        let root = temp_root("draft-count");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 50);
        for index in 0..7 {
            file_at(
                &root,
                &format!("msg-{index}"),
                "one of seven",
                100.0 + f64::from(index),
            );
        }
        file_at(&root, "old-1", "old news", 10.0);
        let id = queue_digest_at(&root, 200.0).unwrap().expect("queued");
        let item: Value = serde_json::from_str(
            &fs::read_to_string(root.join("inbox.v2").join(format!("{id}.json"))).unwrap(),
        )
        .unwrap();
        let draft = item["text"].as_str().unwrap().to_owned();
        assert!(draft.contains("+2 more failed entries"), "{draft}");
        assert!(draft.contains("older failed entry"), "{draft}");
        assert_eq!(digest_draft_entries(&root, &draft).expect("own").len(), 5);
        assert!(digest_draft_entries(&root, &format!("{draft} please")).is_none());
        for name in ["draft-summary", "draft-count"] {
            let _ = fs::remove_dir_all(temp_root_path(name));
        }
    }

    #[test]
    fn damaged_state_is_refused_by_mutators_and_left_alone() {
        // #3034: `shown: []` returned success recording nothing, `[]`
        // panicked after an acknowledgement moved its entry, a directory
        // left a live digest on each failed call, a pipe hung under the
        // digest lock, corrupt bytes were overwritten with shown emptied,
        // and a huge stamp stopped digests for ever.
        use std::os::unix::fs::PermissionsExt;
        fn refused(root: &Path) -> (bool, bool, bool, bool) {
            (
                queue_digest_at(root, 1_000.0).is_err(),
                ack_failed(root, &["msg-1".to_owned()], false).is_err(),
                record_shown(root, &["msg-1".to_owned()]).is_err(),
                pending_digest_at(root, 1_000.0).is_none(),
            )
        }
        let valid = json!({"schema": STATE_SCHEMA, "shown": {}, "enabled_at": 1}).to_string();
        let cases: Vec<(&str, Option<String>)> = vec![
            ("array", Some("[]".to_owned())),
            (
                "shown-array",
                Some(json!({"schema": STATE_SCHEMA, "shown": [], "enabled_at": 1}).to_string()),
            ),
            (
                "string-time",
                Some(
                    json!({"schema": STATE_SCHEMA, "shown": {"msg-1": "yesterday"},
                           "enabled_at": 1})
                    .to_string(),
                ),
            ),
            (
                "planted-key",
                Some(json!({"schema": STATE_SCHEMA, "shown": {"../../x": 1}}).to_string()),
            ),
            (
                "wrong-schema",
                Some(json!({"schema": "other/v1", "shown": {}, "enabled_at": 1}).to_string()),
            ),
            (
                "duplicate-keys",
                Some(format!(
                    "{{\"schema\": {STATE_SCHEMA:?}, \"shown\": {{}}, \"shown\": {{}}}}"
                )),
            ),
            (
                "huge-enabled",
                Some(format!(
                    "{{\"schema\": {STATE_SCHEMA:?}, \"shown\": {{}}, \"enabled_at\": 1e100}}"
                )),
            ),
            (
                "huge-last",
                Some(format!(
                    "{{\"schema\": {STATE_SCHEMA:?}, \"shown\": {{}}, \"enabled_at\": 1, \
                     \"last_digest_at\": 1e100}}"
                )),
            ),
            (
                "flag-string",
                Some(
                    json!({"schema": STATE_SCHEMA, "shown": {}, "backlog_summarised": "yes"})
                        .to_string(),
                ),
            ),
            ("corrupt", Some("{".to_owned())),
            ("directory", None),
            ("pipe", None),
            ("link", None),
            ("hard-link", None),
            ("public", None),
            ("over-cap", None),
        ];
        for (name, bytes) in cases {
            let root = temp_root(&format!("state-{name}"));
            agent_queue::queue::prepare(&root).unwrap();
            file_at(&root, "msg-1", "real one", 100.0);
            let state = root.join(SHOWN_FILE);
            match (name, &bytes) {
                (_, Some(bytes)) => write_state_file(&root, bytes),
                ("directory", _) => fs::create_dir(&state).unwrap(),
                ("pipe", _) => fifo(&state),
                ("link", _) => {
                    let outside = root.join("outside-state");
                    fs::write(&outside, &valid).unwrap();
                    fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
                    std::os::unix::fs::symlink(&outside, &state).unwrap();
                }
                ("hard-link", _) => {
                    write_state_file(&root, &valid);
                    fs::hard_link(&state, root.join("state-hard")).unwrap();
                }
                ("public", _) => {
                    write_state_file(&root, &valid);
                    fs::set_permissions(&state, fs::Permissions::from_mode(0o644)).unwrap();
                }
                _ => {
                    let file = fs::File::create(&state).unwrap();
                    file.set_len(MAX_STATE_BYTES + 1).unwrap();
                    fs::set_permissions(&state, fs::Permissions::from_mode(0o600)).unwrap();
                }
            }
            let before = bytes.as_ref().map(|_| fs::read(&state).unwrap());
            let outcome = if name == "pipe" {
                // On a thread, so a hang is this case failing, not the suite.
                let (sender, receiver) = std::sync::mpsc::channel();
                let worker = root.clone();
                std::thread::spawn(move || {
                    let _ = sender.send(refused(&worker));
                });
                receiver
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .expect("a pipe at the state answers")
            } else {
                refused(&root)
            };
            assert_eq!(outcome, (true, true, true, true), "{name}");
            assert!(shown_ids(&root).is_empty(), "{name}");
            assert!(
                root.join("failed/msg-1.json").exists(),
                "{name}: nothing moved"
            );
            assert!(
                names_in(&root.join("inbox.v2")).is_empty(),
                "{name}: nothing queued"
            );
            assert!(
                names_in(&root)
                    .iter()
                    .all(|name| !name.starts_with(ARCHIVE_PREFIX)),
                "{name}"
            );
            if let Some(before) = before {
                assert_eq!(fs::read(&state).unwrap(), before, "{name}: bytes alone");
            }
            if name == "over-cap" {
                assert_eq!(fs::metadata(&state).unwrap().len(), MAX_STATE_BYTES + 1);
            }
            if name == "link" {
                assert_eq!(
                    fs::read_to_string(root.join("outside-state")).unwrap(),
                    valid
                );
            }
            let _ = fs::remove_dir_all(&root);
        }
        // Unknown keys still load and are kept, for forward compatibility.
        let root = temp_root("state-unknown");
        agent_queue::queue::prepare(&root).unwrap();
        write_state_file(
            &root,
            &json!({"schema": STATE_SCHEMA, "shown": {}, "enabled_at": 1, "future": 7}).to_string(),
        );
        file_at(&root, "msg-1", "real one", 100.0);
        assert!(queue_digest_at(&root, 200.0).unwrap().is_some());
        let state: Value =
            serde_json::from_str(&fs::read_to_string(root.join(SHOWN_FILE)).unwrap()).unwrap();
        assert_eq!(state["future"], 7, "{state}");
        assert_eq!(
            state["last_digest_at"], 200.0,
            "the supplied clock: {state}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn damaged_items_stay_listed_by_identifier_without_quoted_text() {
        // #3034: a linked item quoted outside text under the link's
        // identifier, a pipe blocked the scan, a huge stamp sorted newest
        // for ever, and sender text carried a raw escape and a line of
        // its own. Skipping a damaged item would hide a failure.
        let root = temp_root("damaged-items");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 1);
        file_at(&root, "msg-1", "the healthy one", 100.0);
        let failed = root.join("failed");
        fifo(&failed.join("msg-pipe.json"));
        let outside = root.join("outside-item");
        fs::write(
            &outside,
            json!({"id": "msg-link", "text": "OUTSIDE TEXT"}).to_string(),
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, failed.join("msg-link.json")).unwrap();
        fs::create_dir(failed.join("msg-dir.json")).unwrap();
        fs::File::create(failed.join("msg-huge.json"))
            .unwrap()
            .set_len(MAX_ITEM_BYTES + 1)
            .unwrap();
        file_doc(
            &root,
            "msg-mismatch",
            &json!({"id": "somebody-else", "text": "SECRET TEXT"}),
            "cancelled",
            110.0,
        );
        fs::write(failed.join("msg-corrupt.json"), "raw first line\nmore").unwrap();
        file_at(&root, "msg-sidecar", "sidecar is a pipe", 120.0);
        fs::remove_file(failed.join("msg-sidecar.json.error")).unwrap();
        fifo(&failed.join("msg-sidecar.json.error"));
        file_doc(
            &root,
            "msg-sender",
            &json!({"id": "msg-sender", "text": "body line",
                    "sender_agent": "\u{1b}[31mlead\ninjected own line",
                    "queued_at": 100.0}),
            &format!("\u{1b}[31mbroken\nsecond line {}", "e".repeat(900)),
            130.0,
        );
        file_doc(
            &root,
            "msg-stamp",
            &json!({"id": "msg-stamp", "text": "huge stamp", "queued_at": 90.0}),
            "cancelled",
            1e100,
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = root.clone();
        std::thread::spawn(move || {
            let _ = sender.send(failed_entries(&worker));
        });
        let entries = receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("pipes in failed/ answer");
        let by_id = |id: &str| entries.iter().find(|e| e.id == id).expect(id);
        for id in [
            "msg-pipe",
            "msg-link",
            "msg-dir",
            "msg-huge",
            "msg-mismatch",
        ] {
            let entry = by_id(id);
            assert_eq!(entry.first_line, "", "{entry:?}");
            assert!(!entry.error.is_empty(), "{entry:?}");
            assert!(!entry.error.contains("OUTSIDE"), "{entry:?}");
            assert!(!entry.error.contains("SECRET"), "{entry:?}");
        }
        assert!(by_id("msg-huge")
            .error
            .contains(&MAX_ITEM_BYTES.to_string()));
        assert_eq!(by_id("msg-1").first_line, "the healthy one");
        assert_eq!(by_id("msg-corrupt").first_line, "raw first line");
        assert_eq!(by_id("msg-sidecar").first_line, "sidecar is a pipe");
        assert!(
            by_id("msg-sidecar").error.contains("sidecar"),
            "{:?}",
            by_id("msg-sidecar")
        );
        assert_ne!(by_id("msg-stamp").failed_at, i64::MAX);
        let sender = by_id("msg-sender");
        assert!(sender.sender.contains(r"\u{1b}[31mlead"), "{sender:?}");
        assert!(!sender.sender.contains("injected"), "{sender:?}");
        assert!(sender.error.chars().count() <= ERROR_CHARS, "{sender:?}");
        for entry in &entries {
            for text in [&entry.sender, &entry.first_line, &entry.error] {
                assert!(!text.chars().any(char::is_control), "{entry:?}");
            }
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ack_prechecks_everything_before_creating_or_moving() {
        // #3034: a duplicated identifier archived first and then errored,
        // same-day reuse overwrote the first archived filing, a
        // nonexistent digest-prefixed identifier answered success, and one
        // stray filename blocked `--all` unnamed.
        use std::os::unix::ffi::OsStringExt;
        let root = temp_root("ack-duplicate");
        agent_queue::queue::prepare(&root).unwrap();
        file_at(&root, "msg-1", "first filing", 100.0);
        assert_eq!(
            ack_failed(&root, &["msg-1".to_owned(), "msg-1".to_owned()], false).unwrap(),
            ["msg-1"]
        );
        assert!(shown_ids(&root).contains_key("msg-1"));
        let archive = names_in(&root)
            .into_iter()
            .find(|name| name.starts_with(ARCHIVE_PREFIX))
            .expect("archive");
        file_at(&root, "msg-1", "second filing", 200.0);
        let error = ack_failed(&root, &["msg-1".to_owned()], false).expect_err("collision");
        assert!(error.contains("refusing to replace"), "{error}");
        assert!(
            fs::read_to_string(root.join(&archive).join("msg-1.json"))
                .unwrap()
                .contains("first filing"),
            "the first filing stands"
        );
        assert!(
            fs::read_to_string(root.join("failed/msg-1.json"))
                .unwrap()
                .contains("second filing"),
            "the second filing stands"
        );
        // A sidecar destination alone is judged before the item moves.
        let root = temp_root("ack-sidecar-destination");
        agent_queue::queue::prepare(&root).unwrap();
        file_at(&root, "msg-1", "real one", 100.0);
        let archive = root.join(format!(
            "failed-archive-{}",
            archive_date(agent_queue::queue::unix_seconds())
        ));
        fs::create_dir(&archive).unwrap();
        fs::write(archive.join("msg-1.json.error"), "earlier").unwrap();
        assert!(ack_failed(&root, &["msg-1".to_owned()], false).is_err());
        assert!(root.join("failed/msg-1.json").exists());
        // A digest, a ghost and a missing entry create nothing at all.
        let root = temp_root("ack-nothing");
        agent_queue::queue::prepare(&root).unwrap();
        file_at(&root, "failed-digest-old", "a digest", 100.0);
        for id in ["failed-digest-old", "failed-digest-ghost", "msg-ghost"] {
            assert!(ack_failed(&root, &[id.to_owned()], false).is_err(), "{id}");
        }
        assert!(
            names_in(&root)
                .iter()
                .all(|name| !name.starts_with(ARCHIVE_PREFIX)
                    && name != ".failed-digest.lock"
                    && name != ".delivery.lock"
                    && name != SHOWN_FILE),
            "{:?}",
            names_in(&root)
        );
        // A stray name under `--all` is refused by name, UTF-8 or not.
        let root = temp_root("ack-stray");
        agent_queue::queue::prepare(&root).unwrap();
        file_at(&root, "msg-1", "real one", 100.0);
        fs::write(root.join("failed/a b.json"), "{}").unwrap();
        let error = ack_failed(&root, &[], true).expect_err("stray");
        assert!(error.contains("a b.json"), "{error}");
        assert!(root.join("failed/msg-1.json").exists());
        fs::remove_file(root.join("failed/a b.json")).unwrap();
        let stray = std::ffi::OsString::from_vec(vec![0xff, b'.', b'j', b's', b'o', b'n']);
        fs::write(root.join("failed").join(&stray), "{}").unwrap();
        let error = ack_failed(&root, &[], true).expect_err("non-UTF-8 stray");
        assert!(error.contains("not a message id filename"), "{error}");
        assert!(root.join("failed/msg-1.json").exists());
        for name in [
            "ack-duplicate",
            "ack-sidecar-destination",
            "ack-nothing",
            "ack-stray",
        ] {
            let _ = fs::remove_dir_all(temp_root_path(name));
        }
    }

    #[test]
    fn a_state_write_failure_after_enqueue_leaves_no_live_digest() {
        // #3034: the digest was queued before it could be recorded, in two
        // writes, so each failed call left a live digest whose identifier
        // the watcher never learned and could never discard.
        let root = temp_root("write-failure");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 1);
        file_at(&root, "msg-1", "real one", 900.0);
        {
            let _lock = digest_lock(&root).unwrap();
            let error = queue_digest_locked(&root, 1_000.0, &|_, _| {
                Err("the state write failed".to_owned())
            })
            .expect_err("the write's error");
            assert_eq!(error, "the state write failed");
        }
        assert!(
            names_in(&root.join("inbox.v2")).is_empty(),
            "no live digest"
        );
        assert!(shown_ids(&root).is_empty(), "nothing recorded");
        let id = queue_digest_at(&root, 1_000.0)
            .unwrap()
            .expect("queued now");
        // A null stamp typed nothing, so the unconfirmed digest is
        // withdrawn rather than left pending for ever.
        let path = root.join("inbox.v2").join(format!("{id}.json"));
        let mut item: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        item["stranded_at"] = Value::Null;
        fs::write(&path, item.to_string()).unwrap();
        assert!(discard_unconfirmed(&root, &id).unwrap());
        assert!(names_in(&root.join("inbox.v2")).is_empty());
        // Non-finite environment intervals and an insane clock fall back or
        // refuse, before anything is created.
        for value in [
            None,
            Some("inf"),
            Some("-inf"),
            Some("nan"),
            Some("0"),
            Some("-1"),
            Some("x"),
        ] {
            assert_eq!(parse_interval(value, 30.0), 30.0, "{value:?}");
        }
        assert_eq!(parse_interval(Some("2.5"), 30.0), 2.5);
        let root = temp_root("bad-now");
        agent_queue::queue::prepare(&root).unwrap();
        for now in [f64::NAN, f64::INFINITY, -1.0, 1e100] {
            assert!(queue_digest_at(&root, now).is_err(), "{now}");
            assert!(pending_digest_at(&root, now).is_none(), "{now}");
        }
        assert!(!root.join(DIGEST_LOCK).exists());
        for name in ["write-failure", "bad-now"] {
            let _ = fs::remove_dir_all(temp_root_path(name));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_digest_lock_replaced_while_a_writer_waits_is_refused() {
        // No sleep: this test holds the flock, and the writer has opened
        // the old lock exactly when a second descriptor in this process
        // names that device and inode. Only then is the path replaced and
        // the old lock let go (#3034, the #3028 staging).
        use fs2::FileExt;
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("replaced-lock");
        agent_queue::queue::prepare(&root).unwrap();
        enable_since(&root, 1);
        file_at(&root, "msg-1", "real one", 900.0);
        let lock_path = root.join(DIGEST_LOCK);
        let held =
            agent_queue::fsio::open_private_lock(&lock_path, "test failed digest lock").unwrap();
        held.lock_exclusive().unwrap();
        let metadata = held.metadata().unwrap();
        let identity = (metadata.dev(), metadata.ino());
        let open_copies = || {
            fs::read_dir("/proc/self/fd").map_or(0, |entries| {
                entries
                    .filter_map(std::result::Result::ok)
                    .filter_map(|entry| fs::metadata(entry.path()).ok())
                    .filter(|metadata| (metadata.dev(), metadata.ino()) == identity)
                    .count()
            })
        };
        assert_eq!(open_copies(), 1);
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = root.clone();
        std::thread::spawn(move || {
            let _ = sender.send(queue_digest_at(&worker, 1_000.0));
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while open_copies() < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "the writer never opened the lock it waits on"
            );
            if let Ok(result) = receiver.try_recv() {
                panic!("the writer finished while the lock was held: {result:?}");
            }
            std::thread::yield_now();
        }
        fs::remove_file(&lock_path).unwrap();
        fs::write(&lock_path, "").unwrap();
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600)).unwrap();
        drop(held);
        let error = receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the writer answers")
            .expect_err("locking the old inode is refused");
        assert!(error.contains("replaced"), "{error}");
        assert!(names_in(&root.join("inbox.v2")).is_empty());
        // The replacement is the lock now, and a fresh writer uses it.
        assert!(queue_digest_at(&root, 1_000.0).unwrap().is_some());
        let _ = fs::remove_dir_all(&root);
    }
}
