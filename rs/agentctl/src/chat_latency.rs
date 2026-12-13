//! Per-profile chat latency summaries (#801 chat-latency-summaries) and their stamps, jams,
//! archive and weekly export (#897 chat-latency-stamps).
//!
//! Each request is folded once (marked on its own record) into a per-day
//! summary file under `<bridge-state>/latency/`, keyed by the bridge,
//! coordinator and the stamps it carried at delivery: model, effort,
//! adapter, harness, launch profile, role, protocol, and whether it was
//! admitted inside a jam. Summaries are bounded: ten stages over fixed
//! log buckets, well under a kilobyte a day. Folding is exact-once live and
//! in backfill because the request record itself carries `folded_at`.
//!
//! Beside them, in directories of their own: `latency-records/<day>.jsonl`
//! keeps one row of timings and stamps (no message text) per folded request,
//! `latency-exports/<week>.json` the weekly export, and `latency-jams.jsonl`
//! the jam windows. Everything is pruned after [`RETENTION_DAYS`].
//!
//! A summary directory is keyed by every raw stamp, in a name that always
//! fits a path component, and a summary that is present but corrupt is
//! refused with its bytes left alone rather than reset (#3026
//! chat-latency-state-failures). The weekly export refuses an in-window
//! summary it cannot read where a listing skips it, the jam and row files
//! cannot hang a fold, and a day is a real `YYYY-MM-DD` date.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Stage names in order. The last two split `delivered_to_first_reply` where the target's
/// transcript is followed (#897 chat-latency-stamps): until its first tool call (thinking, or
/// waiting for its turn), and from then until the first reply (its tools and what follows).
pub const STAGES: [&str; 10] = [
    "posted_to_admitted",
    "admitted_to_ack",
    "ack_to_delivered",
    "delivered_to_first_reply",
    "posted_to_first_reply",
    "admitted_to_delivered",
    "delivered_to_first_tool",
    "first_tool_to_first_reply",
    // #1313: headless ingestion splits at queue acceptance, so it can
    // be compared with a terminal target's admitted -> typed.
    "admitted_to_accepted",
    "accepted_to_delivered",
];

/// Bucket upper bounds in milliseconds (log-spaced); the last bucket is
/// open-ended. 15 buckets.
pub const EDGES_MS: [u64; 14] = [
    100, 250, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 60_000, 150_000, 300_000, 600_000,
    1_500_000, 3_600_000,
];

/// The bucket a duration falls in.
#[must_use]
pub fn bucket_of(millis: u64) -> usize {
    EDGES_MS
        .iter()
        .position(|edge| millis < *edge)
        .unwrap_or(EDGES_MS.len())
}

/// A human bucket range such as `10-25 s`. A bucket past the last one is
/// the last bucket, which is open-ended.
#[must_use]
pub fn bucket_label(bucket: usize) -> String {
    let bucket = bucket.min(EDGES_MS.len());
    let lo = if bucket == 0 { 0 } else { EDGES_MS[bucket - 1] };
    if bucket >= EDGES_MS.len() {
        return format!("{}+", human(lo));
    }
    let hi = EDGES_MS[bucket];
    if lo >= 1_000 && hi <= 60_000 {
        return format!("{}-{} s", lo / 1_000, hi / 1_000);
    }
    format!("{}-{}", human(lo), human(hi))
}

fn human(millis: u64) -> String {
    if millis < 1_000 {
        format!("{millis} ms")
    } else if millis < 60_000 {
        format!("{} s", millis / 1_000)
    } else {
        format!("{} min", millis / 60_000)
    }
}

/// A safe file-name slug for one profile value; the raw value stays in
/// the file, so the slug only needs to be stable and safe.
#[must_use]
pub fn slug(value: &str) -> String {
    let slug: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let slug = if slug.len() > 48 {
        slug[..48].trim_end_matches('-').to_owned()
    } else {
        slug
    };
    if slug.is_empty() {
        "unknown".to_owned()
    } else {
        slug
    }
}

/// The value a stamp gets when its source does not say (#897): never a guess.
pub const UNKNOWN: &str = "unknown";

fn unknown() -> String {
    UNKNOWN.to_owned()
}

/// What one request is folded under: the bridge, the agent it served, and the stamps that
/// agent's request carried at delivery (#801, #897 chat-latency-stamps).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldKey {
    /// Bridge name (its state directory's name).
    pub bridge: String,
    /// The agent the request was delivered to.
    pub coordinator: String,
    /// Model, as the agent record or its launch profile names it.
    pub model: String,
    /// Effective reasoning effort.
    pub effort: String,
    /// `tui` or `headless`.
    pub adapter: String,
    /// Harness (`claude`, `codex`, `muse`, `agentcloud`, `unknown` ...).
    pub harness: String,
    /// Launch profile name.
    pub profile: String,
    /// Role: `coordinator`, `liaison`, `coordinator-hands`, `worker`, or as labelled.
    pub role: String,
    /// Protocol: `self-tooling`, `hands-delegating`, or as labelled.
    pub protocol: String,
    /// Whether the request was admitted inside a jam window known when it was folded.
    pub jammed: bool,
}

impl FoldKey {
    /// A key with every stamp unknown, as a request folded before #897 has.
    #[must_use]
    pub fn unstamped(bridge: &str, coordinator: &str) -> Self {
        Self {
            bridge: bridge.to_owned(),
            coordinator: coordinator.to_owned(),
            model: unknown(),
            effort: unknown(),
            adapter: unknown(),
            harness: unknown(),
            profile: unknown(),
            role: unknown(),
            protocol: unknown(),
            jammed: false,
        }
    }
}

/// One day's summary for one profile.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Summary {
    /// Schema marker.
    pub schema: String,
    /// Bridge agent name.
    pub bridge: String,
    /// Coordinator agent name.
    pub coordinator: String,
    /// Raw model value (the file name carries its slug).
    pub model: String,
    /// Raw effort value.
    pub effort: String,
    /// Adapter: `tui` or `headless` (registry record's harness mode).
    pub adapter: String,
    /// Harness (#897); `unknown` in a summary written before it was stamped.
    #[serde(default = "unknown")]
    pub harness: String,
    /// Launch profile name (#897).
    #[serde(default = "unknown")]
    pub profile: String,
    /// Role (#897).
    #[serde(default = "unknown")]
    pub role: String,
    /// Protocol (#897).
    #[serde(default = "unknown")]
    pub protocol: String,
    /// Whether these requests were admitted inside a jam window (#897).
    #[serde(default)]
    pub jammed: bool,
    /// ET day, `YYYY-MM-DD`.
    pub day: String,
    /// Per-stage bucket counts.
    pub stages: BTreeMap<String, Vec<u32>>,
    /// Requests folded into this file.
    pub folded: u64,
}

/// The directory a summary lives in: `<state>/latency/<key>/` (#3026
/// chat-latency-state-failures). The readable part is the five original
/// slugs, each cut to 43 characters here, and every name then carries a
/// digest of the whole raw key: bridge, coordinator, model, effort,
/// adapter, harness, launch profile, role and protocol, each
/// length-prefixed so no separator a value can hold joins two keys, and
/// the jammed flag. A slug alone cannot name a profile, because it
/// lowercases, folds punctuation and non-ASCII away and truncates, so
/// two ordinary model names shared one directory and the second folded
/// into the first's raw values. The cut slugs and the 32 hex digits keep
/// the longest name at 252 bytes, inside a path component. The digest is
/// 128 bits of a hash, not the key itself, so it separates keys without
/// naming them.
///
/// Old directories are not renamed, and a directory two profiles already
/// shared cannot be unmixed. Readers scan every directory and group by
/// the raw stamps in the files, so a day split between an old and a new
/// directory merges in a listing and an export, prune judges both by
/// their file days, and the old names age out under [`RETENTION_DAYS`].
#[must_use]
pub fn summary_dir(state: &Path, key: &FoldKey) -> PathBuf {
    use sha2::{Digest, Sha256};
    // A slug is ASCII, so this cuts characters, and a plus cannot appear
    // in one, so the readable parts stay readable as parts.
    let cut = |value: &str| {
        let slug = slug(value);
        slug[..slug.len().min(43)].trim_end_matches('-').to_owned()
    };
    let mut name = format!(
        "{}+{}+{}+{}+{}",
        cut(&key.bridge),
        cut(&key.coordinator),
        cut(&key.model),
        cut(&key.effort),
        cut(&key.adapter)
    );
    let mut digest = Sha256::new();
    digest.update(b"agentctl.chat-latency-summary-dir/1");
    for field in [
        &key.bridge,
        &key.coordinator,
        &key.model,
        &key.effort,
        &key.adapter,
        &key.harness,
        &key.profile,
        &key.role,
        &key.protocol,
    ] {
        digest.update(u64::try_from(field.len()).unwrap_or(u64::MAX).to_le_bytes());
        digest.update(field.as_bytes());
    }
    digest.update([u8::from(key.jammed)]);
    let digest = digest.finalize();
    name.push('+');
    for byte in &digest[..16] {
        name.push_str(&format!("{byte:02x}"));
    }
    state.join("latency").join(name)
}

