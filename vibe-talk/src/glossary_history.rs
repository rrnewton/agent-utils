//! Dated glossary meanings (`#3456 dated-glossary-definitions`).
//!
//! A definition is an append-only event, and the standing glossary is
//! derived from the events rather than stored beside them. That order
//! matters because a term that was redefined has two true answers: what
//! it means now, and what it meant when an older message was written.
//! The old store kept whichever row it learned last — compaction at the
//! size cap deleted the rest outright — so an old message read today
//! got today's meaning with nothing to say it had ever differed.
//!
//! Events live in their own file ([`EVENTS_FILE`]), beside the file the
//! rows lived in ([`crate::glossary_dynamic::GLOSSARY_FILE`]) and tagged
//! `v: 2` with an `event` kind, while the backup older rotation left is
//! still read first. The separation is what makes a rollback safe. An
//! older build runs `serde_json::from_str::<DynamicEntry>` on each line
//! of the file it knows, serde ignores the fields a row hasn't got, and
//! a definition or proposal event carries enough of a row to parse as
//! one — so events interleaved there wouldn't be missed on a rollback,
//! they'd be served as rows, a rejected proposal included, and the old
//! build's next compaction would rewrite the file to the latest such
//! row per term and delete the history outright. It doesn't know this
//! filename, so it can neither misread nor compact what's in it.
//! Nothing here compacts, rotates or rewrites any of the files either,
//! so no size can delete history; the price is files that grow with
//! definitions, which are one line apiece and learned a few a day. A
//! rollback therefore reads only the rows it left, plus whatever it
//! learns while it's back, and returning to this build finds the events
//! still standing beside them.
//!
//! Today's rows migrate on load, deterministically and without writing
//! anything. No migrated row gets a known start: the prompt an older
//! build asked with let one date mean established or last verified, so
//! a named date survives only as a verification, and the instant the
//! row was recorded bounds the interval either way, because compaction
//! may have taken earlier rows and that instant is the only honest
//! boundary left. Duplicate rows a failed compaction left in both
//! files collapse by their deterministic id, as duplicate event lines
//! do, and a legacy tombstone becomes a retraction of everything
//! before it. An event an intermediate build did interleave into the
//! legacy file is still read where it stands rather than dropped,
//! although nothing writes one there any more.
//!
//! Use is its own record, in its own file, since a definition's dates
//! and a term's dates aren't the same thing. Daily records the earliest
//! and latest message of its window that used each term it knew or
//! reported unknown, deduped by message, so "first seen" means the
//! first use this server observed and never pretends to know more.
//!
//! Meanings stand in acceptance order. A redefinition's interval starts
//! at its definition site where that date is known and later than the
//! meaning before it; where a site is older than the standing meaning —
//! a replacement for a source that moved, say, citing an old message —
//! the interval starts when the event was recorded instead, marked
//! unknown, because the new meaning didn't stand before somebody
//! accepted it. This store therefore isn't archaeology: discovering a
//! genuinely older meaning after a newer one records it as the standing
//! meaning from now, and a person who knows better has the reviewed
//! file and Delete. Reviewed entries win in every view and at every
//! date, since the file a person maintains is the current statement and
//! carries no dates of its own; a learned redefinition of a reviewed
//! term stays a proposal until a person decides it, and even then the
//! file wins until somebody edits it.
//!
//! Detection only proposes ([`crate::glossary_detection`]), and no
//! server path calls it. A proposal becomes a definition through a
//! decision event alone, which keeps the proposal's citations whether
//! the answer was yes or no.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::glossary_dynamic::{normalize, DynamicEntry, GlossarySource};

/// The definition events, in a file no row-only build knows the name
/// of. That name is the rollback boundary: an older reader parses an
/// event line as a row happily enough, so the only safe place for one
/// is a file it never opens.
pub const EVENTS_FILE: &str = "definition-events.jsonl";
/// The term-use file, beside the definition events.
pub const USES_FILE: &str = "term-uses.jsonl";

/// Whether a person reviewed a definition or the server learned it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefinitionOrigin {
    /// The reviewed file a person maintains.
    Reviewed,
    /// Learned, unreviewed.
    #[default]
    Learned,
}

/// One piece of evidence a proposal or a decision rests on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Citation {
    /// What the reader is told, e.g. `message, Tue 09:51`.
    pub label: String,
    /// Where it lives, where that can still be linked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<GlossarySource>,
    /// When the cited material was written, where that's known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<i64>,
}

/// Why a proposal thinks the standing gloss is stale, strongest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalSignal {
    /// A later source explicitly defines the term, and disagrees.
    ExplicitLaterSite,
    /// The document that defined it now defines it differently.
    DefiningPlanChanged,
    /// Usage no longer fits the standing gloss.
    UsageMoved,
    /// Readers keep pressing WTF? on it, or it keeps recurring unknown.
    StalePress,
    /// The channel's coding agent answered with a different meaning
    /// for a term somebody else owns.
    CodingAgentAnswer,
}

impl ProposalSignal {
    /// The signal's name on the wire and in reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitLaterSite => "explicit_later_site",
            Self::DefiningPlanChanged => "defining_plan_changed",
            Self::UsageMoved => "usage_moved",
            Self::StalePress => "stale_press",
            Self::CodingAgentAnswer => "coding_agent_answer",
        }
    }
}

/// One accepted definition, as it was accepted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefinitionEvent {
    /// Stable id, a hash of the event's content and recording instant
    /// (a migrated row's id hashes the row, so a duplicate in the
    /// backup collapses into the same event).
    pub id: String,
    /// The term as displayed.
    pub term: String,
    /// Normalized identity.
    pub norm: String,
    /// The channel scope; `None` is a legacy unchannelled row.
    #[serde(default)]
    pub channel: Option<String>,
    /// One-line definition.
    pub definition: String,
    /// The definition site: a message, a document section or a link.
    #[serde(default)]
    pub site: Option<GlossarySource>,
    /// Who or what wrote it: a model, `coding-agent`, a person.
    #[serde(default)]
    pub author: String,
    /// Reviewed or learned.
    #[serde(default)]
    pub origin: DefinitionOrigin,
    /// When this server recorded it, RFC 3339. Empty for a reviewed
    /// entry, whose file carries no date this server may invent.
    #[serde(default)]
    pub recorded: String,
    /// When the meaning was established, where a date is known or a
    /// recording instant stands in for one.
    #[serde(default)]
    pub effective_ms: Option<i64>,
    /// The calendar date the answer named, `YYYY-MM-DD`, where it named
    /// one. The page shows this as written rather than converting a
    /// midnight into somebody else's yesterday.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_date: Option<String>,
    /// Whether `effective_ms` is a definition date rather than the
    /// instant recording started.
    #[serde(default)]
    pub start_known: bool,
    /// The date the answer last checked the meaning, where it said
    /// one. A verification bounds a start from above and names none,
    /// so it never moves `effective_ms`; a migrated row's one
    /// ambiguous date lands here, because that prompt let it mean
    /// either thing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_on: Option<String>,
    /// Whether this event was derived from a row an older build wrote.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub migrated: bool,
    /// The event this one supersedes, where somebody said so: an
    /// accepted proposal names the meaning it was judged against, and
    /// a coding agent's answer names the standing meaning it replaces.
    /// An ordinary first definition supersedes nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    /// Terms this definition's own text depends on, as the answer that
    /// filed it named them. Edges belong on the dated event, because a
    /// closure can change when a dependency is redefined even when
    /// this definition's words don't.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
    /// Only the exact case links.
    #[serde(default)]
    pub case_sensitive: bool,
}

/// A redefinition nobody with the right to decide it has decided yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalEvent {
    /// Stable id, a hash of the proposal's content without its
    /// recording instant, so detecting the same disagreement twice —
    /// or again after somebody rejected it — is one proposal.
    pub id: String,
    /// The term as displayed.
    pub term: String,
    /// Normalized identity.
    pub norm: String,
    /// The channel scope.
    #[serde(default)]
    pub channel: Option<String>,
    /// The proposed meaning, where a signal carried one. Usage moving
    /// under repeated presses can say a gloss looks stale without
    /// knowing what replaced it, and that proposal can only be
    /// rejected or sent back for a definition.
    #[serde(default)]
    pub definition: Option<String>,
    /// The site the proposed meaning rests on.
    #[serde(default)]
    pub site: Option<GlossarySource>,
    /// Who or what proposed it.
    #[serde(default)]
    pub author: String,
    /// When this server recorded it, RFC 3339.
    #[serde(default)]
    pub recorded: String,
    /// When the proposed meaning was established, as on a definition.
    #[serde(default)]
    pub effective_ms: Option<i64>,
    /// The calendar date an answer named, where it named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_date: Option<String>,
    /// Whether `effective_ms` is a definition date.
    #[serde(default)]
    pub start_known: bool,
    /// The date the answer last checked the meaning, as on a
    /// definition: an upper bound, never a start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_on: Option<String>,
    /// The standing meaning this proposal was judged against. A
    /// decision refuses a proposal whose standing meaning has moved,
    /// since accepting it would judge a disagreement nobody saw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    /// Terms the proposed definition leans on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
    /// Only the exact case links.
    #[serde(default)]
    pub case_sensitive: bool,
    /// Why it was proposed, strongest first.
    #[serde(default)]
    pub signals: Vec<ProposalSignal>,
    /// The evidence, kept through the decision either way.
    #[serde(default)]
    pub citations: Vec<Citation>,
    /// Whether a person has to decide it, because the term stands in
    /// the reviewed file.
    #[serde(default)]
    pub requires_person: bool,
}

/// Who may decide a proposal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionRole {
    /// The coding agent that owns a learned term.
    CodingAgent,
    /// A person, who keeps the reviewed ones.
    Person,
}

/// One decision about one proposal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionEvent {
    /// Stable id.
    pub id: String,
    /// The proposal decided.
    pub proposal: String,
    /// Whether it was accepted.
    pub accepted: bool,
    /// Who decided it.
    pub by: String,
    /// In what capacity.
    pub role: DecisionRole,
    /// When, RFC 3339.
    pub recorded: String,
    /// The proposal's citations, copied because a decision that
    /// dropped its evidence couldn't be re-examined later.
    #[serde(default)]
    pub citations: Vec<Citation>,
    /// What the decider said, where they said anything.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// Delete, as an event: everything accepted or proposed for the scope
