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
//! still read first. The separation alone didn't make a rollback safe,
//! though, and the first version of this store claimed it did. An older
//! build runs `serde_json::from_str::<DynamicEntry>` on each line of
//! the file it knows, serde ignores the fields a row hasn't got, and a
//! definition or proposal event carries enough of a row to parse as
//! one. Legacy history that existed nowhere but the row files was
//! therefore still one rollback compaction from gone, because that
//! compaction keeps the latest row per term and removes the backup,
//! and an event an intermediate build interleaved into a row file would
//! be served as a row — a rejected proposal included — then rewritten
//! by compaction into a clean row this build would read back as a
//! meaning at every date.
//!
//! [`ensure_migrated`] is what closes both. Before this build writes an
//! event, and again at server startup, one pass copies every parseable
//! legacy row in the backup and the live file into the events file,
//! superseded meanings and tombstones included, unless that id already
//! stands in the events file. It copies rather than moves, since a
//! rollback should still serve the standing glossary it left, and it
//! keeps no marker: appending whatever ids are missing is idempotent
//! and incremental in one move, so rows a rollback learns while it's
//! back get picked up on the next pass. The same pass copies every
//! tagged line out of both legacy files raw, one this build can't parse
//! included, because a future build might. It syncs the events file, and
//! only then rewrites each legacy file that held tagged lines without
//! them, preserving every other line byte for byte. Loads stay pure,
//! so inspecting a copied store doesn't mutate it; the honest residual
//! is that a store which only ever meets this binary through `show`
//! isn't normalized. Nothing here compacts or rotates anything, so no
//! size can delete history, and the price is files that grow with
//! definitions, which are one line apiece and learned a few a day.
//!
//! A rollback therefore reads the rows it left, plus whatever it learns
//! while it's back, and its compaction can now delete only rows whose
//! copies stand where it never opens. Two limits belong to that
//! boundary rather than to the migration. The old build misses
//! event-only terms altogether, so a legacy term somebody deleted
//! through an event retraction reappears during a rollback, and an
//! accepted proposal rolls back to the old gloss. Projecting events
//! back into rows would fix the visibility, but it'd be a second writer
//! into the old build's file, and the history doesn't need one.
//!
//! No migrated row gets a known start: the prompt an older build asked
//! with let one date mean established or last verified, so a named
//! date survives only as a verification, and the instant the row was
//! recorded bounds the interval either way, because compaction may
//! have taken earlier rows and that instant is the only honest boundary
//! left. Duplicate rows a failed compaction left in both files collapse
//! by their deterministic id, as duplicate event lines do. A legacy
//! tombstone becomes a retraction of everything before it, and so does
//! an empty row, which the parent filtered out of its live view —
//! although an undated empty row or tombstone sorts before everything
//! dated, so it clears an undated meaning and retracts nothing dated
//! that's standing. Changing that order would let an undated deletion
//! erase dated history nobody can place it against, so the bound stays
//! named here rather than guessed away.
//!
//! Intermediate events keep one date residual beside that one. The
//! loader clamps a start after the recording back to the recording and
//! marks it unknown, because those bytes contradict themselves, but an
//! intermediate build that dated an event from the old ambiguous prompt
//! left a plausible known start that nothing distinguishes from a
//! legitimate established date a later build wrote. Renormalizing it
//! would mean distrusting every known start already in the file, so
//! that ambiguous-date half stays as the intermediate build claimed
//! it. A start on an event with no parseable recording can't be clamped
//! either, for the plainer reason that there's nothing to clamp it to.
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
//! A writer that claims its event follows a locked read stamps that
//! event behind the same lock, because replay sorts by the recording
//! instant rather than by who appended first. Holding the lock over
//! the read alone didn't hold the outcome: Delete collected a scope
//! another writer had just filed and retracted it, but the route had
//! stamped the retraction before `retract_term` took the lock, so a
//! meaning stamped later that won the lock first stood over a deletion
//! that reported success. Nothing makes the lock queue fair, either; a
//! third writer holding it through a migration scan and its syncs
//! leaves both parties waiting, and barging does the rest.
//! `append_judged`, `retract_term` and [`decide`] therefore take no
//! timestamp from a caller at all. Each private core evaluates a clock
//! closure after the migration and after its own locked read or checks,
//! which puts the event behind everything the pass actually read, a
//! legacy row a row-only process appended included. `append_judged`
//! stamps its row before the caller makes the event, so the effective
//! dates and the id describe the instant that really happened.
//! The kind rank covers an exact tie for a decision or a retraction,
//! and the stable sort leaves a newly appended definition behind a
//! standing definition event. It doesn't leave one behind a meaning a
//! decision accepted at that same instant, since definitions rank in
//! front of decisions; this build's own stamps don't make that tie
//! across a lock, a migration and a sync, so a restored or hand-written
//! store is where it lives.
//!
//! That guarantee covers what the migration read while the host's clock
//! doesn't step backwards and the store doesn't carry a future stamp.
//! Taking the later of now and the latest stamp seen would repair the
//! outcome in both cases while recording a time when the server plainly
//! didn't record anything, and one hand-written 2030 event would poison
//! every later stamp for its term, so the bound stands here instead.
//! Writers that append against a snapshot rather than a locked read
//! also stay caller-stamped, because a later stamp wouldn't make them
//! judged; it would only change which overlapping operation wins. A
//! lookup rechecks only its pre-model snapshot, so Daily's append can
//! land on top of a concurrent press, and a reply definition has the
//! same shape. Detection proposes against a history loaded outside the
//! lock, where [`decide`]'s moved-standing refusal is what makes a
//! stale proposal safe rather than wrong, and an observed use orders by
//! its message's instant rather than by when it was recorded. An early
//! lookup stamp even helps Delete, since a row created before its
//! append predates a deletion that stamps after acquiring the lock.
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
/// A verified date never starts anything here, since checking a
/// meaning today says nothing about when it began. It is judged beside
/// the established date all the same, because an answer that checked a
/// meaning before it says the meaning began has contradicted itself:
/// one of the two dates is wrong and nothing says which, so this
/// filing keeps neither of that pair rather than serving the later
/// one as a known start. A site alone isn't judged against the
/// verification here, though. A message site after the verification's
/// day, with no established date beside it, files a known start and
/// the verification together, and [`clamp_start`] reduces that pair to
/// an unknown start with no verification where it's read; nothing
/// wrong is served, but "keeps neither date" is the loader's truth for
/// that half of the shape, not the stored bytes'.
/// A site dated after the recording gets the established date's
/// treatment too. A cached message ahead of this server's clock can't
/// prove a meaning starts in the future, whatever its timestamp says.
fn effective(
    row: &DynamicEntry,
    site_ms: Option<i64>,
) -> (Option<i64>, Option<String>, bool, Option<String>) {
    let recorded = instant_ms(&row.created);
    let dated = |date: &Option<String>| {
        date.as_ref()
            .and_then(|date| date_ms(date).map(|ms| (ms, date.clone())))
            .filter(|(ms, _)| recorded.is_none_or(|recorded| *ms <= recorded))
    };
    let mut established = dated(&row.defined_on);
    let mut verified = dated(&row.verified_on);
    if matches!((&established, &verified), (Some((began, _)), Some((checked, _))) if began > checked)
    {
        established = None;
        verified = None;
    }
    let site_ms = site_ms.filter(|site| recorded.is_none_or(|recorded| *site <= recorded));
    let verified = verified.map(|(_, date)| date);
    match (established, site_ms) {
        (Some((ms, _)), Some(site)) if site < ms => (Some(site), None, true, verified),
        (Some((ms, date)), _) => (Some(ms), Some(date), true, verified),
        (None, Some(site)) => (Some(site), None, true, verified),
        // No date anybody knows: a document with no date in the index,
        // an answer that only verified the meaning, or a row from
        // before answers carried one. The recording instant bounds
        // the interval and says plainly that it isn't a definition
        // date.
        (None, None) => (recorded, None, false, verified),
    }
}

/// Clamp one stored event's start to its recording. Intermediate
/// events travel raw through the migration pass, as they should, but a
/// start after the recording is a contradiction the loader doesn't
/// have to serve: the recording bounds the interval and the start
/// stops claiming to be known. A named date after the recording and a
/// verification after it go with it. Dates that merely look plausible
/// stay, which is the ambiguous-date residual the module names.
fn clamp_start(
    recorded: &str,
    effective_ms: &mut Option<i64>,
    effective_date: &mut Option<String>,
    start_known: &mut bool,
    verified_on: &mut Option<String>,
) {
    let Some(recorded) = instant_ms(recorded) else {
        return;
    };
    if effective_ms.is_some_and(|ms| ms > recorded) {
        *effective_ms = Some(recorded);
        *effective_date = None;
        *start_known = false;
    }
    if effective_date
        .as_deref()
        .is_some_and(|date| date_ms(date).is_none_or(|ms| ms > recorded))
    {
        *effective_date = None;
    }
    if verified_on
        .as_deref()
        .is_some_and(|date| date_ms(date).is_none_or(|ms| ms > recorded))
    {
        *verified_on = None;
    }
    // A known start needs an instant behind it, and it can't stand
    // after the day somebody checked the meaning. The recording bounds
    // both shapes, unknown, as a fresh filing's contradiction does.
    let checked_before = *start_known
        && matches!(
            (*effective_ms, verified_on.as_deref().and_then(date_ms)),
            (Some(began), Some(checked)) if checked + 86_400_000 <= began
        );
    if effective_ms.is_none() || checked_before {
        *effective_ms = Some(recorded);
        *effective_date = None;
        *start_known = false;
        if checked_before {
            *verified_on = None;
        }
    }
}

/// [`clamp_start`] for whichever kind of event carries dates.
fn clamp_event(mut event: HistoryEvent) -> HistoryEvent {
    match &mut event {
        HistoryEvent::Definition(held) => clamp_start(
            &held.recorded.clone(),
            &mut held.effective_ms,
            &mut held.effective_date,
            &mut held.start_known,
            &mut held.verified_on,
        ),
        HistoryEvent::Proposal(held) => clamp_start(
            &held.recorded.clone(),
            &mut held.effective_ms,
            &mut held.effective_date,
            &mut held.start_known,
            &mut held.verified_on,
        ),
        HistoryEvent::Decision(_) | HistoryEvent::Retraction(_) => {}
    }
    event
}

