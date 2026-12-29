//! Whether a definition's dependencies hold, for the page
//! (`#3462 wtf-grounding-page`).
//!
//! The resolver has closed definitions over their dependencies since
//! `#3452`, and the metric and the warm-up both read that verdict,
//! while the page never saw it: the lookup answer carried one
//! definition and one source, the term list served a learned row
//! whose source had moved without checking it, and the popover
//! presented a row explaining pidgin with more pidgin exactly as it
//! presented one that closes to plain English. This module is the
//! server's answer to that, and it has to be the server's, because a
//! term nobody defined isn't in the term list for the page to find.
//!
//! What gets checked is the glossary the page links, at the instant
//! being asked about. Reviewed entries stand at every date, as they
//! do everywhere else (`#3456`), and a learned term contributes the
//! meaning that stood at that instant, its own dated edges included,
//! because a closure can change when a dependency is redefined even
//! where the definition's words don't. A dependency first defined
//! later isn't in the snapshot at all, so it dangles for an old
//! message and holds for a new one, which is the same honesty the
//! dated popover already gives the definition itself. Legacy
//! unchannelled terms stay in, since page linking is the one surface
//! that still reads them and a verdict about a different term set
//! than the one on screen would call a linked dependency missing;
//! the metric keeps its exact-channel snapshot, so the two can still
//! differ over a legacy term, and that survivor is named rather than
//! settled here.
//!
//! Source links are checked now whatever instant the meanings came
//! from. The message cache is disposable and can't say what it held
//! last month, so a source it dropped reads `inaccessible_source`
//! for an old meaning too, never "deleted" — the address still
//! travels, since the message may well open upstream.
//!
//! No dependency spends a retrieval or a model call here. A press
//! returns the selected term as soon as it's sourced, and checking
//! what its words lean on against the glossary is a bounded in-memory
//! closure ([`crate::glossary_resolver::bounded_closure`]); learning
//! the missing terms is Daily's cycle and the coding agent's job, not
//! a popover's. The cost that does land here is one source check per
//! distinct source in the snapshot, each its own blocking cache read,
//! which the term list didn't pay before — the resolver's snapshot
//! already pays it on every press, and the list is read on a first
//! selection and a panel open rather than per message.

use std::collections::BTreeMap;

use crate::contract::{GlossaryDependencyView, GlossaryGroundingView, GlossarySourceView};
use crate::glossary_dynamic::{normalize, GlossarySource};
use crate::glossary_history::TermHistory;
use crate::glossary_resolver::{Definition, Origin, Status, TermKey};
use crate::state::AppState;

/// The most dependencies one check reads, direct ones first. Twelve
/// is more than a one-line definition usually leans on transitively
/// and small enough that the popover's list stays a list; what the
/// bound leaves is counted as unattempted rather than dropped.
pub const MAX_CHECKED_DEPENDENCIES: usize = 12;

/// One source as the page reads it.
#[must_use]
pub fn source_view(source: &GlossarySource) -> GlossarySourceView {
    match source {
        GlossarySource::Message { href, label, .. } => GlossarySourceView {
            kind: "message".to_owned(),
            href: href.clone(),
            label: label.clone(),
        },
        GlossarySource::Document { key, label, .. } => GlossarySourceView {
            kind: "document".to_owned(),
            href: key.clone(),
            label: label.clone(),
        },
        GlossarySource::Link { href, label } => GlossarySourceView {
            kind: "link".to_owned(),
            href: href.clone(),
            label: label.clone(),
        },
    }
}

fn verdict(status: Status) -> (String, Option<String>) {
    match status {
        Status::Grounded => ("grounded".to_owned(), None),
        Status::Dangling(why) => ("dangling".to_owned(), Some(why.as_str().to_owned())),
        Status::Unattempted(why) => ("unattempted".to_owned(), Some(why.as_str().to_owned())),
        // A snapshot term was never a selection, so this can't arise
        // here; it still travels as a dangling row with its reason
        // rather than as a status the page has no words for.
        Status::Ineligible => ("dangling".to_owned(), Some("ineligible".to_owned())),
    }
}

/// One bounded closure as the page reads it.
fn view(
    definitions: &BTreeMap<TermKey, Definition>,
    root: &str,
    at_ms: Option<i64>,
) -> GlossaryGroundingView {
    let closed =
        crate::glossary_resolver::bounded_closure(definitions, root, MAX_CHECKED_DEPENDENCIES);
    let (status, reason) = verdict(closed.status);
    GlossaryGroundingView {
        status,
        reason,
        dependencies: closed
            .dependencies
            .into_iter()
            .map(|held| {
                let (status, reason) = verdict(held.node.status);
                let definition = held.node.definition.as_ref();
                GlossaryDependencyView {
                    term: held.node.term,
                    status,
                    reason,
                    origin: definition.map(|held| {
                        match held.origin {
                            Origin::Reviewed => "reviewed",
                            Origin::Learned => "dynamic",
                        }
                        .to_owned()
                    }),
                    definition: definition.map(|held| held.definition.clone()),
                    source: definition
                        .and_then(|held| held.source.as_ref())
                        .map(source_view),
                    depth: held.depth,
                }
            })
            .collect(),
        unattempted: closed.unattempted,
        at_ms,
    }
}