const SUMMARY_SCHEMA: &str = "agentctl.chat-latency/1";
// One summary, at most. Every raw stamp comes out of a request record
// capped at 512 KiB, the bridge is one path component and the histograms
// are fixed, so a summary a record can ask this module to write is well
// inside it. The well-under-a-kilobyte day in the module doc is a typical
// size, not a bound, and a fold refuses an encoded summary past this
// before writing, so it never writes a file its reader refuses.
const MAX_SUMMARY_BYTES: usize = 1_024 * 1_024;

/// One regular file of this account, or `None` when it is missing
/// (#3026). No link is followed, so a dangling link is not missing, and
/// `O_NONBLOCK` means a pipe where a summary or the jam file belongs is
/// refused by the type check instead of blocking a fold under the state
/// lock, and with it every bridge writer. The type and owner are asked
/// through the descriptor. A capped summary, replaced by atomic rename,
/// has its cap refused from the opened length before any byte is read,
/// at most the cap plus one byte read, and any length change while it is
/// read refused rather than returned in part. The uncapped jam file is
/// appended in place, by the operator outside a fold's lock too, so it
/// is a snapshot instead: exactly the opened length is read, bytes
/// appended after that length was taken are ignored, and only a short
/// read, which is shrinkage, is refused. A concurrent jam append can
/// therefore not turn every jam into none; a partly visible final line
/// is left for [`read_jams`] to skip as unparseable. No mode or
/// link-count claim: summaries are written at the umask's mode inside
/// the private state root, so the private contract the other state
/// readers keep would refuse every summary already there. A same-length
/// in-place rewrite during a read is not detected.
fn read_regular_file(path: &Path, maximum: Option<usize>) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read as _;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !metadata.file_type().is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err(format!(
            "{} is not a regular file of this account",
            path.display()
        ));
    }
    if let Some(maximum) =
        maximum.filter(|maximum| metadata.len() > u64::try_from(*maximum).unwrap_or(u64::MAX))
    {
        return Err(format!(
            "{} is {} bytes, over the {maximum}-byte latency limit",
            path.display(),
            metadata.len()
        ));
    }
    // Capped, one byte past the cap, so a summary that grows while it
    // is read shows a length of its own instead of a torn copy.
    // Uncapped, exactly the opened length, so the length check below
    // can fail only on a short read and an append after the snapshot
    // is ignored.
    let limit = maximum.map_or(metadata.len(), |maximum| {
        u64::try_from(maximum).unwrap_or(u64::MAX).saturating_add(1)
    });
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(limit)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != metadata.len() {
        return Err(format!("{} changed while it was read", path.display()));
    }
    Ok(Some(bytes))
}

/// A day that may be a path component: a real `YYYY-MM-DD` date.
fn require_day(day: &str) -> Result<(), String> {
    if day_number(day).is_some() {
        Ok(())
    } else {
        Err(format!("{day:?} is not a YYYY-MM-DD date"))
    }
}

/// Strict JSON judged as a summary (#3026): duplicate keys are refused
/// rather than last-wins, the schema is exactly this one, the day is a
/// real date, and every stage vector present has the fixed buckets and
/// sums to at most `folded`. Missing known stages stay legal and unknown
/// stages are kept, because the stage list has grown under this schema
/// with the edges unchanged, so an old summary reads and a newer stage is
/// not dropped by a fold. An unknown top-level key still goes at the next
/// fold, which writes the fields it knows.
fn decode_summary(path: &Path, bytes: &[u8]) -> Result<Summary, String> {
    let summary: Summary = chat_subscription_plugin::decode_strict_json(bytes)
        .map_err(|error| format!("{} is not a chat latency summary: {error}", path.display()))?;
    if summary.schema != SUMMARY_SCHEMA {
        return Err(format!(
            "{} has schema {:?}, expected {SUMMARY_SCHEMA}",
            path.display(),
            summary.schema
        ));
    }
    if day_number(&summary.day).is_none() {
        return Err(format!(
            "{} is for {:?}, which is not a YYYY-MM-DD date",
            path.display(),
            summary.day
        ));
    }
    for (stage, counts) in &summary.stages {
        if counts.len() != EDGES_MS.len() + 1 {
            return Err(format!(
                "{} stage {stage:?} has {} buckets, expected {}",
                path.display(),
                counts.len(),
                EDGES_MS.len() + 1
            ));
        }
        let total: u64 = counts.iter().map(|count| u64::from(*count)).sum();
        if total > summary.folded {
            return Err(format!(
                "{} stage {stage:?} counts {total} requests of {} folded",
                path.display(),
                summary.folded
            ));
        }
    }
    Ok(summary)
}

/// Load one summary file, or a fresh empty one when it is missing.
/// Absence alone is fresh (#3026): a summary that is present but
/// truncated, corrupt, unreadable, of another schema, another profile
/// or another day, or with a stage vector no fold wrote, is refused with
/// its bytes left alone instead of being reset or folded into.
///
/// # Errors
/// `day` is not a real date, or the file is present and cannot be read
/// as `key`'s summary of `day`.
pub fn load(path: &Path, key: &FoldKey, day: &str) -> Result<Summary, String> {
    require_day(day)?;
    if let Some(bytes) = read_regular_file(path, Some(MAX_SUMMARY_BYTES))? {
        let summary = decode_summary(path, &bytes)?;
        let raw = [
            &summary.bridge,
            &summary.coordinator,
            &summary.model,
            &summary.effort,
            &summary.adapter,
            &summary.harness,
            &summary.profile,
            &summary.role,
            &summary.protocol,
        ];
        let wanted = [
            &key.bridge,
            &key.coordinator,
            &key.model,
            &key.effort,
            &key.adapter,
            &key.harness,
            &key.profile,
            &key.role,
            &key.protocol,
        ];
        if raw != wanted || summary.jammed != key.jammed || summary.day != day {
            return Err(format!(
                "{} is a summary of another profile or day",
                path.display()
            ));
        }
        return Ok(summary);
    }
    Ok(Summary {
        schema: SUMMARY_SCHEMA.to_owned(),
        bridge: key.bridge.clone(),
        coordinator: key.coordinator.clone(),
        model: key.model.clone(),
        effort: key.effort.clone(),
        adapter: key.adapter.clone(),
        harness: key.harness.clone(),
        profile: key.profile.clone(),
        role: key.role.clone(),
        protocol: key.protocol.clone(),
        jammed: key.jammed,
        day: day.to_owned(),
        stages: STAGES
            .iter()
            .map(|stage| ((*stage).to_owned(), vec![0; EDGES_MS.len() + 1]))
            .collect(),
        folded: 0,
    })
}

/// Write `bytes` to `path` through a unique temporary file, synced before the rename.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    {
        let mut file = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        std::io::Write::write_all(&mut file, bytes).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// Fold one request's stage durations (milliseconds, missing = skipped)
/// into its day file. Atomic tmp-plus-rename write. A summary already
/// there that cannot be read as this profile's day is refused with its
/// bytes left alone (#3026), and a bucket or `folded` at its maximum is
/// an error rather than a panic under the caller's state lock.
///
/// # Errors
/// `day` is not a real date, the summary present is refused, a count is
/// at its maximum, the encoded summary is past the reader's limit, or an
/// I/O or serialization error.
pub fn fold(
    state: &Path,
    key: &FoldKey,
    day: &str,
    durations: &[Option<u64>; STAGES.len()],
) -> Result<(), String> {
    require_day(day)?;
    let dir = summary_dir(state, key);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{day}.json"));
    let mut summary = load(&path, key, day)?;
    for (stage, duration) in STAGES.iter().zip(durations.iter()) {
        if let Some(millis) = duration {
            let bucket = &mut summary
                .stages
                .entry((*stage).to_owned())
                .or_insert_with(|| vec![0; EDGES_MS.len() + 1])[bucket_of(*millis)];
            *bucket = bucket
                .checked_add(1)
                .ok_or_else(|| format!("{} stage {stage:?} is at its maximum", path.display()))?;
        }
    }
    summary.folded = summary
        .folded
        .checked_add(1)
        .ok_or_else(|| format!("{} is at its maximum folded count", path.display()))?;
    let bytes = serde_json::to_vec(&summary).map_err(|e| e.to_string())?;
    if bytes.len() > MAX_SUMMARY_BYTES {
        return Err(format!(
            "{} would be {} bytes, over the {MAX_SUMMARY_BYTES}-byte latency limit",
            path.display(),
            bytes.len()
        ));
    }
    write_atomic(&path, &bytes)
}