impl DefinitionEvent {
    /// The event a freshly filed row becomes. The row shape stays the
    /// filing callers' input because it already carries term, scope,
    /// site, author, dependencies and the answer's date; `site_ms` is
    /// when the site itself was written, where the caller knows it.
    #[must_use]
    pub fn from_row(row: &DynamicEntry, site_ms: Option<i64>, supersedes: Option<String>) -> Self {
        let (effective_ms, effective_date, start_known, verified_on) = effective(row, site_ms);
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
            verified_on,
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
        let (effective_ms, effective_date, start_known, verified_on) = effective(row, site_ms);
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
            verified_on,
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

/// A legacy row's identity: the projection of the row the rollback
/// build at the stack base (`5e53726a7e`) could write. That build's
/// row hadn't got `dependencies`, `defined_on` or `verified_on`, so its
/// compaction strips all three from an intermediate row, and an id
/// hashed over the current struct split exactly there — the stripped
/// row came back as a second meaning with the same words. These ids
/// have never shipped, so the projection costs no migration of its
/// own. A `Link` source stays in it: the rollback build can't parse
/// such a row at all, so no stripped counterpart ever comes back for
/// the id to disagree with. Two intermediate rows that differed only
/// in the stripped fields are one row here. This build could have told
/// them apart, and the old latest-row rule would have preferred the
/// live one, so the collision is a real cost rather than a fact about
/// what a rollback knew. Migration reads the backup before the live
/// file and copies the first id it meets, then the loader prefers that
/// stored copy over a row-derived event under the same id; the
/// backup's dependencies and dates therefore win, or the first line's
/// where both rows sat in one file. Same created instant, definition,
/// source and channel with different dependencies isn't a shape an
/// intermediate build wrote, since its filings stamped subsecond
/// `now()` and a compaction duplicate is the identical row.
fn legacy_id(row: &DynamicEntry) -> String {
    #[derive(Serialize)]
    struct RollbackRow<'a> {
        v: u32,
        term: &'a str,
        norm: &'a str,
        definition: &'a str,
        source: &'a Option<GlossarySource>,
        model: &'a str,
        created: &'a str,
        deleted: bool,
        case_sensitive: bool,
        channel: &'a Option<String>,
    }
    format!(
        "legacy-{}",
        hash(
            &serde_json::to_string(&RollbackRow {
                v: row.v,
                term: &row.term,
                norm: &row.norm,
                definition: &row.definition,
                source: &row.source,
                model: &row.model,
                created: &row.created,
                deleted: row.deleted,
                case_sensitive: row.case_sensitive,
                channel: &row.channel,
            })
            .unwrap_or_default()
        )
    )
}

/// The event one legacy row migrates into. The id hashes the
/// rollback-stable projection ([`legacy_id`]), so the same row in the
/// backup and the live file — what a compaction that couldn't remove
/// the backup left — is one event, a row recorded again at another
/// instant is another, and a rollback compaction that stripped the
/// fields its build never knew doesn't mint a third.
fn migrated(row: &DynamicEntry) -> HistoryEvent {
    let id = legacy_id(row);
    // An empty row retracts too. The parent filtered empty definitions
    // out of its live view, so an empty latest row shielded an earlier
    // meaning there, and reading it as a definition would revive a
    // term with no gloss — undated, at every date. A retraction also
    // recovers the intent of one an old compaction flattened into an
    // empty row. The claim has a bound: an undated empty row sorts
    // before everything dated, so it retracts nothing standing.
    if row.deleted || row.definition.trim().is_empty() {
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

/// What one stored line is, as the loader and the migration pass both
/// read it. One spelling of the rules matters here more than usual: a
/// pass that classified lines its own way could leave in a legacy file
/// exactly the line the loader reads as an event, which is the defect
/// the pass exists to close.
enum StoredLine {
    /// A tagged line this build parses, in whichever file it stands.
    Event(HistoryEvent),
    /// An untagged legacy row.
    Row(DynamicEntry),
    /// A tagged line this build can't parse — a kind it predates, say.
    /// The loader skips it, but the migration pass still has to move
    /// it, because an older reader might parse it as a row.
    Tagged,
    /// Blank, or nothing either shape can read. Garbage stands where it
    /// is: no build reads it, and removing it isn't this store's call.
    Other,
}

/// One stored segment's own bytes, without the terminator it carried.
fn line_text(segment: &[u8]) -> &[u8] {
    let held = segment.strip_suffix(b"\n").unwrap_or(segment);
    held.strip_suffix(b"\r").unwrap_or(held)
}

/// The segments of a store file, each with its terminator where it had
/// one. Every reader splits bytes this way before it tries any text,
/// because a file is lines that happen to be UTF-8, not text that
/// happens to hold lines: `read_to_string` turned one torn multibyte
/// character at the end of an unsynced append into an unreadable file,
/// and the loader discarded every event before it while migration,
/// which read bytes, saw their ids and quite rightly copied nothing.
fn line_segments(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split_inclusive(|byte| *byte == b'\n')
}

fn classify_bytes(line: &[u8]) -> StoredLine {
    std::str::from_utf8(line).map_or(StoredLine::Other, classify_line)
}

fn classify_line(line: &str) -> StoredLine {
    if line.trim().is_empty() {
        return StoredLine::Other;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return StoredLine::Other;
    };
    if value.get("event").is_some() {
        // Bytes travel raw; what they mean gets clamped where they're
        // read, so an intermediate event dated after its recording
        // doesn't serve a future known start wherever it stands.
        return serde_json::from_value::<Stored>(value).map_or(StoredLine::Tagged, |held| {
            StoredLine::Event(clamp_event(held.event))
        });
    }
    serde_json::from_value::<DynamicEntry>(value).map_or(StoredLine::Other, StoredLine::Row)
}

/// The events one file holds, each beside whether a row derived it.
/// Provenance is what lets the dedupe keep a migrated copy's fields
/// where a rollback compaction stripped them from the row that came
/// back under the same id.
fn parse_events(bytes: &[u8]) -> Vec<(HistoryEvent, bool)> {
    line_segments(bytes)
        .filter_map(|segment| match classify_bytes(line_text(segment)) {
            StoredLine::Event(event) => Some((event, false)),
            StoredLine::Row(row) => Some((migrated(&row), true)),
            // A line that isn't UTF-8 lands in `Other` with the rest of
            // the garbage, which is the whole point of reading bytes:
            // the torn line costs itself and nothing around it.
            StoredLine::Tagged | StoredLine::Other => None,
        })
        .collect()
}

/// Deduped by id, then sorted into recording order. First standing
/// wins, with one exception: a stored event replaces a row-derived
/// event under the same id in place, keeping the row's position. The
/// rollback-stable id is what makes that case ordinary — a rollback
/// compaction hands back a stripped row under the migrated copy's id,
/// and keeping the first reading whole would lose the dependencies
/// and dates the copy exists to preserve. Two stored events under one
/// id still keep the first, since nothing says which was real. The sort is stable and reads the full instant rather than
/// milliseconds: copies keep their original recording instants, so the
/// sort restores acceptance order after a migration moved a line, and
/// truncating first would leave ties that aren't really ties to file
/// order. An undated row sorts before everything dated, which is all
/// anybody can say about it.
///
/// At a genuinely identical instant — a second-precision restored
/// store makes one where this build's own subsecond stamps don't —
/// file order isn't a fact migration preserves, since a tagged line
/// moved out of a legacy file lands after everything the events file
/// already held. So the kind ranks inside the instant: definitions and
/// proposals first, then the decisions about them, then retractions,
/// and file order decides only inside a kind. A decision therefore
/// still finds its proposal wherever the two lines stood, and a
/// retraction still clears what stood at its instant. What the rank
/// can't know is a relearn filed in the same second as the deletion
/// before it, which the retraction now clears, or a definition filed
/// in the same second after an acceptance, which no longer stands over
/// it; nothing in the bytes orders either pair, and guessing from a
/// file position migration moved would be worse than saying so. Two
/// definitions of one term at one instant keep file order, so moving
/// one of them can still flip which meaning stands.
fn in_recording_order(events: Vec<(HistoryEvent, bool)>) -> Vec<HistoryEvent> {
    let rank = |event: &HistoryEvent| match event {
        HistoryEvent::Definition(_) | HistoryEvent::Proposal(_) => 0,
        HistoryEvent::Decision(_) => 1,
        HistoryEvent::Retraction(_) => 2,
    };
    let mut seen: std::collections::BTreeMap<String, (usize, bool)> =
        std::collections::BTreeMap::new();
    let mut out: Vec<HistoryEvent> = Vec::new();
    for (event, row_derived) in events {
        match seen.get(event.id()) {
            None => {
                seen.insert(event.id().to_owned(), (out.len(), row_derived));
                out.push(event);
            }
            Some(&(at, true)) if !row_derived => {
                seen.insert(event.id().to_owned(), (at, false));
                out[at] = event;
            }
            Some(_) => {}
        }
    }
    out.sort_by_key(|event| {
        (
            event.recorded().parse::<jiff::Timestamp>().ok(),
            rank(event),
        )
    });
    out
}

/// Every event the store holds, read without writing anything. The
/// backup older rotation left reads first, then the live legacy file,
/// then the events file, and a stable sort by recording instant puts
/// the three back into the order things were learned in. That order
/// matters across a rollback: rows an older build learns while it's
/// back are newer than the events beside them, and reading the legacy
/// file whole first would let an earlier event stand over them. A
/// tagged line an intermediate build interleaved into a legacy file
/// reads as the event it is here, wherever it stands, until the next
/// migration pass moves it; the reader was never the hazard, the old
/// build opening that file is.
///
/// Every event stands once by id, wherever its line turns up. A failed
/// compaction left rows in both legacy files, the migration pass leaves
/// a copy of each row beside its original, and a crash can leave a
/// moved event in both files; none of those is two meanings.
fn stored_events(path: &Path) -> Vec<HistoryEvent> {
    in_recording_order(
        [
            path.with_file_name(crate::glossary_dynamic::GLOSSARY_BACKUP),
            path.to_path_buf(),
            events_beside(path),
        ]
        .iter()
        .flat_map(|candidate| parse_events(&std::fs::read(candidate).unwrap_or_default()))
        .collect(),
    )
}

/// The uses one file's bytes hold, line by line for the events loader's
/// reason: a use append torn inside a multibyte character shouldn't
/// discard every observation before it.
fn parse_uses(bytes: &[u8]) -> Vec<TermUse> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    line_segments(bytes)
        .filter_map(|segment| {
            serde_json::from_str::<TermUse>(std::str::from_utf8(line_text(segment)).ok()?).ok()
        })
        .filter(|held| seen.insert(held.id.clone()))
        .collect()
}

fn stored_uses(path: &Path) -> Vec<TermUse> {
    parse_uses(&std::fs::read(path).unwrap_or_default())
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
/// a use file that grows with Daily runs. Loads are pure either way:
/// migration runs at startup and before a write, never here, since a
/// read shouldn't mutate a copied store or turn a read-only filesystem
/// into a swallowed error on every press.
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

/// The store's write lock, held. The CLI is meant to run beside the
/// server — `decide` against a live store is its ordinary use — so a
/// process mutex alone never coordinated the writers that matter, and
/// a legacy rewrite racing an append by another process running this
/// build would lose one side whole. That qualifier is the lock's whole
/// reach: only this build takes it, so a row-only or intermediate
/// server still running during startup or a hand-run `migrate` neither
/// sees it nor checks it. The rewrite re-reads the file it's about to
/// replace for exactly that process ([`rewrite_file`]), and a deploy
/// that stops the old server before starting the new one — which is
/// how a deploy and a rollback here already run — never has the two
/// writers at once at all. The lock file stands beside the events file
/// under a name no row-only build opens, and the lock blocks rather
/// than refuses, since every writer here is brief and a refusal would
/// only turn a wait into a lost definition.
///
/// The process mutex comes first, everywhere. `flock` is per open file
/// description, so two threads of one process each opening the lock
/// file would contend exactly as two processes do, while one thread
/// acquiring it twice would deadlock against itself. That's why the
/// inner functions below assume the lock instead of taking it: only the
/// public writers acquire, once each. Off Unix there's no `flock` to
/// take (`rustix` isn't a dependency there), so those builds keep the
/// process mutex alone, as the message cache's lock does.
struct StoreLock {
    _process: std::sync::MutexGuard<'static, ()>,
    #[cfg(unix)]
    _file: std::fs::File,
}

fn lock_store(path: &Path) -> std::io::Result<StoreLock> {
    let process = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(parent) = path.parent().filter(|one| !one.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut name = events_beside(path).into_os_string();
        name.push(".lock");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(PathBuf::from(name))?;
        rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)
            .map_err(|errno| std::io::Error::from_raw_os_error(errno.raw_os_error()))?;
        file
    };
    Ok(StoreLock {
        _process: process,
        #[cfg(unix)]
        _file: file,
    })
}

fn sync_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    if let Some(parent) = path.parent().filter(|one| !one.as_os_str().is_empty()) {
        std::fs::File::open(parent)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// One line of a store file as it stands on disk: its bytes with the
/// terminator it carried, if any, beside what the shared classifier
/// made of it. The migration pass reads bytes rather than text because
/// a rewrite owes every line it keeps an exact copy, and a file holding
/// one line that isn't UTF-8 shouldn't lose the rows around it.
struct ReadLine {
    segment: Vec<u8>,
    line: StoredLine,
}

impl ReadLine {
    /// The line's own bytes, without its terminator.
    fn text(&self) -> &[u8] {
        line_text(&self.segment)
    }
}

fn read_store_lines(path: &Path) -> std::io::Result<Option<Vec<ReadLine>>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(Some(
        line_segments(&bytes)
            .map(|segment| ReadLine {
                segment: segment.to_vec(),
                line: classify_bytes(line_text(segment)),
            })
            .collect(),
    ))
}

/// What one migration pass did, for a caller that wants to say so. Both
/// counts are zero for a store that's already normalized, which is
/// every store after its first pass until a rollback learns something.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Migration {
    /// Lines copied into the events file: legacy rows it didn't hold,
    /// and tagged lines moved out of the legacy files.
    pub copied: usize,
    /// Legacy files rewritten without their tagged lines.
    pub rewritten: usize,
}

/// The store as the migration pass left it, so the writer that asked
/// for the pass doesn't rescan the files it just normalized.
struct Normalized {
    events: Vec<HistoryEvent>,
    /// Whether the events file ends mid-line. Appends weren't synced
    /// before this pass existed, so a torn last line with no newline is
    /// a real shape, and the next append owes it a newline first rather
    /// than gluing itself onto the fragment.
    unterminated: bool,
    migration: Migration,
}

/// Append `bytes` to one of this build's own files and sync it with its
/// directory. The file stands `0600` whether this append created it or
/// found one an earlier build left at the default mode, because the
/// events file holds what a legacy file a person kept at `0600` held,
/// and copying history into a world-readable file shouldn't be the step
/// that publishes it. A mode this process can't set refuses the append
/// rather than writing into a file whose privacy it couldn't check.
fn append_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    sync_dir(path)
}