/// before it stops standing, and the events stay on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetractionEvent {
    /// Stable id.
    pub id: String,
    /// The term as displayed.
    pub term: String,
    /// Normalized identity.
    pub norm: String,
    /// The channel scope.
    #[serde(default)]
    pub channel: Option<String>,
    /// Who deleted it, where that's known.
    #[serde(default)]
    pub author: String,
    /// When, RFC 3339.
    #[serde(default)]
    pub recorded: String,
    /// Whether an older build's tombstone became this.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub migrated: bool,
}

/// One line of the event log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum HistoryEvent {
    /// An accepted definition.
    Definition(DefinitionEvent),
    /// A proposed redefinition.
    Proposal(ProposalEvent),
    /// A decision about a proposal.
    Decision(DecisionEvent),
    /// A deletion.
    Retraction(RetractionEvent),
}

impl HistoryEvent {
    /// The event's id.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Definition(event) => &event.id,
            Self::Proposal(event) => &event.id,
            Self::Decision(event) => &event.id,
            Self::Retraction(event) => &event.id,
        }
    }

    /// When the event was recorded, RFC 3339, whichever kind it is.
    #[must_use]
    pub fn recorded(&self) -> &str {
        match self {
            Self::Definition(event) => &event.recorded,
            Self::Proposal(event) => &event.recorded,
            Self::Decision(event) => &event.recorded,
            Self::Retraction(event) => &event.recorded,
        }
    }
}

/// One observed use of a term in one message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermUse {
    /// Record shape version.
    pub v: u32,
    /// Stable id: the term, the channel and the message, so a Daily
    /// run repeated over the same window records nothing twice.
    pub id: String,
    /// The term as displayed when it was observed.
    pub term: String,
    /// Normalized identity.
    pub norm: String,
    /// The channel the message stands in.
    pub channel: String,
    /// When the message was written, in Unix milliseconds.
    pub at_ms: i64,
    /// The message, linked in-app.
    pub source: GlossarySource,
    /// When this server observed it, RFC 3339.
    #[serde(default)]
    pub recorded: String,
}

impl TermUse {
    /// One use, with its deterministic id filled in.
    #[must_use]
    pub fn new(
        term: &str,
        channel: &str,
        at_ms: i64,
        source: GlossarySource,
        recorded: String,
    ) -> Self {
        let mut held = Self {
            v: 1,
            id: String::new(),
            term: term.to_owned(),
            norm: normalize(term),
            channel: channel.to_owned(),
            at_ms,
            source,
            recorded,
        };
        held.id = format!(
            "use-{}",
            hash(&serde_json::json!([held.norm, held.channel, held.source]).to_string())
        );
        held
    }
}

fn hash(text: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, text.as_bytes())
        .as_ref()
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// An RFC 3339 instant in Unix milliseconds, where it parses.
#[must_use]
pub fn instant_ms(value: &str) -> Option<i64> {
    value
        .parse::<jiff::Timestamp>()
        .ok()
        .map(|instant| instant.as_millisecond())
}

/// The start of a `YYYY-MM-DD` date in UTC, in Unix milliseconds. The
/// date itself travels beside it for display; this instant only orders
/// a dated meaning against messages.
#[must_use]
pub fn date_ms(value: &str) -> Option<i64> {
    value
        .parse::<jiff::civil::Date>()
        .ok()?
        .to_zoned(jiff::tz::TimeZone::UTC)
        .ok()
        .map(|zoned| zoned.timestamp().as_millisecond())
}

/// What a definition's dates are, from the date an answer said the
/// meaning was established, the site's own instant and the recording
/// instant.
///
/// Only an established date may start an interval, and only where it
/// can be one. A date after the recording is a typo (2030 for 2026),
/// not a meaning that hasn't started, so it drops rather than leaving
/// the standing gloss in the future while the warm-up teaches it now;
/// the definition itself still files, bounded by its site or its
/// recording. Where a site and an established date disagree, the
/// earlier stands: a message that already defines the term proves the
/// meaning stood then whatever the answer claimed, while code history
/// may honestly put the start before the message that spelled it out.
/// A verified date never appears here at all, since checking a meaning
/// today says nothing about when it began.
fn effective(row: &DynamicEntry, site_ms: Option<i64>) -> (Option<i64>, Option<String>, bool) {
    let recorded = instant_ms(&row.created);
    let established = row
        .defined_on
        .as_ref()
        .and_then(|date| date_ms(date).map(|ms| (ms, date.clone())))
        .filter(|(ms, _)| recorded.is_none_or(|recorded| *ms <= recorded));
    match (established, site_ms) {
        (Some((ms, _)), Some(site)) if site < ms => (Some(site), None, true),
        (Some((ms, date)), _) => (Some(ms), Some(date), true),
        (None, Some(site)) => (Some(site), None, true),
        // No date anybody knows: a document with no date in the index,
        // an answer that only verified the meaning, or a row from
        // before answers carried one. The recording instant bounds
        // the interval and says plainly that it isn't a definition
        // date.
        (None, None) => (recorded, None, false),
    }
}

/// A verified date the store may keep: one that exists and isn't after
/// the recording. A future check is the same typo a future start is.
fn verified(row: &DynamicEntry) -> Option<String> {
    let recorded = instant_ms(&row.created);
    row.verified_on
        .clone()
        .filter(|date| date_ms(date).is_some_and(|ms| recorded.is_none_or(|at| ms <= at)))
}

impl DefinitionEvent {
    /// The event a freshly filed row becomes. The row shape stays the
    /// filing callers' input because it already carries term, scope,
    /// site, author, dependencies and the answer's date; `site_ms` is
    /// when the site itself was written, where the caller knows it.
    #[must_use]
    pub fn from_row(row: &DynamicEntry, site_ms: Option<i64>, supersedes: Option<String>) -> Self {
        let (effective_ms, effective_date, start_known) = effective(row, site_ms);
        let mut held = Self {
            id: String::new(),
            term: row.term.clone(),
            norm: row.norm.clone(),
            channel: row.channel.clone(),
            definition: row.definition.clone(),
            site: row.source.clone(),
            author: row.model.clone(),
            origin: DefinitionOrigin::Learned,
            recorded: row.created.clone(),
            effective_ms,
            effective_date,
            start_known,
            verified_on: verified(row),
            migrated: false,
            supersedes,
            dependencies: row.dependencies.clone(),
            case_sensitive: row.case_sensitive,
        };
        held.id = format!(
            "def-{}",
            hash(&serde_json::to_string(&held).unwrap_or_default())
        );
        held
    }

    /// The standing row consumers that want today's glossary still read.
    #[must_use]
    pub fn row(&self) -> DynamicEntry {
        DynamicEntry {
            v: 1,
            term: self.term.clone(),
            norm: self.norm.clone(),
            definition: self.definition.clone(),
            source: self.site.clone(),
            model: self.author.clone(),
            created: self.recorded.clone(),
            deleted: false,
            case_sensitive: self.case_sensitive,
            channel: self.channel.clone(),
            dependencies: self.dependencies.clone(),
            defined_on: self.effective_date.clone(),
            verified_on: self.verified_on.clone(),
        }
    }
}

impl ProposalEvent {
    /// Fill in the deterministic id, which ignores the recording
    /// instant so the same disagreement detected again is one proposal.
    pub fn seal(&mut self) {
        if !self.id.is_empty() {
            return;
        }
        let mut copy = self.clone();
        copy.recorded.clear();
        self.id = format!(
            "prop-{}",
            hash(&serde_json::to_string(&copy).unwrap_or_default())
        );
    }

    /// A coding agent's different meaning for a term it doesn't own.
    /// The answer's site is its citation, because a person deciding it
    /// later needs the place the agent pointed at, not a paraphrase.
    #[must_use]
    pub fn coding_agent(
        row: &DynamicEntry,
        site_ms: Option<i64>,
        standing: Option<String>,
        requires_person: bool,
    ) -> Self {
        let (effective_ms, effective_date, start_known) = effective(row, site_ms);
        let mut held = Self {
            id: String::new(),
            term: row.term.clone(),
            norm: row.norm.clone(),
            channel: row.channel.clone(),
            definition: Some(row.definition.clone()),
            site: row.source.clone(),
            author: row.model.clone(),
            recorded: row.created.clone(),
            effective_ms,
            effective_date,
            start_known,
            verified_on: verified(row),
            supersedes: standing,
            dependencies: row.dependencies.clone(),
            case_sensitive: row.case_sensitive,
            signals: vec![ProposalSignal::CodingAgentAnswer],
            citations: vec![Citation {
                label: row
                    .source
                    .as_ref()
                    .map_or_else(|| "coding agent answer".to_owned(), source_label),
                source: row.source.clone(),
                at_ms: site_ms,
            }],
            requires_person,
        };
        held.seal();
        held
    }
}

/// A source's human label, whichever kind it is.
#[must_use]
pub fn source_label(source: &GlossarySource) -> String {
    match source {
        GlossarySource::Message { label, .. }
        | GlossarySource::Document { label, .. }
        | GlossarySource::Link { label, .. } => label.clone(),
    }
}

/// Whether two definitions say the same thing as far as code may claim:
/// the same words, folded. A paraphrase reads as a disagreement, which
/// is exactly why detection proposes and somebody else decides.
#[must_use]
pub fn same_definition(a: &str, b: &str) -> bool {
    let fold = |text: &str| {
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
            .trim_end_matches('.')
            .to_owned()
    };
    fold(a) == fold(b)
}

/// The event one legacy row migrates into. The id hashes the row as
/// written, so the same row in the backup and the live file — what a
/// compaction that couldn't remove the backup left — is one event,
/// while a row recorded again at another instant is another.
fn migrated(row: &DynamicEntry) -> HistoryEvent {
    let id = format!(
        "legacy-{}",
        hash(&serde_json::to_string(row).unwrap_or_default())
    );
    if row.deleted {
        return HistoryEvent::Retraction(RetractionEvent {
            id,
            term: row.term.clone(),
            norm: row.norm.clone(),
            channel: row.channel.clone(),
            author: row.model.clone(),
            recorded: row.created.clone(),
            migrated: true,
        });
    }
    // The one date an older answer gave won't say which thing it was,
    // because its prompt asked for established or last verified in one
    // breath. Keeping it as a verification is the only reading that's
    // true either way, and the recording instant bounds the interval.
    let mut honest = row.clone();
    if honest.verified_on.is_none() {
        honest.verified_on = honest.defined_on.take();
    } else {
        honest.defined_on = None;
    }
    let mut event = DefinitionEvent::from_row(&honest, None, None);
    event.id = id;
    event.migrated = true;
    HistoryEvent::Definition(event)
}

