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
/// Rotated backup kept beside the live file.
pub const GLOSSARY_BACKUP: &str = "dynamic-glossary.jsonl.1";
/// Total cap per file; rotation keeps live plus one backup.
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

/// The live entries in `rows`: the latest row per channel and `norm` wins,
/// tombstones remove, order is first-learned order.
#[must_use]
pub fn live_entries(rows: &[DynamicEntry]) -> Vec<DynamicEntry> {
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
        .filter(|row| !row.deleted && !row.definition.trim().is_empty())
        .cloned()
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

/// Load the live dynamic entries for `state_dir` (empty when no file exists).
#[must_use]
pub fn load_entries(state_dir: &Path) -> Vec<DynamicEntry> {
    let text = std::fs::read_to_string(glossary_path(state_dir)).unwrap_or_default();
    live_entries(&parse_rows(&text))
}

/// Find the live entry for `term` (normalized), if any.
#[must_use]
pub fn find<'a>(entries: &'a [DynamicEntry], term: &str) -> Option<&'a DynamicEntry> {
    let norm = normalize(term);
    entries.iter().find(|entry| entry.norm == norm)
}

/// Probe `selection` and its word-prefixes, longest first, against `entries`:
/// the logical term may be a prefix of what was selected.
#[must_use]
pub fn find_for_selection<'a>(
    entries: &'a [DynamicEntry],
    selection: &str,
) -> Option<&'a DynamicEntry> {
    let words: Vec<&str> = selection.split_whitespace().collect();
    for take in (1..=words.len()).rev() {
        for start in 0..=(words.len() - take) {
            let candidate = words[start..start + take].join(" ");
            if let Some(entry) = find(entries, &candidate) {
                return Some(entry);
            }
        }
    }
    None
}

/// Serialize one row as a single JSON line (no newline).
#[must_use]
pub fn row_line(row: &DynamicEntry) -> String {
    serde_json::to_string(row).unwrap_or_else(|_| "{}".to_owned())
}

/// Append one row, rotating to the backup when the cap would be exceeded.
///
/// Best-effort by contract, like the unknown-terms log: callers warn and
/// continue on error; a lookup never fails because the glossary write did.
///
/// # Errors
///
/// [`std::io::Error`] when the directory or file cannot be written.
pub fn append_row(path: &Path, row: &DynamicEntry, max_bytes: u64) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut line = row_line(row);
    line.push('\n');
    let line_len = line.len() as u64;
    if max_bytes > 0 {
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.len() + line_len > max_bytes && meta.len() > 0 {
                let backup = path.with_file_name(GLOSSARY_BACKUP);
                let _ = std::fs::remove_file(&backup);
                std::fs::rename(path, &backup)?;
            }
        }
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
    fn selection_probe_prefers_the_longest_known_prefix() {
        let entries = vec![
            entry("Family A", "the family."),
            entry("Family", "the word."),
        ];
        let found =
            find_for_selection(&entries, "the Family A test fix landed").expect("prefix hit");
        assert_eq!(found.term, "Family A");
        assert!(find_for_selection(&entries, "something else entirely").is_none());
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

/// `#3211`: a definition that is just a usage site: a long verbatim word run
/// shared with the triggering context in the triggering context.
#[must_use]
pub fn definition_is_usage(definition: &str, usages: &[&str]) -> bool {
    let words = |s: &str| -> Vec<String> {
        s.to_lowercase()
            .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '.')
            .filter(|w| !w.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    };
    let def = words(definition);
    if def.len() < 4 {
        return true;
    }
    usages.iter().any(|usage| {
        let other = words(usage);
        let mut longest = 0;
        for i in 0..def.len() {
            for j in 0..other.len() {
                let run = def[i..]
                    .iter()
                    .zip(&other[j..])
                    .take_while(|(a, b)| a == b)
                    .count();
                longest = longest.max(run);
            }
        }
        longest >= 8 || (def.len() >= 6 && longest * 10 >= def.len() * 7)
    })
}

#[cfg(test)]
mod candidate_tests {
    use super::{candidate_term, candidate_uncertain, definition_is_usage};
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
    #[test]
    fn usage_guard() {
        let usage = "the frobnicator exploded again during the nightly deploy run yesterday";
        assert!(definition_is_usage(usage, &[usage]));
        assert!(definition_is_usage(
            "frobnicator exploded again during the nightly deploy",
            &[usage]
        ));
        assert!(!definition_is_usage(
            "a tool that rewrites deployment manifests",
            &[usage]
        ));
    }
}