/// Rewrite `path` to hold `bytes`, where `expected` is what the pass
/// read from it, through a temporary beside it: sync, rename, sync the
/// directory, as Daily's state is filed. Answers whether the rewrite
/// landed.
///
/// The last step before the rename is re-reading the file, and that
/// check exists for the process the store lock can't reach. A row-only
/// server still running beside this one appends rows to the live legacy
/// file without ever seeing the lock, so a rewrite built from the
/// pass's earlier read would rename that append away; where the bytes
/// moved, this skips the rewrite instead. Skipping loses no history,
/// because the copies already stand synced in the events file and the
/// next pass rereads the store whole and tries again, but it leaves
/// tagged lines exactly where a rollback misreads them, so the pass
/// above reports it as an unfinished migration rather than success. What stays is the
/// gap between the check and the rename itself, which no sequence of
/// filesystem calls closes against a writer that takes no lock, and the
/// assumption behind it: a deploy here stops the old server before
/// starting the new one, so the two writers meeting at all is already
/// the hand-run case.
///
/// The temporary is unique to this process and attempt and opened
/// `create_new`, so a planted symlink or an orphan a crash left can't
/// redirect the write or lend it a mode, and it carries the legacy
/// file's own permissions from before its contents land rather than
/// after they're synced. A symlinked legacy file is rewritten through
/// its target, since replacing the link would leave the file a rollback
/// opens still holding the tagged lines. A hard link has no such cheap
/// answer — the rename leaves the other name holding the old bytes —
/// and a store directory where somebody hard-linked the glossary to
/// somewhere else keeps that copy until they remove it. Ownership and
/// ACLs don't travel either: a state directory one user owns is the
/// case this serves, and a store shared more cleverly than that keeps
/// its mode and loses the rest on the one rewrite that moves events
/// out.
fn rewrite_file(path: &Path, bytes: &[u8], expected: &[u8]) -> std::io::Result<bool> {
    static ATTEMPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let target = if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
        std::fs::canonicalize(path)?
    } else {
        path.to_path_buf()
    };
    let permissions = std::fs::metadata(&target)?.permissions();
    let name = target.file_name().map_or_else(
        || "store".to_owned(),
        |one| one.to_string_lossy().into_owned(),
    );
    let (temporary, mut file) = loop {
        let attempt = ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temporary = target.with_file_name(format!(
            ".{name}.migrating-{}-{attempt}",
            std::process::id()
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        match options.open(&temporary) {
            Ok(file) => break (temporary, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    };
    let done = (|| {
        file.set_permissions(permissions)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        match std::fs::read(&target) {
            Ok(standing) if standing == expected => {}
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        }
        std::fs::rename(&temporary, &target)?;
        sync_dir(&target)?;
        Ok(true)
    })();
    if !matches!(done, Ok(true)) {
        let _ = std::fs::remove_file(&temporary);
    }
    done
}

/// Copy legacy history into the events file and move tagged lines out
/// of the legacy files, with the store lock already held.
///
/// The id check reads the events file alone, and that qualifier is the
/// whole pass: "stands anywhere" would find each row in the file it was
/// read from and copy nothing. A compaction-rewritten latest row comes
/// back stripped of the fields the rollback build never knew —
/// intermediate builds did write `dependencies` and `defined_on` into
/// rows, which an earlier version of this comment denied — but the id
/// hashes only the rollback-stable projection ([`legacy_id`]), so the
/// stripped row keeps the copy's id and the pass copies nothing twice.
/// The loader then prefers the stored copy over the row-derived
/// reading, or the strip would still win the view.
///
/// Ordering does the crash safety. Every missing line goes to the events
/// file in one open and one write, synced with its directory, and only
/// then does a legacy file lose its tagged lines; a pass with nothing to
/// copy still syncs an existing events file before it rewrites anything,
/// because the tagged lines may stand there through an older append
/// nobody synced, and syncing the directory doesn't make that data
/// durable. A crash between the two steps leaves duplicates the loader
/// dedupes, and the next pass redoes the rewrite without copying
/// anything twice — unparseable tagged lines included, which the pass
/// dedupes by their raw bytes because they carry no id this build can
/// read. Treating the backup exactly as the live file costs nothing and
/// covers a hand-restored store, although only the live file ever took
/// an interleaved append.
///
/// One exotic shape the pass preserves without settling. Two different
/// events under one id — a hand-edited or restored store, since ids hash
/// their content — both travel into the events file raw, so the rewrite
/// doesn't delete either, while the loader keeps the first it reads.
/// That means the served copy can still flip when the legacy line leaves
/// the file that read first, and only a person who knows which event was
/// real can settle it; the bytes for that repair are what the pass owes.
fn migrate_locked(path: &Path) -> std::io::Result<Normalized> {
    migrate_locked_with(path, &mut || {})
}

/// [`migrate_locked`], with a seam between the synced copies and the
/// legacy rewrites. Production passes nothing; the seam exists so a
/// test can move the legacy bytes at exactly the moment a row-only
/// writer the lock can't reach would, instead of racing a thread and
/// hoping the schedule cooperates.
fn migrate_locked_with(
    path: &Path,
    before_rewrite: &mut dyn FnMut(),
) -> std::io::Result<Normalized> {
    let events_file = events_beside(path);
    let stored = read_store_lines(&events_file)?;
    if stored.is_some() {
        // An idle normalized store doesn't keep loose permissions
        // until its next append. The pass is the one visit that
        // startup guarantees, so it tightens the events file it found
        // even where there's nothing to copy into it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&events_file, std::fs::Permissions::from_mode(0o600))?;
        }
    }
    let mut in_events: BTreeSet<String> = BTreeSet::new();
    // The events themselves by id, not the ids alone: deduping a tagged
    // line by id before deleting it would drop a conflicting event a
    // hand-restored store filed under an id the events file already held.
    let mut held_events: std::collections::BTreeMap<String, Vec<HistoryEvent>> =
        std::collections::BTreeMap::new();
    // Raw bytes of every tagged line, parseable or not. Serde has
    // already dropped the fields this build doesn't know from a parsed
    // event, so comparing parsed events alone would call an enriched
    // line a duplicate of the plain one and let the rewrite delete the
    // only copy of whatever a later build added.
    let mut raw_tagged: BTreeSet<Vec<u8>> = BTreeSet::new();
    let mut standing: Vec<(HistoryEvent, bool)> = Vec::new();
    let mut unterminated = false;
    if let Some(lines) = &stored {
        unterminated = lines
            .last()
            .is_some_and(|one| !one.segment.ends_with(b"\n"));
        for one in lines {
            match &one.line {
                StoredLine::Event(event) => {
                    in_events.insert(event.id().to_owned());
                    raw_tagged.insert(one.text().to_vec());
                    held_events
                        .entry(event.id().to_owned())
                        .or_default()
                        .push(event.clone());
                    standing.push((event.clone(), false));
                }
                // A row somebody left in the events file still counts as
                // standing there, or the pass would copy it again as an
                // event on every run that met its original.
                StoredLine::Row(row) => {
                    let event = migrated(row);
                    in_events.insert(event.id().to_owned());
                    standing.push((event, true));
                }
                StoredLine::Tagged => {
                    raw_tagged.insert(one.text().to_vec());
                }
                StoredLine::Other => {}
            }
        }
    }

    let legacy = [
        path.with_file_name(crate::glossary_dynamic::GLOSSARY_BACKUP),
        path.to_path_buf(),
    ];
    let mut read = Vec::new();
    for candidate in &legacy {
        read.push(read_store_lines(candidate)?);
    }
    let mut rows: Vec<(HistoryEvent, bool)> = Vec::new();
    let mut moved: Vec<(HistoryEvent, bool)> = Vec::new();
    let mut copies: Vec<Vec<u8>> = Vec::new();
    for lines in read.iter().flatten() {
        for one in lines {
            match &one.line {
                StoredLine::Row(row) => {
                    let event = migrated(row);
                    if in_events.insert(event.id().to_owned()) {
                        copies.push(
                            serde_json::to_string(&Stored {
                                v: 2,
                                event: event.clone(),
                            })
                            .unwrap_or_else(|_| "{}".to_owned())
                            .into_bytes(),
                        );
                    }
                    rows.push((event, true));
                }
                // Tagged lines travel raw, parseable or not. Reserializing
                // one would drop fields this build doesn't know, and the
                // bytes are the only copy of whatever a later build wrote.
                StoredLine::Event(event) => {
                    // The bytes decide whether a copy travels, as they
                    // do for a line this build can't parse; the parsed
                    // event only decides what joins the store this pass
                    // hands back. A line that differs from the standing
                    // one solely in fields serde dropped therefore
                    // travels too, and the loader still serves one
                    // event under the id.
                    if raw_tagged.insert(one.text().to_vec()) {
                        copies.push(one.text().to_vec());
                    }
                    let known = held_events.entry(event.id().to_owned()).or_default();
                    if !known.contains(event) {
                        known.push(event.clone());
                        // Only the first event under an id joins the store
                        // this pass hands back, as the loader dedupes; a
                        // conflicting copy stands in the file for a person
                        // to settle, as above.
                        if in_events.insert(event.id().to_owned()) {
                            moved.push((event.clone(), false));
                        }
                    }
                }
                StoredLine::Tagged => {
                    if raw_tagged.insert(one.text().to_vec()) {
                        copies.push(one.text().to_vec());
                    }
                }
                StoredLine::Other => {}
            }
        }
    }

    let mut migration = Migration {
        copied: copies.len(),
        rewritten: 0,
    };
    let rewriting = read.iter().flatten().any(|lines| {
        lines
            .iter()
            .any(|one| matches!(one.line, StoredLine::Event(_) | StoredLine::Tagged))
    });
    if !copies.is_empty() {
        let mut bytes = Vec::new();
        if unterminated {
            bytes.push(b'\n');
        }
        for copy in &copies {
            bytes.extend_from_slice(copy);
            bytes.push(b'\n');
        }
        append_synced(&events_file, &bytes)?;
        unterminated = false;
    } else if rewriting && stored.is_some() {
        // Nothing to copy, and a legacy file is still about to lose its
        // tagged lines: those lines stand in the events file through an
        // append this pass didn't make and nobody may have synced, so
        // the file gets its sync before the rewrite rather than after a
        // power loss could take the only durable copy with it.
        std::fs::File::open(&events_file)?.sync_all()?;
        sync_dir(&events_file)?;
    }
    before_rewrite();
    // Only now, and only a file that held tagged lines. A legacy file of
    // rows alone isn't rewritten at all, so a rollback finds its own
    // rows in the bytes it left them in. A file whose bytes moved since
    // the pass read it keeps its tagged lines for the next pass, since
    // the writer that moved them is one the lock couldn't reach.
    let mut pending: Vec<String> = Vec::new();
    for (candidate, lines) in legacy.iter().zip(&read) {
        let Some(lines) = lines else { continue };
        if !lines
            .iter()
            .any(|one| matches!(one.line, StoredLine::Event(_) | StoredLine::Tagged))
        {
            continue;
        }
        let kept: Vec<u8> = lines
            .iter()
            .filter(|one| matches!(one.line, StoredLine::Row(_) | StoredLine::Other))
            .flat_map(|one| one.segment.iter().copied())
            .collect();
        let expected: Vec<u8> = lines
            .iter()
            .flat_map(|one| one.segment.iter().copied())
            .collect();
        if rewrite_file(candidate, &kept, &expected)? {
            migration.rewritten += 1;
        } else {
            pending.push(candidate.display().to_string());
        }
    }
    if !pending.is_empty() {
        // A skipped rewrite isn't a successful migration with a smaller
        // count. The copies stand synced, but tagged lines still stand
        // in a file an older build opens, which is the state this pass
        // exists to prevent — startup used to log that interleaved
        // events had moved out while a rejected proposal was still
        // there for a rollback to serve and compact into a clean row.
        // An error is the words every caller already has: startup warns
        // and serves, an append refuses the way it refuses a failed
        // pass, and the operator's `migrate` says the store isn't
        // normalized yet. The next pass rereads the store whole, the
        // appended row included, and tries again.
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            format!(
                "the glossary migration is still pending: {} changed while the pass was \
                 running, so tagged lines still stand where an older build can misread \
                 them; the copies are synced in the events file, and the next pass retries",
                pending.join(", ")
            ),
        ));
    }

    // The order a fresh load now reads: the rows where they stand, the
    // events that already stood, then what this pass moved. A copied row
    // keeps its legacy position through the dedupe, and the kind rank
    // inside an instant is what keeps a moved proposal ahead of the
    // decision that was already in the events file.
    rows.extend(standing);
    rows.extend(moved);
    Ok(Normalized {
        events: in_recording_order(rows),
        unterminated,
        migration,
    })
}

/// Normalize a state directory's glossary store: copy every legacy row
/// into the events file, and move any tagged line an intermediate build
/// interleaved into a legacy file out of it. Idempotent and incremental,
/// with no marker, so calling it on a normalized store copies and
/// rewrites nothing — the lock file it takes is the one file a pass may
/// create — and calling it after a rollback picks up what the rollback
/// learned.
///
/// The server runs this at startup, before it serves anything, because
/// definitions arrive a few a day and a deploy followed by a rollback
/// before anyone files one is exactly the window that loses history.
/// [`append_event`] runs it too, which covers CLI-only stores. A state
/// directory with no glossary at all stays that way, rather than gaining
/// one because a server started.
///
/// # Errors
///
/// [`std::io::Error`] when the store can't be read, locked or written,
/// or when a legacy file changed during the pass and its rewrite is
/// still pending. The caller decides what that costs: startup warns
/// and serves, since the glossary shouldn't take chat down and every
/// later append retries.
pub fn ensure_migrated(state_dir: &Path) -> std::io::Result<Migration> {
    let path = crate::glossary_dynamic::glossary_path(state_dir);
    if !crate::glossary_dynamic::glossary_dir(state_dir).exists() {
        return Ok(Migration::default());
    }
    let _lock = lock_store(&path)?;
    Ok(migrate_locked(&path)?.migration)
}

