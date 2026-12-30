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
//! being asked about — and discovery and presence are separate
//! questions there. The names a definition's words can mention come
//! from the all-time glossary, while the definitions beside them hold
//! only what stood at that instant. Reviewed entries stand at every
//! date, as they do everywhere else (`#3456`), and a learned term
//! contributes the meaning that stood then, its own dated edges
//! included, because a closure can change when a dependency is
//! redefined even where the definition's words don't. A dependency
//! first defined later is therefore found in the words and found
//! absent, so it dangles for an old message and holds for a new one.
//! This module first claimed that while scanning the dated
//! definitions for mentions, which made the dependency vanish
//! altogether wherever the words were the only edge — the usual case,
//! since reviewed and model-learned definitions carry no explicit
//! edges — and an old message's popover said grounded about a
//! definition naming a term plainly. The fixtures hid it by adding
//! an explicit edge the real paths never file; they're words-only
//! now, reviewed case included. Legacy unchannelled terms stay in,
//! since page linking is the one surface that still reads them and a
//! verdict about a different term set than the one on screen would
//! call a linked dependency missing; the metric keeps its
//! exact-channel snapshot, so the two can still differ over a legacy
//! term, and that survivor is named rather than settled here.
//!
//! Source links are checked now whatever instant the meanings came
//! from. The message cache is disposable and can't say what it held
//! last month, so a source it dropped reads `inaccessible_source`
//! for an old meaning too, never "deleted" — the address still
//! travels, since the message may well open upstream.
//!
//! No dependency spends a retrieval or a model call here. A press
//! returns the selected term as soon as it's sourced, and checking
//! what its words lean on is an in-memory closure over a
//! [`DependencyGraph`]; learning the missing terms is Daily's cycle
//! and the coding agent's job, not a popover's. The dependency bound
//! doesn't bound that work by itself, which is the other half of what
//! the review found: asking the list's 2,000 roots one rescan at a
//! time took about nine seconds on chained definitions, all of it on
//! an async worker, beside a whole-history load that parsed uses
//! nobody here reads and a blocking cache read per distinct source.
//! The list now builds the adjacency once, a single check memoizes
//! only the nodes it visits, the histories come from the events
//! alone, and source checks group by channel into one ids-only query
//! each. What's left is one pass of names against texts, and it runs
//! in blocking tasks: loading and selecting, then the awaited source
//! checks, then the graph and its closures. A blocking task that
//! doesn't finish fails the request, because an empty snapshot would
//! report grounded for everything.

use std::collections::BTreeMap;

