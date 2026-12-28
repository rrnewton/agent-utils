//! Dynamic glossary entries learned by WTF lookups (`#2156 vibe-talk-wtf-glossary-lookup`).
//!
//! A dynamic entry is a machine-written gloss (term, one-line definition, best
//! source link) produced when a reader selects an unfamiliar term and presses
//! WTF?. Entries live in deployment state — never in this repository — in
//! their own subdirectory of the state directory, beside the unknown-terms
//! log they complement. The committed, human-reviewed glossary
//! (`vibe-talk/prompts/discuss-glossary.md`, parsed by [`crate::glossary`])
//! always wins over a dynamic row for the same term: a wrong reviewed gloss
//! is worse than an unknown term, and a machine gloss must never shadow one.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Subdirectory under the state directory holding the dynamic glossary.
pub const GLOSSARY_SUBDIR: &str = "glossary";
/// Live file name inside [`GLOSSARY_SUBDIR`].
pub const GLOSSARY_FILE: &str = "dynamic-glossary.jsonl";
/// The backup older rotation left beside the live file. Load still reads
/// it, and the next compaction folds it in and removes it.
pub const GLOSSARY_BACKUP: &str = "dynamic-glossary.jsonl.1";
/// The size that triggers compaction. The standing view itself may
/// exceed it: dropping definitions to fit a cap isn't a trade on offer.
pub const DEFAULT_MAX_BYTES: u64 = 1_048_576;
/// The longest selected text a lookup accepts, in characters.
pub const MAX_SELECTION_CHARS: usize = 200;
/// The most words a selection (or a chosen term) may hold.
pub const MAX_TERM_WORDS: usize = 8;
/// The longest context line a lookup accepts, in characters.
pub const MAX_CONTEXT_CHARS: usize = 500;
/// The longest definition stored or served, in characters.
pub const MAX_DEFINITION_CHARS: usize = 240;

/// Whether learned (dynamic) entries may join the Discuss warm-up.
///
/// Off by default: learned entries are popover-only (stored, shown in the
/// popover and as glossary links) and the warm-up stays reviewed-only.
/// Naming daily summary channels opens the warm-up to relevant learned
/// entries too (`#3233`), because that cycle exists so later summaries know
/// the terms; this constant would open it without the daily job.
pub const DYNAMIC_IN_WARMUP: bool = false;

/// Where a definition's evidence lives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GlossarySource {
    /// A cached message, linked in-app.
    Message {
        /// Channel the message lives in.
        channel: String,
        /// Message id.
        message: String,
        /// In-app href (`catchup::message_link`).
        href: String,
        /// Human label for the popover, e.g. `message, Tue 09:51`.
        label: String,
    },
    /// An already-fetched document, narrowed to a section where possible.
    Document {
        /// Document key.
        key: String,
        /// Section heading, when one resolved.
        heading: Option<String>,
        /// Document href.
        href: String,
        /// Human label for the popover.
        label: String,
    },
    /// An outside definition site a coding agent cited (`#3455`): a
    /// permalink to code, a document or a message. The server never
    /// fetches it, so the link check is the shape alone — `https`, a
    /// host, and nothing a browser could read as another scheme —
    /// and the page opens it in a new tab only where that check held
    /// again on its side.
    Link {
        /// The `https` address.
        href: String,
        /// Human label for the popover.
        label: String,
    },
}

/// Whether `value` is an outside link a definition may rest on:
/// `https`, a host with no credentials in front of it, and printable
/// ASCII without the characters that break out of a fence or a prompt
/// header. The bridge's permalink rule (`#3454`), kept to one spelling
/// here so a source the request carried and a site an answer cites
/// can't disagree about what a link is.
#[must_use]
pub fn valid_link(value: &str) -> bool {
    value.len() <= 512
        && value.starts_with("https://")
        && value.bytes().all(|byte| {
            byte.is_ascii_graphic() && !matches!(byte, b'[' | b']' | b'<' | b'>' | b'`' | b'|')
        })
        && value[8..]
            .split(['/', '?', '#'])
            .next()
            .is_some_and(|host| !host.is_empty() && !host.contains('@'))
}