#[derive(Serialize, Deserialize)]
struct Stored {
    v: u32,
    #[serde(flatten)]
    event: HistoryEvent,
}

/// The events file for a state directory.
#[must_use]
pub fn events_path(state_dir: &Path) -> PathBuf {
    crate::glossary_dynamic::glossary_dir(state_dir).join(EVENTS_FILE)
}

/// The events file beside the legacy file `path` names. Callers hand
/// around `glossary_path(state_dir)`, as they always have; deriving
/// the sibling here keeps one spelling of where the store lives and
/// leaves no caller able to aim an event at the legacy file.
fn events_beside(path: &Path) -> PathBuf {
    path.with_file_name(EVENTS_FILE)
}

/// The use file for a state directory.
#[must_use]
pub fn uses_path(state_dir: &Path) -> PathBuf {
    crate::glossary_dynamic::glossary_dir(state_dir).join(USES_FILE)
}

fn parse_events(text: &str) -> Vec<HistoryEvent> {
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("event").is_some() {
            if let Ok(held) = serde_json::from_value::<Stored>(value) {
                out.push(held.event);
            }
        } else if let Ok(row) = serde_json::from_value::<DynamicEntry>(value) {
            out.push(migrated(&row));
        }
    }
    out
}

/// Every event the store holds. The backup older rotation left reads
/// first, then the live legacy file, then the events file, and a
/// stable sort by recording instant puts the three back into the
/// order things were learned in. That order matters across a
/// rollback: rows an older build learns while it's back are newer
/// than the events beside them, and reading the legacy file whole
/// first would let an earlier event stand over them. Events sharing
/// an instant keep file order, so a proposal still stands before the
/// decision about it, and an undated row sorts before everything
/// dated, which is all anybody can say about it.
///
/// Every event stands once by id, wherever its line turns up. A failed
/// compaction left rows in both legacy files, and two processes racing
/// an append can leave the same event line twice; neither is two
/// meanings.
fn stored_events(path: &Path) -> Vec<HistoryEvent> {
    let mut events = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for candidate in [
        path.with_file_name(crate::glossary_dynamic::GLOSSARY_BACKUP),
        path.to_path_buf(),
        events_beside(path),
    ] {
        for event in parse_events(&std::fs::read_to_string(&candidate).unwrap_or_default()) {
            if seen.insert(event.id().to_owned()) {
                events.push(event);
            }
        }
    }
    events.sort_by_key(|event| instant_ms(event.recorded()));
    events
}

fn stored_uses(path: &Path) -> Vec<TermUse> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<TermUse>(line).ok())
        .filter(|held| seen.insert(held.id.clone()))
        .collect()
}

/// The whole store: definition events and observed uses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    /// Events in the order they were recorded, legacy rows migrated.
    pub events: Vec<HistoryEvent>,
    /// Observed uses, deduped by message.
    pub uses: Vec<TermUse>,
}

/// Load the definition events alone. The standing view doesn't need
/// the uses, and a snapshot taken on every WTF? press shouldn't parse
/// a use file that grows with Daily runs.
#[must_use]
pub fn load_events(state_dir: &Path) -> History {
    History {
        events: stored_events(&crate::glossary_dynamic::glossary_path(state_dir)),
        uses: Vec::new(),
    }
}

/// Load a state directory's history (empty where nothing stands).
#[must_use]
pub fn load_history(state_dir: &Path) -> History {
    History {
        events: stored_events(&crate::glossary_dynamic::glossary_path(state_dir)),
        uses: stored_uses(&uses_path(state_dir)),
    }
}

static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn locked<T>(work: impl FnOnce() -> std::io::Result<T>) -> std::io::Result<T> {
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    work()
}

fn append_line(path: &Path, line: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    // One write for the line and its newline, so another process
    // appending at the same moment can't land between them.
    let mut held = line.to_owned();
    held.push('\n');
    file.write_all(held.as_bytes())
}

/// Append one event to the events file beside the legacy file `path`
/// names, unless an event with its id already stands anywhere in the
/// store. Returns whether it was written. The legacy file itself is
/// only ever read, because a build that knows rows alone would parse
/// an event line there as a row and compact the history away.
///
/// There is no cap and no compaction (`#3456`, replacing `#3465`'s
/// compaction, which kept the standing view by deleting the history
/// this store exists to keep). One process lock covers the read and
/// the append, so two threads can't both pass the id check; another
/// process sharing the state directory still isn't coordinated, as it
/// never was, although `O_APPEND` now keeps both lines where a
/// compaction rename used to lose one side whole.
///
/// # Errors
///
/// [`std::io::Error`] when the directory or file cannot be written.
pub fn append_event(path: &Path, event: &HistoryEvent) -> std::io::Result<bool> {
    locked(|| {
        if stored_events(path)
            .iter()
            .any(|held| held.id() == event.id())
        {
            return Ok(false);
        }
        let line = serde_json::to_string(&Stored {
            v: 2,
            event: event.clone(),
        })
        .unwrap_or_else(|_| "{}".to_owned());
        append_line(&events_beside(path), &line)?;
        Ok(true)
    })
}

/// Append a filed definition and answer with the event.
///
/// # Errors
///
/// [`std::io::Error`] when the store cannot be written.
pub fn append_definition(
    path: &Path,
    row: &DynamicEntry,
    site_ms: Option<i64>,
    supersedes: Option<String>,
) -> std::io::Result<DefinitionEvent> {
    let event = DefinitionEvent::from_row(row, site_ms, supersedes);
    append_event(path, &HistoryEvent::Definition(event.clone()))?;
    Ok(event)
}

/// Record observed uses, skipping messages already recorded. Returns
/// how many were new.
///
/// # Errors
///
/// [`std::io::Error`] when the use file cannot be written.
pub fn record_uses(state_dir: &Path, uses: &[TermUse]) -> std::io::Result<usize> {
    let path = uses_path(state_dir);
    locked(|| {
        let mut seen: BTreeSet<String> =
            stored_uses(&path).into_iter().map(|held| held.id).collect();
        let mut written = 0;
        for held in uses {
            if !seen.insert(held.id.clone()) {
                continue;
            }
            append_line(
                &path,
                &serde_json::to_string(held).unwrap_or_else(|_| "{}".to_owned()),
            )?;
            written += 1;
        }
        Ok(written)
    })
}

/// One meaning and the span it stood for, with the uses inside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meaning {
    /// The accepted definition.
    pub event: DefinitionEvent,
    /// Where the interval starts: the definition site where that date
    /// is known and later than the meaning before it, else the instant
    /// the event was recorded. `None` for a reviewed entry, which
    /// stands at every date.
    pub from_ms: Option<i64>,
    /// The date the answer named, where the interval really starts
    /// there rather than at a clamped recording instant.
    pub from_date: Option<String>,
    /// Whether `from_ms` is a definition date.
    pub start_known: bool,
    /// Where the next meaning takes over, where one does.
    pub until_ms: Option<i64>,
    /// The next meaning's named date, where its interval starts there.
    pub until_date: Option<String>,
    /// Whether `until_ms` is the next meaning's definition date rather
    /// than the instant a clamped replacement was recorded. Without
    /// it a display says "redefined Apr 1" where Apr 1 is only when
    /// somebody filed the newer gloss.
    pub until_known: bool,
    /// Observed uses inside this interval, oldest first.
    pub uses: Vec<TermUse>,
}

/// How a message's instant stands against the meaning offered for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeaningFit {
    /// The message was written while this meaning stood.
    Inside,
    /// The message predates the first definition this server holds, so
    /// the earliest meaning is offered with that said out loud.
    BeforeFirst,
}

/// One term in one scope: its meanings, its pending proposals and the
/// uses observed in the channel that asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermHistory {
    /// The term as the standing meaning displays it.
    pub term: String,
    /// Normalized identity.
    pub norm: String,
    /// The scope the definitions belong to; `None` is legacy.
    pub channel: Option<String>,
    /// Meanings in acceptance order, oldest first.
    pub meanings: Vec<Meaning>,
    /// Proposals nobody has decided.
    pub proposals: Vec<ProposalEvent>,
    /// Every observed use, oldest first, including uses before the
    /// first definition.
    pub uses: Vec<TermUse>,
}

impl TermHistory {
    /// The standing meaning.
    #[must_use]
    pub fn current(&self) -> Option<&Meaning> {
        self.meanings.last()
    }

    /// The meaning that stood at `at_ms`. A message older than the
    /// first definition gets the earliest meaning marked
    /// [`MeaningFit::BeforeFirst`], because offering nothing for a term
    /// the glossary knows would hide the one gloss there is, while
    /// offering it plain would claim a date nobody recorded.
    #[must_use]
    pub fn meaning_at(&self, at_ms: i64) -> Option<(&Meaning, MeaningFit)> {
        let mut held: Option<&Meaning> = None;
        for meaning in &self.meanings {
            if meaning.from_ms.is_none_or(|from| from <= at_ms) {
                held = Some(meaning);
            }
        }
        match held {
            Some(meaning) => Some((meaning, MeaningFit::Inside)),
            None => self
                .meanings
                .first()
                .map(|meaning| (meaning, MeaningFit::BeforeFirst)),
        }
    }

    /// The first use this server observed.
    #[must_use]
    pub fn first_seen(&self) -> Option<&TermUse> {
        self.uses.first()
    }

    /// The latest use this server observed.
    #[must_use]
    pub fn latest_seen(&self) -> Option<&TermUse> {
        self.uses.last()
    }

    /// A reviewed term, which wins whole: one meaning at every date,
    /// with the learned proposals and the observed uses beside it
    /// rather than under it. Prior learned meanings don't show, since a
    /// view that offered one for an old message would be a view where
    /// reviewed didn't win.
    #[must_use]
    pub fn reviewed(
        entry: &crate::glossary::GlossaryEntry,
        channel: Option<String>,
        mut uses: Vec<TermUse>,
        proposals: Vec<ProposalEvent>,
    ) -> Self {
        uses.sort_by_key(|held| held.at_ms);
        let norm = normalize(&entry.term);
        let mut event = DefinitionEvent {
            id: String::new(),
            term: entry.term.clone(),
            norm: norm.clone(),
            channel: channel.clone(),
            definition: entry.definition.clone(),
            site: None,
            author: "reviewed".to_owned(),
            origin: DefinitionOrigin::Reviewed,
            recorded: String::new(),
            effective_ms: None,
            effective_date: None,
            start_known: false,
            verified_on: None,
            migrated: false,
            supersedes: None,
            dependencies: Vec::new(),
            case_sensitive: entry.case_sensitive,
        };
        event.id = format!(
            "reviewed-{}",
            hash(&serde_json::to_string(&event).unwrap_or_default())
        );
        Self {
            term: entry.term.clone(),
            norm,
            channel,
            meanings: vec![Meaning {
                event,
                from_ms: None,
                from_date: None,
                start_known: false,
                until_ms: None,
                until_date: None,
                until_known: false,
                uses: uses.clone(),
            }],
            proposals,
            uses,
        }
    }
}