/// The definitions the page may gloss with at one instant: reviewed
/// first and winning whole, then each learned history's meaning at
/// that instant (the standing one where no instant is named), with
/// every source checked once.
async fn definitions(
    state: &AppState,
    reviewed: &[crate::glossary::GlossaryEntry],
    histories: &[TermHistory],
    at_ms: Option<i64>,
) -> BTreeMap<TermKey, Definition> {
    let mut out: BTreeMap<TermKey, Definition> = BTreeMap::new();
    for entry in reviewed {
        out.entry(normalize(&entry.term))
            .or_insert_with(|| crate::glossary_resolver::reviewed_definition(entry));
    }
    let mut links: BTreeMap<String, bool> = BTreeMap::new();
    for history in histories {
        if out.contains_key(&history.norm) {
            continue;
        }
        let meaning = match at_ms {
            // Not `meaning_at`, which offers the earliest meaning to
            // a message older than it. That's right for the term a
            // reader tapped and wrong for its dependencies: a term
            // first defined next month defined nothing here.
            Some(at) => history
                .meanings
                .iter()
                .rev()
                .find(|held| held.from_ms.is_none_or(|from| from <= at)),
            None => history.current(),
        };
        let Some(meaning) = meaning else {
            continue;
        };
        let sourced = match &meaning.event.site {
            Some(source) => {
                let key = serde_json::to_string(source).unwrap_or_default();
                match links.get(&key) {
                    Some(held) => *held,
                    None => {
                        let held =
                            crate::glossary_resolver::source_still_links(state, source).await;
                        links.insert(key, held);
                        held
                    }
                }
            }
            None => false,
        };
        out.insert(
            history.norm.clone(),
            Definition {
                term: meaning.event.term.clone(),
                definition: meaning.event.definition.clone(),
                origin: Origin::Learned,
                sourced,
                case_sensitive: meaning.event.case_sensitive,
                source: meaning.event.site.clone(),
                dependencies: meaning.event.dependencies.clone(),
            },
        );
    }
    out
}

/// The reviewer and the histories one channel's page reads.
fn channel_glossary(
    state: &AppState,
    channel: Option<&str>,
) -> (Vec<crate::glossary::GlossaryEntry>, Vec<TermHistory>) {
    let reviewed = crate::glossary_resolver::reviewed_entries(state, channel);
    let histories = channel
        .and_then(|channel| {
            crate::glossary_dynamic::state_dir_of(state.config.storage.path.as_deref())
                .map(|dir| crate::glossary_history::load_history(&dir).for_channel(channel))
        })
        .unwrap_or_default();
    (reviewed, histories)
}

/// Every standing term's verdict, by normalized term, over one
/// snapshot the caller already holds. The term list assembles its
/// rows from these same entries, so the verdict beside a row is
/// about the row rather than about a second read of the store.
pub async fn standing(
    state: &AppState,
    reviewed: &[crate::glossary::GlossaryEntry],
    histories: &[TermHistory],
) -> BTreeMap<TermKey, GlossaryGroundingView> {
    let definitions = definitions(state, reviewed, histories, None).await;
    definitions
        .keys()
        .map(|key| (key.clone(), view(&definitions, key, None)))
        .collect()
}

/// Whether `root`'s dependencies hold in the standing glossary, with
/// `root` itself taken as given.
///
/// A lookup and a reply extraction both end holding a definition the
/// store may not carry yet — a probe files nothing, and an append can
/// fail — so the definition the reader is about to see is the one
/// that gets checked, over the glossary around it.
pub async fn for_definition(
    state: &AppState,
    channel: &str,
    root: Definition,
) -> GlossaryGroundingView {
    let (reviewed, histories) = channel_glossary(state, Some(channel));
    let mut definitions = definitions(state, &reviewed, &histories, None).await;
    let key = normalize(&root.term);
    definitions.insert(key.clone(), root);
    view(&definitions, &key, None)
}

/// Whether one term's dependencies held at one instant, with the term
/// as displayed, or `None` where the channel's glossary has no such
/// term with a meaning to check.
///
/// `at_ms` is the tapped message's instant. Where the message
/// predates the term's first definition, the popover offers that
/// earliest meaning and says so, so the check runs where that meaning
/// began rather than at a date when neither it nor anything it leans
/// on had been defined; the answer names the instant it really used.
/// Reviewed terms stand at every date and keep the instant they were
/// asked about, since their dependencies still move under them.
pub async fn at(
    state: &AppState,
    channel: &str,
    term: &str,
    at_ms: Option<i64>,
) -> Option<(String, GlossaryGroundingView)> {
    let (reviewed, histories) = channel_glossary(state, Some(channel));
    let key = normalize(term);
    let mut checked_at = at_ms;
    let displayed = if let Some(entry) = reviewed.iter().find(|entry| normalize(&entry.term) == key)
    {
        entry.term.clone()
    } else {
        let history = histories.iter().find(|held| held.norm == key)?;
        let meaning = match at_ms {
            Some(at) => {
                let (meaning, fit) = history.meaning_at(at)?;
                if fit == crate::glossary_history::MeaningFit::BeforeFirst {
                    checked_at = meaning.from_ms.or(checked_at);
                }
                meaning
            }
            None => history.current()?,
        };
        meaning.event.term.clone()
    };
    let definitions = definitions(state, &reviewed, &histories, checked_at).await;
    definitions.contains_key(&key).then(|| {
        let grounding = view(&definitions, &key, checked_at);
        (displayed, grounding)
    })
}