/// One dynamic glossary row as stored on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DynamicEntry {
    /// Row shape version.
    pub v: u32,
    /// The term as displayed.
    pub term: String,
    /// Normalized identity ([`normalize`]).
    pub norm: String,
    /// One-line definition. Empty on a tombstone row.
    #[serde(default)]
    pub definition: String,
    /// Best source, or `None` on a tombstone row.
    #[serde(default)]
    pub source: Option<GlossarySource>,
    /// Model that wrote the definition (audit only).
    #[serde(default)]
    pub model: String,
    /// RFC 3339 creation instant.
    #[serde(default)]
    pub created: String,
    /// Tombstone: the latest row for `norm` removes the entry.
    #[serde(default)]
    pub deleted: bool,
    /// Only the exact case links (`vibe-talk-glossary-case-sensitive`).
    #[serde(default)]
    pub case_sensitive: bool,
    /// The channel this definition was learned for. `None` is a legacy row:
    /// it still answers a popover, but it doesn't enter any warm-up, because
    /// a slug from one project mustn't gloss the same words in another.
    #[serde(default)]
    pub channel: Option<String>,
    /// Terms the definition leans on, as the answer that filed it named
    /// them (`#3455`). The closure reads these beside the terms the
    /// definition's own words mention, because an agent can lean on a
    /// name it didn't spell out, and a dependency nobody has defined
    /// yet has to keep the term dangling rather than vanish.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
    /// The date the definition was established or last verified,
    /// `YYYY-MM-DD`, where the answer said one. `#3456` turns this and
    /// the source into a definition event; until then it stands on the
    /// row so that move loses nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defined_on: Option<String>,
}

/// Normalize a term to its identity: trimmed, whitespace-collapsed, case-folded.
#[must_use]
pub fn normalize(term: &str) -> String {
    term.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Directory holding the dynamic glossary for a state directory.
#[must_use]
pub fn glossary_dir(state_dir: &Path) -> PathBuf {
    state_dir.join(GLOSSARY_SUBDIR)
}

/// Live dynamic-glossary path for a state directory.
#[must_use]
pub fn glossary_path(state_dir: &Path) -> PathBuf {
    glossary_dir(state_dir).join(GLOSSARY_FILE)
}

/// State directory from the store path: the store file's parent.
#[must_use]
pub fn state_dir_of(storage_path: Option<&Path>) -> Option<PathBuf> {
    storage_path.and_then(|p| p.parent()).map(Path::to_path_buf)
}

/// Parse every row in `text`, skipping lines that do not parse.
#[must_use]
pub fn parse_rows(text: &str) -> Vec<DynamicEntry> {
    text.lines()
        .filter_map(|line| serde_json::from_str::<DynamicEntry>(line).ok())
        .collect()
}

/// The latest row per channel and `norm`, tombstones included, in
/// first-learned order. Compaction writes exactly this, because a
/// tombstone dropped beside the definition it removed would let that
/// definition back in from an older file.
#[must_use]
pub fn latest_rows(rows: &[DynamicEntry]) -> Vec<DynamicEntry> {
    let mut order: Vec<(Option<String>, String)> = Vec::new();
    let mut latest: std::collections::HashMap<(Option<String>, String), DynamicEntry> =
        std::collections::HashMap::new();
    for row in rows {
        let key = (row.channel.clone(), row.norm.clone());
        if !latest.contains_key(&key) {
            order.push(key.clone());
        }
        latest.insert(key, row.clone());
    }
    order
        .iter()
        .filter_map(|key| latest.get(key))
        .cloned()
        .collect()
}

/// The live entries in `rows`: the latest row per channel and `norm` wins,
/// tombstones remove, order is first-learned order.
#[must_use]
pub fn live_entries(rows: &[DynamicEntry]) -> Vec<DynamicEntry> {
    latest_rows(rows)
        .into_iter()
        .filter(|row| !row.deleted && !row.definition.trim().is_empty())
        .collect()
}

/// Rows scoped to exactly one channel. Warm-up, learner and metric share
/// this: legacy unchannelled rows must not become a cross-team glossary.
#[must_use]
pub fn scoped_to_channel(entries: Vec<DynamicEntry>, channel: &str) -> Vec<DynamicEntry> {
    entries
        .into_iter()
        .filter(|row| row.channel.as_deref() == Some(channel))
        .collect()
}

/// Entries for one channel, scoped rows ahead of legacy ones. Page linking
/// only; do not use where a term must belong to the channel.
#[must_use]
pub fn for_channel(entries: Vec<DynamicEntry>, channel: Option<&str>) -> Vec<DynamicEntry> {
    let mut held: Vec<_> = entries
        .into_iter()
        .filter(|row| {
            channel.is_none_or(|held| row.channel.as_deref().is_none_or(|scope| scope == held))
        })
        .collect();
    held.sort_by_key(|row| row.channel.is_none());
    held
}

/// Every row a store holds, oldest file first: the backup older rotation
/// left, then the live file, so the live row wins where both name a term.
fn stored_rows(path: &Path) -> Vec<DynamicEntry> {
    let mut rows = Vec::new();
    for candidate in [path.with_file_name(GLOSSARY_BACKUP), path.to_path_buf()] {
        rows.extend(parse_rows(
            &std::fs::read_to_string(&candidate).unwrap_or_default(),
        ));
    }
    rows
}

/// Load the live dynamic entries for `state_dir` (empty when no file exists).
///
/// The backup is read too (`#3465`). Rotation used to rename the only
/// readable file to `.1` at the cap and load never looked there, so a
/// store that had rotated has definitions and tombstones sitting in
/// that backup; reading it recovers them before any new write compacts.
#[must_use]
pub fn load_entries(state_dir: &Path) -> Vec<DynamicEntry> {
    live_entries(&stored_rows(&glossary_path(state_dir)))
}

/// Find the live entry for `term` (normalized), if any.
#[must_use]
pub fn find<'a>(entries: &'a [DynamicEntry], term: &str) -> Option<&'a DynamicEntry> {
    let norm = normalize(term);
    entries.iter().find(|entry| entry.norm == norm)
}

