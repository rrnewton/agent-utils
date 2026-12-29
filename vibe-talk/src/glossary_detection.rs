//! Detecting a stale gloss, without deciding anything (`#3456`).
//!
//! An automatic redefinition is a wrong gloss with a timestamp, so this
//! module only proposes. It reads lookups the replay tool re-ran
//! against a local server ([`crate::wtf_replay`]) beside the standing
//! meanings, and it names the signal behind every proposal, strongest
//! first: a later source that explicitly defines the term and
//! disagrees, the document that defined it now defining it
//! differently, usage that no longer fits, and readers who keep
//! pressing WTF? on it. Precision matters more than recall here, so
//! the two weak signals only propose together, and a different
//! document with no date proposes nothing at all — a fetched document
//! carries no date this server may claim, and calling it a later
//! definition site would be guessing.
//!
//! Nothing on the server calls this. Detection is off in the only way
//! that can't drift, which is that the replay tool is its one caller
//! and writing a proposal into a store takes an explicit flag there.
//! It stays that way until an operator has measured it on real
//! lookup-log misses with labels, because the synthetic fixtures below
//! prove the rules do what they say and nothing about how often a real
//! channel's presses mean a term moved.
//!
//! Two limits are structural and worth stating beside any measurement.
//! A lookup short-circuits a reviewed term at the start of a selection
//! even under a probe, so replayed misses say almost nothing about
//! reviewed terms; and a miss is usually a term with no standing
//! meaning at all, so the eligible set — replayed terms the glossary
//! already defines in that channel — is the denominator that matters,
//! never the whole log.
//!
//! A proposal always belongs to the channel whose presses produced the
//! evidence, even where the standing gloss is a legacy unchannelled
//! one. One channel's usage doesn't redefine a term for every other
//! channel, and acceptance says exactly that much: it files a scoped
//! meaning that takes the term whole there, while the rest keep
//! reading the legacy gloss. The scorer counts in the same units, one
//! judgement per channel and term, so a proposal can't be a false
//! positive in a channel that never pressed anything.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::glossary_dynamic::{normalize, GlossarySource};
use crate::glossary_history::{
    instant_ms, same_definition, Citation, History, ProposalEvent, ProposalSignal,
};
use crate::glossary_lookup_log::LoggedSource;

/// One lookup as the replay tool re-ran it, with how often the log
/// held it. The presses count readers and Daily together, since both
/// write the same log and neither is labelled there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayedLookup {
    /// Channel the lookup was pressed in.
    pub channel: String,
    /// The selected words.
    pub selected: String,
    /// The term the replay answered with, where it answered one.
    pub term: Option<String>,
    /// The replay's outcome (`found`, `miss_usage_only`, …).
    pub outcome: String,
    /// The definition the replay produced, where it produced one. A
    /// usage-only miss carries the model's coinage here, which is
    /// evidence usage moved and never a meaning to accept.
    pub definition: Option<String>,
    /// The definition site a found lookup rests on.
    pub source: Option<LoggedSource>,
    /// How many times the log held this selection in this channel.
    pub presses: usize,
    /// The latest press, in Unix milliseconds.
    pub latest_press_ms: Option<i64>,
}

/// One replayed term detection could judge: the glossary already
/// defined it in that channel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Eligible {
    /// The channel.
    pub channel: String,
    /// The term as the standing meaning displays it.
    pub term: String,
}

/// What detection found in one replay.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Detection {
    /// Replayed terms with a standing meaning, the honest denominator.
    pub eligible: Vec<Eligible>,
    /// Proposals, in eligible order.
    pub proposals: Vec<ProposalEvent>,
}

/// A person's label for one replayed term.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Label {
    /// The channel.
    pub channel: String,
    /// The term.
    pub term: String,
    /// Whether the term really had been redefined.
    pub redefinition: bool,
}