type Scope = (Option<String>, String);

/// What one scope holds while the log is replayed in recorded order.
#[derive(Default)]
struct Held {
    accepted: Vec<DefinitionEvent>,
    proposals: Vec<ProposalEvent>,
}

impl History {
    /// Replay the log. A decision accepts or refuses its proposal
    /// where the decision stands, so an accepted meaning takes its
    /// place in acceptance order at the decision rather than at the
    /// proposal; a retraction clears what stood before it.
    fn replay(&self) -> (Vec<Scope>, std::collections::HashMap<Scope, Held>) {
        let mut order: Vec<Scope> = Vec::new();
        let mut held: std::collections::HashMap<Scope, Held> = std::collections::HashMap::new();
        let scope = |order: &mut Vec<Scope>,
                     held: &mut std::collections::HashMap<Scope, Held>,
                     key: Scope|
         -> Scope {
            if !held.contains_key(&key) {
                order.push(key.clone());
                held.insert(key.clone(), Held::default());
            }
            key
        };
        for event in &self.events {
            match event {
                HistoryEvent::Definition(definition) => {
                    let key = scope(
                        &mut order,
                        &mut held,
                        (definition.channel.clone(), definition.norm.clone()),
                    );
                    held.get_mut(&key)
                        .expect("scoped")
                        .accepted
                        .push(definition.clone());
                }
                HistoryEvent::Proposal(proposal) => {
                    let key = scope(
                        &mut order,
                        &mut held,
                        (proposal.channel.clone(), proposal.norm.clone()),
                    );
                    let slot = held.get_mut(&key).expect("scoped");
                    if !slot.proposals.iter().any(|one| one.id == proposal.id) {
                        slot.proposals.push(proposal.clone());
                    }
                }
                HistoryEvent::Decision(decision) => {
                    // The proposal names its scope, so a decision about a
                    // proposal a retraction already cleared decides
                    // nothing rather than reviving it.
                    let found = held.values_mut().find_map(|slot| {
                        slot.proposals
                            .iter()
                            .position(|one| one.id == decision.proposal)
                            .map(|at| (slot, at))
                    });
                    if let Some((slot, at)) = found {
                        let proposal = slot.proposals.remove(at);
                        if decision.accepted {
                            if let Some(definition) = accepted(&proposal, decision) {
                                slot.accepted.push(definition);
                            }
                        }
                    }
                }
                HistoryEvent::Retraction(retraction) => {
                    if let Some(slot) =
                        held.get_mut(&(retraction.channel.clone(), retraction.norm.clone()))
                    {
                        slot.accepted.clear();
                        slot.proposals.clear();
                    }
                }
            }
        }
        (order, held)
    }

    fn term(
        &self,
        channel: Option<String>,
        norm: &str,
        held: Held,
        uses_channel: Option<&str>,
    ) -> Option<TermHistory> {
        if held.accepted.is_empty() && held.proposals.is_empty() {
            return None;
        }
        let mut uses: Vec<TermUse> = self
            .uses
            .iter()
            .filter(|one| one.norm == norm && uses_channel == Some(one.channel.as_str()))
            .cloned()
            .collect();
        uses.sort_by_key(|one| one.at_ms);
        let mut meanings: Vec<Meaning> = Vec::new();
        for event in held.accepted {
            let candidate = event.effective_ms.or_else(|| instant_ms(&event.recorded));
            let (from_ms, start_known) =
                match (meanings.last().and_then(|one| one.from_ms), candidate) {
                    (Some(previous), Some(candidate)) if candidate <= previous => (
                        Some(
                            instant_ms(&event.recorded)
                                .unwrap_or(previous)
                                .max(previous),
                        ),
                        false,
                    ),
                    (_, candidate) => (candidate, event.start_known),
                };
            let from_date = (start_known && from_ms == event.effective_ms)
                .then(|| event.effective_date.clone())
                .flatten();
            meanings.push(Meaning {
                event,
                from_ms,
                from_date,
                start_known,
                until_ms: None,
                until_date: None,
                until_known: false,
                uses: Vec::new(),
            });
        }
        for at in 0..meanings.len() {
            let next = meanings
                .get(at + 1)
                .map(|next| (next.from_ms, next.from_date.clone(), next.start_known));
            if let Some((until_ms, until_date, until_known)) = next {
                meanings[at].until_ms = until_ms;
                meanings[at].until_date = until_date;
                meanings[at].until_known = until_known;
            }
            let (from, until) = (meanings[at].from_ms, meanings[at].until_ms);
            meanings[at].uses = uses
                .iter()
                .filter(|one| {
                    from.is_none_or(|from| one.at_ms >= from)
                        && until.is_none_or(|until| one.at_ms < until)
                })
                .cloned()
                .collect();
        }
        let term = meanings
            .last()
            .map(|one| one.event.term.clone())
            .or_else(|| held.proposals.last().map(|one| one.term.clone()))
            .unwrap_or_else(|| norm.to_owned());
        Some(TermHistory {
            term,
            norm: norm.to_owned(),
            channel,
            meanings,
            proposals: held.proposals,
            uses,
        })
    }

    /// Every term in every scope, in first-learned order. A legacy
    /// scope carries no uses here, because uses belong to a channel and
    /// this view hasn't been told which one is asking.
    #[must_use]
    pub fn term_histories(&self) -> Vec<TermHistory> {
        let (order, mut held) = self.replay();
        order
            .into_iter()
            .filter_map(|(channel, norm)| {
                let slot = held.remove(&(channel.clone(), norm.clone()))?;
                self.term(channel.clone(), &norm, slot, channel.as_deref())
            })
            .collect()
    }

    /// One channel's terms, one history per normalized term, with this
    /// channel's uses beside each. Page linking is the one surface that
    /// still reads legacy rows, and the store owns the invariant here
    /// because the terms route, grounding, detection and the CLI all
    /// read this view: two histories for one norm would let whichever
    /// a caller found first decide the gloss, and a reviewed term was
    /// exactly where that bit.
    ///
    /// The rule for a term both scopes hold. A scoped meaning takes the
    /// term whole, legacy proposals included, rather than mixing two
    /// scopes' intervals. A scope holding only proposals hasn't defined
    /// anything, though — that's the shape a coding agent's different
    /// answer makes for a term with a legacy learned row and no scoped
    /// one — so its proposals sit beside the legacy meanings, which
    /// keep the term's channel label, and beside any legacy proposals.
    /// Accepting such a proposal files a scoped meaning, and from then
    /// on the first rule applies in this channel while every other
    /// channel keeps reading the legacy one. Scoped terms come first,
    /// in first-learned order, then the legacy terms this channel holds
    /// nothing of.
    #[must_use]
    pub fn for_channel(&self, channel: &str) -> Vec<TermHistory> {
        let (order, mut held) = self.replay();
        let mut norms: Vec<String> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for want_legacy in [false, true] {
            for (scope, norm) in &order {
                let wanted = if want_legacy {
                    scope.is_none()
                } else {
                    scope.as_deref() == Some(channel)
                };
                if wanted && seen.insert(norm.clone()) {
                    norms.push(norm.clone());
                }
            }
        }
        let mut out = Vec::new();
        for norm in norms {
            let take = |held: &mut std::collections::HashMap<Scope, Held>,
                        scope: Option<String>| {
                held.remove(&(scope, norm.clone()))
                    .filter(|slot| !slot.accepted.is_empty() || !slot.proposals.is_empty())
            };
            let scoped = take(&mut held, Some(channel.to_owned()));
            let legacy = take(&mut held, None);
            let (scope, slot) = match (scoped, legacy) {
                (Some(scoped), _) if !scoped.accepted.is_empty() => {
                    (Some(channel.to_owned()), scoped)
                }
                (Some(scoped), Some(legacy)) => {
                    let scope = legacy.accepted.is_empty().then(|| channel.to_owned());
                    let mut proposals = legacy.proposals;
                    for proposal in scoped.proposals {
                        if !proposals.iter().any(|one| one.id == proposal.id) {
                            proposals.push(proposal);
                        }
                    }
                    proposals.sort_by_key(|proposal| instant_ms(&proposal.recorded));
                    (
                        scope,
                        Held {
                            accepted: legacy.accepted,
                            proposals,
                        },
                    )
                }
                (Some(scoped), None) => (Some(channel.to_owned()), scoped),
                (None, Some(legacy)) => (None, legacy),
                (None, None) => continue,
            };
            if let Some(term) = self.term(scope, &norm, slot, Some(channel)) {
                out.push(term);
            }
        }
        out
    }

    /// The standing learned rows, derived. Terms holding only a
    /// proposal aren't in it, because a proposal isn't a meaning.
    #[must_use]
    pub fn live_entries(&self) -> Vec<DynamicEntry> {
        self.term_histories()
            .iter()
            .filter_map(|term| term.current().map(|one| one.event.row()))
            .collect()
    }

    /// The standing meaning's event id as one scope sees it, where one
    /// stands. A channel sees the meaning [`Self::for_channel`] serves
    /// it, so a proposal judged against a legacy gloss names that gloss
    /// rather than nothing, and the decision's moved-standing check
    /// reads the same view the proposal was made in. `None` asks the
    /// legacy scope alone.
    #[must_use]
    pub fn standing_id(&self, channel: Option<&str>, norm: &str) -> Option<String> {
        let terms = match channel {
            Some(channel) => self.for_channel(channel),
            None => self
                .term_histories()
                .into_iter()
                .filter(|term| term.channel.is_none())
                .collect(),
        };
        terms
            .iter()
            .find(|term| term.norm == norm)
            .and_then(|term| term.current().map(|one| one.event.id.clone()))
    }

    /// Every proposal nobody has decided, in first-proposed order.
    #[must_use]
    pub fn pending_proposals(&self) -> Vec<ProposalEvent> {
        self.term_histories()
            .into_iter()
            .flat_map(|term| term.proposals)
            .collect()
    }