/// Serialize one row as a single JSON line (no newline).
#[must_use]
pub fn row_line(row: &DynamicEntry) -> String {
    serde_json::to_string(row).unwrap_or_else(|_| "{}".to_owned())
}

/// Append one row, compacting the store when the cap would be exceeded.
///
/// Compaction writes the latest row per channel and term — tombstones
/// included — from the backup and the live file together, plus the new
/// row, and replaces the live file atomically (`#3465`). The old
/// rotation renamed the only readable file away and load never read the
/// backup, so crossing 1 MiB deleted every definition and tombstone at
/// once; reading the backup alone wouldn't have fixed it either, since
/// the second rotation would drop the first backup. The cap is
/// therefore a compaction trigger rather than a hard size: a standing
/// view bigger than the cap stays whole and compacts again on the next
/// append, which is dearer than an append and cheaper than forgetting.
///
/// The replacement is synced before and after the rename, the pattern
/// Daily's receipt already uses. Without that a power loss could
/// persist the rename without the data, and compaction would turn the
/// old code's worst loss — one append — into the whole standing view,
/// tombstones included.
///
/// One process lock covers the read, the decision and the write, so two
/// threads can't compact over each other's row. Another process sharing
/// the state directory still isn't coordinated, as it never was, and
/// compaction widens what that costs: two processes reading the same
/// old store and both renaming lose one side's row outright, where
/// `O_APPEND` used to keep both until rotation. A standing view past
/// the cap also means every append reads and rewrites the whole store
/// under a lock that's global across paths, on the async worker's
/// thread. That's cheap at the size anyone has today and unbounded in
/// principle; both are residuals this slice names rather than fixes.
///
/// Best-effort by contract, like the unknown-terms log: callers warn and
/// continue on error; a lookup never fails because the glossary write did.
///
/// # Errors
///
/// [`std::io::Error`] when the directory or file cannot be written.
pub fn append_row(path: &Path, row: &DynamicEntry, max_bytes: u64) -> std::io::Result<()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut line = row_line(row);
    line.push('\n');
    let live = std::fs::metadata(path).map_or(0, |meta| meta.len());
    let backup = path.with_file_name(GLOSSARY_BACKUP);
    let held = live + std::fs::metadata(&backup).map_or(0, |meta| meta.len());
    if max_bytes > 0 && held > 0 && held + line.len() as u64 > max_bytes {
        let mut rows = stored_rows(path);
        rows.push(row.clone());
        let mut text = String::new();
        for held in latest_rows(&rows) {
            text.push_str(&row_line(&held));
            text.push('\n');
        }
        // Beside the live file, so the rename stays on one filesystem,
        // and named for this process so a neighbour's temp isn't ours.
        // Write, sync, rename, then sync the directory: an atomic
        // rename alone doesn't make the replacement durable.
        let temp = path.with_extension(format!("compacting-{}", std::process::id()));
        let written = std::fs::File::create(&temp).and_then(|mut file| {
            file.write_all(text.as_bytes())
                .and_then(|()| file.sync_all())
        });
        written.inspect_err(|_| {
            let _ = std::fs::remove_file(&temp);
        })?;
        std::fs::rename(&temp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&temp);
        })?;
        // The live file holds every latest row now, so the backup can
        // only mislead a reader that finds it later. A failure here is
        // harmless: load reads the backup first and the live row wins.
        let _ = std::fs::remove_file(&backup);
        // One directory sync after both names settle, so the rename
        // and the backup's removal reach disk together. A store whose
        // parent can't be named was refused by the write above.
        if let Some(parent) = path.parent() {
            std::fs::File::open(parent).and_then(|dir| dir.sync_all())?;
        }
        return Ok(());
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(term: &str, definition: &str) -> DynamicEntry {
        DynamicEntry {
            v: 1,
            term: term.to_owned(),
            norm: normalize(term),
            definition: definition.to_owned(),
            source: None,
            model: "test".to_owned(),
            created: "2026-11-23T00:00:00Z".to_owned(),
            deleted: false,
            case_sensitive: false,
            channel: None,
            dependencies: Vec::new(),
            defined_on: None,
        }
    }

    #[test]
    fn latest_row_wins_and_tombstone_removes() {
        let rows = vec![
            entry("Family A", "first gloss."),
            entry("family  a", "second gloss."),
            DynamicEntry {
                deleted: true,
                definition: String::new(),
                ..entry("Family A", "")
            },
        ];
        assert!(live_entries(&rows).is_empty());
        let rows = vec![
            entry("Family A", "first gloss."),
            entry("FAMILY A", "second gloss."),
        ];
        let live = live_entries(&rows);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].definition, "second gloss.");
    }

    #[test]
    fn rows_round_trip_through_jsonl() {
        let row = entry("Family A test fix", "the fix for the family.");
        let text = format!("{}\nnot json\n", row_line(&row));
        assert_eq!(parse_rows(&text), vec![row]);
    }

    #[test]
    fn a_scoped_definition_wins_over_a_legacy_one() {
        let mut scoped = entry("moonbase", "this channel's job");
        scoped.channel = Some("c1".to_owned());
        let mut other = entry("moonbase", "another channel's job");
        other.channel = Some("c2".to_owned());
        let held = for_channel(vec![entry("moonbase", "legacy"), scoped, other], Some("c1"));
        assert_eq!(held[0].definition, "this channel's job");
        assert_eq!(held.len(), 2);
        // Metric/warm-up scope is exact: legacy doesn't ground every channel.
        let mut scoped = entry("moonbase", "this channel's job");
        scoped.channel = Some("c1".into());
        assert_eq!(
            scoped_to_channel(vec![entry("moonbase", "legacy"), scoped], "c1").len(),
            1
        );
        assert!(scoped_to_channel(vec![entry("moonbase", "legacy")], "c1").is_empty());
    }

    #[test]
    fn compaction_keeps_definitions_and_tombstones_past_the_cap() {
        // `#3465`: the old rotation renamed the only readable file at
        // the cap, so every definition and tombstone disappeared
        // together. A tiny cap compacts on nearly every append here,
        // and the standing view outgrows it on purpose.
        let dir = crate::testing::TempDir::new("glossary-compact");
        let path = glossary_path(dir.path());
        let scoped = |term: &str, definition: &str, channel: &str| DynamicEntry {
            channel: Some(channel.to_owned()),
            ..entry(term, definition)
        };
        append_row(&path, &scoped("moonbase", "the nightly sweep", "c1"), 200).unwrap();
        append_row(
            &path,
            &scoped("quiesce", "waiting for the writer", "c1"),
            200,
        )
        .unwrap();
        append_row(
            &path,
            &scoped("moonbase", "another channel's job", "c2"),
            200,
        )
        .unwrap();
        // An update and a tombstone, each past the cap.
        append_row(
            &path,
            &scoped("moonbase", "the nightly cache sweep", "c1"),
            200,
        )
        .unwrap();
        append_row(
            &path,
            &DynamicEntry {
                deleted: true,
                definition: String::new(),
                ..scoped("quiesce", "", "c1")
            },
            200,
        )
        .unwrap();
        for n in 0..12 {
            append_row(
                &path,
                &scoped(
                    &format!("term {n}"),
                    &format!("made-up gloss number {n}"),
                    "c1",
                ),
                200,
            )
            .unwrap();
        }
        let live = load_entries(dir.path());
        let moonbase: Vec<_> = live.iter().filter(|row| row.norm == "moonbase").collect();
        assert_eq!(moonbase.len(), 2, "one row per channel survives: {live:?}");
        assert!(
            moonbase
                .iter()
                .any(|row| row.definition == "the nightly cache sweep"),
            "the latest row wins through compaction: {live:?}"
        );
        assert!(
            !live.iter().any(|row| row.norm == "quiesce"),
            "the tombstone survives too: {live:?}"
        );
        assert_eq!(
            live.iter()
                .filter(|row| row.norm.starts_with("term "))
                .count(),
            12,
            "a standing view past the cap stays whole"
        );
        // The file holds the standing view alone, not the whole history.
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(parse_rows(&text).len(), 15, "14 live plus one tombstone");
        // A backup older rotation left is recovered on load, with the
        // live file winning where both name a term.
        let dir = crate::testing::TempDir::new("glossary-backup");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path.with_file_name(GLOSSARY_BACKUP),
            format!(
                "{}\n{}\n",
                row_line(&scoped("moonbase", "the old sweep", "c1")),
                row_line(&scoped("quiesce", "waiting for the writer", "c1"))
            ),
        )
        .unwrap();
        append_row(
            &path,
            &scoped("moonbase", "the new sweep", "c1"),
            DEFAULT_MAX_BYTES,
        )
        .unwrap();
        let live = load_entries(dir.path());
        assert_eq!(live.len(), 2, "{live:?}");
        assert_eq!(find(&live, "moonbase").unwrap().definition, "the new sweep");
        // And the next compaction folds the backup in and removes it.
        append_row(&path, &scoped("extra", "one more gloss", "c1"), 10).unwrap();
        assert!(!path.with_file_name(GLOSSARY_BACKUP).exists());
        assert_eq!(load_entries(dir.path()).len(), 3);
        // The syncs around the rename aren't something a fixture can
        // watch, since nothing here pulls the power. What it can pin is
        // that the synced replacement is the only file left standing.
        let held: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(held, [GLOSSARY_FILE], "no temp file outlives compaction");
    }
}