/// Detection measured against labels.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DetectionScore {
    /// Replayed terms with a standing meaning.
    pub eligible: usize,
    /// Proposals made.
    pub proposals: usize,
    /// Eligible terms somebody labelled.
    pub labelled: usize,
    /// Labelled proposals that were real redefinitions.
    pub true_positives: usize,
    /// Labelled proposals that weren't.
    pub false_positives: usize,
    /// Real redefinitions among the labelled that got no proposal.
    pub false_negatives: usize,
    /// Proposals nobody labelled, which no rate below counts.
    pub unlabelled_proposals: usize,
    /// True over labelled proposals; absent where nobody labelled one,
    /// because an unmeasured detector has no precision to report.
    pub precision: Option<f64>,
    /// True over real redefinitions among the labelled.
    pub recall: Option<f64>,
}

fn site_of(source: &LoggedSource) -> Option<GlossarySource> {
    match source.kind.as_str() {
        "message" if !source.channel.is_empty() && !source.id.is_empty() => {
            Some(GlossarySource::Message {
                channel: source.channel.clone(),
                message: source.id.clone(),
                href: source.href.clone(),
                label: if source.label.is_empty() {
                    "message".to_owned()
                } else {
                    source.label.clone()
                },
            })
        }
        "document" if !source.id.is_empty() => Some(GlossarySource::Document {
            key: source.id.clone(),
            heading: None,
            href: source.id.clone(),
            label: if source.label.is_empty() {
                "document".to_owned()
            } else {
                source.label.clone()
            },
        }),
        _ => None,
    }
}

fn same_site(a: Option<&GlossarySource>, b: Option<&GlossarySource>) -> bool {
    match (a, b) {
        (
            Some(GlossarySource::Message {
                message: a,
                channel: ac,
                ..
            }),
            Some(GlossarySource::Message {
                message: b,
                channel: bc,
                ..
            }),
        ) => a == b && ac == bc,
        (
            Some(GlossarySource::Document { key: a, .. }),
            Some(GlossarySource::Document { key: b, .. }),
        ) => a == b,
        (
            Some(GlossarySource::Link { href: a, .. }),
            Some(GlossarySource::Link { href: b, .. }),
        ) => a == b,
        _ => false,
    }
}