    /// Observed uses of one term in one channel, oldest first.
    #[must_use]
    pub fn uses_of(&self, channel: &str, norm: &str) -> Vec<TermUse> {
        let mut uses: Vec<TermUse> = self
            .uses
            .iter()
            .filter(|one| one.channel == channel && one.norm == norm)
            .cloned()
            .collect();
        uses.sort_by_key(|one| one.at_ms);
        uses
    }
}

/// The definition an accepted proposal becomes, where it carried one
/// with a site. The event keeps the proposal's author, dates, edges and
/// superseded meaning; only its recording instant is the decision's,
/// because that's when the meaning began to stand here.
fn accepted(proposal: &ProposalEvent, decision: &DecisionEvent) -> Option<DefinitionEvent> {
    let definition = proposal.definition.clone()?;
    let site = proposal.site.clone()?;
    Some(DefinitionEvent {
        id: format!("def-{}", hash(&format!("{}\n{}", proposal.id, decision.id))),
        term: proposal.term.clone(),
        norm: proposal.norm.clone(),
        channel: proposal.channel.clone(),
        definition,
        site: Some(site),
        author: proposal.author.clone(),
        origin: DefinitionOrigin::Learned,
        recorded: decision.recorded.clone(),
        effective_ms: proposal.effective_ms,
        effective_date: proposal.effective_date.clone(),
        start_known: proposal.start_known,
        verified_on: proposal.verified_on.clone(),
        migrated: false,
        supersedes: proposal.supersedes.clone(),
        dependencies: proposal.dependencies.clone(),
        case_sensitive: proposal.case_sensitive,
    })
}

/// Decide one pending proposal and record the decision with its
/// citations. The coding agent that owns a learned term may accept it;
/// a reviewed term's proposal needs a person, and even a person's
/// acceptance only records a learned meaning, since the reviewed file
/// wins until somebody edits it.
///
/// # Errors
///
/// A sentence naming the refusal: no such pending proposal, the wrong
/// role, a proposal with no sourced definition to accept, a standing
/// meaning that has moved since the proposal was judged, or a store
/// that couldn't be written.
pub fn decide(
    state_dir: &Path,
    proposal_id: &str,
    accepted_flag: bool,
    by: &str,
    role: DecisionRole,
    note: &str,
    recorded: &str,
) -> Result<DecisionEvent, String> {
    let history = load_history(state_dir);
    let proposal = history
        .pending_proposals()
        .into_iter()
        .find(|one| one.id == proposal_id)
        .ok_or_else(|| format!("no pending proposal {proposal_id}"))?;
    if proposal.requires_person && role != DecisionRole::Person {
        return Err(format!(
            "{:?} stands in the reviewed file, so a person has to decide this proposal",
            proposal.term
        ));
    }
    if accepted_flag {
        if proposal.definition.is_none() || proposal.site.is_none() {
            return Err(format!(
                "the proposal for {:?} says the gloss looks stale without a sourced \
                 definition to accept; ask for a definition, or reject it",
                proposal.term
            ));
        }
        let standing = history.standing_id(proposal.channel.as_deref(), &proposal.norm);
        if standing != proposal.supersedes {
            return Err(format!(
                "the standing meaning of {:?} has moved since this proposal was judged \
                 against it; detect or ask again rather than accepting a stale comparison",
                proposal.term
            ));
        }
    }
    let mut decision = DecisionEvent {
        id: String::new(),
        proposal: proposal.id.clone(),
        accepted: accepted_flag,
        by: by.to_owned(),
        role,
        recorded: recorded.to_owned(),
        citations: proposal.citations.clone(),
        note: note.to_owned(),
    };
    decision.id = format!(
        "dec-{}",
        hash(&serde_json::to_string(&decision).unwrap_or_default())
    );
    append_event(
        &crate::glossary_dynamic::glossary_path(state_dir),
        &HistoryEvent::Decision(decision.clone()),
    )
    .map_err(|error| format!("writing the decision failed: {error}"))?;
    Ok(decision)
}

/// A retraction's stable id, from its content and recording instant.
#[must_use]
pub fn retraction_id(event: &RetractionEvent) -> String {
    let mut copy = event.clone();
    copy.id.clear();
    format!(
        "ret-{}",
        hash(&serde_json::to_string(&copy).unwrap_or_default())
    )
}

/// Usage for `vibe-talk glossary-history`.
pub const HISTORY_USAGE: &str = "\
vibe-talk glossary-history: dated meanings, proposals and decisions (#3456)

USAGE:
    vibe-talk glossary-history proposals STATE_DIR [--json]
    vibe-talk glossary-history decide STATE_DIR PROPOSAL_ID
                             (--accept | --reject) --by NAME
                             --role coding-agent|person [--note TEXT]
    vibe-talk glossary-history show STATE_DIR [--channel ID] [--json]

proposals  lists what detection or a coding agent proposed and nobody has
           decided, with the citations each proposal rests on.
decide     records one decision with those citations. The coding agent
           that owns a learned term may accept its redefinition; a term
           in the reviewed file needs --role person, and even then the
           file wins until somebody edits it, since acceptance only
           records a learned meaning. A proposal whose standing meaning
           has moved can't be accepted, and neither can one that says a
           gloss looks stale without a sourced definition.
show       prints each term's dated meanings, first and latest seen, and
           its pending proposals.

Detection itself lives in `vibe-talk wtf-replay detect`, which is its only
caller: nothing on the server runs it.
";