fn candidate_token_char(c: char) -> bool {
    c.is_alphanumeric() || "_-.".contains(c)
}

fn candidate_clean(selected: &str) -> String {
    let mut s = selected
        .trim_matches(|c: char| c.is_whitespace() || "\"'“”‘’()[]{}<>|,;:!?".contains(c))
        .to_owned();
    while s.split_whitespace().count() > 1
        && matches!(
            s.split_whitespace()
                .next()
                .unwrap_or("")
                .to_lowercase()
                .as_str(),
            "the" | "a" | "an" | "this" | "that" | "these" | "those"
        )
    {
        s = s.split_whitespace().skip(1).collect::<Vec<_>>().join(" ");
    }
    s
}

/// Where the cleaned selection stands in `context`, as char offsets.
fn candidate_locate(selected: &str, context: &str) -> (String, Option<usize>) {
    let cleaned = candidate_clean(selected);
    let ctx: Vec<char> = context.chars().collect();
    let want: Vec<char> = cleaned.chars().collect();
    let at = (!want.is_empty() && want.len() <= ctx.len())
        .then(|| {
            (0..=ctx.len() - want.len())
                .filter(|&i| {
                    ctx[i..i + want.len()]
                        .iter()
                        .zip(&want)
                        .all(|(a, b)| a.to_lowercase().eq(b.to_lowercase()))
                })
                .min_by_key(|&i| {
                    let end = i + want.len();
                    usize::from(i > 0 && candidate_token_char(ctx[i - 1]))
                        + usize::from(end < ctx.len() && candidate_token_char(ctx[end]))
                })
        })
        .flatten();
    (cleaned, at)
}