/// Propose redefinitions from replayed lookups. `recorded` is the
/// instant the proposals are made, which a plan change with no date of
/// its own is bounded by. `reviewed` holds the normalized terms a
/// person reviewed, from the files the operator named: the store
/// doesn't know a channel's reviewed file, so a proposal for one of
/// those terms needs a person, and naming no file is the operator
/// saying the replay's channels review nothing.
#[must_use]
pub fn detect(
    history: &History,
    lookups: &[ReplayedLookup],
    recorded: &str,
    reviewed: &BTreeSet<String>,
) -> Detection {
    // One judgement per channel and term, however many selections
    // named it, with the signals combined.
    let mut grouped: BTreeMap<(String, String), Vec<&ReplayedLookup>> = BTreeMap::new();
    let mut order: Vec<(String, String)> = Vec::new();
    for lookup in lookups {
        let norm = normalize(lookup.term.as_deref().unwrap_or(&lookup.selected));
        let key = (lookup.channel.clone(), norm);
        if !grouped.contains_key(&key) {
            order.push(key.clone());
        }
        grouped.entry(key).or_default().push(lookup);
    }
    let mut out = Detection::default();
    let mut channels: BTreeMap<String, Vec<crate::glossary_history::TermHistory>> = BTreeMap::new();
    for (channel, norm) in order {
        let terms = channels
            .entry(channel.clone())
            .or_insert_with(|| history.for_channel(&channel));
        let Some(term) = terms.iter().find(|term| term.norm == norm) else {
            continue;
        };
        let Some(standing) = term.current() else {
            continue;
        };
        out.eligible.push(Eligible {
            channel: channel.clone(),
            term: term.term.clone(),
        });
        let held = &grouped[&(channel.clone(), norm.clone())];
        let mut signals: Vec<ProposalSignal> = Vec::new();
        let mut citations: Vec<Citation> = Vec::new();
        let mut definition: Option<String> = None;
        let mut site: Option<GlossarySource> = None;
        let mut effective_ms: Option<i64> = None;
        let mut start_known = false;
        let mut later_ms: Option<i64> = None;
        let mut note = |signal: ProposalSignal, citation: Citation| {
            if !signals.contains(&signal) {
                signals.push(signal);
            }
            if !citations.contains(&citation) {
                citations.push(citation);
            }
        };
        for lookup in held {
            let disagrees = lookup
                .definition
                .as_deref()
                .is_some_and(|held| !same_definition(held, &standing.event.definition));
            if lookup.outcome == "found" && disagrees {
                if let Some(source) = &lookup.source {
                    let found_site = site_of(source);
                    let plan_changed =
                        matches!(
                            (&standing.event.site, &found_site),
                            (
                                Some(GlossarySource::Document { .. }),
                                Some(GlossarySource::Document { .. })
                            )
                        ) && same_site(standing.event.site.as_ref(), found_site.as_ref());
                    let later = source
                        .at_ms
                        .is_some_and(|at| standing.from_ms.is_none_or(|from| at > from))
                        && !same_site(standing.event.site.as_ref(), found_site.as_ref());
                    if later || plan_changed {
                        // The strongest sourced meaning wins the
                        // proposal's definition; a plan change beside a
                        // later site stays a citation. Among later sites
                        // the latest by its own date wins, not whichever
                        // the report happened to list last, since a replay
                        // orders lookups by the log rather than by the
                        // messages they cite. Sites at one instant keep
                        // the first, and every site stays a citation
                        // either way.
                        let take = if later {
                            source
                                .at_ms
                                .is_some_and(|at| later_ms.is_none_or(|held| at > held))
                        } else {
                            definition.is_none()
                        };
                        if take {
                            if later {
                                later_ms = source.at_ms;
                            }
                            definition.clone_from(&lookup.definition);
                            site = found_site.clone();
                            effective_ms = if later {
                                source.at_ms
                            } else {
                                instant_ms(recorded)
                            };
                            start_known = later;
                        }
                        note(
                            if later {
                                ProposalSignal::ExplicitLaterSite
                            } else {
                                ProposalSignal::DefiningPlanChanged
                            },
                            Citation {
                                label: if source.label.is_empty() {
                                    source.kind.clone()
                                } else {
                                    source.label.clone()
                                },
                                source: found_site,
                                at_ms: source.at_ms,
                            },
                        );
                        continue;
                    }
                }
            }
            if lookup.outcome == "miss_usage_only" && disagrees {
                note(
                    ProposalSignal::UsageMoved,
                    Citation {
                        label: format!("usage of {:?} no longer fits the gloss", term.term),
                        source: None,
                        at_ms: lookup.latest_press_ms,
                    },
                );
            }
        }
        let presses: usize = held.iter().map(|lookup| lookup.presses).sum();
        let latest = held
            .iter()
            .filter_map(|lookup| lookup.latest_press_ms)
            .max();
        let standing_recorded = instant_ms(&standing.event.recorded);
        if presses >= 2
            && match (latest, standing_recorded) {
                (Some(latest), Some(recorded_at)) => latest > recorded_at,
                _ => true,
            }
        {
            note(
                ProposalSignal::StalePress,
                Citation {
                    label: format!("{presses} presses or recurrences in the lookup log"),
                    source: None,
                    at_ms: latest,
                },
            );
        }
        signals.sort();
        // Precision first: a sourced disagreement proposes alone,
        // while usage moving and repeated presses only propose
        // together, since either one alone is an ordinary busy week.
        let sourced = signals.iter().any(|signal| {
            matches!(
                signal,
                ProposalSignal::ExplicitLaterSite | ProposalSignal::DefiningPlanChanged
            )
        });
        let weak = signals.contains(&ProposalSignal::UsageMoved)
            && signals.contains(&ProposalSignal::StalePress);
        if !sourced && !weak {
            continue;
        }
        if !sourced {
            // The model's usage coinage isn't a meaning anybody may
            // accept, so it doesn't travel as one.
            definition = None;
            site = None;
            effective_ms = instant_ms(recorded);
            start_known = false;
        }
        let mut proposal = ProposalEvent {
            id: String::new(),
            term: term.term.clone(),
            norm: norm.clone(),
            // The evidence's channel, never the standing gloss's
            // scope: a legacy term judged in two channels is two
            // judgements, and accepting one redefines that channel
            // alone. `supersedes` still names the legacy meaning it
            // was judged against, which the decision checks in the
            // same channel view.
            channel: Some(channel.clone()),
            definition,
            site,
            author: "detection".to_owned(),
            recorded: recorded.to_owned(),
            effective_ms,
            effective_date: None,
            start_known,
            verified_on: None,
            supersedes: Some(standing.event.id.clone()),
            dependencies: Vec::new(),
            case_sensitive: standing.event.case_sensitive,
            signals,
            citations,
            requires_person: reviewed.contains(&norm),
        };
        proposal.seal();
        out.proposals.push(proposal);
    }
    out
}