/// The summary a scan found at `path`, which must carry its file's day.
/// A scan cannot judge an old directory name, so a summary copied into a
/// second directory is still counted twice.
fn read_summary(path: &Path, day: &str) -> Result<Summary, String> {
    let bytes = read_regular_file(path, Some(MAX_SUMMARY_BYTES))?
        .ok_or_else(|| format!("cannot read {}: it is missing", path.display()))?;
    let summary = decode_summary(path, &bytes)?;
    if summary.day != day {
        return Err(format!(
            "{} is a summary of {}, not its file's day {day}",
            path.display(),
            summary.day
        ));
    }
    Ok(summary)
}

/// Every summary in the window, in one scan behind the listing and the
/// export (#3026). A missing `latency/` is empty, a non-directory entry
/// and a file that is not a real day's `.json` are not summaries, and an
/// in-window summary must read through the bounded regular-file reader,
/// validate, and carry its file's day. The strict form errors on a
/// directory it cannot list or a summary it cannot read, naming the
/// path; the listing's form skips what fails. Ties in the sort break on
/// the whole raw key and then the path, so the order is the same on every
/// run, an old and a new directory for one day included. No cap on
/// directories or files in a scan.
fn scan_window(
    state: &Path,
    since: &str,
    until: &str,
    strict: bool,
) -> Result<Vec<Summary>, String> {
    let root = state.join("latency");
    let dirs = match std::fs::read_dir(&root) {
        Ok(dirs) => dirs,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) if strict => {
            return Err(format!("cannot list {}: {error}", root.display()));
        }
        Err(_) => return Ok(Vec::new()),
    };
    let mut out: Vec<(PathBuf, Summary)> = Vec::new();
    for dir in dirs {
        let dir = match dir {
            Ok(dir) => dir,
            Err(error) if strict => {
                return Err(format!("cannot list {}: {error}", root.display()));
            }
            Err(_) => continue,
        };
        match dir.file_type() {
            Ok(kind) if kind.is_dir() => {}
            Ok(_) => continue,
            Err(error) if strict => {
                return Err(format!("cannot list {}: {error}", dir.path().display()));
            }
            Err(_) => continue,
        }
        let files = match std::fs::read_dir(dir.path()) {
            Ok(files) => files,
            Err(error) if strict => {
                return Err(format!("cannot list {}: {error}", dir.path().display()));
            }
            Err(_) => continue,
        };
        for file in files {
            let file = match file {
                Ok(file) => file,
                Err(error) if strict => {
                    return Err(format!("cannot list {}: {error}", dir.path().display()));
                }
                Err(_) => continue,
            };
            let name = file.file_name();
            let Some(day) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
                continue;
            };
            if day_number(day).is_none() || day < since || day > until {
                continue;
            }
            let path = file.path();
            match read_summary(&path, day) {
                Ok(summary) => out.push((path, summary)),
                Err(error) if strict => return Err(error),
                Err(_) => {}
            }
        }
    }
    fn fields(summary: &Summary) -> [&String; 10] {
        [
            &summary.model,
            &summary.effort,
            &summary.adapter,
            &summary.day,
            &summary.bridge,
            &summary.coordinator,
            &summary.harness,
            &summary.profile,
            &summary.role,
            &summary.protocol,
        ]
    }
    out.sort_by(|a, b| {
        fields(&a.1)
            .cmp(&fields(&b.1))
            .then(a.1.jammed.cmp(&b.1.jammed))
            .then(a.0.cmp(&b.0))
    });
    Ok(out.into_iter().map(|(_, summary)| summary).collect())
}

/// Every summary in the window, for a listing. A summary that cannot be
/// read is skipped in silence here, where the weekly export refuses it
/// (#3026).
#[must_use]
pub fn read_window(state: &Path, since: &str, until: &str) -> Vec<Summary> {
    scan_window(state, since, until, false).unwrap_or_default()
}

/// Merge summaries of one profile across days: stage counts summed.
#[must_use]
pub fn merge(summaries: &[&Summary]) -> BTreeMap<String, Vec<u32>> {
    let mut stages: BTreeMap<String, Vec<u32>> = STAGES
        .iter()
        .map(|stage| ((*stage).to_owned(), vec![0; EDGES_MS.len() + 1]))
        .collect();
    for summary in summaries {
        for (stage, counts) in &summary.stages {
            let target = stages
                .entry(stage.clone())
                .or_insert_with(|| vec![0; EDGES_MS.len() + 1]);
            for (i, count) in counts.iter().enumerate() {
                if i < target.len() {
                    target[i] = target[i].saturating_add(*count);
                }
            }
        }
    }
    stages
}

/// The bucket holding the `fraction` quantile of a stage, if any.
#[must_use]
pub fn quantile_bucket(counts: &[u32], fraction: f64) -> Option<usize> {
    let total: u64 = counts.iter().map(|c| u64::from(*c)).sum();
    if total == 0 {
        return None;
    }
    let target = (fraction * total as f64).ceil() as u64;
    let mut seen = 0u64;
    for (bucket, count) in counts.iter().enumerate() {
        seen += u64::from(*count);
        if seen >= target {
            return Some(bucket);
        }
    }
    Some(counts.len() - 1)
}

/// The dimensions `chat latency --by` groups by (#897). `profile` keeps its #801 meaning, the
/// model, effort and adapter together; `launch-profile` is the launch profile's name.
pub const DIMENSIONS: [&str; 9] = [
    "profile",
    "model",
    "effort",
    "adapter",
    "harness",
    "launch-profile",
    "role",
    "protocol",
    "coordinator",
];

/// The dimensions named by `by`, a comma-separated list of [`DIMENSIONS`], with `profile`
/// expanded to `model`, `effort` and `adapter`.
///
/// # Errors
/// A name that is not a dimension, or an empty list.
pub fn parse_dimensions(by: &str) -> Result<Vec<&'static str>, String> {
    let mut out: Vec<&'static str> = Vec::new();
    for name in by.split(',').map(str::trim).filter(|name| !name.is_empty()) {
        let expanded: &[&'static str] = match name {
            "profile" => &["model", "effort", "adapter"],
            other => match DIMENSIONS.iter().find(|known| **known == other) {
                Some(known) => std::slice::from_ref(known),
                None => {
                    return Err(format!(
                        "--by takes a comma-separated list of {}; {other:?} is not one",
                        DIMENSIONS.join(", ")
                    ))
                }
            },
        };
        for dimension in expanded {
            if !out.contains(dimension) {
                out.push(dimension);
            }
        }
    }
    if out.is_empty() {
        return Err(format!(
            "--by needs one or more of {}",
            DIMENSIONS.join(", ")
        ));
    }
    Ok(out)
}

/// A summary's value for one dimension from [`parse_dimensions`].
#[must_use]
pub fn dimension<'a>(summary: &'a Summary, name: &str) -> &'a str {
    match name {
        "model" => &summary.model,
        "effort" => &summary.effort,
        "adapter" => &summary.adapter,
        "harness" => &summary.harness,
        "launch-profile" => &summary.profile,
        "role" => &summary.role,
        "protocol" => &summary.protocol,
        "coordinator" => &summary.coordinator,
        _ => UNKNOWN,
    }
}

/// `summaries` grouped by the values of `dimensions`, leaving out jammed ones when
/// `exclude_jams`.
#[must_use]
pub fn group<'a>(
    summaries: &'a [Summary],
    dimensions: &[&str],
    exclude_jams: bool,
) -> BTreeMap<Vec<String>, Vec<&'a Summary>> {
    let mut groups: BTreeMap<Vec<String>, Vec<&Summary>> = BTreeMap::new();
    for summary in summaries {
        if exclude_jams && summary.jammed {
            continue;
        }
        let values = dimensions
            .iter()
            .map(|name| dimension(summary, name).to_owned())
            .collect();
        groups.entry(values).or_default().push(summary);
    }
    groups
}

/// The stages of a group of summaries as JSON: count, median and p90 buckets, and counts.
#[must_use]
pub fn stages_json(group: &[&Summary]) -> serde_json::Map<String, serde_json::Value> {
    merge(group)
        .iter()
        .map(|(stage, counts)| {
            (
                stage.clone(),
                serde_json::json!({
                    "n": counts.iter().map(|count| u64::from(*count)).sum::<u64>(),
                    "median": quantile_bucket(counts, 0.5).map(bucket_label),
                    "p90": quantile_bucket(counts, 0.9).map(bucket_label),
                    "counts": counts,
                }),
            )
        })
        .collect()
}