/// `#3211`, measured 2026-12-13: a selection is uncertain when it has over
/// four words (neighbours or a sentence) or at least three words with a
/// boundary inside a context token (a clumsy drag into adjacent words).
/// Clean, article, punctuation and partial-term selections are resolved
/// deterministically; only uncertain ones ask the model.
#[must_use]
pub fn candidate_uncertain(selected: &str, context: &str) -> bool {
    let (cleaned, at) = candidate_locate(selected, context);
    let words = cleaned.split_whitespace().count();
    if words > 4 {
        return true;
    }
    let Some(at) = at else { return false };
    if words < 3 {
        return false;
    }
    let ctx: Vec<char> = context.chars().collect();
    let end = at + cleaned.chars().count();
    (at > 0 && candidate_token_char(ctx[at - 1]))
        || (end < ctx.len() && candidate_token_char(ctx[end]))
}

/// `#3211`: trim a selection to its candidate term. Articles go first, then
/// the selection is located in `context` and its edges expanded to whole
/// tokens there (not the first token elsewhere containing a fragment);
/// hyphenated/dotted identifiers stay whole, other punctuation separates.
#[must_use]
pub fn candidate_term(selected: &str, context: &str) -> String {
    let (cleaned, at) = candidate_locate(selected, context);
    if let Some(at) = at {
        let ctx: Vec<char> = context.chars().collect();
        let (mut a, mut b) = (at, at + cleaned.chars().count());
        while a > 0 && candidate_token_char(ctx[a - 1]) {
            a -= 1;
        }
        while b < ctx.len() && candidate_token_char(ctx[b]) {
            b += 1;
        }
        return ctx[a..b]
            .iter()
            .collect::<String>()
            .trim_matches(|c| c == '.' || c == '-')
            .to_owned();
    }
    let tokens: Vec<&str> = context
        .split(|c: char| !candidate_token_char(c))
        .map(|t| t.trim_matches(|c| c == '.' || c == '-'))
        .filter(|t| !t.is_empty())
        .collect();
    cleaned
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| "\"'“”‘’()[]{}<>|,;:!?".contains(c)))
        .filter(|w| !w.is_empty())
        .map(|w| {
            if tokens.iter().any(|t| t.eq_ignore_ascii_case(w)) {
                w.to_owned()
            } else {
                tokens
                    .iter()
                    .find(|t| t.to_lowercase().contains(&w.to_lowercase()) && t.len() > w.len())
                    .map_or_else(|| w.to_owned(), |t| (*t).to_owned())
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod candidate_tests {
    use super::{candidate_term, candidate_uncertain};
    #[test]
    fn trims_and_expands() {
        assert_eq!(candidate_term("the Foo", "the Foo broke"), "Foo");
        assert_eq!(
            candidate_term("oobar", "the foobar-baz.qux broke"),
            "foobar-baz.qux"
        );
        assert_eq!(
            candidate_term("the nightly build check", "the nightly build check ran"),
            "nightly build check"
        );
    }
    #[test]
    fn uncertain_only_for_neighbours_sentences_and_clumsy_edges() {
        let ctx = "the nightly frobnicator exploded during the deploy run yesterday evening";
        assert!(!candidate_uncertain("robnicator", ctx));
        assert!(!candidate_uncertain("the frobnicator", ctx));
        assert!(candidate_uncertain(
            "nightly frobnicator exploded during the deploy",
            ctx
        ));
        assert!(candidate_uncertain(ctx, ctx));
        assert!(candidate_uncertain("ly frobnicator ex", ctx));
        // The fragment expands where it stands, not into an earlier token.
        assert_eq!(candidate_term("gate", "gatekeeper said gate"), "gate");
    }
}