use crate::contract::{GlossaryDependencyView, GlossaryGroundingView, GlossarySourceView};
use crate::glossary_dynamic::{normalize, GlossarySource};
use crate::glossary_history::{RetractedName, TermHistory};
use crate::glossary_resolver::{
    Definition, DependencyGraph, Origin, RegisteredName, Status, TermKey,
};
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
fn view(graph: &mut DependencyGraph, root: &str, at_ms: Option<i64>) -> GlossaryGroundingView {
    let closed = graph.bounded_closure(root, MAX_CHECKED_DEPENDENCIES);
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

/// What one instant's check reads: the definitions that stood, beside
/// every name their words can mention.
struct Snapshot {
    definitions: BTreeMap<TermKey, Definition>,
    names: BTreeMap<TermKey, RegisteredName>,
}

impl Snapshot {
    fn graph(self) -> DependencyGraph {
        DependencyGraph::new(self.definitions, self.names)
    }
}

/// Select one instant's snapshot: reviewed first and winning whole,
/// then each learned history's meaning at that instant (the standing
/// one where no instant is named), with the all-time register beside
/// it. Learned definitions come back unsourced whatever they cite,
/// because [`check_sources`] is an awaited phase of its own and this
/// pass is the linear one a blocking task can hold whole.
///
/// The register is what a words-only definition needs. Every reviewed
/// entry registers its name, a learned term that stood registers its
/// dated meaning's spelling and case rule, and one that hadn't
/// arrived yet registers its first meaning's — the meaning that
/// hadn't arrived is the honest one to scan for, and its case rule
/// still decides whether the words mention it at all. A term the
/// histories don't carry at all registers the name its last accepted
/// meaning stood under, where `retracted` holds one: a deletion cleared
/// those meanings at every date, so checking only the histories that
/// survived made a deleted dependency vanish exactly as a later one
/// used to. A proposal-only term still registers nothing, since a
/// proposal isn't a definition and [`at`] already refuses it as a root.
/// Intervals are continuous, so a standing history absent at the date
/// always means its first meaning hadn't started; an undated learned
/// meaning counts as standing, as
/// `TermHistory::meaning_at` offers it for a message at any date, and
/// the popover's own note is where the page says the server can't
/// place it.
fn select(
    reviewed: &[crate::glossary::GlossaryEntry],
    histories: &[TermHistory],
    retracted: &[RetractedName],
    at_ms: Option<i64>,
) -> Snapshot {
    let mut definitions: BTreeMap<TermKey, Definition> = BTreeMap::new();
    let mut names: BTreeMap<TermKey, RegisteredName> = BTreeMap::new();
    for entry in reviewed {
        let key = normalize(&entry.term);
        if definitions.contains_key(&key) {
            continue;
        }
        names.insert(
            key.clone(),
            RegisteredName {
                term: entry.term.clone(),
                case_sensitive: entry.case_sensitive,
            },
        );
        definitions.insert(key, crate::glossary_resolver::reviewed_definition(entry));
    }
    for history in histories {
        // Reviewed wins whole, register included: a learned meaning
        // under a reviewed term contributes neither the definition
        // nor a spelling of its own.
        if definitions.contains_key(&history.norm) {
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
            if let Some(first) = history.meanings.first() {
                names
                    .entry(history.norm.clone())
                    .or_insert_with(|| RegisteredName {
                        term: first.event.term.clone(),
                        case_sensitive: first.event.case_sensitive,
                    });
            }
            continue;
        };
        names.insert(
            history.norm.clone(),
            RegisteredName {
                term: meaning.event.term.clone(),
                case_sensitive: meaning.event.case_sensitive,
            },
        );
        definitions.insert(
            history.norm.clone(),
            Definition {
                term: meaning.event.term.clone(),
                definition: meaning.event.definition.clone(),
                origin: Origin::Learned,
                sourced: false,
                case_sensitive: meaning.event.case_sensitive,
                source: meaning.event.site.clone(),
                dependencies: meaning.event.dependencies.clone(),
            },
        );
    }
    for held in retracted {
        // Reviewed wins whole here too, and a history that survived
        // already registered its own name.
        if definitions.contains_key(&held.norm) {
            continue;
        }
        names
            .entry(held.norm.clone())
            .or_insert_with(|| RegisteredName {
                term: held.term.clone(),
                case_sensitive: held.case_sensitive,
            });
    }
    Snapshot { definitions, names }
}

/// Check every cited source in one batch, and mark what still links.
/// A definition citing nothing stays unsourced, and a reviewed entry
/// cites nothing while standing on its file, so only the definitions
/// carrying a source are asked about.
async fn check_sources(state: &AppState, snapshot: &mut Snapshot) {
    let (keys, sources): (Vec<TermKey>, Vec<GlossarySource>) = snapshot
        .definitions
        .iter()
        .filter_map(|(key, held)| held.source.clone().map(|source| (key.clone(), source)))
        .unzip();
    for (key, held) in keys
        .into_iter()
        .zip(crate::glossary_resolver::sources_still_link(state, &sources).await)
    {
        if let Some(definition) = snapshot.definitions.get_mut(&key) {
            definition.sourced = held;
        }
    }
}

/// The reviewed entries, the histories and the deleted names one
/// channel's page reads. The events
/// alone: grounding never reads a use, and the uses file grows with
/// Daily runs, so loading the whole history here parsed chat volume to
/// answer a tap. The term list still loads the whole history, because
/// its rows carry the uses.
fn channel_glossary(
    state: &AppState,
    channel: Option<&str>,
) -> (
    Vec<crate::glossary::GlossaryEntry>,
    Vec<TermHistory>,
    Vec<RetractedName>,
) {
    let reviewed = crate::glossary_resolver::reviewed_entries(state, channel);
    let (histories, retracted) = channel
        .and_then(|channel| {
            crate::glossary_dynamic::state_dir_of(state.config.storage.path.as_deref()).map(|dir| {
                let history = crate::glossary_history::load_events(&dir);
                (
                    history.for_channel(channel),
                    history.retracted_names(channel),
                )
            })
        })
        .unwrap_or_default();
    (reviewed, histories, retracted)
}

/// Every standing term's verdict, by normalized term, over one
/// snapshot the caller already holds. The term list assembles its rows
/// from these same entries, so the verdict beside a row is about the
/// row rather than about a second read of the store.
///
/// Selection stays on the async worker here and the closures don't.
/// The inputs arrive borrowed, selecting is a linear pass over them,
/// and cloning every history with its uses into a task would cost more
/// than the pass does; the route already loaded those histories in a
/// blocking task of its own. The adjacency is the quadratic part, so
/// that's what moves, built once for every root the list is about to
/// ask about.
///
/// # Errors
///
/// A blocking task that doesn't finish. The caller fails the request
/// rather than serving rows whose verdicts nobody computed.
pub async fn standing(
    state: &AppState,
    reviewed: &[crate::glossary::GlossaryEntry],
    histories: &[TermHistory],
    retracted: &[RetractedName],
) -> Result<BTreeMap<TermKey, GlossaryGroundingView>, tokio::task::JoinError> {
    let mut snapshot = select(reviewed, histories, retracted, None);
    check_sources(state, &mut snapshot).await;
    tokio::task::spawn_blocking(move || {
        let mut graph = snapshot.graph();
        graph.build_adjacency();
        graph
            .definition_keys()
            .into_iter()
            .map(|key| {
                let held = view(&mut graph, &key, None);
                (key, held)
            })
            .collect()
    })
    .await
}

/// Whether `root`'s dependencies hold in the standing glossary, with
/// `root` itself taken as given.
///
/// A lookup and a reply extraction both end holding a definition the
/// store may not carry yet — a probe files nothing, and an append can
/// fail — so the definition the reader is about to see is the one that
/// gets checked, over the glossary around it. The root joins the
/// register as well as the definitions, after the source checks so it
/// stays taken as given: an existing term that mentions a fresh root
/// in its words would otherwise lose the circle back to it, and a
/// cycle the press just closed would read grounded. One root expands
/// at most the bound plus itself, so the walk memoizes what it visits
/// rather than building the whole adjacency.
///
/// # Errors
///
/// A blocking task that doesn't finish.
pub async fn for_definition(
    state: &AppState,
    channel: &str,
    root: Definition,
) -> Result<GlossaryGroundingView, tokio::task::JoinError> {
    let (held_state, held_channel) = (state.clone(), channel.to_owned());
    let mut snapshot = tokio::task::spawn_blocking(move || {
        let (reviewed, histories, retracted) = channel_glossary(&held_state, Some(&held_channel));
        select(&reviewed, &histories, &retracted, None)
    })
    .await?;
    check_sources(state, &mut snapshot).await;
    let key = normalize(&root.term);
    snapshot.names.insert(
        key.clone(),
        RegisteredName {
            term: root.term.clone(),
            case_sensitive: root.case_sensitive,
        },
    );
    snapshot.definitions.insert(key.clone(), root);
    tokio::task::spawn_blocking(move || view(&mut snapshot.graph(), &key, None)).await
}

/// Whether one term's dependencies held at one instant, with the term
/// as displayed, or `None` where the channel's glossary has no such
/// term with a meaning to check.
///
/// `at_ms` is the tapped message's instant. Where the message predates
/// the term's first definition, the popover offers that earliest
/// meaning and says so, so the check runs where that meaning began
/// rather than at a date when neither it nor anything it leans on had
/// been defined; the answer names the instant it really used, and a
/// dependency arriving after that clamped instant still dangles,
/// because the register knows its name either way. Reviewed terms
/// stand at every date and keep the instant they were asked about,
/// since their dependencies still move under them.
///
/// # Errors
///
/// A blocking task that doesn't finish.
pub async fn at(
    state: &AppState,
    channel: &str,
    term: &str,
    at_ms: Option<i64>,
) -> Result<Option<(String, GlossaryGroundingView)>, tokio::task::JoinError> {
    let key = normalize(term);
    let (held_state, held_channel, held_key) = (state.clone(), channel.to_owned(), key.clone());
    // Loading, deciding which meaning the reader is looking at, and
    // selecting that instant's snapshot are one blocking phase. A term
    // the glossary doesn't hold stops there, so a 404 pays for no
    // source check and no graph.
    let selected = tokio::task::spawn_blocking(move || {
        let (reviewed, histories, retracted) = channel_glossary(&held_state, Some(&held_channel));
        let mut checked_at = at_ms;
        let displayed = if let Some(entry) = reviewed
            .iter()
            .find(|entry| normalize(&entry.term) == held_key)
        {
            entry.term.clone()
        } else {
            let history = histories.iter().find(|held| held.norm == held_key)?;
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
        Some((
            displayed,
            checked_at,
            select(&reviewed, &histories, &retracted, checked_at),
        ))
    })
    .await?;
    let Some((displayed, checked_at, mut snapshot)) = selected else {
        return Ok(None);
    };
    check_sources(state, &mut snapshot).await;
    tokio::task::spawn_blocking(move || {
        let mut graph = snapshot.graph();
        graph
            .holds(&key)
            .then(|| (displayed, view(&mut graph, &key, checked_at)))
    })
    .await
}