/// How long jam windows, stamped records, exports and day summaries are kept (#897).
pub const RETENTION_DAYS: i64 = 90;
/// The jam windows, one JSON object per line.
pub const JAMS_FILE: &str = "latency-jams.jsonl";
/// One `<ET day>.jsonl` of stamped request rows per day.
pub const RECORDS_DIR: &str = "latency-records";
/// One `<ISO week>.json` export per week.
pub const EXPORTS_DIR: &str = "latency-exports";
/// The causes a jam window is given. A delivery that waits while the agent works is queueing,
/// the latency being measured, and never a jam.
pub const JAM_CAUSES: [&str; 8] = [
    "composer-blocked",
    "pane-lock",
    "queue-held",
    "refused-retry",
    "target-down",
    "bridge-restart",
    "provider-gap",
    "other",
];
/// A blocked delivery that lasted at least this long, from when it was first blocked, marks a
/// jam window.
pub const JAM_AFTER_MILLIS: u64 = 5 * 60 * 1_000;

/// A period in which the bridge could not deliver (#897): requests admitted inside one are left
/// out by `chat latency --exclude-jams`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Jam {
    /// Start, Unix milliseconds.
    pub start_millis: u64,
    /// End, Unix milliseconds.
    pub end_millis: u64,
    /// One of [`JAM_CAUSES`].
    pub cause: String,
    /// `bridge` (marked on a slow delivery) or `operator` (`chat jam`).
    pub source: String,
    /// The request whose delivery marked it, for a bridge mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    /// What happened, for an operator mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Append one line to `path`, creating it private (0600). No link is
/// followed and `O_NONBLOCK` keeps a pipe at the jam file or a day's rows
/// from blocking the open until a reader comes, under the caller's state
/// lock (#3026); what was opened must be a regular file of this account
/// before a byte is written.
fn append_line(path: &Path, line: &str) -> Result<(), String> {
    use std::io::Write as _;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !metadata.file_type().is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err(format!(
            "{} is not a regular file of this account",
            path.display()
        ));
    }
    file.write_all(format!("{line}\n").as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Record a jam window.
///
/// # Errors
/// An unknown cause, an end before the start, or an I/O error.
pub fn append_jam(state: &Path, jam: &Jam) -> Result<(), String> {
    if !JAM_CAUSES.contains(&jam.cause.as_str()) {
        return Err(format!(
            "jam cause {:?} is not one of {}",
            jam.cause,
            JAM_CAUSES.join(", ")
        ));
    }
    if jam.end_millis < jam.start_millis {
        return Err("a jam window cannot end before it starts".to_owned());
    }
    let line = serde_json::to_string(jam).map_err(|e| e.to_string())?;
    append_line(&state.join(JAMS_FILE), &line)
}

/// Every readable jam window; a line that does not parse is skipped.
/// Missing, a pipe, a link or another account's file is no jams, so a
/// pipe here cannot hang the fold that reads the jams first (#3026). No
/// cap: the file is [`RETENTION_DAYS`] of blocked deliveries and operator
/// notes and no writer bounds it, so a number here would be invented.
/// It is read as a snapshot of its opened length, because the operator
/// appends in place outside a fold's lock, so an append racing the read
/// is ignored rather than turning every jam into none. A jam line is
/// not revalidated.
#[must_use]
pub fn read_jams(state: &Path) -> Vec<Jam> {
    let Ok(Some(bytes)) = read_regular_file(&state.join(JAMS_FILE), None) else {
        return Vec::new();
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Whether `at_millis` falls inside any of `jams`.
#[must_use]
pub fn in_jam(jams: &[Jam], at_millis: u64) -> bool {
    jams.iter()
        .any(|jam| (jam.start_millis..=jam.end_millis).contains(&at_millis))
}

/// The jam cause a delivery error names, when it says the delivery was blocked: a stranded paste
/// or a draft in the composer, a wait for the pane's lock, a held or paused queue, a refusal that
/// is retried, or a target that is down. `None` for anything else, above all an agent that is
/// busy, which is queueing behind its work rather than a jam.
#[must_use]
pub fn jam_cause(error: &str) -> Option<&'static str> {
    let error = error.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| error.contains(word));
    if has(&[
        "did not become idle",
        "running turn",
        "last status=working",
        "busy",
    ]) {
        None
    } else if has(&[
        "stranded",
        "composer already holds",
        "draft",
        "menu or dialog",
    ]) {
        Some("composer-blocked")
    } else if error.match_indices("lock").any(|(at, _)| {
        // "lock" as a word of its own, not inside "blocked" or "clock".
        !error[..at].ends_with(|c: char| c.is_ascii_alphabetic())
    }) {
        Some("pane-lock")
    } else if has(&["paused", "on hold", "held by", "hold "]) {
        Some("queue-held")
    } else if has(&[
        "wrapper is down",
        "not running",
        "is stopped",
        "no live",
        "dead",
    ]) {
        Some("target-down")
    } else if has(&["refus"]) {
        Some("refused-retry")
    } else {
        None
    }
}

/// Append one stamped request row (timings and stamps, no text) to its day's archive.
///
/// # Errors
/// `day` is not a real date, or an I/O or serialization error.
pub fn append_record(state: &Path, day: &str, row: &serde_json::Value) -> Result<(), String> {
    require_day(day)?;
    let dir = state.join(RECORDS_DIR);
    create_private_dir(&dir)?;
    let line = serde_json::to_string(row).map_err(|e| e.to_string())?;
    append_line(&dir.join(format!("{day}.jsonl")), &line)
}

fn create_private_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))
}

/// The day number (days since 1970-01-01) of a real `YYYY-MM-DD` date
/// (#3026): exactly ten bytes, digits and the two hyphens, a year from 1
/// to 9999 and the real month lengths under the Gregorian leap rule, so
/// 31 February is refused rather than read as a day in March.
#[must_use]
pub fn day_number(day: &str) -> Option<i64> {
    let bytes = day.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let number = |held: &[u8]| -> Option<i64> {
        held.iter().try_fold(0i64, |value, byte| {
            byte.is_ascii_digit()
                .then(|| value * 10 + i64::from(byte - b'0'))
        })
    };
    let (year, month, date) = (
        number(&bytes[..4])?,
        number(&bytes[5..7])?,
        number(&bytes[8..])?,
    );
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let length = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    ((1..=9999).contains(&year) && (1..=length).contains(&date)).then(|| days(year, month, date))
}