/// Measure one detection against a person's labels. Labels for terms
/// detection couldn't judge are ignored rather than counted, and an
/// unlabelled proposal joins no rate.
///
/// Everything counts per channel and term, and the unlabelled count
/// comes from the proposals themselves rather than from subtracting
/// rates off a total. A legacy-scoped proposal used to match every
/// channel here, so one proposal judged in two channels made that
/// subtraction go negative — a panic in a debug build and an enormous
/// unlabelled count in a release one, from the tool standing between
/// detection and anybody turning it on. Such a proposal now matches
/// no channel's label and counts once, unlabelled, which is what it
/// is; detection doesn't make one any more either.
#[must_use]
pub fn evaluate(detection: &Detection, labels: &[Label]) -> DetectionScore {
    let label_of = |channel: &str, norm: &str| {
        labels
            .iter()
            .find(|label| label.channel == channel && normalize(&label.term) == norm)
            .map(|label| label.redefinition)
    };
    // One judgement per channel and term, however the detection was
    // assembled.
    let mut eligible: Vec<(String, String)> = Vec::new();
    for held in &detection.eligible {
        let key = (held.channel.clone(), normalize(&held.term));
        if !eligible.contains(&key) {
            eligible.push(key);
        }
    }
    let proposed = |channel: &str, norm: &str| {
        detection
            .proposals
            .iter()
            .any(|proposal| proposal.channel.as_deref() == Some(channel) && proposal.norm == norm)
    };
    let mut score = DetectionScore {
        eligible: eligible.len(),
        proposals: detection.proposals.len(),
        ..DetectionScore::default()
    };
    let mut labelled: Vec<&(String, String)> = Vec::new();
    for key in &eligible {
        let Some(real) = label_of(&key.0, &key.1) else {
            continue;
        };
        labelled.push(key);
        score.labelled += 1;
        match (proposed(&key.0, &key.1), real) {
            (true, true) => score.true_positives += 1,
            (true, false) => score.false_positives += 1,
            (false, true) => score.false_negatives += 1,
            (false, false) => {}
        }
    }
    score.unlabelled_proposals = detection
        .proposals
        .iter()
        .filter(|proposal| {
            !labelled.iter().any(|(channel, norm)| {
                proposal.channel.as_deref() == Some(channel.as_str()) && &proposal.norm == norm
            })
        })
        .count();
    let labelled_proposals = score.true_positives + score.false_positives;
    score.precision =
        (labelled_proposals > 0).then(|| score.true_positives as f64 / labelled_proposals as f64);
    let real = score.true_positives + score.false_negatives;
    score.recall = (real > 0).then(|| score.true_positives as f64 / real as f64);
    score
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glossary_dynamic::{glossary_path, DynamicEntry};
    use crate::glossary_history::{append_definition, load_history};

    fn ms(value: &str) -> i64 {
        instant_ms(value).unwrap()
    }

    fn store() -> (crate::testing::TempDir, History) {
        let dir = crate::testing::TempDir::new("detection");
        let path = glossary_path(dir.path());
        let row = |term: &str, definition: &str, source: GlossarySource| DynamicEntry {
            v: 1,
            term: term.to_owned(),
            norm: normalize(term),
            definition: definition.to_owned(),
            source: Some(source),
            model: "coding-agent".to_owned(),
            created: "2026-01-10T00:00:00Z".to_owned(),
            deleted: false,
            case_sensitive: false,
            channel: Some("c1".to_owned()),
            dependencies: Vec::new(),
            defined_on: None,
            verified_on: None,
        };
        append_definition(
            &path,
            &row(
                "moonbase",
                "the nightly sweep",
                GlossarySource::Message {
                    channel: "c1".to_owned(),
                    message: "10".to_owned(),
                    href: "?m=10".to_owned(),
                    label: "message 10".to_owned(),
                },
            ),
            Some(ms("2026-01-10T00:00:00Z")),
            None,
        )
        .unwrap();
        append_definition(
            &path,
            &row(
                "zephyr",
                "the runner cache",
                GlossarySource::Document {
                    key: "paste:plan".to_owned(),
                    heading: Some("Caches".to_owned()),
                    href: "paste:plan".to_owned(),
                    label: "the plan".to_owned(),
                },
            ),
            None,
            None,
        )
        .unwrap();
        append_definition(
            &path,
            &row(
                "quiesce",
                "waiting for the writer",
                GlossarySource::Message {
                    channel: "c1".to_owned(),
                    message: "11".to_owned(),
                    href: "?m=11".to_owned(),
                    label: "message 11".to_owned(),
                },
            ),
            Some(ms("2026-01-10T00:00:00Z")),
            None,
        )
        .unwrap();
        let history = load_history(dir.path());
        (dir, history)
    }

    fn lookup(term: &str, outcome: &str, definition: Option<&str>) -> ReplayedLookup {
        ReplayedLookup {
            channel: "c1".to_owned(),
            selected: term.to_owned(),
            term: Some(term.to_owned()),
            outcome: outcome.to_owned(),
            definition: definition.map(str::to_owned),
            source: None,
            presses: 1,
            latest_press_ms: Some(ms("2026-03-01T00:00:00Z")),
        }
    }

    fn message_source(id: &str, at: &str) -> LoggedSource {
        LoggedSource {
            kind: "message".to_owned(),
            id: id.to_owned(),
            channel: "c1".to_owned(),
            href: format!("?c=c1&v=all&m=discord:c1:{id}"),
            label: format!("message {id}"),
            at_ms: Some(ms(at)),
        }
    }

    #[test]
    fn signals_rank_and_weak_ones_only_propose_together() {
        let (_dir, history) = store();
        let mut later = lookup("moonbase", "found", Some("the crew that runs the sweep"));
        later.source = Some(message_source("30", "2026-02-20T00:00:00Z"));
        later.presses = 3;
        let mut plan = lookup(
            "zephyr",
            "found",
            Some("the shared runner cache for every lane"),
        );
        plan.source = Some(LoggedSource {
            kind: "document".to_owned(),
            id: "paste:plan".to_owned(),
            label: "the plan".to_owned(),
            ..LoggedSource::default()
        });
        // Usage moving alone is an ordinary busy week.
        let usage = lookup("quiesce", "miss_usage_only", Some("draining the queue"));
        let unknown = lookup("mystery", "miss_no_evidence", None);
        let detection = detect(
            &history,
            &[later, plan, usage.clone(), unknown],
            "2026-03-02T00:00:00Z",
            &BTreeSet::new(),
        );
        assert_eq!(
            detection.eligible.len(),
            3,
            "a term nobody defined isn't eligible"
        );
        assert_eq!(detection.proposals.len(), 2);
        let moonbase = &detection.proposals[0];
        assert_eq!(
            moonbase.signals,
            [
                ProposalSignal::ExplicitLaterSite,
                ProposalSignal::StalePress
            ]
        );
        assert_eq!(
            moonbase.definition.as_deref(),
            Some("the crew that runs the sweep")
        );
        assert_eq!(moonbase.effective_ms, Some(ms("2026-02-20T00:00:00Z")));
        assert!(moonbase.start_known);
        assert_eq!(moonbase.citations.len(), 2);
        let zephyr = &detection.proposals[1];
        assert_eq!(zephyr.signals, [ProposalSignal::DefiningPlanChanged]);
        assert!(!zephyr.start_known, "a document carries no date to claim");

        // The same usage under repeated presses proposes, without the
        // model's coinage travelling as a meaning to accept.
        let mut pressed = usage;
        pressed.presses = 4;
        let detection = detect(
            &history,
            &[pressed],
            "2026-03-02T00:00:00Z",
            &BTreeSet::new(),
        );
        assert_eq!(detection.proposals.len(), 1);
        assert_eq!(
            detection.proposals[0].signals,
            [ProposalSignal::UsageMoved, ProposalSignal::StalePress]
        );
        assert_eq!(detection.proposals[0].definition, None);
    }

    #[test]
    fn an_older_site_a_restatement_and_an_undated_document_propose_nothing() {
        let (_dir, history) = store();
        let mut older = lookup("moonbase", "found", Some("the crew that runs the sweep"));
        older.source = Some(message_source("5", "2026-01-01T00:00:00Z"));
        let mut same = lookup("moonbase", "found", Some("The nightly sweep."));
        same.source = Some(message_source("30", "2026-02-20T00:00:00Z"));
        // A different document disagrees, but nothing dates it, so it
        // isn't a later definition site however confident it sounds.
        let mut undated = lookup("zephyr", "found", Some("a cache for something else"));
        undated.source = Some(LoggedSource {
            kind: "document".to_owned(),
            id: "paste:other".to_owned(),
            ..LoggedSource::default()
        });
        // Presses before the standing meaning was recorded aren't stale.
        let mut early = lookup("quiesce", "miss_usage_only", Some("draining the queue"));
        early.presses = 5;
        early.latest_press_ms = Some(ms("2026-01-05T00:00:00Z"));
        let detection = detect(
            &history,
            &[older, same, undated, early],
            "2026-03-02T00:00:00Z",
            &BTreeSet::new(),
        );
        assert_eq!(detection.eligible.len(), 3);
        assert!(detection.proposals.is_empty(), "{:?}", detection.proposals);
    }

    #[test]
    fn a_reviewed_term_needs_a_person_and_labels_decide_the_rates() {
        let (_dir, history) = store();
        let mut later = lookup("moonbase", "found", Some("the crew that runs the sweep"));
        later.source = Some(message_source("30", "2026-02-20T00:00:00Z"));
        let mut plan = lookup("zephyr", "found", Some("the shared runner cache"));
        plan.source = Some(LoggedSource {
            kind: "document".to_owned(),
            id: "paste:plan".to_owned(),
            ..LoggedSource::default()
        });
        let quiet = lookup("quiesce", "learned_hit", Some("waiting for the writer"));
        let detection = detect(
            &history,
            &[later, plan, quiet],
            "2026-03-02T00:00:00Z",
            &BTreeSet::from(["moonbase".to_owned()]),
        );
        assert!(detection.proposals[0].requires_person);
        // No labels, no precision: an unmeasured detector says so.
        let score = evaluate(&detection, &[]);
        assert_eq!(score.precision, None);
        assert_eq!(score.recall, None);
        assert_eq!(score.unlabelled_proposals, 2);
        let labels = vec![
            Label {
                channel: "c1".to_owned(),
                term: "moonbase".to_owned(),
                redefinition: true,
            },
            Label {
                channel: "c1".to_owned(),
                term: "quiesce".to_owned(),
                redefinition: true,
            },
            // A label for a term detection couldn't judge counts nowhere.
            Label {
                channel: "c1".to_owned(),
                term: "mystery".to_owned(),
                redefinition: true,
            },
        ];
        let score = evaluate(&detection, &labels);
        assert_eq!((score.eligible, score.labelled), (3, 2));
        assert_eq!(
            (
                score.true_positives,
                score.false_positives,
                score.false_negatives
            ),
            (1, 0, 1)
        );
        assert_eq!(score.unlabelled_proposals, 1);
        assert_eq!(score.precision, Some(1.0));
        assert_eq!(score.recall, Some(0.5));
    }
    #[test]
    fn a_legacy_term_judged_in_two_channels_counts_once_in_each() {
        // The scorer used to treat a legacy-scoped proposal as matching
        // every channel, so one proposal became a false positive twice
        // and the unlabelled count went negative. Detection also let
        // one channel's presses propose a redefinition every channel
        // would read.
        let (dir, _) = store();
        let legacy = DynamicEntry {
            v: 1,
            term: "harbor".to_owned(),
            norm: normalize("harbor"),
            definition: "the queue a lane waits in".to_owned(),
            source: Some(GlossarySource::Message {
                channel: "c1".to_owned(),
                message: "5".to_owned(),
                href: "?m=5".to_owned(),
                label: "message 5".to_owned(),
            }),
            model: "coding-agent".to_owned(),
            created: "2026-01-01T00:00:00Z".to_owned(),
            deleted: false,
            case_sensitive: false,
            channel: None,
            dependencies: Vec::new(),
            defined_on: None,
            verified_on: None,
        };
        append_definition(
            &glossary_path(dir.path()),
            &legacy,
            Some(ms("2026-01-01T00:00:00Z")),
            None,
        )
        .unwrap();
        let history = load_history(dir.path());
        let mut later = lookup("harbor", "found", Some("the crew that staffs the queue"));
        later.source = Some(message_source("30", "2026-02-20T00:00:00Z"));
        // Judged in c2 too, where nothing disagreed.
        let mut quiet = lookup("harbor", "learned_hit", Some("the queue a lane waits in"));
        quiet.channel = "c2".to_owned();
        let labels = vec![
            Label {
                channel: "c1".to_owned(),
                term: "harbor".to_owned(),
                redefinition: false,
            },
            Label {
                channel: "c2".to_owned(),
                term: "harbor".to_owned(),
                redefinition: false,
            },
        ];
        let detection = detect(
            &history,
            &[later.clone(), quiet],
            "2026-03-02T00:00:00Z",
            &BTreeSet::new(),
        );
        assert_eq!(detection.eligible.len(), 2);
        assert_eq!(detection.proposals.len(), 1);
        assert_eq!(
            detection.proposals[0].channel.as_deref(),
            Some("c1"),
            "the evidence's channel, not the legacy scope"
        );
        let score = evaluate(&detection, &labels);
        assert_eq!(
            (score.false_positives, score.unlabelled_proposals),
            (1, 0),
            "{score:?}"
        );
        assert_eq!(score.precision, Some(0.0));

        // Evidence in both channels is two judgements, each with its
        // own proposal to decide.
        let mut elsewhere = later;
        elsewhere.channel = "c2".to_owned();
        elsewhere.source = Some(LoggedSource {
            channel: "c2".to_owned(),
            ..message_source("31", "2026-02-21T00:00:00Z")
        });
        let mut first = lookup("harbor", "found", Some("the crew that staffs the queue"));
        first.source = Some(message_source("30", "2026-02-20T00:00:00Z"));
        let detection = detect(
            &history,
            &[first, elsewhere],
            "2026-03-02T00:00:00Z",
            &BTreeSet::new(),
        );
        assert_eq!(detection.proposals.len(), 2);
        assert_ne!(detection.proposals[0].id, detection.proposals[1].id);
        let score = evaluate(&detection, &labels);
        assert_eq!((score.false_positives, score.unlabelled_proposals), (2, 0));

        // A legacy-scoped proposal an older detection left in a report
        // matches no channel's label and still can't underflow.
        let mut old = detection.clone();
        old.proposals.truncate(1);
        old.proposals[0].channel = None;
        let score = evaluate(&old, &labels);
        assert_eq!(
            (score.false_positives, score.unlabelled_proposals),
            (0, 1),
            "{score:?}"
        );
    }

    /// A replay orders lookups by the log, not by the messages they cite,
    /// so two later sites in reverse report order are the ordinary case
    /// rather than a contrived one. Both stay citations.
    #[test]
    fn the_latest_later_site_by_date_wins_whatever_the_report_order() {
        let (_dir, history) = store();
        let mut latest = lookup("moonbase", "found", Some("the crew that runs the sweep"));
        latest.source = Some(message_source("40", "2026-03-01T00:00:00Z"));
        let mut earlier = lookup("moonbase", "found", Some("the sweep's own crew"));
        earlier.source = Some(message_source("30", "2026-02-20T00:00:00Z"));
        for held in [vec![latest.clone(), earlier.clone()], vec![earlier, latest]] {
            let detection = detect(&history, &held, "2026-03-02T00:00:00Z", &BTreeSet::new());
            assert_eq!(detection.proposals.len(), 1, "{detection:?}");
            let proposal = &detection.proposals[0];
            assert_eq!(
                proposal.definition.as_deref(),
                Some("the crew that runs the sweep")
            );
            assert_eq!(proposal.effective_ms, Some(ms("2026-03-01T00:00:00Z")));
            assert!(matches!(
                &proposal.site,
                Some(GlossarySource::Message { message, .. }) if message == "40"
            ));
            // Both sites, beside the repeated presses they came with.
            assert_eq!(proposal.citations.len(), 3, "a site lost its citation");
        }
    }
}