/// Append `event` with the store lock already held and the store
/// already normalized, unless its id stands anywhere in it.
fn append_locked(
    path: &Path,
    event: &HistoryEvent,
    normalized: &mut Normalized,
) -> std::io::Result<bool> {
    if normalized.events.iter().any(|held| held.id() == event.id()) {
        return Ok(false);
    }
    let mut bytes = Vec::new();
    if normalized.unterminated {
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(
        serde_json::to_string(&Stored {
            v: 2,
            event: event.clone(),
        })
        .unwrap_or_else(|_| "{}".to_owned())
        .as_bytes(),
    );
    bytes.push(b'\n');
    // One synced write for the line and its newline, so a crash can't
    // leave the two apart and a decision that reported success stands.
    append_synced(&events_beside(path), &bytes)?;
    // A second append under the same lock — Delete's other scope, say —
    // shouldn't owe a torn tail another newline or miss the id this one
    // just wrote.
    normalized.unterminated = false;
    normalized.events.push(event.clone());
    Ok(true)
}

/// Append one event to the events file beside the legacy file `path`
/// names, unless an event with its id already stands anywhere in the
/// store. Returns whether it was written. An event never lands in a
/// legacy file, because a build that knows rows alone would parse it
/// there as a row and compact the history away.
///
/// The migration pass runs first, under the same lock, and hands back
/// the events it already read, so the append doesn't rescan the store
/// it just normalized. That hook is what covers a store only the CLI
/// ever writes, and rows a rollback learned if startup somehow missed
/// them. Waiting for the lock has no bound, so an async caller runs
/// this in a blocking task; the CLI and startup are the synchronous
/// forms.
///
/// This is the caller-stamped primitive underneath the unconditional
/// writers, detection among them; it reads no standing meaning, so a
/// caller whose event has to follow one wants `append_judged`, which
/// stamps behind the lock with the read.
///
/// There is no cap and no compaction (`#3456`, replacing `#3465`'s
/// compaction, which kept the standing view by deleting the history
/// this store exists to keep).
///
/// # Errors
///
/// [`std::io::Error`] when the directory or file cannot be written, or
/// when the migration pass ahead of the append couldn't finish. A
/// failed pass refuses the append rather than writing into a store
/// whose legacy history still stands only where a rollback can eat it,
/// and the next append retries the pass whole.
pub fn append_event(path: &Path, event: &HistoryEvent) -> std::io::Result<bool> {
    append_event_with(path, event, &mut || {})
}

/// [`append_event`] with the migration seam, for the fixture that moves
/// the legacy bytes during the pass ahead of the append.
fn append_event_with(
    path: &Path,
    event: &HistoryEvent,
    before_rewrite: &mut dyn FnMut(),
) -> std::io::Result<bool> {
    let _lock = lock_store(path)?;
    let mut normalized = migrate_locked_with(path, before_rewrite)?;
    append_locked(path, event, &mut normalized)
}

/// The recording instant a judged writer stamps with. Production
/// passes this function itself rather than its answer, so the core
/// below evaluates it where the lock already stands; a `&str`
/// parameter would let a caller stamp in front of the lock again,
/// which is the defect the seam exists to close.
fn recording_now() -> String {
    jiff::Timestamp::now().to_string()
}

/// File one event judged against the standing meaning, with the lock
/// held over the migration, the standing read, the recording stamp and
/// the append together. Reading the standing id first and locking
/// afterwards left a proposal judged against a meaning that had already
/// moved, and stamping the row in front of the lock left a definition
/// that named a `supersedes` replay placed after it, so it never
/// became the standing gloss although its caller returned it as
/// defined; `make` receives the standing id this lock actually saw,
/// beside a row this function stamped. Whatever `created` the caller
/// left on the row doesn't travel, because the store owns that instant
/// now and a caller shouldn't have to remember to overwrite it.
pub(crate) fn append_judged(
    path: &Path,
    channel: Option<&str>,
    norm: &str,
    row: &DynamicEntry,
    make: impl FnOnce(&DynamicEntry, Option<String>) -> HistoryEvent,
) -> std::io::Result<bool> {
    append_judged_with(path, channel, norm, row, recording_now, make)
}

/// [`append_judged`] with the clock seam, for the fixture that advances
/// time while another writer holds the lock. The stamp lands after the
/// migration and the standing read, and before `make` runs, because
/// [`DefinitionEvent::from_row`] and [`ProposalEvent::coding_agent`]
/// both derive their effective dates from `row.created`: patching the
/// event afterwards would leave those dates and the id describing a
/// stamp that never happened.
fn append_judged_with(
    path: &Path,
    channel: Option<&str>,
    norm: &str,
    row: &DynamicEntry,
    now: impl FnOnce() -> String,
    make: impl FnOnce(&DynamicEntry, Option<String>) -> HistoryEvent,
) -> std::io::Result<bool> {
    let _lock = lock_store(path)?;
    let mut normalized = migrate_locked(path)?;
    let history = History {
        events: normalized.events.clone(),
        uses: Vec::new(),
    };
    let standing = history.standing_id(channel, norm);
    let mut row = row.clone();
    row.created = now();
    let event = make(&row, standing);
    append_locked(path, &event, &mut normalized)
}

/// Delete one term in every scope this channel reads, under one lock:
/// the migration, the scope collection, the recording stamp and each
/// retraction together. Collecting the scopes outside the lock left a
/// scoped meaning standing because Delete never saw the scope another
/// process filed between its read and its appends, and a stamp taken in
/// front of it left one standing that Delete had seen and retracted,
/// because replay orders by that stamp. The scope rule itself doesn't
/// change here — the channel's own scope beside the legacy one, or the
/// channel alone where nothing stands — since whether a reader may
/// retract a legacy meaning every channel reads is a product call,
/// not a locking one. Returns how many scopes were retracted.
///
/// # Errors
///
/// [`std::io::Error`] when the migration pass couldn't finish or a
/// retraction couldn't be written. A caller that answers success
/// anyway would be claiming a deletion the store refused.
pub(crate) fn retract_term(path: &Path, term: &str, channel: &str) -> std::io::Result<usize> {
    retract_term_with(path, term, channel, recording_now)
}

/// [`retract_term`] with the clock seam. One stamp covers every scope,
/// taken after the migration and the scope collection, so a meaning
/// this lock saw can't sort behind the retraction that cleared it.
fn retract_term_with(
    path: &Path,
    term: &str,
    channel: &str,
    now: impl FnOnce() -> String,
) -> std::io::Result<usize> {
    let _lock = lock_store(path)?;
    let mut normalized = migrate_locked(path)?;
    let norm = normalize(term);
    let history = History {
        events: normalized.events.clone(),
        uses: Vec::new(),
    };
    // Every scope holding meanings or proposals, so Delete doesn't
    // leave a pending proposal to revive the term later.
    let scopes: Vec<_> = history
        .term_histories()
        .into_iter()
        .filter(|held| {
            held.norm == norm && held.channel.as_deref().is_none_or(|scope| scope == channel)
        })
        .map(|held| held.channel)
        .collect();
    let scopes = if scopes.is_empty() {
        vec![Some(channel.to_owned())]
    } else {
        scopes
    };
    let count = scopes.len();
    let recorded = now();
    for scope in scopes {
        let mut event = RetractionEvent {
            id: String::new(),
            term: term.to_owned(),
            norm: norm.clone(),
            channel: scope,
            author: String::new(),
            recorded: recorded.clone(),
            migrated: false,
        };
        event.id = retraction_id(&event);
        append_locked(path, &HistoryEvent::Retraction(event), &mut normalized)?;
    }
    Ok(count)
}

/// Append a filed definition and answer with the event. The caller
/// stamped the row and this builds the event before locking, on
/// purpose: a lookup and a reply definition append against the snapshot
/// they took before their model call, so they claim no locked read and
/// a later stamp wouldn't give them one. A filing judged against the
/// standing meaning goes through `append_judged` instead.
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
/// how many were new. The use file is separate, so no legacy rewrite
/// can race it; this takes the store lock anyway, because two processes
/// recording the same Daily window would otherwise both pass the id
/// check and leave every observation twice. The migration pass doesn't
/// run here, since uses say nothing about legacy history and Daily
/// shouldn't pay for a store scan it doesn't need. The batch keeps its
/// caller's stamp for the plainer reason that `recorded` doesn't order
/// uses at all; the message's own instant does.
///
/// # Errors
///
/// [`std::io::Error`] when the use file cannot be written.
pub fn record_uses(state_dir: &Path, uses: &[TermUse]) -> std::io::Result<usize> {
    let path = uses_path(state_dir);
    let _lock = lock_store(&crate::glossary_dynamic::glossary_path(state_dir))?;
    let standing = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let mut seen: BTreeSet<String> = parse_uses(&standing)
        .into_iter()
        .map(|held| held.id)
        .collect();
    let mut bytes = Vec::new();
    let mut written = 0;
    for held in uses {
        if !seen.insert(held.id.clone()) {
            continue;
        }
        if written == 0 && standing.last().is_some_and(|byte| *byte != b'\n') {
            // A use append torn mid-line keeps its fragment, exactly as
            // an events append does; gluing the first new use onto it
            // lost both lines.
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(
            serde_json::to_string(held)
                .unwrap_or_else(|_| "{}".to_owned())
                .as_bytes(),
        );
        bytes.push(b'\n');
        written += 1;
    }
    if written > 0 {
        append_synced(&path, &bytes)?;
    }
    Ok(written)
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

/// The name one deleted term last stood under, for a caller that
/// discovers mentions in words (`#3462`).
///
/// A deletion isn't dated in this store: a retraction clears a scope's
/// accepted meanings whole rather than ending their intervals, so a
/// deleted term has no meaning at any date, the dates before somebody
/// deleted it included. That makes the term vanish from every history
/// view, which is right for the glossary a reader links and wrong for
/// discovering what a definition's words lean on — a words-only
/// definition naming the deleted term read grounded, at every date,
/// because nothing registered the name. Dating deletions, so a meaning
/// stands until its retraction, is a change of its own; what travels
/// here is the name alone, and presence stays what replay says it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetractedName {
    /// Normalized identity.
    pub norm: String,
    /// The term as its last accepted meaning spelled it.
    pub term: String,
    /// Only the exact case links, as that meaning had it.
    pub case_sensitive: bool,
}

type Scope = (Option<String>, String);

/// What one scope holds while the log is replayed in recorded order.
#[derive(Default)]
struct Held {
    accepted: Vec<DefinitionEvent>,
    proposals: Vec<ProposalEvent>,
    /// The last meaning this scope accepted, kept through a retraction
    /// so [`History::retracted_names`] can still name the term. A
    /// proposal nobody accepted never lands here, and neither does a
    /// tombstone for a term this store never defined.
    last_accepted: Option<DefinitionEvent>,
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
                    let slot = held.get_mut(&key).expect("scoped");
                    slot.last_accepted = Some(definition.clone());
                    slot.accepted.push(definition.clone());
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
                                slot.last_accepted = Some(definition.clone());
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
        channel: Option<String>,
        norm: &str,
        held: Held,
        uses: Vec<TermUse>,
    ) -> Option<TermHistory> {
        if held.accepted.is_empty() && held.proposals.is_empty() {
            return None;
        }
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

    /// Every observed use, grouped by channel and normalized term and
    /// oldest first inside each group. The views below take this once
    /// apiece, and the terms route takes it for its reviewed entries:
    /// scanning the whole use list once per term made that route
    /// quadratic in files that now grow without bound, on an async
    /// worker, which is work a cache would only have hidden.
    #[must_use]
    pub fn grouped_uses(&self) -> std::collections::HashMap<(String, String), Vec<TermUse>> {
        let mut grouped: std::collections::HashMap<(String, String), Vec<TermUse>> =
            std::collections::HashMap::new();
        for one in &self.uses {
            grouped
                .entry((one.channel.clone(), one.norm.clone()))
                .or_default()
                .push(one.clone());
        }
        for uses in grouped.values_mut() {
            uses.sort_by_key(|one| one.at_ms);
        }
        grouped
    }

    /// Every term in every scope, in first-learned order. A legacy
    /// scope carries no uses here, because uses belong to a channel and
    /// this view hasn't been told which one is asking.
    #[must_use]
    pub fn term_histories(&self) -> Vec<TermHistory> {
        let (order, mut held) = self.replay();
        let mut uses = self.grouped_uses();
        order
            .into_iter()
            .filter_map(|(channel, norm)| {
                let slot = held.remove(&(channel.clone(), norm.clone()))?;
                let uses = channel
                    .as_ref()
                    .and_then(|one| uses.remove(&(one.clone(), norm.clone())))
                    .unwrap_or_default();
                Self::term(channel, &norm, slot, uses)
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
        let mut uses = self.grouped_uses();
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
                    proposals
                        .sort_by_key(|proposal| proposal.recorded.parse::<jiff::Timestamp>().ok());
                    (
                        scope,
                        Held {
                            accepted: legacy.accepted,
                            proposals,
                            last_accepted: legacy.last_accepted,
                        },
                    )
                }
                (Some(scoped), None) => (Some(channel.to_owned()), scoped),
                (None, Some(legacy)) => (None, legacy),
                (None, None) => continue,
            };
            let uses = uses
                .remove(&(channel.to_owned(), norm.clone()))
                .unwrap_or_default();
            if let Some(term) = Self::term(scope, &norm, slot, uses) {
                out.push(term);
            }
        }
        out
    }

    /// The names of the terms one channel once defined and now doesn't
    /// (`#3462`): what [`Self::for_channel`] can't carry, since a
    /// retraction cleared the meanings and a history with none isn't a
    /// term a reader links. The grounding register is the caller, and a
    /// words-only definition naming one of these dangles instead of
    /// reading as plain English.
    ///
    /// The scope rules are `for_channel`'s. A term any scope this channel
    /// reads still defines isn't here, because its history registers the
    /// dated or first meaning's name — a deleted scoped meaning beside a
    /// standing legacy one included, since the legacy meaning is what
    /// the channel reads. A term only another channel defined isn't here
    /// either, whatever happened to it there, and a proposal alone
    /// registers nothing: only a meaning somebody accepted, a decision's
    /// included, leaves a name behind. Where both scopes accepted and
    /// neither stands, the channel's own spelling and case rule answer,
    /// as its meaning would have.
    #[must_use]
    pub fn retracted_names(&self, channel: &str) -> Vec<RetractedName> {
        let (order, held) = self.replay();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut out = Vec::new();
        for (scope, norm) in &order {
            if !(scope.is_none() || scope.as_deref() == Some(channel)) || !seen.insert(norm.clone())
            {
                continue;
            }
            let scoped = held.get(&(Some(channel.to_owned()), norm.clone()));
            let legacy = held.get(&(None, norm.clone()));
            if [scoped, legacy]
                .iter()
                .flatten()
                .any(|slot| !slot.accepted.is_empty())
            {
                continue;
            }
            if let Some(event) = scoped
                .and_then(|slot| slot.last_accepted.as_ref())
                .or_else(|| legacy.and_then(|slot| slot.last_accepted.as_ref()))
            {
                out.push(RetractedName {
                    norm: norm.clone(),
                    term: event.term.clone(),
                    case_sensitive: event.case_sensitive,
                });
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

    /// Observed uses of one term in one channel, oldest first. A caller
    /// asking about many terms wants [`Self::grouped_uses`] instead.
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
    let mut held = DefinitionEvent {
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
    };
    // The loader clamped the proposal to its own recording, and a
    // decision recorded before that — a restored store, say — would
    // otherwise revive a start after this definition's recording.
    clamp_start(
        &held.recorded.clone(),
        &mut held.effective_ms,
        &mut held.effective_date,
        &mut held.start_known,
        &mut held.verified_on,
    );
    Some(held)
}

/// Decide one pending proposal and record the decision with its
/// citations. The coding agent that owns a learned term may accept it;
/// a reviewed term's proposal needs a person, and even a person's
/// acceptance only records a learned meaning, since the reviewed file
/// wins until somebody edits it.
///
/// This form knows no reviewed file, so its role check reads only the
/// flag the proposal captured when somebody made it. The CLI's
/// `--reviewed` is the form that also catches a term reviewed since.
/// Neither form takes a recording instant, because the store stamps the
/// decision behind its lock with the checks; a proposal filed while the
/// CLI waited would otherwise sort behind the decision that accepted
/// it, where replay finds nothing to decide and the CLI had already
/// printed success.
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
) -> Result<DecisionEvent, String> {
    decide_reviewed(
        state_dir,
        proposal_id,
        accepted_flag,
        by,
        role,
        note,
        &BTreeSet::new(),
    )
}

/// [`decide`], also told which normalized terms a person reviewed.
/// The store doesn't know a channel's reviewed file, so the operator
/// names the files, exactly as `wtf-replay detect` works; the set is
/// global across channels, which means a term reviewed in one channel
/// needs a person everywhere. That's the cautious direction, and
/// splitting it needs the CLI to map files to channels first.
fn decide_reviewed(
    state_dir: &Path,
    proposal_id: &str,
    accepted_flag: bool,
    by: &str,
    role: DecisionRole,
    note: &str,
    reviewed: &BTreeSet<String>,
) -> Result<DecisionEvent, String> {
    decide_with(
        state_dir,
        proposal_id,
        accepted_flag,
        by,
        role,
        note,
        reviewed,
        recording_now,
    )
}

/// [`decide_reviewed`] with the clock seam. The moved-standing refusal
/// already protected the ordinary case, so this one is narrower than
/// Delete's: proposal ids are deterministic, which is what lets an
/// operator name a proposal another writer files while the CLI waits
/// for the lock. Consistency is the other half of the reason, since the
/// next reader shouldn't have to work out why two of three judged
/// writers stamp under the lock.
#[allow(clippy::too_many_arguments)]
fn decide_with(
    state_dir: &Path,
    proposal_id: &str,
    accepted_flag: bool,
    by: &str,
    role: DecisionRole,
    note: &str,
    reviewed: &BTreeSet<String>,
    now: impl FnOnce() -> String,
) -> Result<DecisionEvent, String> {
    // One lock over the migration, the load, the checks, the stamp and
    // the append.
    // Loading outside it let a definition the server filed between the
    // CLI's read and its append slip past the moved-standing refusal,
    // so the accepted proposal landed as the current meaning in replay
    // order having never been judged against it. Uses aren't read at
    // all: no check here reads one.
    let path = crate::glossary_dynamic::glossary_path(state_dir);
    let _lock = lock_store(&path).map_err(|error| format!("locking the store failed: {error}"))?;
    let mut normalized =
        migrate_locked(&path).map_err(|error| format!("migrating the store failed: {error}"))?;
    let history = History {
        events: normalized.events.clone(),
        uses: Vec::new(),
    };
    let proposal = history
        .pending_proposals()
        .into_iter()
        .find(|one| one.id == proposal_id)
        .ok_or_else(|| format!("no pending proposal {proposal_id}"))?;
    // The captured flag, or a reviewed file the operator named now: a
    // term reviewed after the proposal was made was exactly the one the
    // flag alone couldn't catch.
    if (proposal.requires_person || reviewed.contains(&proposal.norm))
        && role != DecisionRole::Person
    {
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
        recorded: now(),
        citations: proposal.citations.clone(),
        note: note.to_owned(),
    };
    decision.id = format!(
        "dec-{}",
        hash(&serde_json::to_string(&decision).unwrap_or_default())
    );
    append_locked(
        &path,
        &HistoryEvent::Decision(decision.clone()),
        &mut normalized,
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
                             [--reviewed GLOSSARY.md]...
    vibe-talk glossary-history show STATE_DIR [--channel ID] [--json]
    vibe-talk glossary-history migrate STATE_DIR

proposals  lists what detection or a coding agent proposed and nobody has
           decided, with the citations each proposal rests on.
decide     records one decision with those citations. The coding agent
           that owns a learned term may accept its redefinition; a term
           in the reviewed file needs --role person, and even then the
           file wins until somebody edits it, since acceptance only
           records a learned meaning. A proposal whose standing meaning
           has moved can't be accepted, and neither can one that says a
           gloss looks stale without a sourced definition. --reviewed
           names a reviewed glossary file, whose terms need a person
           whatever the proposal captured when it was made; the store
           doesn't know a channel's reviewed file, so naming none falls
           back to that captured flag alone and a term reviewed since can
           still be decided by a coding agent. The set is global across
           channels, as it is in `wtf-replay detect`.
show       prints each term's dated meanings, first and latest seen, and
           its pending proposals. It writes nothing, which also means a
           store that only ever meets this binary through show isn't
           normalized.
migrate    copies every legacy row into the events file and moves any
           event an intermediate build interleaved into a legacy file out
           of it, so a rollback's compaction can't delete the history
           or rewrite a rejected proposal as a row. The server runs the
           same pass at startup and before every event it writes; this
           is the way to normalize a store by hand, and running it on a
           normalized store copies and rewrites nothing.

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
                "--json"
                    | "--accept"
                    | "--reject"
                    | "--by"
                    | "--role"
                    | "--note"
                    | "--channel"
                    | "--reviewed"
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
    let values = |name: &str| {
        rest.iter()
            .enumerate()
            .filter(|(_, held)| held.as_str() == name)
            .filter_map(|(at, _)| rest.get(at + 1).cloned())
            .collect::<Vec<String>>()
    };
    let positional: Vec<&String> = {
        let mut out = Vec::new();
        let mut skip = false;
        for held in &rest {
            if skip {
                skip = false;
            } else if matches!(
                held.as_str(),
                "--by" | "--role" | "--note" | "--channel" | "--reviewed"
            ) {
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
            let proposals = load_events(Path::new(state)).pending_proposals();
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
            let named = values("--reviewed");
            if named.len() != rest.iter().filter(|held| *held == "--reviewed").count() {
                anyhow::bail!("glossary-history decide: --reviewed needs a glossary file");
            }
            let mut reviewed = BTreeSet::new();
            for file in &named {
                let text = std::fs::read_to_string(file).map_err(|error| {
                    anyhow::anyhow!("reading the reviewed glossary {file}: {error}")
                })?;
                reviewed.extend(
                    crate::glossary::parse_glossary(&text)
                        .into_iter()
                        .map(|entry| normalize(&entry.term)),
                );
            }
            let decision = decide_reviewed(
                Path::new(state),
                proposal,
                accepted,
                &by,
                role,
                value("--note").as_deref().unwrap_or_default(),
                &reviewed,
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
        Some("migrate") => {
            let [state] = positional.as_slice() else {
                anyhow::bail!("glossary-history migrate takes one state directory");
            };
            // Startup may leave a state directory with no glossary
            // alone, but an operator who named one by hand is owed the
            // difference between a typo and a normalized store.
            let glossary = crate::glossary_dynamic::glossary_dir(Path::new(state));
            if !glossary.is_dir() {
                anyhow::bail!(
                    "glossary-history migrate: {} isn't a glossary directory, so there's \
                     no store there to normalize",
                    glossary.display()
                );
            }
            let done = ensure_migrated(Path::new(state))?;
            Ok(format!(
                "copied {} lines into the events file and rewrote {} legacy files\n",
                done.copied, done.rewritten
            ))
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

    /// [`decide`] at one fixed instant, through the clock seam. The
    /// fixtures below care where a decision stands against dates they
    /// spelled out, and production rightly gives them no way to say so.
    #[allow(clippy::too_many_arguments)]
    fn decide_at(
        state_dir: &Path,
        proposal_id: &str,
        accepted_flag: bool,
        by: &str,
        role: DecisionRole,
        note: &str,
        recorded: &str,
    ) -> Result<DecisionEvent, String> {
        decide_with(
            state_dir,
            proposal_id,
            accepted_flag,
            by,
            role,
            note,
            &BTreeSet::new(),
            || recorded.to_owned(),
        )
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

    /// The rollback build's source, its shape verbatim from
    /// `5e53726a7e:vibe-talk/src/glossary_dynamic.rs`: a message or a
    /// document, and no `Link`, so a link-sourced row doesn't parse for
    /// that build at all.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum ParentSource {
        Message {
            channel: String,
            message: String,
            href: String,
            label: String,
        },
        Document {
            key: String,
            heading: Option<String>,
            href: String,
            label: String,
        },
    }

    /// The rollback build's row, its shape and defaults verbatim from
    /// `5e53726a7e`. It hasn't got `dependencies`, `defined_on` or
    /// `verified_on`, and modelling the shape rather than only the
    /// algorithm is the point: running the old compaction over the
    /// current struct couldn't see it stripping fields it never knew,
    /// which is exactly where a migrated id split.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct ParentEntry {
        v: u32,
        term: String,
        norm: String,
        #[serde(default)]
        definition: String,
        #[serde(default)]
        source: Option<ParentSource>,
        #[serde(default)]
        model: String,
        #[serde(default)]
        created: String,
        #[serde(default)]
        deleted: bool,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default)]
        channel: Option<String>,
    }

    /// The parent build's reader, verbatim over its own row shape: every
    /// line as a row, backup first, lines that don't parse skipped.
    /// Serde ignores the fields a row hasn't got, so a tagged event
    /// standing in one of these files comes back here as a row, which is
    /// the whole hazard.
    fn parent_rows(path: &Path) -> Vec<ParentEntry> {
        [path.with_file_name(GLOSSARY_BACKUP), path.to_path_buf()]
            .iter()
            .flat_map(|candidate| {
                std::fs::read_to_string(candidate)
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|line| serde_json::from_str::<ParentEntry>(line).ok())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// The parent's compaction, as an append past its 1 MiB cap ran it:
    /// the latest row per channel and term from both files plus the new
    /// one, tombstones included, written over the live file with the
    /// backup removed. `learned` is what the rollback learned while it
    /// was back, read back through the parent shape first because that
    /// build couldn't have written a field or a source it hadn't got.
    fn parent_compaction(path: &Path, learned: DynamicEntry) {
        let learned: ParentEntry = serde_json::from_value(serde_json::to_value(&learned).unwrap())
            .expect("a row the rollback build could write");
        let mut rows = parent_rows(path);
        rows.push(learned);
        let mut order: Vec<(Option<String>, String)> = Vec::new();
        let mut latest: std::collections::HashMap<(Option<String>, String), ParentEntry> =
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
            text.push_str(&serde_json::to_string(&latest[key]).unwrap());
            text.push('\n');
        }
        std::fs::write(path, text).unwrap();
        let _ = std::fs::remove_file(path.with_file_name(GLOSSARY_BACKUP));
    }

    /// The store files' bytes, the lock included, for fixtures that
    /// claim a pass wrote nothing or preserved a file exactly. The lock
    /// belongs in the list because a pass that creates it hasn't written
    /// nothing, whatever the three files beside it say.
    fn store_bytes(path: &Path) -> Vec<Option<Vec<u8>>> {
        let mut lock = events_beside(path).into_os_string();
        lock.push(".lock");
        [
            path.with_file_name(GLOSSARY_BACKUP),
            path.to_path_buf(),
            events_beside(path),
            PathBuf::from(lock),
        ]
        .iter()
        .map(|candidate| std::fs::read(candidate).ok())
        .collect()
    }

    fn definitions(term: &TermHistory) -> Vec<&str> {
        term.meanings
            .iter()
            .map(|one| one.event.definition.as_str())
            .collect()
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
        let refused = decide_at(
            dir.path(),
            &proposal.id,
            true,
            "the coding agent",
            DecisionRole::CodingAgent,
            "",
            "2026-03-02T00:00:00Z",
        );
        assert!(refused.unwrap_err().contains("a person has to decide"));
        let decision = decide_at(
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
        decide_at(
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
        let error = decide_at(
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
        let error = decide_at(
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
        decide_at(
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
        // A load writes nothing, so loading again is the same store and
        // inspecting a copied one doesn't mutate it.
        assert_eq!(load_history(dir.path()), history);
        assert!(!events_path(dir.path()).exists(), "a load migrated");
        assert_eq!(
            crate::glossary_dynamic::parse_rows(&std::fs::read_to_string(&path).unwrap()).len(),
            4
        );
        // A new event migrates the legacy history ahead of itself and
        // lands in the events file, leaving the rows where they stand.
        // The five copies collapse against their originals, so the
        // store holds six events rather than eleven.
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
        decide_at(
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
            "rows alone aren't rewritten, so the old build finds its own rows in the bytes it left"
        );

        let held = parent_rows(&path);
        assert_eq!(
            held.iter()
                .map(|one| one.definition.as_str())
                .collect::<Vec<_>>(),
            ["the queue a lane waits in", "the validation runner"],
            "a rollback serves no event as a row, rejected proposal included"
        );

        parent_compaction(
            &path,
            row(
                "moonbase",
                "what the rollback learned",
                "2026-04-01T00:00:00Z",
                "40",
            ),
        );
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
        decide_at(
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

        // A site dated ahead of the recording can't start a known
        // interval either: a cached message in front of this server's
        // clock used to pass through unchecked while the established
        // date beside it was filtered.
        held.defined_on = None;
        held.verified_on = None;
        let event = DefinitionEvent::from_row(&held, Some(ms("2030-01-01T00:00:00Z")), None);
        assert!(!event.start_known, "{event:?}");
        assert_eq!(event.effective_ms, Some(ms("2026-03-20T12:00:00Z")));
        let proposal =
            ProposalEvent::coding_agent(&held, Some(ms("2030-01-01T00:00:00Z")), None, false);
        assert!(!proposal.start_known, "{proposal:?}");

        // Checked before it began: one date is wrong and nothing says
        // which, so the store keeps neither. A site that can be believed
        // still bounds the meaning on its own.
        held.defined_on = Some("2026-03-15".to_owned());
        held.verified_on = Some("2026-01-01".to_owned());
        let event = DefinitionEvent::from_row(&held, None, None);
        assert!(!event.start_known, "{event:?}");
        assert_eq!(event.effective_date, None);
        assert_eq!(event.verified_on, None);
        assert_eq!(event.effective_ms, Some(ms("2026-03-20T12:00:00Z")));
        let event = DefinitionEvent::from_row(&held, Some(ms("2026-03-18T09:00:00Z")), None);
        assert!(event.start_known);
        assert_eq!(event.effective_ms, Some(ms("2026-03-18T09:00:00Z")));
        assert_eq!(event.verified_on, None);
        // The same day both ways isn't a contradiction.
        held.verified_on = Some("2026-03-15".to_owned());
        let event = DefinitionEvent::from_row(&held, None, None);
        assert_eq!(event.effective_date.as_deref(), Some("2026-03-15"));
        assert_eq!(event.verified_on.as_deref(), Some("2026-03-15"));
    }

    /// The shape the rollback fixture above couldn't see, because its
    /// legacy terms held one row each and compaction keeps those. A term
    /// with an old meaning in the backup and a new one in the live file
    /// loses the old meaning to the first rollback append past the cap
    /// unless a copy stands where the old build never opens.
    #[test]
    fn legacy_history_survives_a_rollback_compaction_twice() {
        let dir = crate::testing::TempDir::new("history-legacy-compaction");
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
            format!(
                "{}\n{}\n{}\n",
                row_line(&harbor),
                row_line(&row(
                    "moonbase",
                    "the old sweep",
                    "2026-01-05T00:00:00Z",
                    "11"
                )),
                row_line(&row(
                    "quiesce",
                    "waiting for the writer",
                    "2026-01-10T00:00:00Z",
                    "12"
                ))
            ),
        )
        .unwrap();
        let tombstone = DynamicEntry {
            deleted: true,
            definition: String::new(),
            source: None,
            ..row("quiesce", "", "2026-03-01T00:00:00Z", "40")
        };
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n",
                row_line(&row(
                    "moonbase",
                    "the new sweep",
                    "2026-02-01T00:00:00Z",
                    "20"
                )),
                row_line(&tombstone)
            ),
        )
        .unwrap();
        let before = store_bytes(&path);

        // Startup's pass, with nobody having filed a definition first.
        let done = ensure_migrated(dir.path()).unwrap();
        assert_eq!(
            done,
            Migration {
                copied: 5,
                rewritten: 0
            }
        );
        assert_eq!(
            store_bytes(&path)[..2],
            before[..2],
            "the rows stay in the bytes the old build left them in"
        );
        // The rollback still serves the standing glossary it left.
        assert_eq!(
            parent_rows(&path)
                .iter()
                .map(|one| one.definition.as_str())
                .collect::<Vec<_>>(),
            [
                "the queue a lane waits in",
                "the old sweep",
                "waiting for the writer",
                "the new sweep",
                ""
            ]
        );

        parent_compaction(
            &path,
            row(
                "moonbase",
                "what the rollback learned",
                "2026-04-01T00:00:00Z",
                "50",
            ),
        );
        let terms = load_history(dir.path()).for_channel("c1");
        let moonbase = terms.iter().find(|term| term.norm == "moonbase").unwrap();
        assert_eq!(
            definitions(moonbase),
            [
                "the old sweep",
                "the new sweep",
                "what the rollback learned"
            ],
            "compaction kept one row; the copies kept the history"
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
        assert!(
            !terms.iter().any(|term| term.norm == "quiesce"),
            "the tombstone survived as more than a missing term"
        );
        assert!(terms.iter().any(|term| term.norm == "harbor"));

        // A second pass and a second compaction, because the row the
        // rollback learned is exactly the case a marker would have
        // missed: nothing recorded that this store had been migrated,
        // so the pass simply appends the id it doesn't hold.
        assert_eq!(
            ensure_migrated(dir.path()).unwrap(),
            Migration {
                copied: 1,
                rewritten: 0
            }
        );
        parent_compaction(
            &path,
            row(
                "moonbase",
                "the second rollback's gloss",
                "2026-05-01T00:00:00Z",
                "60",
            ),
        );
        let terms = load_history(dir.path()).for_channel("c1");
        assert_eq!(
            definitions(terms.iter().find(|term| term.norm == "moonbase").unwrap()),
            [
                "the old sweep",
                "the new sweep",
                "what the rollback learned",
                "the second rollback's gloss"
            ]
        );
        // The operator's verb is the same pass, and says what it did.
        let printed =
            run_history_cli(vec!["migrate".to_owned(), dir.path().display().to_string()]).unwrap();
        assert_eq!(
            printed,
            "copied 1 lines into the events file and rewrote 0 legacy files\n"
        );
    }

    /// An intermediate build's store, staged by building a real one and
    /// then interleaving its event lines into the files that build wrote
    /// them to. This reader was never the hazard — the tag routes each
    /// line correctly wherever it stands — but a rollback parses the
    /// proposal as a row, can't parse the decision at all, and serves
    /// the rejected gloss; its compaction then rewrites that misreading
    /// as a clean undated row, which this build would read back as a
    /// meaning at every date.
    #[test]
    fn an_interleaved_store_is_renormalized_before_a_rollback_can_misread_it() {
        let dir = crate::testing::TempDir::new("history-interleaved");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut harbor = row(
            "harbor",
            "the queue a lane waits in",
            "2026-01-01T00:00:00Z",
            "5",
        );
        harbor.channel = None;
        let gate = row("gate", "the validation runner", "2026-01-02T00:00:00Z", "6");
        std::fs::write(
            path.with_file_name(GLOSSARY_BACKUP),
            format!("{}\n", row_line(&harbor)),
        )
        .unwrap();
        std::fs::write(&path, format!("{}\n", row_line(&gate))).unwrap();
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
        let decision = decide_at(
            dir.path(),
            &proposal.id,
            false,
            "the owner",
            DecisionRole::Person,
            "not what it means",
            "2026-02-15T00:00:00Z",
        )
        .unwrap();

        // The three event lines by id, since the appends also copied the
        // legacy rows in. The future kind stands for a line this build
        // can't parse and an older reader happily would.
        let stored = std::fs::read_to_string(events_path(dir.path())).unwrap();
        let line_of = |id: &str| {
            stored
                .lines()
                .find(|line| {
                    serde_json::from_str::<serde_json::Value>(line)
                        .ok()
                        .and_then(|value| value.get("id")?.as_str().map(str::to_owned))
                        .as_deref()
                        == Some(id)
                })
                .unwrap()
                .to_owned()
        };
        let future = r#"{"v":3,"event":"merge","term":"zephyr","norm":"zephyr","channel":"c1","definition":"a kind this build predates"}"#;
        let garbage = "this line isn't json at all";
        std::fs::write(
            path.with_file_name(GLOSSARY_BACKUP),
            format!("{}\n{}\n", row_line(&harbor), line_of(&decision.id)),
        )
        .unwrap();
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n{garbage}\n\n{}\n{future}\n",
                row_line(&gate),
                line_of(&first.id),
                line_of(&proposal.id)
            ),
        )
        .unwrap();
        std::fs::remove_file(events_path(dir.path())).unwrap();
        // The premise, in the parent's own reading: the rejected
        // proposal and the future line both come back as rows.
        let misread: Vec<String> = parent_rows(&path)
            .iter()
            .map(|one| one.definition.clone())
            .collect();
        assert!(
            misread.iter().any(|one| one == "UNACCEPTED proposal"),
            "the premise: a rollback doesn't serve the rejected proposal: {misread:?}"
        );
        assert!(misread
            .iter()
            .any(|one| one == "a kind this build predates"));

        let done = ensure_migrated(dir.path()).unwrap();
        assert_eq!(
            done,
            Migration {
                // Two legacy rows, three events and the future line.
                copied: 6,
                rewritten: 2
            }
        );
        assert_eq!(
            parent_rows(&path)
                .iter()
                .map(|one| one.definition.as_str())
                .collect::<Vec<_>>(),
            ["the queue a lane waits in", "the validation runner"],
            "an old build now finds only its own rows"
        );
        // Every line the rewrite kept, in the bytes it found them in:
        // the garbage and the blank line included, since no build reads
        // either and removing them isn't this store's call.
        assert_eq!(
            std::fs::read_to_string(path.with_file_name(GLOSSARY_BACKUP)).unwrap(),
            format!("{}\n", row_line(&harbor))
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{}\n{garbage}\n\n", row_line(&gate))
        );
        assert!(
            std::fs::read_to_string(events_path(dir.path()))
                .unwrap()
                .lines()
                .any(|line| line == future),
            "the unparseable line's bytes survive where no old build opens them"
        );
        let history = load_history(dir.path());
        assert!(
            history.events.iter().any(|event| matches!(
                event,
                HistoryEvent::Decision(held)
                    if !held.accepted && held.citations == proposal.citations
            )),
            "the rejection survived with its citations"
        );

        // Now the rollback compaction that used to bring the misreading
        // home to this build.
        parent_compaction(
            &path,
            row(
                "gate",
                "the queue in front of the runner",
                "2026-04-01T00:00:00Z",
                "50",
            ),
        );
        let terms = load_history(dir.path()).for_channel("c1");
        let moonbase = terms.iter().find(|term| term.norm == "moonbase").unwrap();
        assert_eq!(definitions(moonbase), ["the nightly sweep"]);
        assert!(moonbase.proposals.is_empty());
        for at in [
            "2020-01-01T00:00:00Z",
            "2026-01-20T00:00:00Z",
            "2026-02-10T00:00:00Z",
            "2030-01-01T00:00:00Z",
        ] {
            assert_eq!(
                moonbase.meaning_at(ms(at)).unwrap().0.event.definition,
                "the nightly sweep",
                "the rejected proposal is a meaning at {at}"
            );
        }
        assert!(
            !terms.iter().any(|term| term.norm == "zephyr"),
            "a line this build can't parse became a term"
        );
        assert_eq!(
            definitions(terms.iter().find(|term| term.norm == "gate").unwrap()),
            ["the validation runner", "the queue in front of the runner"]
        );
    }

    /// Ordering is the crash safety, so the crash shape is a store where
    /// the copies landed and the rewrite didn't. The next pass has to
    /// converge on the same bytes without copying anything twice, the
    /// unparseable tagged line included, since it carries no id.
    #[test]
    fn a_crash_between_the_copy_and_the_rewrite_converges_and_a_pass_repeats_cleanly() {
        let dir = crate::testing::TempDir::new("history-migration-crash");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let gate = row("gate", "the validation runner", "2026-01-02T00:00:00Z", "6");
        append_definition(
            &path,
            &row(
                "moonbase",
                "the nightly sweep",
                "2026-01-12T00:00:00Z",
                "10",
            ),
            None,
            None,
        )
        .unwrap();
        let event = std::fs::read_to_string(events_path(dir.path()))
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_owned();
        let future = r#"{"v":3,"event":"merge","term":"zephyr","norm":"zephyr"}"#;
        let interleaved = format!("{}\n{event}\n{future}\n", row_line(&gate));
        std::fs::write(&path, &interleaved).unwrap();
        std::fs::remove_file(events_path(dir.path())).unwrap();

        ensure_migrated(dir.path()).unwrap();
        let normalized = store_bytes(&path);
        // A second pass over a normalized store writes nothing at all,
        // the lock the first pass created included.
        assert_eq!(ensure_migrated(dir.path()).unwrap(), Migration::default());
        assert_eq!(store_bytes(&path), normalized, "a repeat pass moved bytes");

        // The crash: the copies stand, the legacy file still holds its
        // tagged lines. Converging means the same three files, not a
        // second copy of anything.
        std::fs::write(&path, &interleaved).unwrap();
        assert_eq!(
            ensure_migrated(dir.path()).unwrap(),
            Migration {
                copied: 0,
                rewritten: 1
            }
        );
        assert_eq!(store_bytes(&path), normalized);
        let terms = load_history(dir.path()).for_channel("c1");
        assert_eq!(terms.len(), 2, "{terms:?}");
    }

    /// Appends weren't synced before the pass existed, so an events file
    /// ending mid-line is a shape a real store can hold. Neither the
    /// pass nor an ordinary append may glue its first line onto the
    /// fragment, which would lose both.
    #[test]
    fn a_torn_last_line_gets_the_next_event_on_a_line_of_its_own() {
        let dir = crate::testing::TempDir::new("history-torn-line");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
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
        let torn = r#"{"v":2,"event":"definition","term":"moon"#;
        std::fs::write(events_path(dir.path()), torn).unwrap();

        assert_eq!(ensure_migrated(dir.path()).unwrap().copied, 1);
        let stored = std::fs::read_to_string(events_path(dir.path())).unwrap();
        assert_eq!(
            stored.lines().next(),
            Some(torn),
            "the fragment keeps its own line: {stored}"
        );
        assert_eq!(load_history(dir.path()).events.len(), 1);

        // The same shape with nothing missing to copy, where the append
        // itself owes the fragment its newline.
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(events_path(dir.path()))
            .unwrap();
        file.write_all(torn.as_bytes()).unwrap();
        drop(file);
        append_definition(
            &path,
            &row(
                "moonbase",
                "the nightly sweep",
                "2026-01-12T00:00:00Z",
                "10",
            ),
            None,
            None,
        )
        .unwrap();
        let terms = load_history(dir.path()).for_channel("c1");
        assert_eq!(
            terms
                .iter()
                .map(|term| term.norm.as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["gate", "moonbase"])
        );
    }

    /// Empty rows, which the parent filtered out of its live view.
    #[test]
    fn an_empty_legacy_row_retracts_rather_than_reviving_a_term() {
        let dir = crate::testing::TempDir::new("history-empty-rows");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut lone = row("zephyr", "", "", "1");
        lone.source = None;
        let mut undated = row("harbor", "  ", "", "2");
        undated.source = None;
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n{}\n{}\n{}\n",
                row_line(&row(
                    "moonbase",
                    "the nightly sweep",
                    "2026-01-05T00:00:00Z",
                    "10"
                )),
                // Dated after the meaning, as a retraction an old
                // compaction flattened would stand.
                row_line(&row("moonbase", "", "2026-02-01T00:00:00Z", "20")),
                row_line(&lone),
                row_line(&undated),
                row_line(&row(
                    "harbor",
                    "the queue a lane waits in",
                    "2026-01-06T00:00:00Z",
                    "11"
                ))
            ),
        )
        .unwrap();
        ensure_migrated(dir.path()).unwrap();
        let history = load_history(dir.path());
        let terms = history.for_channel("c1");
        assert!(
            !terms.iter().any(|term| term.norm == "moonbase"),
            "an empty dated row didn't retract: {terms:?}"
        );
        assert!(
            !terms.iter().any(|term| term.norm == "zephyr"),
            "a lone undated empty row is live at every date"
        );
        // The bound on the claim: an undated empty row sorts before
        // everything dated, so the meaning after it still stands.
        assert_eq!(
            definitions(terms.iter().find(|term| term.norm == "harbor").unwrap()),
            ["the queue a lane waits in"]
        );
        assert_eq!(history.live_entries().len(), 1);
    }

    /// A term reviewed after the proposal was made. The flag the proposal
    /// captured can't catch it, so the operator naming the reviewed
    /// files is what puts the decision back with a person — and naming
    /// none still gets the old behaviour, which the usage text says.
    #[test]
    fn decide_reads_the_reviewed_files_the_operator_names() {
        let dir = crate::testing::TempDir::new("history-decide-reviewed");
        let path = glossary_path(dir.path());
        let first = append_definition(
            &path,
            &row(
                "gate",
                "the validation runner",
                "2026-01-01T00:00:00Z",
                "10",
            ),
            None,
            None,
        )
        .unwrap();
        let proposal = ProposalEvent::coding_agent(
            &row(
                "gate",
                "the queue in front of the runner",
                "2026-02-01T00:00:00Z",
                "20",
            ),
            None,
            Some(first.id),
            false,
        );
        append_event(&path, &HistoryEvent::Proposal(proposal.clone())).unwrap();
        let reviewed = dir.path().join("glossary.md");
        std::fs::write(&reviewed, "- **gate**: the validation gate.\n").unwrap();
        let other = dir.path().join("other.md");
        std::fs::write(&other, "- **zephyr**: the runner cache.\n").unwrap();

        let run = |role: &str, files: &[&Path]| {
            let mut args = vec![
                "decide".to_owned(),
                dir.path().display().to_string(),
                proposal.id.clone(),
                "--reject".to_owned(),
                "--by".to_owned(),
                "somebody".to_owned(),
                "--role".to_owned(),
                role.to_owned(),
            ];
            for file in files {
                args.push("--reviewed".to_owned());
                args.push(file.display().to_string());
            }
            run_history_cli(args)
        };
        let refused = run("coding-agent", &[&other, &reviewed]).unwrap_err();
        assert!(
            refused.to_string().contains("a person has to decide"),
            "{refused}"
        );
        assert_eq!(load_events(dir.path()).pending_proposals().len(), 1);
        // A file that isn't there refuses by name rather than deciding
        // without the check the operator asked for.
        let missing = dir.path().join("missing.md");
        assert!(run("person", &[&missing])
            .unwrap_err()
            .to_string()
            .contains("missing.md"));
        assert!(run("person", &[&reviewed]).unwrap().contains("rejected"));
        assert!(load_events(dir.path()).pending_proposals().is_empty());
    }

    /// A torn append that cuts a multibyte character, in both files this
    /// build appends to. The loader read text where migration read
    /// bytes, so one invalid byte discarded every event before it while
    /// migration saw their ids, copied nothing, and left new events
    /// landing in a file no load could read.
    #[test]
    fn a_torn_multibyte_character_costs_its_own_line_and_nothing_else() {
        let dir = crate::testing::TempDir::new("history-torn-multibyte");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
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
        append_definition(
            &path,
            &row(
                "moonbase",
                "the nightly sweep",
                "2026-01-12T00:00:00Z",
                "10",
            ),
            None,
            None,
        )
        .unwrap();
        record_uses(
            dir.path(),
            &[use_at("moonbase", "2026-02-01T09:00:00Z", "20")],
        )
        .unwrap();
        // `é` cut in half at the end of an unsynced append, with no
        // newline after it, in the events file and the uses file alike.
        let torn: &[u8] = b"{\"v\":2,\"event\":\"definition\",\"term\":\"caf\xc3";
        for file in [events_path(dir.path()), uses_path(dir.path())] {
            let mut held = std::fs::OpenOptions::new()
                .append(true)
                .open(&file)
                .unwrap();
            held.write_all(torn).unwrap();
        }
        assert!(
            std::str::from_utf8(&std::fs::read(events_path(dir.path())).unwrap()).is_err(),
            "the premise: the file isn't text any more"
        );

        let history = load_history(dir.path());
        assert_eq!(
            history
                .for_channel("c1")
                .iter()
                .map(|term| term.norm.as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["gate", "moonbase"]),
            "one torn byte discarded the events before it"
        );
        assert_eq!(history.uses.len(), 1, "and the uses before it");

        // Migration and both appends keep working over the fragment,
        // which keeps its own line rather than gluing itself to the next.
        assert_eq!(ensure_migrated(dir.path()).unwrap(), Migration::default());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(
                events_path(dir.path()),
                std::fs::Permissions::from_mode(0o644),
            )
            .unwrap();
        }
        append_definition(
            &path,
            &row("zephyr", "the runner cache", "2026-03-01T00:00:00Z", "30"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            record_uses(
                dir.path(),
                &[use_at("zephyr", "2026-03-02T09:00:00Z", "31")],
            )
            .unwrap(),
            1
        );
        let history = load_history(dir.path());
        assert_eq!(
            history
                .for_channel("c1")
                .iter()
                .map(|term| term.norm.as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["gate", "moonbase", "zephyr"]),
            "the append after the fragment didn't land readably"
        );
        assert_eq!(
            history
                .uses
                .iter()
                .map(|held| held.norm.as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["moonbase", "zephyr"])
        );
        for file in [events_path(dir.path()), uses_path(dir.path())] {
            let bytes = std::fs::read(&file).unwrap();
            assert!(
                line_segments(&bytes).any(|segment| line_text(segment) == torn),
                "the fragment isn't a line of its own in {}",
                file.display()
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for file in [events_path(dir.path()), uses_path(dir.path())] {
                assert_eq!(
                    std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                    0o600,
                    "{} isn't private beside the store it copied",
                    file.display()
                );
            }
        }
    }

    /// A proposal in a legacy file and its decision in the events file,
    /// recorded at one instant, as a second-precision restored store
    /// holds them. Migration moves the proposal after everything the
    /// events file held, so file order alone replayed the decision
    /// first, where it found nothing and the proposal came back pending.
    #[test]
    fn a_decision_finds_its_proposal_at_a_shared_instant() {
        let dir = crate::testing::TempDir::new("history-shared-instant");
        let path = glossary_path(dir.path());
        let first = append_definition(
            &path,
            &row(
                "moonbase",
                "the nightly sweep",
                "2026-01-12T00:00:00Z",
                "10",
            ),
            None,
            None,
        )
        .unwrap();
        let shared = "2026-02-01T00:00:00Z";
        let proposal = ProposalEvent::coding_agent(
            &row("moonbase", "the crew that runs it", shared, "20"),
            Some(ms("2026-01-25T00:00:00Z")),
            Some(first.id),
            false,
        );
        append_event(&path, &HistoryEvent::Proposal(proposal.clone())).unwrap();
        decide_at(
            dir.path(),
            &proposal.id,
            true,
            "the coding agent",
            DecisionRole::CodingAgent,
            "",
            shared,
        )
        .unwrap();
        // Interleave the proposal into the legacy file and take it out
        // of the events file, which is the shape an intermediate build
        // beside a newer one leaves.
        let stored = std::fs::read_to_string(events_path(dir.path())).unwrap();
        let (moved, kept): (Vec<&str>, Vec<&str>) = stored.lines().partition(|line| {
            line.contains(&proposal.id) && line.contains("\"event\":\"proposal\"")
        });
        assert_eq!(moved.len(), 1, "{stored}");
        std::fs::write(&path, format!("{}\n", moved[0])).unwrap();
        std::fs::write(events_path(dir.path()), format!("{}\n", kept.join("\n"))).unwrap();
        assert_eq!(
            definitions(&load_history(dir.path()).for_channel("c1")[0]),
            ["the nightly sweep", "the crew that runs it"],
            "the premise: the legacy file reads first, so the decision finds it"
        );

        let done = ensure_migrated(dir.path()).unwrap();
        assert_eq!(done.rewritten, 1);
        let history = load_history(dir.path());
        let term = &history.for_channel("c1")[0];
        assert_eq!(
            definitions(term),
            ["the nightly sweep", "the crew that runs it"],
            "migration replayed the decision before its proposal"
        );
        assert!(
            term.proposals.is_empty(),
            "the accepted proposal came back pending"
        );
    }

    /// The rewrite against a file that moved and a file that's a link.
    /// The store lock can't reach a row-only server, so the bytes are
    /// the check; a link is followed, because replacing it would leave
    /// the file a rollback opens still holding the tagged lines.
    #[test]
    fn a_rewrite_skips_bytes_that_moved_and_follows_a_link() {
        let dir = crate::testing::TempDir::new("history-rewrite-guard");
        let path = dir.path().join("dynamic-glossary.jsonl");
        std::fs::write(&path, "row\ntagged\nappended by an old server\n").unwrap();
        assert!(
            !rewrite_file(&path, b"row\n", b"row\ntagged\n").unwrap(),
            "a rewrite renamed an append it never read away"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"row\ntagged\nappended by an old server\n"
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "the skipped rewrite left its temporary behind"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let target = dir.path().join("elsewhere.jsonl");
            std::fs::write(&target, "row\ntagged\n").unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
            let link = dir.path().join("linked.jsonl");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            // A symlink planted at the fixed name the rewrite used to
            // take, pointing somewhere it must never write.
            let victim = dir.path().join("victim");
            std::fs::write(&victim, "not yours\n").unwrap();
            std::os::unix::fs::symlink(&victim, dir.path().join(".elsewhere.jsonl.migrating"))
                .unwrap();
            assert!(rewrite_file(&link, b"row\n", b"row\ntagged\n").unwrap());
            assert_eq!(std::fs::read(&target).unwrap(), b"row\n");
            assert!(
                std::fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "the rewrite replaced the link instead of its target"
            );
            assert_eq!(
                std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o640,
                "the legacy file's own mode didn't survive"
            );
            assert_eq!(std::fs::read(&victim).unwrap(), b"not yours\n");
        }
    }

    /// Which deleted terms leave a name for one channel (`#3462`). A
    /// meaning somebody accepted does, a decision's included; a proposal
    /// alone, another channel's term, and a term a standing legacy
    /// meaning still defines don't.
    #[test]
    fn a_deleted_term_leaves_its_name_only_where_the_channel_defined_it() {
        let dir = crate::testing::TempDir::new("history-retracted-names");
        let path = glossary_path(dir.path());
        let delete = |term: &str, channel: Option<&str>, at: &str| {
            let mut held = row(term, "", at, "99");
            held.deleted = true;
            held.source = None;
            held.channel = channel.map(str::to_owned);
            append_row(&path, &held, 0).unwrap();
        };
        let mut zephyr = row(
            "Zephyr Cache",
            "the runner cache",
            "2026-01-02T00:00:00Z",
            "6",
        );
        zephyr.case_sensitive = true;
        append_definition(&path, &zephyr, None, None).unwrap();
        delete("Zephyr Cache", Some("c1"), "2026-02-01T00:00:00Z");
        // A legacy term, deleted in its own scope.
        let mut harbor = row(
            "harbor",
            "the queue a lane waits in",
            "2026-01-03T00:00:00Z",
            "7",
        );
        harbor.channel = None;
        append_definition(&path, &harbor, None, None).unwrap();
        delete("harbor", None, "2026-02-02T00:00:00Z");
        // Another channel's, defined and deleted there.
        let mut other = row("orbit lane", "their lane", "2026-01-04T00:00:00Z", "8");
        other.channel = Some("c2".to_owned());
        append_definition(&path, &other, None, None).unwrap();
        delete("orbit lane", Some("c2"), "2026-02-03T00:00:00Z");
        // A proposal alone, which was never a definition.
        let proposal = ProposalEvent::coding_agent(
            &row("gamma job", "maybe a cleanup", "2026-01-05T00:00:00Z", "9"),
            None,
            None,
            false,
        );
        append_event(&path, &HistoryEvent::Proposal(proposal)).unwrap();
        // A meaning a decision accepted, then deleted.
        let proposal = ProposalEvent::coding_agent(
            &row(
                "splice",
                "the assembly output",
                "2026-01-06T00:00:00Z",
                "10",
            ),
            None,
            None,
            false,
        );
        append_event(&path, &HistoryEvent::Proposal(proposal.clone())).unwrap();
        decide_at(
            dir.path(),
            &proposal.id,
            true,
            "the coding agent",
            DecisionRole::CodingAgent,
            "",
            "2026-01-07T00:00:00Z",
        )
        .unwrap();
        delete("splice", Some("c1"), "2026-02-04T00:00:00Z");
        // A scoped meaning deleted beside a legacy one that stands: the
        // channel reads the legacy history, so nothing is retracted.
        let mut legacy_gate = row("gate", "the legacy runner", "2026-01-08T00:00:00Z", "11");
        legacy_gate.channel = None;
        append_definition(&path, &legacy_gate, None, None).unwrap();
        append_definition(
            &path,
            &row(
                "gate",
                "this channel's runner",
                "2026-01-09T00:00:00Z",
                "12",
            ),
            None,
            None,
        )
        .unwrap();
        delete("gate", Some("c1"), "2026-02-05T00:00:00Z");

        let history = load_history(dir.path());
        let names = history.retracted_names("c1");
        assert_eq!(
            names
                .iter()
                .map(|held| held.norm.as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["harbor", "splice", "zephyr cache"]),
            "{names:?}"
        );
        let zephyr = names
            .iter()
            .find(|held| held.norm == "zephyr cache")
            .unwrap();
        assert_eq!(zephyr.term, "Zephyr Cache");
        assert!(zephyr.case_sensitive, "the case rule didn't travel");
        assert_eq!(
            history
                .retracted_names("c2")
                .iter()
                .map(|held| held.norm.as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["harbor", "orbit lane"]),
            "a legacy deletion reads in every channel and a scoped one doesn't"
        );
        assert_eq!(
            definitions(
                history
                    .for_channel("c1")
                    .iter()
                    .find(|term| term.norm == "gate")
                    .unwrap()
            ),
            ["the legacy runner"]
        );
        // The deletion itself stays undated: no history carries the
        // term at any date, which is why the name has to travel alone.
        assert!(!history
            .for_channel("c1")
            .iter()
            .any(|term| term.norm == "zephyr cache"));
    }

    /// Two different events under one id, which only a hand-edited or
    /// restored store makes. The pass can't know which was real, but it
    /// owes both bytes before it takes the legacy line out.
    #[test]
    fn a_conflicting_id_keeps_both_events() {
        let dir = crate::testing::TempDir::new("history-conflicting-id");
        let path = glossary_path(dir.path());
        append_definition(
            &path,
            &row(
                "moonbase",
                "the nightly sweep",
                "2026-01-12T00:00:00Z",
                "10",
            ),
            None,
            None,
        )
        .unwrap();
        let standing = std::fs::read_to_string(events_path(dir.path())).unwrap();
        let conflicting = standing.replace("the nightly sweep", "the crew that runs it");
        std::fs::write(&path, &conflicting).unwrap();

        let done = ensure_migrated(dir.path()).unwrap();
        assert_eq!((done.copied, done.rewritten), (1, 1), "{done:?}");
        let stored = std::fs::read_to_string(events_path(dir.path())).unwrap();
        assert!(stored.contains("the nightly sweep"), "{stored}");
        assert!(
            stored.contains("the crew that runs it"),
            "the rewrite deleted the only copy of a conflicting event: {stored}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"");
        // A repeat pass copies neither again.
        assert_eq!(ensure_migrated(dir.path()).unwrap(), Migration::default());
        assert_eq!(
            std::fs::read_to_string(events_path(dir.path())).unwrap(),
            stored
        );
    }

    /// One stored line for an event, as an intermediate build wrote it.
    fn event_line(event: &HistoryEvent) -> String {
        serde_json::to_string(&Stored {
            v: 2,
            event: event.clone(),
        })
        .unwrap()
    }

    /// A row-only writer the lock can't reach appends during the pass.
    /// The rewrite rightly skips the file whose bytes moved, and the
    /// pass has to say the migration is still pending: reporting the
    /// copies as success let startup log that interleaved events had
    /// moved out while the rejected proposal still stood where a
    /// rollback would serve it, and it let the append behind the pass
    /// write into exactly the store the pass exists to prevent.
    #[test]
    fn a_skipped_rewrite_is_pending_and_the_append_refuses() {
        let dir = crate::testing::TempDir::new("history-skipped-rewrite");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let gate = row("gate", "the validation runner", "2026-01-02T00:00:00Z", "6");
        let proposal = ProposalEvent::coding_agent(
            &row(
                "moonbase",
                "REJECTED intermediate",
                "2026-02-01T00:00:00Z",
                "20",
            ),
            Some(ms("2026-01-25T09:00:00Z")),
            None,
            false,
        );
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n",
                row_line(&gate),
                event_line(&HistoryEvent::Proposal(proposal))
            ),
        )
        .unwrap();
        let fresh = HistoryEvent::Definition(DefinitionEvent::from_row(
            &row("harbor", "the queue", "2026-03-01T00:00:00Z", "30"),
            None,
            None,
        ));
        let legacy = path.clone();
        let mut during = move || {
            // The old server, still running beside this one: it takes no
            // lock it knows about and appends its row between the pass's
            // read and its rename.
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&legacy)
                .unwrap();
            writeln!(
                file,
                "{}",
                row_line(&row(
                    "zephyr",
                    "learned mid-pass",
                    "2026-02-15T00:00:00Z",
                    "25"
                ))
            )
            .unwrap();
        };
        let error = append_event_with(&path, &fresh, &mut during)
            .expect_err("a skipped rewrite reported success");
        assert!(error.to_string().contains("still pending"), "{error}");
        // Nothing was lost and nothing extra landed: the copies stand
        // synced, the tagged line is still where the error says it is,
        // and the append didn't write behind a failed pass.
        let events = std::fs::read_to_string(events_path(dir.path())).unwrap();
        assert!(events.contains("REJECTED intermediate"), "{events}");
        assert!(!events.contains("the queue"), "{events}");
        assert!(
            parent_rows(&path)
                .iter()
                .any(|one| one.definition == "REJECTED intermediate"),
            "the premise: a rollback still misreads the proposal here"
        );

        // The next pass rereads the store whole, the mid-pass row
        // included, and finishes the job.
        let done = ensure_migrated(dir.path()).unwrap();
        assert_eq!(done.rewritten, 1, "{done:?}");
        assert_eq!(
            parent_rows(&path)
                .iter()
                .map(|one| one.definition.as_str())
                .collect::<Vec<_>>(),
            ["the validation runner", "learned mid-pass"]
        );
        assert!(append_event(&path, &fresh).unwrap());
        assert!(
            load_history(dir.path())
                .for_channel("c1")
                .iter()
                .any(|term| term.norm == "harbor"),
            "the retrying append lands once the store is normalized"
        );
    }

    /// The fidelity the old fixture hadn't got. Intermediate builds
    /// wrote coding-agent answers as rows carrying `dependencies` and
    /// `defined_on`, and the rollback build knows neither field, so its
    /// compaction strips them. Hashing the current struct split the
    /// migrated id exactly there and the stripped row came back as a
    /// phantom earlier meaning with the same words; running the old
    /// compaction over the current struct is why nobody saw it.
    #[test]
    fn a_rollback_compaction_stripping_an_intermediate_row_keeps_one_meaning() {
        let dir = crate::testing::TempDir::new("history-stripped-row");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut moonbase = row(
            "moonbase",
            "the nightly sweep",
            "2026-01-12T00:00:00Z",
            "10",
        );
        moonbase.dependencies = vec!["gate".to_owned()];
        moonbase.defined_on = Some("2026-01-10".to_owned());
        // A link-sourced intermediate row beside it: the rollback build
        // can't parse that one at all, so its compaction drops the row
        // and only the migrated copy is left holding the term.
        let mut zephyr = row("zephyr", "the runner cache", "2026-01-13T00:00:00Z", "11");
        zephyr.source = Some(GlossarySource::Link {
            href: "https://example.test/zephyr".to_owned(),
            label: "definition site".to_owned(),
        });
        zephyr.dependencies = vec!["moonbase".to_owned()];
        std::fs::write(
            &path,
            format!("{}\n{}\n", row_line(&moonbase), row_line(&zephyr)),
        )
        .unwrap();
        // The premise, in the rollback build's own shape: it reads the
        // first row without the fields it hasn't got and can't read the
        // second at all.
        let held = parent_rows(&path);
        assert_eq!(held.len(), 1, "{held:?}");
        assert_eq!(held[0].definition, "the nightly sweep");

        ensure_migrated(dir.path()).unwrap();
        let copied = load_history(dir.path()).for_channel("c1");
        let id = copied
            .iter()
            .find(|term| term.norm == "moonbase")
            .unwrap()
            .current()
            .unwrap()
            .event
            .id
            .clone();
        // A rollback learns an unrelated term past its cap, so its
        // compaction rewrites moonbase stripped and drops zephyr.
        parent_compaction(
            &path,
            row(
                "gate",
                "the validation runner",
                "2026-04-01T00:00:00Z",
                "50",
            ),
        );
        let legacy = std::fs::read_to_string(&path).unwrap();
        assert!(
            !legacy.contains("dependencies") && !legacy.contains("defined_on"),
            "the premise: the compaction stripped the row: {legacy}"
        );
        assert!(!legacy.contains("zephyr"), "{legacy}");

        let done = ensure_migrated(dir.path()).unwrap();
        assert_eq!(
            done.copied, 1,
            "only the rollback's own row is new: {done:?}"
        );
        let terms = load_history(dir.path()).for_channel("c1");
        let moonbase = terms.iter().find(|term| term.norm == "moonbase").unwrap();
        assert_eq!(
            definitions(moonbase),
            ["the nightly sweep"],
            "the stripped row came back as a second meaning"
        );
        let event = &moonbase.current().unwrap().event;
        assert_eq!(event.id, id);
        // The copy wins the view, not just the id: keeping the first
        // reading whole would have served the stripped row, because the
        // legacy files read before the events file.
        assert_eq!(event.dependencies, ["gate"]);
        assert_eq!(event.verified_on.as_deref(), Some("2026-01-10"));
        assert!(
            !event.start_known,
            "the ambiguous date stays a verification"
        );
        let zephyr = terms.iter().find(|term| term.norm == "zephyr").unwrap();
        assert_eq!(definitions(zephyr), ["the runner cache"]);

        // Another compaction and pass don't mint another copy either.
        parent_compaction(
            &path,
            row("harbor", "the queue", "2026-05-01T00:00:00Z", "60"),
        );
        assert_eq!(ensure_migrated(dir.path()).unwrap().copied, 1);
        let terms = load_history(dir.path()).for_channel("c1");
        assert_eq!(
            definitions(terms.iter().find(|term| term.norm == "moonbase").unwrap()),
            ["the nightly sweep"]
        );
    }

    /// Intermediate events travel raw, but the loader doesn't have to
    /// serve a start after the recording. A plausible known start stays
    /// exactly as claimed, which is the residual the module names: the
    /// bytes can't tell the old ambiguous prompt from a legitimate
    /// established date.
    #[test]
    fn an_intermediate_event_dated_in_the_future_loses_its_known_start() {
        let dir = crate::testing::TempDir::new("history-bogus-dates");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut future = DefinitionEvent::from_row(
            &row(
                "moonbase",
                "the nightly sweep",
                "2026-01-12T00:00:00Z",
                "10",
            ),
            None,
            None,
        );
        future.effective_ms = Some(ms("2030-01-01T00:00:00Z"));
        future.effective_date = Some("2030-01-01".to_owned());
        future.start_known = true;
        future.verified_on = Some("2030-01-02".to_owned());
        let mut proposal = ProposalEvent::coding_agent(
            &row("gate", "the runner queue", "2026-02-01T00:00:00Z", "20"),
            None,
            None,
            false,
        );
        proposal.effective_ms = Some(ms("2030-01-01T00:00:00Z"));
        proposal.effective_date = Some("2030-01-01".to_owned());
        proposal.start_known = true;
        let mut plausible = DefinitionEvent::from_row(
            &row("harbor", "the queue", "2026-03-01T00:00:00Z", "30"),
            None,
            None,
        );
        plausible.effective_ms = date_ms("2026-02-15");
        plausible.effective_date = Some("2026-02-15".to_owned());
        plausible.start_known = true;
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n{}\n",
                event_line(&HistoryEvent::Definition(future)),
                event_line(&HistoryEvent::Proposal(proposal)),
                event_line(&HistoryEvent::Definition(plausible))
            ),
        )
        .unwrap();
        ensure_migrated(dir.path()).unwrap();
        // The bytes travelled raw, contradiction and all; what they mean
        // gets clamped where they're read.
        assert!(std::fs::read_to_string(events_path(dir.path()))
            .unwrap()
            .contains("2030-01-01"));
        let terms = load_history(dir.path()).for_channel("c1");
        let moonbase = terms.iter().find(|term| term.norm == "moonbase").unwrap();
        let meaning = moonbase.current().unwrap();
        assert_eq!(meaning.from_ms, Some(ms("2026-01-12T00:00:00Z")));
        assert!(!meaning.start_known);
        assert_eq!(meaning.from_date, None);
        assert_eq!(meaning.event.verified_on, None);
        let gate = terms.iter().find(|term| term.norm == "gate").unwrap();
        assert!(!gate.proposals[0].start_known);
        assert_eq!(
            gate.proposals[0].effective_ms,
            Some(ms("2026-02-01T00:00:00Z"))
        );
        let harbor = terms.iter().find(|term| term.norm == "harbor").unwrap();
        assert!(harbor.current().unwrap().start_known);
        assert_eq!(
            harbor.current().unwrap().from_date.as_deref(),
            Some("2026-02-15"),
            "a plausible date stays claimed; nothing distinguishes it"
        );
        // The other contradictions a stored line can carry: a known
        // start with no instant, and one after the day somebody checked
        // the meaning.
        let mut held = DefinitionEvent::from_row(
            &row("zephyr", "the cache", "2026-03-20T12:00:00Z", "40"),
            None,
            None,
        );
        held.effective_ms = None;
        held.effective_date = Some("2030-01-01".to_owned());
        held.start_known = true;
        let HistoryEvent::Definition(clamped) = clamp_event(HistoryEvent::Definition(held.clone()))
        else {
            unreachable!()
        };
        assert!(!clamped.start_known);
        assert_eq!(clamped.effective_ms, Some(ms("2026-03-20T12:00:00Z")));
        held.effective_ms = date_ms("2026-03-15");
        held.effective_date = Some("2026-03-15".to_owned());
        held.verified_on = Some("2026-01-01".to_owned());
        let HistoryEvent::Definition(clamped) = clamp_event(HistoryEvent::Definition(held)) else {
            unreachable!()
        };
        assert!(!clamped.start_known);
        assert_eq!(clamped.verified_on, None);
    }

    /// Tagged lines travel raw precisely so fields this build doesn't
    /// know survive, and the dedupe has to read the same bytes. Comparing
    /// parsed events alone called an enriched line a duplicate of the
    /// plain one — serde had dropped the future field from both sides —
    /// and the rewrite then deleted its only copy.
    #[test]
    fn an_enriched_line_isnt_a_duplicate_of_the_plain_one() {
        let dir = crate::testing::TempDir::new("history-unknown-fields");
        let path = glossary_path(dir.path());
        append_definition(
            &path,
            &row(
                "moonbase",
                "the nightly sweep",
                "2026-01-12T00:00:00Z",
                "10",
            ),
            None,
            None,
        )
        .unwrap();
        let plain = std::fs::read_to_string(events_path(dir.path())).unwrap();
        let enriched = format!(
            "{},\"future_field\":{{\"kept\":true}}}}\n",
            plain.trim_end().strip_suffix('}').unwrap()
        );
        std::fs::write(&path, &enriched).unwrap();
        let done = ensure_migrated(dir.path()).unwrap();
        assert_eq!((done.copied, done.rewritten), (1, 1), "{done:?}");
        let stored = std::fs::read_to_string(events_path(dir.path())).unwrap();
        assert!(stored.contains("future_field"), "{stored}");
        assert_eq!(std::fs::read(&path).unwrap(), b"");
        // One meaning is served, and a repeat pass copies nothing again.
        assert_eq!(
            definitions(&load_history(dir.path()).for_channel("c1")[0]),
            ["the nightly sweep"]
        );
        assert_eq!(ensure_migrated(dir.path()).unwrap(), Migration::default());
        assert_eq!(
            std::fs::read_to_string(events_path(dir.path())).unwrap(),
            stored
        );
    }

    /// The standing read and Delete's scopes sit under the lock, as
    /// `decide` already showed. The fixture holds the lock itself and
    /// files what another writer would have filed while it had it, so
    /// the waiting thread can only see that work if its read really is
    /// behind the lock rather than in front of it.
    #[test]
    fn judged_writers_and_delete_read_behind_the_lock() {
        let dir = crate::testing::TempDir::new("history-locked-writers");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        // A proposal judged against a meaning filed while it waited.
        let (started, waiting) = std::sync::mpsc::channel();
        let lock = lock_store(&path).unwrap();
        let held_path = path.clone();
        let proposal = std::thread::spawn(move || {
            started.send(()).unwrap();
            append_judged_with(
                &held_path,
                Some("c1"),
                "moonbase",
                &row("moonbase", "the crew", "", "20"),
                || "2026-02-01T00:00:00Z".to_owned(),
                |row, standing| {
                    HistoryEvent::Proposal(ProposalEvent::coding_agent(row, None, standing, true))
                },
            )
        });
        waiting.recv().unwrap();
        let standing = DefinitionEvent::from_row(
            &row(
                "moonbase",
                "the nightly sweep",
                "2026-01-12T00:00:00Z",
                "10",
            ),
            None,
            None,
        );
        append_synced(
            &events_beside(&path),
            format!(
                "{}\n",
                event_line(&HistoryEvent::Definition(standing.clone()))
            )
            .as_bytes(),
        )
        .unwrap();
        drop(lock);
        assert!(proposal.join().unwrap().unwrap());
        let terms = load_history(dir.path()).for_channel("c1");
        assert_eq!(
            terms[0].proposals[0].supersedes.as_deref(),
            Some(standing.id.as_str()),
            "the proposal was judged against a store that had already moved"
        );

        // Scopes filed while Delete waited: a legacy meaning beside the
        // scoped one, which a scope collection in front of the lock
        // would never have seen.
        let (started, waiting) = std::sync::mpsc::channel();
        let lock = lock_store(&path).unwrap();
        let held_path = path.clone();
        let delete = std::thread::spawn(move || {
            started.send(()).unwrap();
            retract_term_with(&held_path, "zephyr", "c1", || {
                "2026-03-01T00:00:00Z".to_owned()
            })
        });
        waiting.recv().unwrap();
        let mut legacy = row("zephyr", "the old cache", "2026-01-01T00:00:00Z", "5");
        legacy.channel = None;
        for held in [
            legacy,
            row("zephyr", "the runner cache", "2026-01-15T00:00:00Z", "15"),
        ] {
            append_synced(
                &events_beside(&path),
                format!(
                    "{}\n",
                    event_line(&HistoryEvent::Definition(DefinitionEvent::from_row(
                        &held, None, None
                    )))
                )
                .as_bytes(),
            )
            .unwrap();
        }
        drop(lock);
        assert_eq!(delete.join().unwrap().unwrap(), 2, "both scopes retracted");
        assert!(
            !load_history(dir.path())
                .for_channel("c1")
                .iter()
                .any(|term| term.norm == "zephyr"),
            "a scope filed while Delete waited stayed standing"
        );
    }

    /// The stamp rides behind the lock with the read, for all three
    /// judged writers. The fixture above can't see this defect, since
    /// everything it files behind the lock is stamped in January and
    /// Delete runs in March; replay sorts by the recording instant, so
    /// those dates pass whether the stamp sat in front of the lock or
    /// behind it. Here the instants stand half a second apart and the
    /// main thread advances a shared clock while it holds the lock. That
    /// staging is deterministic on correct code rather than merely
    /// likely: the waiting writer can't call the clock until it holds
    /// the lock, and it can't hold the lock until the main thread has
    /// advanced the clock and dropped it, so no sleep or timeout belongs
    /// in it. A scratch probe of the parent, staged identically with
    /// each caller's early stamp, left Delete's term standing, left the
    /// judged definition in front of the meaning it superseded, and left the
    /// accepted proposal pending.
    #[test]
    fn the_recording_stamp_sits_behind_the_lock_with_the_read() {
        let early = "2026-02-01T00:00:00Z";
        let middle = "2026-02-01T00:00:00.500Z";
        let late = "2026-02-01T00:00:01Z";

        // Delete: meanings in both scopes filed while it waited,
        // stamped after the instant its route would once have taken.
        let dir = crate::testing::TempDir::new("history-stamp-delete");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let clock = std::sync::Arc::new(std::sync::Mutex::new(early.to_owned()));
        let held_clock = std::sync::Arc::clone(&clock);
        let (started, waiting) = std::sync::mpsc::channel();
        let lock = lock_store(&path).unwrap();
        let held_path = path.clone();
        let delete = std::thread::spawn(move || {
            started.send(()).unwrap();
            retract_term_with(&held_path, "zephyr", "c1", move || {
                held_clock.lock().unwrap().clone()
            })
        });
        waiting.recv().unwrap();
        let mut legacy = row("zephyr", "the old cache", middle, "5");
        legacy.channel = None;
        for held in [
            legacy,
            row("zephyr", "filed while delete waited", middle, "15"),
        ] {
            append_synced(
                &events_beside(&path),
                format!(
                    "{}\n",
                    event_line(&HistoryEvent::Definition(DefinitionEvent::from_row(
                        &held, None, None
                    )))
                )
                .as_bytes(),
            )
            .unwrap();
        }
        *clock.lock().unwrap() = late.to_owned();
        drop(lock);
        assert_eq!(delete.join().unwrap().unwrap(), 2, "both scopes retracted");
        let history = load_history(dir.path());
        assert!(
            !history
                .term_histories()
                .iter()
                .any(|term| term.norm == "zephyr"),
            "Delete reported success over a term that stands"
        );
        let retractions: Vec<_> = history
            .events
            .iter()
            .filter_map(|event| match event {
                HistoryEvent::Retraction(held) => Some(held.recorded.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            retractions,
            [late, late],
            "one stamp, taken behind the lock"
        );

        // A judged definition: the standing meaning arrived while it
        // waited, and its row arrives with no stamp of its own.
        let dir = crate::testing::TempDir::new("history-stamp-judged");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let clock = std::sync::Arc::new(std::sync::Mutex::new(early.to_owned()));
        let held_clock = std::sync::Arc::clone(&clock);
        let (started, waiting) = std::sync::mpsc::channel();
        let lock = lock_store(&path).unwrap();
        let held_path = path.clone();
        let writer = std::thread::spawn(move || {
            started.send(()).unwrap();
            append_judged_with(
                &held_path,
                Some("c1"),
                "moonbase",
                &row("moonbase", "the crew", "", "20"),
                move || held_clock.lock().unwrap().clone(),
                |row, standing| {
                    HistoryEvent::Definition(DefinitionEvent::from_row(row, None, standing))
                },
            )
        });
        waiting.recv().unwrap();
        let standing = DefinitionEvent::from_row(
            &row("moonbase", "the nightly sweep", middle, "10"),
            None,
            None,
        );
        append_synced(
            &events_beside(&path),
            format!(
                "{}\n",
                event_line(&HistoryEvent::Definition(standing.clone()))
            )
            .as_bytes(),
        )
        .unwrap();
        *clock.lock().unwrap() = late.to_owned();
        drop(lock);
        assert!(writer.join().unwrap().unwrap());
        let terms = load_history(dir.path()).for_channel("c1");
        assert_eq!(
            definitions(&terms[0]),
            ["the nightly sweep", "the crew"],
            "the judged definition never became the standing gloss"
        );
        let current = &terms[0].current().unwrap().event;
        assert_eq!(current.supersedes.as_deref(), Some(standing.id.as_str()));
        assert_eq!(current.recorded, late);
        // The stamp landed on the row before `make` ran, so the dates
        // derived from it describe that instant rather than the row's
        // empty `created`.
        assert_eq!(current.effective_ms, Some(ms(late)));
        assert!(!current.start_known);

        // A decision: the proposal it names arrived while the CLI
        // waited, which its deterministic id is what makes nameable.
        // The moved-standing refusal can't catch this one, since the
        // pending check behind the lock finds the proposal and every
        // check then passes.
        let dir = crate::testing::TempDir::new("history-stamp-decide");
        let path = glossary_path(dir.path());
        let first = append_definition(
            &path,
            &row(
                "gate",
                "the validation runner",
                "2026-01-01T00:00:00Z",
                "10",
            ),
            None,
            None,
        )
        .unwrap();
        let proposal = ProposalEvent::coding_agent(
            &row("gate", "the queue in front of the runner", middle, "20"),
            None,
            Some(first.id),
            false,
        );
        let proposal_id = proposal.id.clone();
        let state = dir.path().to_owned();
        let clock = std::sync::Arc::new(std::sync::Mutex::new(early.to_owned()));
        let held_clock = std::sync::Arc::clone(&clock);
        let (started, waiting) = std::sync::mpsc::channel();
        let lock = lock_store(&path).unwrap();
        let writer = std::thread::spawn(move || {
            started.send(()).unwrap();
            decide_with(
                &state,
                &proposal_id,
                true,
                "the coding agent",
                DecisionRole::CodingAgent,
                "",
                &BTreeSet::new(),
                move || held_clock.lock().unwrap().clone(),
            )
        });
        waiting.recv().unwrap();
        append_synced(
            &events_beside(&path),
            format!("{}\n", event_line(&HistoryEvent::Proposal(proposal))).as_bytes(),
        )
        .unwrap();
        *clock.lock().unwrap() = late.to_owned();
        drop(lock);
        let decision = writer.join().unwrap().unwrap();
        assert_eq!(decision.recorded, late);
        let history = load_history(dir.path());
        assert!(
            history.pending_proposals().is_empty(),
            "the CLI printed success and the proposal stands undecided"
        );
        assert_eq!(
            definitions(&history.for_channel("c1")[0]),
            ["the validation runner", "the queue in front of the runner"]
        );
    }

    /// Two ordering costs, pinned so a later sort change flips them only
    /// on purpose. The kind rank inside one instant keeps a moved
    /// proposal ahead of its decision, and it clears a relearn recorded
    /// at the deletion's own instant with it; this build's subsecond
    /// stamps won't make that tie, so it takes a second-precision
    /// restored store. An undated tombstone sorts before everything
    /// dated, so it clears an undated meaning and leaves a dated one
    /// standing, because nothing can place it against the dated one.
    #[test]
    fn the_ordering_costs_stand_where_the_module_names_them() {
        let dir = crate::testing::TempDir::new("history-ordering-costs");
        let path = glossary_path(dir.path());
        append_definition(
            &path,
            &row(
                "moonbase",
                "the nightly sweep",
                "2026-01-12T00:00:00Z",
                "10",
            ),
            None,
            None,
        )
        .unwrap();
        retract_term_with(&path, "moonbase", "c1", || {
            "2026-02-01T00:00:00Z".to_owned()
        })
        .unwrap();
        append_definition(
            &path,
            &row(
                "moonbase",
                "relearned that second",
                "2026-02-01T00:00:00Z",
                "20",
            ),
            None,
            None,
        )
        .unwrap();
        assert!(
            load_history(dir.path()).for_channel("c1").is_empty(),
            "the kind rank's cost: definitions rank before the retraction at their instant"
        );
        // One subsecond later is an ordinary relearn, which is what this
        // build's own stamps make.
        append_definition(
            &path,
            &row(
                "moonbase",
                "relearned after",
                "2026-02-01T00:00:00.500Z",
                "21",
            ),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            definitions(&load_history(dir.path()).for_channel("c1")[0]),
            ["relearned after"]
        );

        let dir = crate::testing::TempDir::new("history-undated-tombstone");
        let path = glossary_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let tombstone = |term: &str| DynamicEntry {
            deleted: true,
            definition: String::new(),
            source: None,
            ..row(term, "", "", "1")
        };
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n{}\n{}\n",
                row_line(&row("dated", "dated backup", "2026-01-01T00:00:00Z", "5")),
                row_line(&tombstone("dated")),
                row_line(&row("undated", "no date kept", "", "6")),
                row_line(&tombstone("undated"))
            ),
        )
        .unwrap();
        let terms = load_history(dir.path()).for_channel("c1");
        assert_eq!(
            terms
                .iter()
                .map(|term| term.norm.as_str())
                .collect::<Vec<_>>(),
            ["dated"],
            "an undated tombstone clears the undated meaning and no dated one"
        );
    }

    /// An idle normalized store doesn't keep loose permissions until its
    /// next append, and a mistyped state directory doesn't read like one.
    #[test]
    fn an_idle_pass_tightens_the_store_and_a_missing_one_is_an_error() {
        let dir = crate::testing::TempDir::new("history-idle-permissions");
        let path = glossary_path(dir.path());
        append_definition(
            &path,
            &row(
                "moonbase",
                "the nightly sweep",
                "2026-01-12T00:00:00Z",
                "10",
            ),
            None,
            None,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(
                events_path(dir.path()),
                std::fs::Permissions::from_mode(0o644),
            )
            .unwrap();
            assert_eq!(ensure_migrated(dir.path()).unwrap(), Migration::default());
            assert_eq!(
                std::fs::metadata(events_path(dir.path()))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600,
                "a pass with nothing to copy left the store world-readable"
            );
        }
        // Startup leaves a directory with no glossary alone; the
        // operator's verb says the store isn't there.
        let missing = crate::testing::TempDir::new("history-missing-store");
        assert_eq!(
            ensure_migrated(missing.path()).unwrap(),
            Migration::default()
        );
        let error = run_history_cli(vec![
            "migrate".to_owned(),
            missing.path().display().to_string(),
        ])
        .expect_err("a mistyped directory read like success");
        assert!(
            error.to_string().contains("isn't a glossary directory"),
            "{error}"
        );
    }
}