/// `YYYY-MM-DD` of a day number.
#[must_use]
pub fn day_string(number: i64) -> String {
    let (y, m, d) = civil(number);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The ISO week holding day number `number`: its Monday's day number and its label, such as
/// `2026-W45`.
#[must_use]
pub fn iso_week(number: i64) -> (i64, String) {
    // 1970-01-01 was a Thursday.
    let monday = number - (number + 3).rem_euclid(7);
    let thursday = monday + 3;
    let (year, _, _) = civil(thursday);
    let week = (thursday - days(year, 1, 1)) / 7 + 1;
    (monday, format!("{year:04}-W{week:02}"))
}

/// Write the export of the ISO week starting on day number `monday`: every summary of its days,
/// grouped by every stamp and by whether it was jammed. Timings only. A
/// summary in the week that cannot be read is an error naming it, and
/// nothing is written (#3026), because an export of what was left would
/// be kept for good and pruned on schedule. A missing `latency/` exports
/// empty.
///
/// # Errors
/// A summary directory cannot be listed, an in-window summary cannot be
/// read, or an I/O or serialization error.
pub fn export_week(state: &Path, monday: i64, now_millis: u64) -> Result<PathBuf, String> {
    let (monday, label) = iso_week(monday);
    let (from, until) = (day_string(monday), day_string(monday + 6));
    let summaries = scan_window(state, &from, &until, true)?;
    let mut dimensions = DIMENSIONS[1..].to_vec();
    dimensions.retain(|name| *name != "coordinator");
    let mut groups: BTreeMap<(Vec<String>, bool), Vec<&Summary>> = BTreeMap::new();
    for summary in &summaries {
        let values = dimensions
            .iter()
            .map(|name| dimension(summary, name).to_owned())
            .collect();
        groups
            .entry((values, summary.jammed))
            .or_default()
            .push(summary);
    }
    let groups: Vec<serde_json::Value> = groups
        .iter()
        .map(|((values, jammed), group)| {
            let mut row = serde_json::Map::new();
            for (name, value) in dimensions.iter().zip(values) {
                row.insert((*name).to_owned(), serde_json::json!(value));
            }
            row.insert("jammed".to_owned(), serde_json::json!(jammed));
            row.insert(
                "folded".to_owned(),
                serde_json::json!(group
                    .iter()
                    .fold(0u64, |total, summary| total.saturating_add(summary.folded))),
            );
            row.insert(
                "stages".to_owned(),
                serde_json::Value::Object(stages_json(group)),
            );
            serde_json::Value::Object(row)
        })
        .collect();
    let document = serde_json::json!({
        "schema": "agentctl-chat-latency-export/v1",
        "week": label,
        "from": from,
        "until": until,
        "generated_at_millis": now_millis,
        "bucket_edges_millis": EDGES_MS,
        "groups": groups,
    });
    let dir = state.join(EXPORTS_DIR);
    create_private_dir(&dir)?;
    let path = dir.join(format!("{label}.json"));
    let bytes = serde_json::to_vec_pretty(&document).map_err(|e| e.to_string())?;
    write_atomic(&path, &bytes)?;
    Ok(path)
}

/// Remove what is older than [`RETENTION_DAYS`] before ET day `today`: day summaries, stamped
/// record days, exports whose week ended before then, and jam windows that ended before then.
/// Returns how many files were removed and jam windows dropped.
#[must_use]
pub fn prune(state: &Path, today: &str) -> usize {
    let Some(cutoff) = day_number(today).map(|today| today - RETENTION_DAYS) else {
        return 0;
    };
    let old_day = |name: &str, suffix: &str| {
        name.strip_suffix(suffix)
            .and_then(day_number)
            .is_some_and(|day| day < cutoff)
    };
    let mut removed = 0;
    let mut remove = |path: &Path| {
        if std::fs::remove_file(path).is_ok() {
            removed += 1;
        }
    };
    if let Ok(dirs) = std::fs::read_dir(state.join("latency")) {
        for dir in dirs.flatten() {
            let Ok(files) = std::fs::read_dir(dir.path()) else {
                continue;
            };
            for file in files.flatten() {
                if old_day(&file.file_name().to_string_lossy(), ".json") {
                    remove(&file.path());
                }
            }
            let _ = std::fs::remove_dir(dir.path());
        }
    }
    if let Ok(files) = std::fs::read_dir(state.join(RECORDS_DIR)) {
        for file in files.flatten() {
            if old_day(&file.file_name().to_string_lossy(), ".jsonl") {
                remove(&file.path());
            }
        }
    }
    if let Ok(files) = std::fs::read_dir(state.join(EXPORTS_DIR)) {
        for file in files.flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            let ended = name
                .strip_suffix(".json")
                .and_then(|label| {
                    let (year, week) = label.split_once("-W")?;
                    let (year, week): (i64, i64) = (year.parse().ok()?, week.parse().ok()?);
                    let (first_monday, _) = iso_week(days(year, 1, 4));
                    Some(first_monday + (week - 1) * 7 + 6)
                })
                .is_some_and(|last| last < cutoff);
            if ended {
                remove(&file.path());
            }
        }
    }
    let jams = read_jams(state);
    let cutoff_millis = u64::try_from(cutoff.max(0)).unwrap_or(0) * 86_400_000;
    let kept: Vec<&Jam> = jams
        .iter()
        .filter(|jam| jam.end_millis >= cutoff_millis)
        .collect();
    if kept.len() < jams.len() {
        let text: String = kept
            .iter()
            .filter_map(|jam| serde_json::to_string(jam).ok())
            .map(|line| line + "\n")
            .collect();
        if write_atomic(&state.join(JAMS_FILE), text.as_bytes()).is_ok() {
            removed += jams.len() - kept.len();
        }
    }
    removed
}

/// The weekly upkeep the service runs (#897): once the export of the last full ISO week before
/// `now_millis` is missing, write it, then prune. Returns the export written, if any. Only a
/// regular file, no link followed, counts as a written export (#3026), so a pipe at its path is
/// replaced by the atomic rename instead of stopping the week and the prune; a regular but
/// corrupt export still counts as written.
///
/// # Errors
/// The export cannot be written.
pub fn maintain(state: &Path, now_millis: u64) -> Result<Option<PathBuf>, String> {
    let today = et_date(now_millis as f64 / 1_000.0);
    let Some(number) = day_number(&today) else {
        return Ok(None);
    };
    let (this_monday, _) = iso_week(number);
    let (last_monday, label) = iso_week(this_monday - 7);
    let held = state.join(EXPORTS_DIR).join(format!("{label}.json"));
    if std::fs::symlink_metadata(&held).is_ok_and(|metadata| metadata.file_type().is_file()) {
        return Ok(None);
    }
    let path = export_week(state, last_monday, now_millis)?;
    let _ = prune(state, &today);
    Ok(Some(path))
}

