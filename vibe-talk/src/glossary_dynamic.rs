//! Dynamic glossary entries learned by WTF lookups (`#2156 vibe-talk-wtf-glossary-lookup`).
//!
//! A dynamic entry is a machine-written gloss (term, one-line definition, best
//! source link) produced when a reader selects an unfamiliar term and presses
//! WTF?. Entries live in deployment state — never in this repository — in
//! their own subdirectory of the state directory, beside the unknown-terms
//! log they complement. The committed, human-reviewed glossary
//! (`vibe-talk/prompts/discuss-glossary.md`, parsed by [`crate::glossary`])
//! always wins over a dynamic row for the same term, in every view and at
//! every date: a wrong reviewed gloss is worse than an unknown term, and a
//! machine gloss must never shadow one.
//!
//! The row here is an input and a derived view, never the store
//! (`#3456 dated-glossary-definitions`). [`crate::glossary_history`]
//! holds the append-only definition events, the proposals and decisions
//! beside them, and the observed uses in their own file; the standing
//! rows this module hands out are derived from those events. The rows an
//! older build wrote are copied into the events file at startup and
//! before every event this build writes, while the rows themselves stay
//! where that build left them.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Subdirectory under the state directory holding the dynamic glossary.
pub const GLOSSARY_SUBDIR: &str = "glossary";
/// The legacy row file inside [`GLOSSARY_SUBDIR`]. Events go in
/// [`crate::glossary_history::EVENTS_FILE`], whose name a row-only
/// build doesn't know; this build rewrites a legacy file only to take
/// tagged lines an intermediate build interleaved into it back out,
/// preserving every other line byte for byte.
pub const GLOSSARY_FILE: &str = "dynamic-glossary.jsonl";
/// The backup older rotation left beside the live file. Load still reads
/// it, before the live file, and nothing here removes it: a backup that
/// compaction folded in and deleted was history one rename from gone,
/// which is why the migration pass copies its rows out first.
pub const GLOSSARY_BACKUP: &str = "dynamic-glossary.jsonl.1";
/// The size that used to trigger compaction. It triggers nothing now
/// (`#3456`): the parameter stays on [`append_row`] so callers didn't
/// all change for a cap that went away, and dropping definitions to
/// fit one was never a trade on offer.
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
    /// The date the meaning was established, `YYYY-MM-DD`, where the
    /// answer's evidence showed when it began. `#3456` makes it the
    /// definition event's known start, unless it's after the recording
    /// (a typo, not a start) or a definition site already proves the
    /// meaning stood earlier. A row an older build wrote doesn't get
    /// this reading on migration: its prompt let one date mean
    /// established or last verified, so the store can only keep it as
    /// [`Self::verified_on`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defined_on: Option<String>,
    /// The date the answer last checked the meaning, `YYYY-MM-DD`,
    /// where it said one. Verification bounds a start from above and
    /// never names one, so no interval begins here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_on: Option<String>,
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

/// Legacy dynamic-glossary path for a state directory. It also names
/// the store for the history functions, which derive the events file
/// beside it.
#[must_use]
pub fn glossary_path(state_dir: &Path) -> PathBuf {
    glossary_dir(state_dir).join(GLOSSARY_FILE)
}

/// State directory from the store path: the store file's parent.
#[must_use]
pub fn state_dir_of(storage_path: Option<&Path>) -> Option<PathBuf> {
    storage_path.and_then(|p| p.parent()).map(Path::to_path_buf)
}

/// Parse every legacy row in `text`, skipping lines that do not parse
/// and any `v: 2` event an intermediate build interleaved with them.
/// Nothing in production calls this any more — the store's own classifier
/// decides what a line is — and it stays for the fixtures that read a
/// legacy file the way this build would.
/// A definition event carries enough row fields to parse as one, so the
/// tag decides rather than the shape. An older build has no tag check,
/// which is why this build never writes events into this file:
/// [`crate::glossary_history::EVENTS_FILE`] is theirs alone.
#[must_use]
pub fn parse_rows(text: &str) -> Vec<DynamicEntry> {
    text.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|value| value.get("event").is_none())
        .filter_map(|value| serde_json::from_value::<DynamicEntry>(value).ok())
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