/// Run `vibe-talk glossary-history …`; returns what to print.
///
/// # Errors
///
/// A usage message, a refusal from [`decide`], or a store that
/// couldn't be written.
pub fn run_history_cli(args: Vec<String>) -> anyhow::Result<String> {
    let mut args = args.into_iter();
    let verb = args.next();
    let rest: Vec<String> = args.collect();
    if let Some(unknown) = rest.iter().find(|held| {
        held.starts_with("--")
            && !matches!(
                held.as_str(),
                "--json" | "--accept" | "--reject" | "--by" | "--role" | "--note" | "--channel"
            )
    }) {
        anyhow::bail!("glossary-history: unknown flag {unknown}");
    }
    let flag = |name: &str| rest.iter().any(|held| held == name);
    let value = |name: &str| {
        rest.iter()
            .position(|held| held == name)
            .and_then(|at| rest.get(at + 1))
            .cloned()
    };
    let positional: Vec<&String> = {
        let mut out = Vec::new();
        let mut skip = false;
        for held in &rest {
            if skip {
                skip = false;
            } else if matches!(held.as_str(), "--by" | "--role" | "--note" | "--channel") {
                skip = true;
            } else if !held.starts_with("--") {
                out.push(held);
            }
        }
        out
    };
    match verb.as_deref() {
        None | Some("--help" | "-h" | "help") => Ok(HISTORY_USAGE.to_owned()),
        Some("proposals") => {
            let [state] = positional.as_slice() else {
                anyhow::bail!("glossary-history proposals takes one state directory");
            };
            let proposals = load_history(Path::new(state)).pending_proposals();
            if flag("--json") {
                return Ok(serde_json::to_string_pretty(&proposals)?);
            }
            if proposals.is_empty() {
                return Ok("no pending proposals\n".to_owned());
            }
            let mut out = String::new();
            for proposal in &proposals {
                out.push_str(&format!(
                    "{} {} ({}) [{}]{}: {}\n",
                    proposal.id,
                    proposal.term,
                    proposal.channel.as_deref().unwrap_or("legacy"),
                    proposal
                        .signals
                        .iter()
                        .map(|signal| signal.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    if proposal.requires_person {
                        " (a person decides)"
                    } else {
                        ""
                    },
                    proposal
                        .definition
                        .as_deref()
                        .unwrap_or("the gloss looks stale, with no sourced meaning to accept")
                ));
                for citation in &proposal.citations {
                    out.push_str(&format!("    cite: {}\n", citation.label));
                }
            }
            Ok(out)
        }
        Some("decide") => {
            let [state, proposal] = positional.as_slice() else {
                anyhow::bail!("glossary-history decide takes a state directory and a proposal id");
            };
            let accepted = match (flag("--accept"), flag("--reject")) {
                (true, false) => true,
                (false, true) => false,
                _ => anyhow::bail!("glossary-history decide needs --accept or --reject"),
            };
            let by = value("--by")
                .ok_or_else(|| anyhow::anyhow!("glossary-history decide needs --by NAME"))?;
            let role = match value("--role").as_deref() {
                Some("coding-agent") => DecisionRole::CodingAgent,
                Some("person") => DecisionRole::Person,
                _ => anyhow::bail!("--role is coding-agent or person"),
            };
            let decision = decide(
                Path::new(state),
                proposal,
                accepted,
                &by,
                role,
                value("--note").as_deref().unwrap_or_default(),
                &jiff::Timestamp::now().to_string(),
            )
            .map_err(anyhow::Error::msg)?;
            Ok(format!(
                "{} {proposal} as {by}, with {} citations kept\n",
                if accepted { "accepted" } else { "rejected" },
                decision.citations.len()
            ))
        }
        Some("show") => {
            let [state] = positional.as_slice() else {
                anyhow::bail!("glossary-history show takes one state directory");
            };
            let history = load_history(Path::new(state));
            let terms = match value("--channel") {
                Some(channel) => history.for_channel(&channel),
                None => history.term_histories(),
            };
            if flag("--json") {
                return Ok(serde_json::to_string_pretty(&serde_json::json!({
                    "events": history.events,
                    "uses": history.uses,
                }))?);
            }
            // The caveat rides with the bound it belongs to: an unknown
            // start and an unknown takeover aren't the same admission.
            let day =
                |ms: Option<i64>, date: Option<&String>, caveat: Option<&str>| match (date, ms) {
                    (Some(date), _) => date.clone(),
                    (None, Some(ms)) => jiff::Timestamp::from_millisecond(ms).map_or_else(
                        |_| ms.to_string(),
                        |at| {
                            let text = at.to_zoned(jiff::tz::TimeZone::UTC).strftime("%Y-%m-%d");
                            caveat.map_or_else(
                                || text.to_string(),
                                |caveat| format!("{text} ({caveat})"),
                            )
                        },
                    ),
                    (None, None) => "undated".to_owned(),
                };
            let mut out = String::new();
            for term in &terms {
                out.push_str(&format!(
                    "{} ({})\n",
                    term.term,
                    term.channel.as_deref().unwrap_or("legacy")
                ));
                for meaning in &term.meanings {
                    out.push_str(&format!(
                        "    {} .. {}: {} [{} observed uses]\n",
                        day(
                            meaning.from_ms,
                            meaning.from_date.as_ref(),
                            (!meaning.start_known)
                                .then_some("recording started; earlier history wasn't kept")
                        ),
                        meaning
                            .until_ms
                            .map(|ms| {
                                day(
                                    Some(ms),
                                    meaning.until_date.as_ref(),
                                    (!meaning.until_known).then_some(
                                        "newer meaning recorded; when it took over wasn't kept",
                                    ),
                                )
                            })
                            .unwrap_or_else(|| "now".to_owned()),
                        meaning.event.definition,
                        meaning.uses.len()
                    ));
                }
                if let (Some(first), Some(latest)) = (term.first_seen(), term.latest_seen()) {
                    out.push_str(&format!(
                        "    first seen {}, latest {}\n",
                        day(Some(first.at_ms), None, None),
                        day(Some(latest.at_ms), None, None)
                    ));
                }
                for proposal in &term.proposals {
                    out.push_str(&format!(
                        "    proposed {}: {}\n",
                        proposal.id, proposal.author
                    ));
                }
            }
            if out.is_empty() {
                out.push_str("no learned terms\n");
            }
            Ok(out)
        }
        Some(other) => anyhow::bail!(
            "glossary-history: unknown command {other}; see vibe-talk glossary-history --help"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glossary_dynamic::{append_row, glossary_path, row_line, GLOSSARY_BACKUP};

    fn ms(value: &str) -> i64 {
        instant_ms(value).unwrap()
    }

    fn message(id: &str) -> GlossarySource {
        GlossarySource::Message {
            channel: "c1".to_owned(),
            message: id.to_owned(),
            href: format!("?c=c1&v=all&m=discord:c1:{id}"),
            label: format!("message {id}"),
        }
    }

    fn row(term: &str, definition: &str, created: &str, site: &str) -> DynamicEntry {
        DynamicEntry {
            v: 1,
            term: term.to_owned(),
            norm: normalize(term),
            definition: definition.to_owned(),
            source: Some(message(site)),
            model: "coding-agent".to_owned(),
            created: created.to_owned(),
            deleted: false,
            case_sensitive: false,
            channel: Some("c1".to_owned()),
            dependencies: Vec::new(),
            defined_on: None,
            verified_on: None,
        }
    }

    fn use_at(term: &str, at: &str, id: &str) -> TermUse {
        TermUse::new(
            term,
            "c1",
            ms(at),
            message(id),
            "2026-04-01T00:00:00Z".to_owned(),
        )
    }

    /// `#3456`'s fixture whole: defined, used, redefined, used again.
    /// The current view, the prior meaning with its dates and the
    /// meaning an old message gets all come from the same events.
    #[test]
    fn an_old_message_gets_the_meaning_it_had_when_it_was_written() {
        let dir = crate::testing::TempDir::new("history-old-message");
        let path = glossary_path(dir.path());
        let mut first = row(
            "moonbase",
            "the nightly cache sweep",
            "2026-01-12T00:00:00Z",
            "10",
        );
        first.dependencies = vec!["cache".to_owned()];
        let first_event =
            append_definition(&path, &first, Some(ms("2026-01-10T09:00:00Z")), None).unwrap();
        let mut second = row(
            "moonbase",
            "the crew that owns the nightly cache sweep",
            "2026-03-20T00:00:00Z",
            "30",
        );
        second.defined_on = Some("2026-03-15".to_owned());
        second.dependencies = vec!["sweep".to_owned(), "crew".to_owned()];
        append_definition(
            &path,
            &second,
            Some(ms("2026-03-18T09:00:00Z")),
            Some(first_event.id.clone()),
        )
        .unwrap();
        record_uses(
            dir.path(),
            &[
                use_at("moonbase", "2026-01-05T09:00:00Z", "5"),
                use_at("moonbase", "2026-02-01T09:00:00Z", "20"),
                use_at("moonbase", "2026-03-25T09:00:00Z", "40"),
                // The same message again, as a repeated Daily run sends it.
                use_at("moonbase", "2026-03-25T09:00:00Z", "40"),
            ],
        )
        .unwrap();

        let history = load_history(dir.path());
        let term = &history.for_channel("c1")[0];
        assert_eq!(term.meanings.len(), 2);
        assert_eq!(
            term.current().unwrap().event.definition,
            "the crew that owns the nightly cache sweep"
        );
        assert_eq!(
            crate::glossary_dynamic::load_entries(dir.path())[0].definition,
            "the crew that owns the nightly cache sweep",
            "the standing view is derived, not stored beside the events"
        );
        // The prior meaning keeps its dates, its site, its author and
        // its own edges, which the newer meaning didn't inherit.
        let prior = &term.meanings[0];
        assert_eq!(prior.from_ms, Some(ms("2026-01-10T09:00:00Z")));
        assert!(prior.start_known);
        assert_eq!(prior.until_date.as_deref(), Some("2026-03-15"));
        assert_eq!(prior.event.author, "coding-agent");
        assert_eq!(prior.event.dependencies, ["cache"]);
        assert_eq!(term.meanings[1].event.dependencies, ["sweep", "crew"]);
        assert_eq!(
            term.meanings[1].event.supersedes.as_deref(),
            Some(first_event.id.as_str())
        );
        assert!(matches!(
            &prior.event.site,
            Some(GlossarySource::Message { message, .. }) if message == "10"
        ));
        // An old message, a new one, and one written before anybody
        // defined the term.
        let (old, fit) = term.meaning_at(ms("2026-02-01T09:00:00Z")).unwrap();
        assert_eq!(old.event.definition, "the nightly cache sweep");
        assert_eq!(fit, MeaningFit::Inside);
        let (new, _) = term.meaning_at(ms("2026-03-25T09:00:00Z")).unwrap();
        assert_eq!(
            new.event.definition,
            "the crew that owns the nightly cache sweep"
        );
        let (earliest, fit) = term.meaning_at(ms("2026-01-01T09:00:00Z")).unwrap();
        assert_eq!(earliest.event.definition, "the nightly cache sweep");
        assert_eq!(fit, MeaningFit::BeforeFirst);
        // Use is its own record: first seen predates the first
        // definition, and each interval carries only its own uses.
        assert_eq!(term.first_seen().unwrap().at_ms, ms("2026-01-05T09:00:00Z"));
        assert_eq!(
            term.latest_seen().unwrap().at_ms,
            ms("2026-03-25T09:00:00Z")
        );
        assert_eq!(
            term.uses.len(),
            3,
            "a repeated observation records nothing twice"
        );
        assert_eq!(term.meanings[0].uses.len(), 1);
        assert_eq!(term.meanings[1].uses.len(), 1);
        // Another channel's uses and meanings don't cross over.
        assert!(history.for_channel("c2").is_empty());
    }

    #[test]
    fn reviewed_wins_at_every_date_and_a_learned_redefinition_stays_a_proposal() {
        let dir = crate::testing::TempDir::new("history-reviewed");
        let path = glossary_path(dir.path());
        append_definition(
            &path,
            &row(
                "gate",
                "the old validation runner",
                "2026-01-01T00:00:00Z",
                "10",
            ),
            Some(ms("2026-01-01T00:00:00Z")),
            None,
        )
        .unwrap();
        let history = load_history(dir.path());
        let standing = history.standing_id(Some("c1"), "gate");
        let proposal = ProposalEvent::coding_agent(
            &row(
                "gate",
                "the queue in front of the runner",
                "2026-03-01T00:00:00Z",
                "30",
            ),
            Some(ms("2026-02-20T00:00:00Z")),
            standing,
            true,
        );
        append_event(&path, &HistoryEvent::Proposal(proposal.clone())).unwrap();
        record_uses(dir.path(), &[use_at("gate", "2026-01-15T00:00:00Z", "15")]).unwrap();

        let history = load_history(dir.path());
        let entry = crate::glossary::GlossaryEntry {
            term: "gate".to_owned(),
            definition: "the validation gate a change passes".to_owned(),
            case_sensitive: false,
        };
        let term = TermHistory::reviewed(
            &entry,
            Some("c1".to_owned()),
            history.uses_of("c1", "gate"),
            history.for_channel("c1")[0].proposals.clone(),
        );
        assert_eq!(
            term.meanings.len(),
            1,
            "no prior learned meaning shows under reviewed"
        );
        for at in [
            "2020-01-01T00:00:00Z",
            "2026-01-15T00:00:00Z",
            "2030-01-01T00:00:00Z",
        ] {
            let (meaning, fit) = term.meaning_at(ms(at)).unwrap();
            assert_eq!(
                meaning.event.definition, "the validation gate a change passes",
                "{at}"
            );
            assert_eq!(meaning.event.origin, DefinitionOrigin::Reviewed);
            assert_eq!(fit, MeaningFit::Inside);
        }
        assert_eq!(term.proposals.len(), 1);
        assert!(term.proposals[0].requires_person);
        assert_eq!(term.first_seen().unwrap().at_ms, ms("2026-01-15T00:00:00Z"));
        // The coding agent can't decide a reviewed term's proposal,
        // and a person's refusal keeps its citations.
        let refused = decide(
            dir.path(),
            &proposal.id,
            true,
            "the coding agent",
            DecisionRole::CodingAgent,
            "",
            "2026-03-02T00:00:00Z",
        );
        assert!(refused.unwrap_err().contains("a person has to decide"));
        let decision = decide(
            dir.path(),
            &proposal.id,
            false,
            "the owner",
            DecisionRole::Person,
            "the file already says it",
            "2026-03-02T00:00:00Z",
        )
        .unwrap();
        assert_eq!(decision.citations, proposal.citations);
        assert!(load_history(dir.path()).pending_proposals().is_empty());
        // Detecting or answering the same disagreement again doesn't
        // revive a proposal a person refused.
        assert!(!append_event(&path, &HistoryEvent::Proposal(proposal)).unwrap());
        assert!(load_history(dir.path()).pending_proposals().is_empty());
    }

    #[test]
    fn an_accepted_proposal_supersedes_rather_than_overwrites() {
        let dir = crate::testing::TempDir::new("history-decide");
        let path = glossary_path(dir.path());
        let first = append_definition(
            &path,
            &row(
                "moonbase",
                "the nightly sweep",
                "2026-01-01T00:00:00Z",
                "10",
            ),
            Some(ms("2026-01-01T00:00:00Z")),
            None,
        )
        .unwrap();
        let proposal = ProposalEvent::coding_agent(
            &row(
                "moonbase",
                "the crew that runs it",
                "2026-03-01T00:00:00Z",
                "30",
            ),
            Some(ms("2026-02-20T00:00:00Z")),
            Some(first.id.clone()),
            false,
        );
        append_event(&path, &HistoryEvent::Proposal(proposal.clone())).unwrap();
        // A proposal alone changes no view.
        assert_eq!(
            load_history(dir.path()).live_entries()[0].definition,
            "the nightly sweep"
        );
        decide(
            dir.path(),
            &proposal.id,
            true,
            "the coding agent",
            DecisionRole::CodingAgent,
            "",
            "2026-03-02T00:00:00Z",
        )
        .unwrap();
        let history = load_history(dir.path());
        let term = &history.for_channel("c1")[0];
        assert_eq!(term.meanings.len(), 2);
        assert_eq!(
            term.current().unwrap().event.definition,
            "the crew that runs it"
        );
        assert_eq!(
            term.current().unwrap().from_ms,
            Some(ms("2026-02-20T00:00:00Z"))
        );
        assert_eq!(
            term.meaning_at(ms("2026-01-15T00:00:00Z"))
                .unwrap()
                .0
                .event
                .definition,
            "the nightly sweep"
        );

        // A proposal judged against a meaning that has since moved
        // can't be accepted, and one with no sourced definition can
        // only be rejected.
        let mut stale = ProposalEvent::coding_agent(
            &row(
                "moonbase",
                "something else again",
                "2026-03-03T00:00:00Z",
                "31",
            ),
            Some(ms("2026-03-01T00:00:00Z")),
            Some(first.id),
            false,
        );
        stale.id.clear();
        stale.seal();
        append_event(&path, &HistoryEvent::Proposal(stale.clone())).unwrap();
        let error = decide(
            dir.path(),
            &stale.id,
            true,
            "agent",
            DecisionRole::CodingAgent,
            "",
            "2026-03-04T00:00:00Z",
        )
        .unwrap_err();
        assert!(error.contains("has moved"), "{error}");
        let mut bare = stale.clone();
        bare.id = String::new();
        bare.definition = None;
        bare.site = None;
        bare.supersedes = history.standing_id(Some("c1"), "moonbase");
        bare.seal();
        append_event(&path, &HistoryEvent::Proposal(bare.clone())).unwrap();
        let error = decide(
            dir.path(),
            &bare.id,
            true,
            "agent",
            DecisionRole::CodingAgent,
            "",
            "2026-03-04T00:00:00Z",
        )
        .unwrap_err();
        assert!(error.contains("without a sourced definition"), "{error}");
        decide(
            dir.path(),
            &bare.id,
            false,
            "agent",
            DecisionRole::CodingAgent,
            "",
            "2026-03-04T00:00:00Z",
        )
        .unwrap();
    }

    /// Today's rows, in the shape an older build left them: a backup
    /// rotation stranded, a duplicate a failed compaction left in both
    /// files, a compacted term holding only its last row, an answer
    /// that named its date, and a tombstone.
    #[test]
    fn todays_rows_migrate_with_intervals_honest_about_recording() {
        let dir = crate::testing::TempDir::new("history-migrate");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let duplicated = row(
            "quiesce",
            "waiting for the writer",
            "2026-01-01T00:00:00Z",
            "10",
        );
        let mut dated = row("zephyr", "the runner cache", "2026-03-01T00:00:00Z", "20");
        dated.defined_on = Some("2026-02-10".to_owned());
        dated.dependencies = vec!["runner".to_owned()];
        std::fs::write(
            path.with_file_name(GLOSSARY_BACKUP),
            format!(
                "{}\n{}\n",
                row_line(&duplicated),
                row_line(&row(
                    "moonbase",
                    "the old sweep",
                    "2026-01-05T00:00:00Z",
                    "11"
                ))
            ),
        )
        .unwrap();
        let tombstone = DynamicEntry {
            deleted: true,
            definition: String::new(),
            source: None,
            ..row("quiesce", "", "2026-04-01T00:00:00Z", "40")
        };
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n{}\n{}\n",
                row_line(&duplicated),
                // Compaction left moonbase only its last row in the live
                // file; the backup still holds the earlier one.
                row_line(&row(
                    "moonbase",
                    "the new sweep",
                    "2026-02-01T00:00:00Z",
                    "12"
                )),
                row_line(&dated),
                row_line(&tombstone),
            ),
        )
        .unwrap();

        let history = load_history(dir.path());
        assert_eq!(history.events.len(), 5, "the duplicated row is one event");
        let terms = history.for_channel("c1");
        let moonbase = terms.iter().find(|term| term.norm == "moonbase").unwrap();
        assert_eq!(moonbase.meanings.len(), 2);
        for meaning in &moonbase.meanings {
            assert!(meaning.event.migrated);
            assert!(
                !meaning.start_known,
                "a recording instant isn't a definition date, and compaction may \
                 have taken what came before it"
            );
        }
        assert_eq!(
            moonbase.meanings[0].from_ms,
            Some(ms("2026-01-05T00:00:00Z"))
        );
        assert_eq!(
            moonbase.meanings[0].until_ms,
            Some(ms("2026-02-01T00:00:00Z"))
        );
        assert_eq!(
            moonbase
                .meaning_at(ms("2026-01-20T00:00:00Z"))
                .unwrap()
                .0
                .event
                .definition,
            "the old sweep"
        );
        // An answer that named its one date keeps its site and its
        // edges, but not a known start: that prompt let the date mean
        // established or last verified, so migration can't tell which
        // it was and keeps the only reading true either way.
        let zephyr = terms.iter().find(|term| term.norm == "zephyr").unwrap();
        assert!(!zephyr.meanings[0].start_known);
        assert_eq!(zephyr.meanings[0].from_date, None);
        assert_eq!(
            zephyr.meanings[0].from_ms,
            Some(ms("2026-03-01T00:00:00Z")),
            "the recording instant bounds it"
        );
        assert_eq!(
            zephyr.meanings[0].event.verified_on.as_deref(),
            Some("2026-02-10")
        );
        assert_eq!(zephyr.meanings[0].event.dependencies, ["runner"]);
        assert!(
            !terms.iter().any(|term| term.norm == "quiesce"),
            "a legacy tombstone still retracts"
        );
        // Migration writes nothing, so loading again is the same store
        // and an older build still reads its own rows.
        assert_eq!(load_history(dir.path()), history);
        assert_eq!(
            crate::glossary_dynamic::parse_rows(&std::fs::read_to_string(&path).unwrap()).len(),
            4
        );
        // A new event lands in the events file and doesn't touch the
        // legacy one, which is the rollback boundary.
        append_row(
            &path,
            &row("extra", "one more gloss", "2026-05-01T00:00:00Z", "50"),
            10,
        )
        .unwrap();
        assert_eq!(
            crate::glossary_dynamic::parse_rows(&std::fs::read_to_string(&path).unwrap()).len(),
            4,
            "an event is never written where a row reader would find it"
        );
        assert!(events_path(dir.path()).exists());
        assert_eq!(load_history(dir.path()).events.len(), 6);
    }

    #[test]
    fn a_replacement_citing_an_old_site_stands_from_when_it_was_accepted() {
        // A source moved, so a fresh lookup filed an explicit definition
        // from a message older than the standing row's recording. The
        // replacement is the standing meaning — anything else leaves
        // the moved row live and every later lookup relearns it — while
        // its interval honestly starts at acceptance.
        let dir = crate::testing::TempDir::new("history-backdated");
        let path = glossary_path(dir.path());
        append_definition(
            &path,
            &row(
                "moonbase",
                "the nightly sweep",
                "2026-03-01T00:00:00Z",
                "30",
            ),
            None,
            None,
        )
        .unwrap();
        append_definition(
            &path,
            &row(
                "moonbase",
                "the nightly cache sweep",
                "2026-04-01T00:00:00Z",
                "10",
            ),
            Some(ms("2026-01-01T00:00:00Z")),
            None,
        )
        .unwrap();
        let history = load_history(dir.path());
        let term = &history.for_channel("c1")[0];
        assert_eq!(
            term.current().unwrap().event.definition,
            "the nightly cache sweep"
        );
        assert_eq!(
            term.current().unwrap().from_ms,
            Some(ms("2026-04-01T00:00:00Z"))
        );
        assert!(!term.current().unwrap().start_known);
        assert_eq!(term.meanings[0].until_ms, Some(ms("2026-04-01T00:00:00Z")));
        assert!(
            !term.meanings[0].until_known,
            "Apr 1 is when the replacement was filed, not when it took over"
        );
        let shown = run_history_cli(vec![
            "show".to_owned(),
            dir.path().display().to_string(),
            "--channel".to_owned(),
            "c1".to_owned(),
        ])
        .unwrap();
        assert!(
            shown.contains("newer meaning recorded; when it took over wasn't kept"),
            "{shown}"
        );
    }

    #[test]
    fn a_scoped_history_takes_the_term_whole_from_a_legacy_one() {
        let dir = crate::testing::TempDir::new("history-legacy-scope");
        let path = glossary_path(dir.path());
        let mut legacy = row("moonbase", "the legacy gloss", "2026-01-01T00:00:00Z", "10");
        legacy.channel = None;
        append_definition(&path, &legacy, None, None).unwrap();
        let mut other = row(
            "moonbase",
            "another channel's job",
            "2026-01-02T00:00:00Z",
            "11",
        );
        other.channel = Some("c2".to_owned());
        append_definition(&path, &other, None, None).unwrap();
        record_uses(
            dir.path(),
            &[use_at("moonbase", "2026-02-01T12:00:00Z", "20")],
        )
        .unwrap();
        // A channel that hasn't defined it reads the legacy history,
        // with its own uses beside it.
        let history = load_history(dir.path());
        let terms = history.for_channel("c1");
        assert_eq!(terms.len(), 1);
        assert_eq!(
            terms[0].current().unwrap().event.definition,
            "the legacy gloss"
        );
        assert_eq!(terms[0].uses.len(), 1);
        append_definition(
            &path,
            &row(
                "moonbase",
                "this channel's job",
                "2026-03-01T00:00:00Z",
                "30",
            ),
            None,
            None,
        )
        .unwrap();
        let terms = load_history(dir.path()).for_channel("c1");
        assert_eq!(terms.len(), 1, "two scopes' intervals never mix");
        assert_eq!(terms[0].meanings.len(), 1);
        assert_eq!(
            terms[0].current().unwrap().event.definition,
            "this channel's job"
        );
    }

    /// A rollback, staged with the parent build's own rules rather than
    /// this build's reading of them. Its `parse_rows` ran
    /// `serde_json::from_str::<DynamicEntry>` on every line, and its
    /// compaction rewrote the live file to the latest such row per
    /// channel and term before removing the backup. Events interleaved
    /// into that file parsed as rows — the latest one here was a
    /// proposal a person rejected — and one ordinary compaction then
    /// deleted the history outright.
    #[test]
    fn a_rollback_reads_only_its_rows_and_its_compaction_deletes_no_history() {
        let dir = crate::testing::TempDir::new("history-rollback");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut harbor = row(
            "harbor",
            "the queue a lane waits in",
            "2026-01-01T00:00:00Z",
            "5",
        );
        harbor.channel = None;
        std::fs::write(
            path.with_file_name(GLOSSARY_BACKUP),
            format!("{}\n", row_line(&harbor)),
        )
        .unwrap();
        std::fs::write(
            &path,
            format!(
                "{}\n",
                row_line(&row(
                    "gate",
                    "the validation runner",
                    "2026-01-02T00:00:00Z",
                    "6"
                ))
            ),
        )
        .unwrap();
        let legacy_before = (
            std::fs::read_to_string(path.with_file_name(GLOSSARY_BACKUP)).unwrap(),
            std::fs::read_to_string(&path).unwrap(),
        );

        // This build learns, proposes, and a person rejects.
        let first = append_definition(
            &path,
            &row(
                "moonbase",
                "the nightly sweep",
                "2026-01-12T00:00:00Z",
                "10",
            ),
            Some(ms("2026-01-10T09:00:00Z")),
            None,
        )
        .unwrap();
        let proposal = ProposalEvent::coding_agent(
            &row(
                "moonbase",
                "UNACCEPTED proposal",
                "2026-02-01T00:00:00Z",
                "20",
            ),
            Some(ms("2026-01-25T09:00:00Z")),
            Some(first.id.clone()),
            false,
        );
        append_event(&path, &HistoryEvent::Proposal(proposal.clone())).unwrap();
        decide(
            dir.path(),
            &proposal.id,
            false,
            "the owner",
            DecisionRole::Person,
            "not what it means",
            "2026-02-15T00:00:00Z",
        )
        .unwrap();
        let mut second = row(
            "moonbase",
            "the crew that runs the sweep",
            "2026-03-20T00:00:00Z",
            "30",
        );
        second.defined_on = Some("2026-03-15".to_owned());
        append_definition(&path, &second, None, Some(first.id)).unwrap();
        assert_eq!(
            legacy_before,
            (
                std::fs::read_to_string(path.with_file_name(GLOSSARY_BACKUP)).unwrap(),
                std::fs::read_to_string(&path).unwrap()
            ),
            "no event touched a file the old build opens"
        );

        // The parent's reader, verbatim: every line as a row, backup
        // first, lines that don't parse skipped.
        let old_rows = |path: &Path| -> Vec<DynamicEntry> {
            [path.with_file_name(GLOSSARY_BACKUP), path.to_path_buf()]
                .iter()
                .flat_map(|candidate| {
                    std::fs::read_to_string(candidate)
                        .unwrap_or_default()
                        .lines()
                        .filter_map(|line| serde_json::from_str::<DynamicEntry>(line).ok())
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        let held = old_rows(&path);
        assert_eq!(
            held.iter()
                .map(|one| one.definition.as_str())
                .collect::<Vec<_>>(),
            ["the queue a lane waits in", "the validation runner"],
            "a rollback serves no event as a row, rejected proposal included"
        );

        // The parent's compaction, triggered by an append past its cap:
        // the latest row per channel and term from both files plus the
        // new one, written over the live file, backup removed. The new
        // row is what the rollback learns while it's back.
        let learned = row(
            "moonbase",
            "what the rollback learned",
            "2026-04-01T00:00:00Z",
            "40",
        );
        let mut rows = old_rows(&path);
        rows.push(learned);
        let mut order: Vec<(Option<String>, String)> = Vec::new();
        let mut latest: std::collections::HashMap<(Option<String>, String), DynamicEntry> =
            std::collections::HashMap::new();
        for one in rows {
            let key = (one.channel.clone(), one.norm.clone());
            if !latest.contains_key(&key) {
                order.push(key.clone());
            }
            latest.insert(key, one);
        }
        let mut text = String::new();
        for key in &order {
            text.push_str(&row_line(&latest[key]));
            text.push('\n');
        }
        std::fs::write(&path, text).unwrap();
        std::fs::remove_file(path.with_file_name(GLOSSARY_BACKUP)).unwrap();

        // Back on this build, the events still stand whole and the
        // rollback's row lands where it was learned rather than under
        // an event that predates it.
        let history = load_history(dir.path());
        let terms = history.for_channel("c1");
        let moonbase = terms.iter().find(|term| term.norm == "moonbase").unwrap();
        assert_eq!(
            moonbase
                .meanings
                .iter()
                .map(|one| one.event.definition.as_str())
                .collect::<Vec<_>>(),
            [
                "the nightly sweep",
                "the crew that runs the sweep",
                "what the rollback learned"
            ]
        );
        assert_eq!(
            moonbase.meanings[1].from_date.as_deref(),
            Some("2026-03-15")
        );
        assert!(moonbase.proposals.is_empty(), "the rejection survived");
        assert!(
            history.events.iter().any(|event| matches!(
                event,
                HistoryEvent::Decision(decision)
                    if !decision.accepted && decision.citations == proposal.citations
            )),
            "the decision and its citations survived the compaction"
        );
        for norm in ["gate", "harbor"] {
            assert!(terms.iter().any(|term| term.norm == norm), "{norm}");
        }
    }

    #[test]
    fn a_scoped_proposal_beside_a_legacy_meaning_is_one_history() {
        // What the coding-agent path makes for a reviewed term with a
        // legacy learned row and no scoped one. Two histories here let
        // the terms route link the legacy gloss beside the reviewed
        // one, so reviewed didn't win the surface readers tap.
        let dir = crate::testing::TempDir::new("history-scoped-proposal");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut legacy = row(
            "gate",
            "the legacy runner queue",
            "2026-01-01T00:00:00Z",
            "10",
        );
        legacy.channel = None;
        std::fs::write(&path, format!("{}\n", row_line(&legacy))).unwrap();
        let standing = load_history(dir.path()).standing_id(Some("c1"), "gate");
        assert!(
            standing.is_some(),
            "the proposal names the legacy gloss it was judged against"
        );
        let proposal = ProposalEvent::coding_agent(
            &row(
                "gate",
                "the queue in front of the runner",
                "2026-03-01T00:00:00Z",
                "30",
            ),
            Some(ms("2026-02-20T00:00:00Z")),
            standing,
            true,
        );
        append_event(&path, &HistoryEvent::Proposal(proposal.clone())).unwrap();

        let history = load_history(dir.path());
        let terms = history.for_channel("c1");
        assert_eq!(terms.len(), 1, "one norm, one history: {terms:?}");
        assert_eq!(terms[0].channel, None, "the meanings are the legacy ones");
        assert_eq!(
            terms[0].current().unwrap().event.definition,
            "the legacy runner queue"
        );
        assert_eq!(terms[0].proposals.len(), 1);
        assert_eq!(terms[0].proposals[0].channel.as_deref(), Some("c1"));
        // Another channel reads the legacy gloss without this
        // channel's proposal.
        let other = history.for_channel("c2");
        assert_eq!(other.len(), 1);
        assert!(other[0].proposals.is_empty());

        // A person's acceptance files a scoped meaning, which then
        // takes the term whole here and nowhere else.
        decide(
            dir.path(),
            &proposal.id,
            true,
            "the owner",
            DecisionRole::Person,
            "",
            "2026-03-02T00:00:00Z",
        )
        .unwrap();
        let history = load_history(dir.path());
        let terms = history.for_channel("c1");
        assert_eq!(terms.len(), 1);
        assert_eq!(terms[0].channel.as_deref(), Some("c1"));
        assert_eq!(
            terms[0].current().unwrap().event.definition,
            "the queue in front of the runner"
        );
        assert_eq!(
            history.for_channel("c2")[0]
                .current()
                .unwrap()
                .event
                .definition,
            "the legacy runner queue",
            "one channel's decision doesn't redefine another's term"
        );
    }

    #[test]
    fn only_an_established_date_that_can_be_one_starts_an_interval() {
        // Verified today, established whenever: the recording bounds
        // the interval and says so, rather than claiming the meaning
        // began on the day somebody checked it.
        let mut held = row("moonbase", "the sweep", "2026-03-20T12:00:00Z", "30");
        held.verified_on = Some("2026-03-20".to_owned());
        let event = DefinitionEvent::from_row(&held, None, None);
        assert!(!event.start_known);
        assert_eq!(event.effective_ms, Some(ms("2026-03-20T12:00:00Z")));
        assert_eq!(event.effective_date, None);
        assert_eq!(event.verified_on.as_deref(), Some("2026-03-20"));

        // A typo'd future date drops instead of leaving the standing
        // meaning one that hasn't started, with or without a site.
        held.defined_on = Some("2030-03-15".to_owned());
        let event = DefinitionEvent::from_row(&held, None, None);
        assert!(!event.start_known);
        assert_eq!(event.effective_ms, Some(ms("2026-03-20T12:00:00Z")));
        let event = DefinitionEvent::from_row(&held, Some(ms("2026-03-18T09:00:00Z")), None);
        assert!(event.start_known);
        assert_eq!(event.effective_ms, Some(ms("2026-03-18T09:00:00Z")));

        // A site that already defines the term beats a later claimed
        // start, while an established date before the site stands.
        held.defined_on = Some("2026-03-15".to_owned());
        let event = DefinitionEvent::from_row(&held, Some(ms("2026-01-10T09:00:00Z")), None);
        assert_eq!(event.effective_ms, Some(ms("2026-01-10T09:00:00Z")));
        assert_eq!(event.effective_date, None);
        let event = DefinitionEvent::from_row(&held, Some(ms("2026-03-18T09:00:00Z")), None);
        assert_eq!(event.effective_date.as_deref(), Some("2026-03-15"));
        assert!(event.start_known);
        // A future verification is the same typo.
        held.verified_on = Some("2030-01-01".to_owned());
        assert_eq!(
            DefinitionEvent::from_row(&held, None, None).verified_on,
            None
        );
    }
}