/// The ET calendar date (`YYYY-MM-DD`) of a Unix time (US DST rules).
#[must_use]
pub fn et_date(unix_secs: f64) -> String {
    let est_days = ((unix_secs - 5.0 * 3600.0).div_euclid(86_400.0)) as i64;
    let (year, _, _) = civil(est_days);
    let start = nth_sunday(year, 3, 2);
    let end = nth_sunday(year, 11, 1);
    let offset = if (start..end).contains(&est_days) {
        -4.0
    } else {
        -5.0
    } * 3600.0;
    let (y, m, d) = civil(((unix_secs + offset).div_euclid(86_400.0)) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

fn nth_sunday(year: i64, month: i64, n: i64) -> i64 {
    let first = days(year, month, 1);
    first + (7 - (first + 4).rem_euclid(7)) % 7 + (n - 1) * 7
}
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let mp = (m + 9) % 12;
    era * 146_097 + (y - era * 400) * 365 + (y - era * 400) / 4 - (y - era * 400) / 100
        + (153 * mp + 2) / 5
        + d
        - 1
        - 719_468
}
fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if m <= 2 { y + 1 } else { y },
        m,
        doy - (153 * mp + 2) / 5 + 1,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> FoldKey {
        FoldKey {
            model: "m".into(),
            effort: "high".into(),
            adapter: "tui".into(),
            ..FoldKey::unstamped("b", "c")
        }
    }

    /// Durations with only the first stage present.
    fn first(millis: Option<u64>) -> [Option<u64>; STAGES.len()] {
        let mut durations = [None; STAGES.len()];
        durations[0] = millis;
        durations
    }

    #[test]
    fn buckets_slugs_and_quantiles() {
        assert_eq!(bucket_of(99), 0);
        assert_eq!(bucket_of(100), 1);
        assert_eq!(bucket_of(3_600_000), 14);
        assert_eq!(bucket_label(7), "10-25 s");
        assert_eq!(slug("Claude Opus 4.5/high"), "claude-opus-4-5-high");
        let key = FoldKey {
            model: "m".into(),
            effort: "e".into(),
            adapter: "tui".into(),
            ..FoldKey::unstamped("a-b", "c")
        };
        // #3026: the readable slugs, then 32 hex digits of whole-key digest.
        let held = summary_dir(Path::new("/s"), &key);
        let name = held.file_name().unwrap().to_str().unwrap();
        let (readable, digest) = name.rsplit_once('+').unwrap();
        assert_eq!(readable, "a-b+c+m+e+tui");
        assert_eq!(digest.len(), 32);
        assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(bucket_label(15), bucket_label(14), "past the last bucket");
        assert_eq!(bucket_label(100), bucket_label(14));
        assert_eq!(slug(""), "unknown");
        let mut counts = vec![0; 15];
        counts[7] = 10;
        assert_eq!(quantile_bucket(&counts, 0.5), Some(7));
        assert_eq!(quantile_bucket(&counts, 0.9), Some(7));
    }

    #[test]
    fn fold_is_bounded_and_readable() {
        let dir = std::env::temp_dir().join(format!("latency-test-{}", std::process::id()));
        let state = dir.as_path();
        for _ in 0..3 {
            fold(state, &key(), "2026-11-03", &first(Some(12_000))).unwrap();
        }
        let all = read_window(state, "2026-11-01", "2026-11-30");
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].folded, 3);
        assert_eq!(all[0].stages["posted_to_admitted"][7], 3);
        let raw = std::fs::read(summary_dir(state, &key()).join("2026-11-03.json")).unwrap();
        assert!(raw.len() < 1_024, "{} bytes", raw.len());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn window_merge_and_json_shape() {
        // The CLI's window merge: one profile's days merged before
        // quantiles, and the --json document built from the same values.
        let dir = std::env::temp_dir().join(format!("latency-merge-{}", std::process::id()));
        let state = dir.as_path();
        for day in ["2026-11-03", "2026-11-04"] {
            fold(state, &key(), day, &first(Some(12_000))).unwrap();
        }
        fold(state, &key(), "2026-11-04", &first(Some(120))).unwrap();
        let all = read_window(state, "2026-11-01", "2026-11-30");
        assert_eq!(all.len(), 2, "both days in the window");
        let merged = merge(&all.iter().collect::<Vec<_>>());
        let counts = &merged["posted_to_admitted"];
        assert_eq!(counts.iter().sum::<u32>(), 3, "days summed");
        assert_eq!(counts[bucket_of(12_000)], 2);
        assert_eq!(counts[bucket_of(120)], 1);
        // Median of [120, 12000, 12000] ms is the 12 s bucket.
        assert_eq!(quantile_bucket(counts, 0.5), Some(bucket_of(12_000)));
        assert_eq!(
            bucket_label(quantile_bucket(counts, 0.5).unwrap()),
            "10-25 s"
        );
        // A narrower window excludes the first day.
        let one = read_window(state, "2026-11-04", "2026-11-04");
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].folded, 2);
        // The --json shape: the summary serializes with its raw profile.
        let json = serde_json::to_value(&all[0]).unwrap();
        assert_eq!(json["model"], "m");
        assert_eq!(json["folded"], 1);
        assert_eq!(
            json["stages"]["posted_to_admitted"][bucket_of(12_000)],
            serde_json::json!(1)
        );
        std::fs::remove_dir_all(&dir).ok();
    }
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("latency-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn stamped_requests_fold_apart_and_group_by_any_dimension() {
        // #897 chat-latency-stamps: role and protocol keep requests apart, the directory name
        // stays short whatever the stamps hold, and jammed summaries can be left out.
        let state = scratch("stamps");
        let liaison = FoldKey {
            harness: "claude".into(),
            profile: "coordinator".into(),
            role: "liaison".into(),
            protocol: "hands-delegating".into(),
            ..key()
        };
        let worker = FoldKey {
            role: "worker".into(),
            protocol: "self-tooling".into(),
            profile: "x".repeat(200),
            ..key()
        };
        let jammed = FoldKey {
            jammed: true,
            ..liaison.clone()
        };
        for (fold_key, millis) in [(&liaison, 2_000), (&worker, 30_000), (&jammed, 900_000)] {
            fold(&state, fold_key, "2026-11-05", &first(Some(millis))).unwrap();
        }
        assert_ne!(summary_dir(&state, &liaison), summary_dir(&state, &jammed));
        let name = summary_dir(&state, &worker);
        assert!(name.file_name().unwrap().len() < 120, "{}", name.display());
        let all = read_window(&state, "2026-11-01", "2026-11-30");
        assert_eq!(all.len(), 3);
        let by_role = group(&all, &parse_dimensions("role,protocol").unwrap(), false);
        assert_eq!(by_role.len(), 2);
        assert_eq!(
            by_role[&vec!["liaison".to_owned(), "hands-delegating".to_owned()]].len(),
            2
        );
        let clean = group(&all, &["role"], true);
        assert_eq!(
            clean[&vec!["liaison".to_owned()]].len(),
            1,
            "the jammed one is left out"
        );
        assert_eq!(
            parse_dimensions("profile,role").unwrap(),
            ["model", "effort", "adapter", "role"]
        );
        assert!(parse_dimensions("colour")
            .unwrap_err()
            .contains("\"colour\""));
        assert!(parse_dimensions(" , ").is_err());
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn jam_windows_are_checked_kept_and_matched() {
        let state = scratch("jams");
        let jam = Jam {
            start_millis: 1_000,
            end_millis: 5_000,
            cause: "composer-blocked".into(),
            source: "bridge".into(),
            request: Some("k".into()),
            note: None,
        };
        append_jam(&state, &jam).unwrap();
        assert!(append_jam(
            &state,
            &Jam {
                cause: "gremlins".into(),
                ..jam.clone()
            }
        )
        .unwrap_err()
        .contains("not one of"));
        assert!(append_jam(
            &state,
            &Jam {
                end_millis: 10,
                ..jam.clone()
            }
        )
        .is_err());
        let jams = read_jams(&state);
        assert_eq!(jams, [jam]);
        assert!(in_jam(&jams, 1_000) && in_jam(&jams, 5_000) && !in_jam(&jams, 5_001));
        // A delivery that waits while the agent works is queueing, not a jam.
        for (error, cause) in [
            ("pane p1: the prompt still sits at the bottom of the screen (stranded)", Some("composer-blocked")),
            ("pane p1 composer already holds unsubmitted text \"x\"", Some("composer-blocked")),
            ("timed out waiting for the pane lock", Some("pane-lock")),
            ("the queue is blocked behind another sender", None),
            ("the queue is paused", Some("queue-held")),
            ("the headless wrapper is down", Some("target-down")),
            ("agentterm refused the paste; retrying", Some("refused-retry")),
            ("message m remains pending: pane p1 did not become idle/done within 0s; last status=working", None),
            ("pane p1: agentterm shows a running turn, and Enter would steer it", None),
            ("something else", None),
        ] {
            assert_eq!(jam_cause(error), cause, "{error}");
        }
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn weeks_export_once_and_old_latency_stats_are_pruned() {
        let state = scratch("export");
        let day = day_number("2026-11-05").unwrap();
        assert_eq!(day_string(day), "2026-11-05");
        let (monday, label) = iso_week(day);
        assert_eq!(
            (day_string(monday).as_str(), label.as_str()),
            ("2026-11-02", "2026-W45")
        );
        assert_eq!(iso_week(day_number("2027-01-01").unwrap()).1, "2026-W53");
        fold(&state, &key(), "2026-10-28", &first(Some(2_000))).unwrap();
        fold(
            &state,
            &FoldKey {
                jammed: true,
                ..key()
            },
            "2026-10-29",
            &first(Some(9_000)),
        )
        .unwrap();
        // 2026-11-05 12:00 ET: last week is 2026-W44, 10-26 to 11-01.
        let now = 1_793_898_000_000;
        let path = maintain(&state, now).unwrap().expect("written");
        assert!(
            path.ends_with("latency-exports/2026-W44.json"),
            "{}",
            path.display()
        );
        let export: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(export["from"], "2026-10-26");
        assert_eq!(export["until"], "2026-11-01");
        assert_eq!(
            export["groups"].as_array().unwrap().len(),
            2,
            "jammed apart"
        );
        assert_eq!(export["groups"][0]["stages"]["posted_to_admitted"]["n"], 1);
        assert!(maintain(&state, now).unwrap().is_none(), "once a week");
        // 91 days before 2026-11-05 is 2026-08-06: everything of that day goes.
        let old = "2026-08-06";
        fold(&state, &key(), old, &first(Some(1))).unwrap();
        append_record(&state, old, &serde_json::json!({"key": "old"})).unwrap();
        append_record(&state, "2026-11-05", &serde_json::json!({"key": "new"})).unwrap();
        let old_millis = u64::try_from(day_number(old).unwrap()).unwrap() * 86_400_000;
        let old_jam = Jam {
            start_millis: old_millis,
            end_millis: old_millis + 1,
            cause: "other".into(),
            source: "operator".into(),
            request: None,
            note: Some("old".into()),
        };
        append_jam(&state, &old_jam).unwrap();
        append_jam(
            &state,
            &Jam {
                start_millis: now,
                end_millis: now,
                ..old_jam.clone()
            },
        )
        .unwrap();
        std::fs::write(state.join(EXPORTS_DIR).join("2026-W30.json"), "{}").unwrap();
        assert_eq!(prune(&state, "2026-11-05"), 4);
        assert!(!summary_dir(&state, &key())
            .join(format!("{old}.json"))
            .exists());
        assert!(summary_dir(&state, &key()).join("2026-10-28.json").exists());
        assert!(!state
            .join(RECORDS_DIR)
            .join(format!("{old}.jsonl"))
            .exists());
        assert!(state.join(RECORDS_DIR).join("2026-11-05.jsonl").exists());
        assert_eq!(read_jams(&state).len(), 1);
        assert!(path.exists(), "a recent export stays");
        std::fs::remove_dir_all(&state).ok();
    }

    /// One summary as a fold would have written it (#3026 fixtures).
    fn held(key: &FoldKey, day: &str, folded: u64) -> Summary {
        Summary {
            schema: SUMMARY_SCHEMA.into(),
            bridge: key.bridge.clone(),
            coordinator: key.coordinator.clone(),
            model: key.model.clone(),
            effort: key.effort.clone(),
            adapter: key.adapter.clone(),
            harness: key.harness.clone(),
            profile: key.profile.clone(),
            role: key.role.clone(),
            protocol: key.protocol.clone(),
            jammed: key.jammed,
            day: day.into(),
            stages: STAGES
                .iter()
                .map(|stage| ((*stage).to_owned(), vec![0; EDGES_MS.len() + 1]))
                .collect(),
            folded,
        }
    }

    fn key_of(summary: &Summary) -> FoldKey {
        FoldKey {
            bridge: summary.bridge.clone(),
            coordinator: summary.coordinator.clone(),
            model: summary.model.clone(),
            effort: summary.effort.clone(),
            adapter: summary.adapter.clone(),
            harness: summary.harness.clone(),
            profile: summary.profile.clone(),
            role: summary.role.clone(),
            protocol: summary.protocol.clone(),
            jammed: summary.jammed,
        }
    }

    fn put(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn make_fifo(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    /// On a thread, so a pipe regression fails a test instead of hanging
    /// the suite in the open.
    fn without_hanging<T: Send + 'static>(
        what: &str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap_or_else(|_| panic!("{what} must not hang"))
    }

    #[test]
    fn raw_keys_a_slug_would_join_fold_apart() {
        // #3026, through fold and the scan, not the name alone: every key
        // here shared a slug or a stamp digest with another, under the
        // same stamps where that is the point.
        let state = scratch("raw-keys");
        let stamped = FoldKey {
            harness: "claude".into(),
            profile: "coordinator".into(),
            role: "liaison".into(),
            protocol: "hands-delegating".into(),
            ..key()
        };
        let model = |model: String| FoldKey {
            model,
            ..stamped.clone()
        };
        let opus = model("Claude Opus 4.5".into());
        let keys = vec![
            opus.clone(),
            model("claude-opus-4-5".into()),
            model(String::new()),
            model("モデル".into()),
            model("unknown".into()),
            model(format!("{}one", "a".repeat(48))),
            model(format!("{}two", "a".repeat(48))),
            // A NUL separator joins these two stamp pairs into one input.
            FoldKey {
                model: "nul".into(),
                harness: "a\0b".into(),
                profile: "c".into(),
                ..stamped.clone()
            },
            FoldKey {
                model: "nul".into(),
                harness: "a".into(),
                profile: "b\0c".into(),
                ..stamped.clone()
            },
            FoldKey {
                jammed: true,
                ..opus
            },
        ];
        for (at, fold_key) in keys.iter().enumerate() {
            for _ in 0..=at {
                fold(&state, fold_key, "2026-11-05", &first(Some(10))).unwrap();
            }
        }
        let all = read_window(&state, "2026-11-01", "2026-11-30");
        assert_eq!(all.len(), keys.len(), "one summary a raw key: {all:?}");
        for (at, fold_key) in keys.iter().enumerate() {
            let summary = all
                .iter()
                .find(|summary| key_of(summary) == *fold_key)
                .unwrap_or_else(|| panic!("no summary of {fold_key:?}"));
            assert_eq!(summary.folded, at as u64 + 1, "{fold_key:?}");
            assert_eq!(summary.stages["posted_to_admitted"][0], at as u32 + 1);
        }
        let by_model = group(&all, &["model"], false);
        assert_eq!(by_model.len(), 8, "the jammed and NUL pairs share a model");
        assert_eq!(by_model[&vec!["Claude Opus 4.5".to_owned()]].len(), 2);
        assert_eq!(by_model[&vec!["claude-opus-4-5".to_owned()]].len(), 1);
        // Five long parts still fit a path component, and fold.
        let long = FoldKey {
            bridge: "a".repeat(200),
            coordinator: "b".repeat(200),
            model: "c".repeat(200),
            effort: "d".repeat(200),
            adapter: "e".repeat(200),
            ..stamped
        };
        let name = summary_dir(&state, &long);
        assert_eq!(name.file_name().unwrap().len(), 252);
        assert!(name.file_name().unwrap().len() <= 255);
        fold(&state, &long, "2026-11-05", &first(Some(10))).unwrap();
        assert_eq!(read_window(&state, "2026-11-01", "2026-11-30").len(), 11);
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn old_names_and_six_stages_still_read_and_merge() {
        // #3026: old directories are not renamed. A day split between an
        // old name, a six-stage summary with no #897 stamps and a new fold
        // merges by the raw stamps in the files.
        let state = scratch("old-names");
        let mut old = held(&key(), "2026-11-05", 2);
        old.stages.get_mut("posted_to_admitted").unwrap()[0] = 2;
        put(
            &state.join("latency/b+c+m+high+tui/2026-11-05.json"),
            &serde_json::to_vec(&old).unwrap(),
        );
        let mut six = held(&key(), "2026-11-05", 3);
        six.stages.get_mut("posted_to_admitted").unwrap()[0] = 3;
        let mut six = serde_json::to_value(&six).unwrap();
        let document = six.as_object_mut().unwrap();
        for stamp in ["harness", "profile", "role", "protocol", "jammed"] {
            document.remove(stamp);
        }
        document["stages"]
            .as_object_mut()
            .unwrap()
            .retain(|stage, _| STAGES[..6].contains(&stage.as_str()));
        put(
            &state.join("latency/older/2026-11-05.json"),
            six.to_string().as_bytes(),
        );
        fold(&state, &key(), "2026-11-05", &first(Some(10))).unwrap();
        let all = read_window(&state, "2026-11-01", "2026-11-30");
        assert_eq!(all.len(), 3, "{all:?}");
        assert!(all.iter().any(|summary| summary.stages.len() == 6));
        assert!(all.iter().all(|summary| key_of(summary) == key()));
        let merged = merge(&all.iter().collect::<Vec<_>>());
        assert_eq!(merged["posted_to_admitted"][0], 6);
        assert_eq!(group(&all, &["model"], false).len(), 1);
        // Counts a merge cannot hold saturate, and a stage total is u64.
        let mut most = held(&key(), "2026-11-05", u64::from(u32::MAX) + 1);
        most.stages.get_mut("posted_to_admitted").unwrap()[..2].copy_from_slice(&[u32::MAX, 1]);
        let other = most.clone();
        assert_eq!(merge(&[&most, &other])["posted_to_admitted"][0], u32::MAX);
        assert_eq!(
            stages_json(&[&most])["posted_to_admitted"]["n"],
            u64::from(u32::MAX) + 1
        );
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn a_present_summary_that_is_wrong_is_refused_alone() {
        // #3026: absence alone is fresh. Each case leaves its bytes alone.
        let state = scratch("refusals");
        let path = summary_dir(&state, &key()).join("2026-11-05.json");
        let valid = serde_json::to_value(held(&key(), "2026-11-05", 1)).unwrap();
        let changed = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut document = valid.clone();
            change(&mut document);
            document.to_string().into_bytes()
        };
        let padded = |target: usize| {
            let mut document = valid.clone();
            document["pad"] = serde_json::json!("");
            let room = target - document.to_string().len();
            document["pad"] = serde_json::json!("x".repeat(room));
            let bytes = document.to_string().into_bytes();
            assert_eq!(bytes.len(), target);
            bytes
        };
        let duplicate = valid
            .to_string()
            .replacen(
                "\"stages\":{",
                &format!("\"stages\":{{\"posted_to_admitted\":{:?},", vec![0; 15]),
                1,
            )
            .into_bytes();
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("truncated", b"{truncated".to_vec()),
            (
                "schema",
                changed(&|d| d["schema"] = serde_json::json!("agentctl.chat-latency/2")),
            ),
            (
                "another profile",
                changed(&|d| d["model"] = serde_json::json!("other")),
            ),
            (
                "another day",
                changed(&|d| d["day"] = serde_json::json!("2026-11-06")),
            ),
            (
                "short vector",
                changed(&|d| d["stages"]["posted_to_admitted"] = serde_json::json!(vec![0; 14])),
            ),
            (
                "long vector",
                changed(&|d| d["stages"]["posted_to_admitted"] = serde_json::json!(vec![0; 16])),
            ),
            (
                "past folded",
                changed(&|d| d["stages"]["posted_to_admitted"][0] = serde_json::json!(2)),
            ),
            ("duplicate stage", duplicate),
            ("over the cap", padded(MAX_SUMMARY_BYTES + 1)),
            (
                "folded at its maximum",
                changed(&|d| d["folded"] = serde_json::json!(u64::MAX)),
            ),
        ];
        for (what, bytes) in cases {
            put(&path, &bytes);
            let error = fold(&state, &key(), "2026-11-05", &first(Some(10))).expect_err(what);
            assert!(
                error.contains(&path.display().to_string()),
                "{what}: {error}"
            );
            if what == "over the cap" {
                assert!(error.contains(&MAX_SUMMARY_BYTES.to_string()), "{error}");
            }
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "{what} bytes");
        }
        // At the cap, in a field this module does not know, it still reads.
        put(&path, &padded(MAX_SUMMARY_BYTES));
        assert_eq!(read_window(&state, "2026-11-01", "2026-11-30").len(), 1);
        // A newer stage survives a fold, and a maximum bucket is an error.
        let mut newer = held(&key(), "2026-11-05", 1);
        newer.stages.insert("future_stage".into(), {
            let mut counts = vec![0; 15];
            counts[0] = 1;
            counts
        });
        put(&path, &serde_json::to_vec(&newer).unwrap());
        fold(&state, &key(), "2026-11-05", &first(Some(10))).unwrap();
        let all = read_window(&state, "2026-11-01", "2026-11-30");
        assert_eq!(all[0].stages["future_stage"][0], 1);
        assert_eq!(all[0].folded, 2);
        let mut most = held(&key(), "2026-11-05", u64::from(u32::MAX));
        most.stages.get_mut("posted_to_admitted").unwrap()[0] = u32::MAX;
        let bytes = serde_json::to_vec(&most).unwrap();
        put(&path, &bytes);
        let error = fold(&state, &key(), "2026-11-05", &first(Some(10))).unwrap_err();
        assert!(error.contains("maximum"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn a_pipe_link_or_directory_summary_is_refused() {
        use std::os::unix::fs::FileTypeExt;
        let state = scratch("summary-kinds");
        let path = summary_dir(&state, &key()).join("2026-11-05.json");
        make_fifo(&path);
        let worker = state.clone();
        let error = without_hanging("a FIFO summary", move || {
            fold(&worker, &key(), "2026-11-05", &first(Some(10)))
        })
        .unwrap_err();
        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(std::fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_fifo());
        std::fs::remove_file(&path).unwrap();
        // A link to a valid summary is not that summary.
        let target = state.join("valid.json");
        let bytes = serde_json::to_vec(&held(&key(), "2026-11-05", 1)).unwrap();
        put(&target, &bytes);
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(fold(&state, &key(), "2026-11-05", &first(Some(10))).is_err());
        assert!(std::fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let error = fold(&state, &key(), "2026-11-05", &first(Some(10))).unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
        assert!(path.is_dir());
        // A fold never writes a summary its reader would refuse.
        let huge = FoldKey {
            model: "m".repeat(MAX_SUMMARY_BYTES),
            ..key()
        };
        let error = fold(&state, &huge, "2026-11-05", &first(Some(10))).unwrap_err();
        assert!(error.contains(&MAX_SUMMARY_BYTES.to_string()), "{error}");
        assert!(!summary_dir(&state, &huge).join("2026-11-05.json").exists());
        std::fs::remove_dir_all(&state).ok();
        // A day that is not a date writes nothing, in either writer.
        let state = scratch("bad-day");
        assert!(fold(&state, &key(), "2026-02-31", &first(Some(10))).is_err());
        assert!(append_record(&state, "../2026-11-05", &serde_json::json!({})).is_err());
        assert_eq!(std::fs::read_dir(&state).unwrap().count(), 0);
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn the_export_refuses_what_a_listing_skips() {
        // #3026: an export of what was left was kept for good.
        let state = scratch("export-refuses");
        fold(&state, &key(), "2026-11-05", &first(Some(10))).unwrap();
        let corrupt = state.join("latency/corrupt/2026-11-05.json");
        put(&corrupt, b"{truncated");
        let monday = day_number("2026-11-02").unwrap();
        let error = export_week(&state, monday, 1).unwrap_err();
        assert!(error.contains(&corrupt.display().to_string()), "{error}");
        assert!(!state.join(EXPORTS_DIR).exists(), "nothing written");
        // The same file outside the week does not stop it.
        std::fs::rename(&corrupt, state.join("latency/corrupt/2026-11-20.json")).unwrap();
        let path = export_week(&state, monday, 1).unwrap();
        let export: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(export["groups"].as_array().unwrap().len(), 1);
        // A listing skips the corrupt, pipe, wrong-day and not-a-date
        // files, and a loose entry that is no directory, and reads the rest.
        make_fifo(&state.join("latency/pipe/2026-11-05.json"));
        put(
            &state.join("latency/wrong/2026-11-05.json"),
            &serde_json::to_vec(&held(&key(), "2026-11-06", 1)).unwrap(),
        );
        put(&state.join("latency/old/2026-02-31.json"), b"{truncated");
        put(&state.join("latency/loose.json"), b"{truncated");
        let worker = state.clone();
        let all = without_hanging("a listing past a pipe", move || {
            read_window(&worker, "2026-11-01", "2026-11-30")
        });
        assert_eq!(all.len(), 1, "{all:?}");
        assert_eq!(all[0].folded, 1);
        std::fs::remove_dir_all(&state).ok();
        // A missing latency root exports empty; one that cannot be listed
        // in a summary directory is an error, not an empty week.
        let state = scratch("export-empty");
        let path = export_week(&state, monday, 1).unwrap();
        let export: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(export["groups"].as_array().unwrap().len(), 0);
        let locked = state.join("latency/locked");
        std::fs::create_dir_all(&locked).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            let error = export_week(&state, monday, 1).unwrap_err();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(error.contains(&locked.display().to_string()), "{error}");
        }
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn pipes_cannot_stop_the_upkeep_or_hang_jams_and_rows() {
        // #3026: a pipe at the export was a written export, and a pipe at
        // the jams or a day's rows held the state lock.
        let state = scratch("upkeep-pipe");
        fold(&state, &key(), "2026-10-28", &first(Some(10))).unwrap();
        make_fifo(&state.join(EXPORTS_DIR).join("2026-W44.json"));
        // 2026-11-05 12:00 ET, as in the weekly test: last week is W44.
        let path = maintain(&state, 1_793_898_000_000).unwrap().unwrap();
        assert!(std::fs::symlink_metadata(&path).unwrap().is_file());
        let export: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(export["groups"].as_array().unwrap().len(), 1);
        std::fs::remove_dir_all(&state).ok();

        let state = scratch("jam-row-pipes");
        let jam = Jam {
            start_millis: 1_000,
            end_millis: 5_000,
            cause: "other".into(),
            source: "operator".into(),
            request: None,
            note: Some("held".into()),
        };
        append_jam(&state, &jam).unwrap();
        let jams = state.join(JAMS_FILE);
        let mut text = std::fs::read_to_string(&jams).unwrap();
        text.push_str("no jam here\n");
        std::fs::write(&jams, &text).unwrap();
        assert_eq!(read_jams(&state), std::slice::from_ref(&jam), "a bad line");
        append_record(&state, "2026-11-05", &serde_json::json!({"key": "k"})).unwrap();
        assert!(state.join(RECORDS_DIR).join("2026-11-05.jsonl").is_file());
        // A pipe at the jams reads as none and refuses an append, by name.
        std::fs::remove_file(&jams).unwrap();
        make_fifo(&jams);
        let worker = state.clone();
        let held_jam = jam.clone();
        let (read, appended) = without_hanging("a FIFO jam file", move || {
            (read_jams(&worker), append_jam(&worker, &held_jam))
        });
        assert!(read.is_empty());
        let error = appended.unwrap_err();
        assert!(error.contains(&jams.display().to_string()), "{error}");
        // So does a link, and a pipe at a day's rows refuses the row.
        std::fs::remove_file(&jams).unwrap();
        put(&state.join("elsewhere.jsonl"), text.as_bytes());
        std::os::unix::fs::symlink(state.join("elsewhere.jsonl"), &jams).unwrap();
        assert!(read_jams(&state).is_empty());
        assert!(append_jam(&state, &jam).is_err());
        assert_eq!(
            std::fs::read_to_string(state.join("elsewhere.jsonl")).unwrap(),
            text
        );
        let rows = state.join(RECORDS_DIR).join("2026-11-06.jsonl");
        make_fifo(&rows);
        let worker = state.clone();
        let error = without_hanging("a FIFO day of rows", move || {
            append_record(&worker, "2026-11-06", &serde_json::json!({"key": "k"}))
        })
        .unwrap_err();
        assert!(error.contains(&rows.display().to_string()), "{error}");
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn a_day_is_a_real_date() {
        // #3026, at the numbers the old function gave the real dates.
        for (day, number) in [
            ("2000-02-29", 11_016),
            ("0001-01-01", -719_162),
            ("9999-12-31", 2_932_896),
            ("2026-11-05", 20_762),
        ] {
            assert_eq!(day_number(day), Some(number), "{day}");
            assert_eq!(day_string(number), day);
        }
        for day in [
            "2026-02-31",
            "1900-02-29",
            "2026-02-29",
            "2026-04-31",
            "0000-01-01",
            "10000-01-01",
            "2026-2-3",
            "+2026-02-03",
            "2026-+2-+3",
            "2026-00-10",
            "2026-01-00",
            "2026-13-01",
        ] {
            assert_eq!(day_number(day), None, "{day}");
        }
        // Prune leaves a file named for 31 February alone, where the old
        // day judged it as one named for March.
        let state = scratch("prune-february");
        let february = state.join("latency/old/2026-02-31.json");
        put(&february, b"{}");
        put(&state.join("latency/old/2026-01-01.json"), b"{}");
        assert_eq!(prune(&state, "2026-11-05"), 1);
        assert!(february.is_file());
        std::fs::remove_dir_all(&state).ok();
    }
}