/// Load the standing learned entries for `state_dir`, derived from
/// the definition events ([`crate::glossary_history`]). Empty where no
/// file exists.
#[must_use]
pub fn load_entries(state_dir: &Path) -> Vec<DynamicEntry> {
    crate::glossary_history::load_events(state_dir).live_entries()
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

/// Append one filed row as a definition event, or a tombstone row as
/// a retraction. `path` names the legacy file beside the events file
/// the event really lands in, so a rollback to a build that only knows
/// rows can't misread or compact it. `max_bytes` is the old compaction cap and does
/// nothing: rotation and compaction both deleted definition history,
/// which is the defect `#3456` exists to close, so no size rewrites
/// the store now. The append migrates legacy history first, under the
/// store lock, as every event write does. A caller that knows when the
/// definition site itself was written wants
/// [`crate::glossary_history::append_definition`] instead, since a row
/// alone can only date a meaning by the answer's date or by when it
/// was recorded. The row's own stamp travels either way, because no
/// production caller files through here and this isn't the judged path
/// that stamps behind the lock with a standing read.
///
/// Best-effort by contract, like the unknown-terms log: callers warn and
/// continue on error; a lookup never fails because the glossary write did.
///
/// # Errors
///
/// [`std::io::Error`] when the directory or file cannot be written.
pub fn append_row(path: &Path, row: &DynamicEntry, max_bytes: u64) -> std::io::Result<()> {
    let _ = max_bytes;
    if row.deleted {
        let mut event = crate::glossary_history::RetractionEvent {
            id: String::new(),
            term: row.term.clone(),
            norm: row.norm.clone(),
            channel: row.channel.clone(),
            author: row.model.clone(),
            recorded: row.created.clone(),
            migrated: false,
        };
        event.id = crate::glossary_history::retraction_id(&event);
        crate::glossary_history::append_event(
            path,
            &crate::glossary_history::HistoryEvent::Retraction(event),
        )?;
        return Ok(());
    }
    crate::glossary_history::append_definition(path, row, None, None)?;
    Ok(())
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
            verified_on: None,
        }
    }

    #[test]
    fn the_standing_view_is_derived_and_a_tombstone_retracts() {
        let dir = crate::testing::TempDir::new("glossary-derived");
        let path = glossary_path(dir.path());
        append_row(&path, &entry("Family A", "first gloss."), 0).unwrap();
        append_row(&path, &entry("FAMILY A", "second gloss."), 0).unwrap();
        let live = load_entries(dir.path());
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].definition, "second gloss.");
        // Both meanings stand in the history; only the view is one row.
        let history = crate::glossary_history::load_history(dir.path());
        assert_eq!(history.term_histories()[0].meanings.len(), 2);
        append_row(
            &path,
            &DynamicEntry {
                deleted: true,
                definition: String::new(),
                ..entry("Family A", "")
            },
            0,
        )
        .unwrap();
        assert!(load_entries(dir.path()).is_empty());
        assert_eq!(
            crate::glossary_history::load_history(dir.path())
                .events
                .len(),
            3,
            "a retraction is an event too, not a deletion of events"
        );
    }

    #[test]
    fn rows_round_trip_through_jsonl() {
        let row = entry("Family A test fix", "the fix for the family.");
        let text = format!("{}\nnot json\n", row_line(&row));
        assert_eq!(parse_rows(&text), vec![row]);
    }

    #[test]
    fn exact_channel_scope_keeps_legacy_rows_out() {
        // Metric/warm-up scope is exact: legacy doesn't ground every
        // channel. The page's history view owns the legacy fallback.
        let mut scoped = entry("moonbase", "this channel's job");
        scoped.channel = Some("c1".into());
        assert_eq!(
            scoped_to_channel(vec![entry("moonbase", "legacy"), scoped], "c1").len(),
            1
        );
        assert!(scoped_to_channel(vec![entry("moonbase", "legacy")], "c1").is_empty());
    }

    #[test]
    fn no_cap_deletes_definition_history() {
        // `#3465`'s compaction kept the standing view at the cap by
        // deleting every earlier meaning, and the rotation before it
        // renamed the only readable file away. A tiny cap crosses on
        // nearly every append here, and it must do nothing at all.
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
            "the latest meaning stands: {live:?}"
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
        // The file holds every event, the superseded moonbase and the
        // retracted quiesce included.
        let history = crate::glossary_history::load_history(dir.path());
        assert_eq!(
            history.events.len(),
            17,
            "five first events plus twelve terms"
        );
        let moonbase = history
            .for_channel("c1")
            .into_iter()
            .find(|term| term.norm == "moonbase")
            .unwrap();
        assert_eq!(
            moonbase
                .meanings
                .iter()
                .map(|one| one.event.definition.as_str())
                .collect::<Vec<_>>(),
            ["the nightly sweep", "the nightly cache sweep"]
        );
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
        // No later write folds the backup in or removes it, however
        // small the old cap says the store may be.
        append_row(&path, &scoped("extra", "one more gloss", "c1"), 10).unwrap();
        assert!(path.with_file_name(GLOSSARY_BACKUP).exists());
        assert_eq!(load_entries(dir.path()).len(), 3);
        let moonbase = crate::glossary_history::load_history(dir.path())
            .for_channel("c1")
            .into_iter()
            .find(|term| term.norm == "moonbase")
            .unwrap();
        assert_eq!(
            moonbase
                .meanings
                .iter()
                .map(|one| one.event.definition.as_str())
                .collect::<Vec<_>>(),
            ["the old sweep", "the new sweep"],
            "the backup's meaning is history, not a row the live file replaced"
        );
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
