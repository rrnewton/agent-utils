//! Reference shapes in the bodies a summary was shown (`#3463`).
//!
//! The metric used to call acronyms, labels, direct references and
//! deictic references unmeasured, because no extractor found them and
//! a count nobody had checked would have been a guess with a number
//! on it. This module is the extractor, and its claim is deliberately
//! narrower than the classes' names suggest. It counts explicit
//! shapes in prose — an unregistered acronym or label, an address or
//! a bare issue reference, a closed list of phrases that point at
//! something outside themselves — and it says nothing about what any
//! of them means. A label shape isn't internal pidgin until somebody
//! defines it, a bare `#3463` may or may not resolve through a
//! deployment's own rules, and "the above" doesn't name its
//! antecedent just because code found the words. Those remainders
//! stay in the record's `not_measured` list by name.
//!
//! The fixtures below are where the shapes earn their place. Each
//! class carries labelled chat lines with ordinary words beside the
//! real thing, and the scorer counts false positives and misses
//! rather than only hits, so a rule that gets noisier turns a test
//! red instead of quietly inflating a daily count. That's fixture
//! precision, though, and the distinction matters as much here as it
//! does for stale-gloss detection: synthetic lines prove the rules do
//! what they say, while how often a real channel's caps words are
//! labels stays unmeasured until an operator labels real days. On
//! the fixtures as they stand, labels read 73 hits with 2 false
//! positives and 7 misses, linked references 8 with none of either,
//! bare references 9 with a bus route invented, and deictic phrases
//! 19 with a grammar example invented. Mixed-case names, spelled
//! numbers, plurals, decimals and a shouted line's acronym are the
//! label misses, and they're priced in the test rather than chased
//! with rules that would invent ordinary words. The
//! record names that too, and the shapes don't join the candidate
//! denominator, spend a learning budget, or ask a coding agent
//! anything. Counting is the whole of it for now.
//!
//! Code and channel markup aren't prose. Fences, inline code and
//! `<#C…>` references wear the hashtag parser's own mask, so a URL in
//! an example and a `#123` in a snippet don't read as references the
//! channel made, and both modules keep one idea of what code is.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::glossary_dynamic::normalize;

/// The reference extractor a record's counts came from. A shape rule
/// that changes the counts moves this and the metric's series with
/// it, since an aggregate sums one series and mustn't pool two ideas
/// of what a label is.
pub const REFERENCE_EXTRACTOR: &str = "shown-reference-shapes/v1";

/// Every shape one set of shown bodies held, occurrences in the order
/// they stood. The metric stores counts alone; the names exist so the
/// fixtures can judge the extractor occurrence by occurrence.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReferenceShapes {
    /// Acronyms, ordinal labels and hashtags nobody registered or
    /// reported unknown, canonicalised (`CI`, `Row 7`, `#kvm`).
    pub labels: Vec<String>,
    /// Addresses the text carried whole.
    pub linked: Vec<String>,
    /// Issue and short references with no address in the shown text.
    pub bare: Vec<String>,
    /// Closed-list phrases that point outside themselves.
    pub deictic: Vec<String>,
}

/// Reference shapes as a record and an aggregate carry them: distinct
/// shapes beside occurrences, and no names at all. A URL can hold
/// whatever its author pasted, so the private record gets the same
/// counts the export does rather than a second, richer copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceCounts {
    /// Distinct unregistered label shapes.
    pub labels: usize,
    /// Their occurrences in the shown bodies.
    pub label_occurrences: usize,
    /// Distinct addresses carried whole.
    pub linked_references: usize,
    /// Their occurrences.
    pub linked_occurrences: usize,
    /// Distinct bare issue and short references.
    pub bare_references: usize,
    /// Their occurrences.
    pub bare_occurrences: usize,
    /// Distinct explicit deictic phrases.
    pub deictic_phrases: usize,
    /// Their occurrences.
    pub deictic_occurrences: usize,
}

impl ReferenceShapes {
    /// The counts a record stores.
    #[must_use]
    pub fn counts(&self) -> ReferenceCounts {
        let distinct = |shapes: &[String]| {
            shapes
                .iter()
                .map(|shape| normalize(shape))
                .collect::<BTreeSet<_>>()
                .len()
        };
        ReferenceCounts {
            labels: distinct(&self.labels),
            label_occurrences: self.labels.len(),
            linked_references: distinct(&self.linked),
            linked_occurrences: self.linked.len(),
            bare_references: distinct(&self.bare),
            bare_occurrences: self.bare.len(),
            deictic_phrases: distinct(&self.deictic),
            deictic_occurrences: self.deictic.len(),
        }
    }
}

impl ReferenceCounts {
    /// Add another record's counts. Distinct counts sum as
    /// record-distinct, exactly as candidates do: an aggregate holds
    /// no names, so it can't claim a week used fewer labels than its
    /// days did between them.
    pub fn add(&mut self, other: Self) {
        self.labels += other.labels;
        self.label_occurrences += other.label_occurrences;
        self.linked_references += other.linked_references;
        self.linked_occurrences += other.linked_occurrences;
        self.bare_references += other.bare_references;
        self.bare_occurrences += other.bare_occurrences;
        self.deictic_phrases += other.deictic_phrases;
        self.deictic_occurrences += other.deictic_occurrences;
    }
}

/// Phrases that can't stand without something outside themselves.
/// Ordinary pronouns and demonstratives aren't here: telling the
/// "that" that points at a lane from the "that" that opens a clause
/// takes understanding this extractor doesn't have, and the record
/// keeps them unmeasured rather than counting grammar.
const DEICTIC_PHRASES: &[&str] = &[
    "the one mentioned above",
    "the one mentioned below",
    "mentioned above",
    "mentioned below",
    "the aforementioned",
    "aforementioned",
    "the one above",
    "the one below",
    "the same one",
    "the other one",
    "the previous one",
    "the earlier one",
    "the following one",
    "as mentioned earlier",
    "as noted above",
    "as noted below",
    "as above",
    "as below",
    "as follows",
    "the above",
    "the below",
    "the latter",
    "the former",
    "that same",
    "this same",
    "the previous",
    "the earlier",
    "the following",
    "see above",
    "see below",
    "this one",
    "that one",
    "the same",
    "the other",
];

/// Caps words that are ordinary English, status, or a clock. The list
/// can't be complete — `NOPE` in the fixtures is the price, counted
/// as a false positive there — so it holds what chat actually shouts
/// rather than pretending to be a dictionary.
const ORDINARY_CAPS: &[&str] = &[
    "OK", "AM", "PM", "ETC", "VS", "THE", "AND", "NOT", "ALL", "ANY", "NEW", "OLD", "YES", "FOR",
    "BUT", "CAN", "MAY", "WHY", "HOW", "WHO", "ITS", "OUR", "YOU", "ARE", "WAS", "HAS", "HAD",
    "DID", "GET", "GOT", "RUN", "SET", "USE", "VIA", "PER", "NOW", "ONE", "TWO", "SIX", "TEN",
    "DAY", "WAY", "TOP", "END", "BIG", "RED", "DONE", "TODO", "NOTE", "WARN", "INFO", "DEBUG",
    "TRACE", "FATAL", "PANIC", "WARNING", "ERROR", "FAILED", "PASSED", "BLOCKED", "READY", "OPEN",
    "CLOSED", "MERGED", "FIXED", "NONE", "TRUE", "FALSE", "NULL", "WITH", "FROM", "THIS", "THAT",
    "WHAT", "WHEN", "WHERE", "WILL", "MUST", "SHOULD", "MIGHT", "SHALL", "WOULD", "COULD", "THERE",
    "THEIR", "ABOUT", "AFTER", "BEFORE", "UNDER", "OVER", "INTO", "THEN", "THAN", "THEM", "THEY",
    "YOUR", "SOME", "MORE", "MOST", "MUCH", "MANY", "EACH", "BOTH", "ONLY", "JUST", "STILL",
    "AGAIN", "HERE", "BACK", "DOWN", "LEFT", "RIGHT", "GOOD", "BEST", "NEXT", "LAST", "FIRST",
    "SECOND", "THIRD", "PLEASE", "THANKS", "SORRY", "HELLO", "STOP", "START", "JAN", "FEB", "MAR",
    "APR", "JUN", "JUL", "AUG", "SEP", "SEPT", "OCT", "NOV", "DEC", "MON", "TUE", "TUES", "WED",
    "THU", "THUR", "FRI", "SAT", "SUN",
];

/// Heads a lowercase ordinal label may carry (`row 7`, `phase 2b`).
/// A capitalised head doesn't need the list, since capitalisation
/// itself is the label's mark; lowercase prose does, or every
/// "builds 3 times" would read as one.
const LABEL_HEADS: &[&str] = &[
    "row",
    "phase",
    "step",
    "tier",
    "box",
    "lane",
    "gate",
    "round",
    "stage",
    "wave",
    "bucket",
    "track",
    "family",
    "plan",
    "item",
    "check",
    "rule",
    "part",
    "section",
    "chapter",
    "figure",
    "table",
    "page",
    "line",
    "version",
    "build",
    "release",
    "sprint",
    "milestone",
    "option",
    "mode",
    "level",
    "class",
    "group",
    "room",
    "model",
    "type",
    "case",
    "run",
    "job",
    "task",
    "test",
    "variant",
    "attempt",
    "pass",
    "slice",
    "batch",
    "shard",
    "slot",
    "seed",
    "cell",
];

/// Capitalised words that open a sentence or name a day, never a
/// label's head. `December 25` and `Monday 5` are dates, and a
/// capitalised pronoun in front of a number is grammar.
const NOT_LABEL_HEADS: &[&str] = &[
    "the",
    "this",
    "that",
    "these",
    "those",
    "it",
    "we",
    "they",
    "there",
    "then",
    "today",
    "yesterday",
    "tomorrow",
    "after",
    "before",
    "when",
    "while",
    "if",
    "but",
    "and",
    "so",
    "now",
    "here",
    "one",
    "two",
    "three",
    "four",
    "five",
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
    "christmas",
    "new",
    "i",
    "a",
    "an",
    "in",
    "on",
    "at",
    "to",
    "for",
    "with",
    "from",
    "by",
    "of",
    "as",
    "is",
    "are",
    "was",
    "were",
    "has",
    "have",
    "had",
    "not",
    "no",
    "yes",
    "all",
    "any",
    "some",
    "each",
    "every",
    "about",
    "over",
    "under",
    "into",
    "than",
    "more",
    "most",
    "other",
    "another",
    "same",
    "first",
    "last",
    "next",
    "previous",
    "following",
];

fn mask_span(masked: &mut [bool], start: usize, end: usize) {
    let end = end.min(masked.len());
    for slot in &mut masked[start..end] {
        *slot = true;
    }
}

/// The prose that remains: masked characters become spaces, with line
/// breaks kept so a phrase or a label can't join across lines.
fn prose(chars: &[char], masked: &[bool]) -> String {
    chars
        .iter()
        .zip(masked)
        .map(|(c, hidden)| if *hidden && *c != '\n' { ' ' } else { *c })
        .collect()
}

/// Addresses the prose carried whole, with their spans. A Slack
/// `<https://…|words>` ends at its bar and a Markdown target at its
/// bracket, while sentence punctuation behind a bare address belongs
/// to the sentence. The host has to look like one, or `https://x` in
/// an example would count beside a real link.
fn linked_spans(chars: &[char], masked: &[bool]) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if masked[i]
            || !(chars[i].eq_ignore_ascii_case(&'h') || chars[i].eq_ignore_ascii_case(&'w'))
        {
            i += 1;
            continue;
        }
        let rest: String = chars[i..(i + 8).min(chars.len())]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();
        let scheme = if rest.starts_with("https://") {
            8
        } else if rest.starts_with("http://") {
            7
        } else if rest.starts_with("www.")
            && (i == 0
                || !(chars[i - 1].is_alphanumeric() || matches!(chars[i - 1], '.' | '@' | '/')))
        {
            0
        } else {
            i += 1;
            continue;
        };
        let mut end = i + scheme;
        while end < chars.len()
            && !masked[end]
            && !chars[end].is_whitespace()
            && !matches!(chars[end], '<' | '>' | '"' | '|' | '`')
        {
            end += 1;
        }
        // Sentence and bracket furniture, with a bracket the address
        // itself opened kept whole.
        let mut trimmed = end;
        while trimmed > i + scheme {
            let last = chars[trimmed - 1];
            let opens = match last {
                ')' => Some('('),
                ']' => Some('['),
                '}' => Some('{'),
                _ => None,
            };
            if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '\u{2019}') {
                trimmed -= 1;
            } else if let Some(open) = opens {
                let held = &chars[i..trimmed];
                if held.iter().filter(|c| **c == open).count()
                    < held.iter().filter(|c| **c == last).count()
                {
                    trimmed -= 1;
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        let address: String = chars[i..trimmed].iter().collect();
        let host = address[scheme..]
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default()
            .rsplit('@')
            .next()
            .unwrap_or_default()
            .split(':')
            .next()
            .unwrap_or_default();
        if host == "localhost"
            || (host.contains('.')
                && host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
                && host
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric())
                && host
                    .chars()
                    .last()
                    .is_some_and(|c| c.is_ascii_alphanumeric()))
        {
            out.push((i, trimmed, address));
            i = end.max(trimmed);
        } else {
            i += scheme;
        }
    }
    out
}

/// The word in front of `at`, folded, where one stands on the same
/// line. A colour's hex is the bare-reference false positive a
/// context word can actually settle.
fn word_before(chars: &[char], masked: &[bool], at: usize) -> String {
    let mut end = at;
    while end > 0 && (masked[end - 1] || chars[end - 1] == ' ' || chars[end - 1] == '\t') {
        if chars[end - 1] == '\n' {
            return String::new();
        }
        end -= 1;
    }
    let mut start = end;
    while start > 0 && !masked[start - 1] && chars[start - 1].is_alphanumeric() {
        start -= 1;
    }
    chars[start..end].iter().collect::<String>().to_lowercase()
}

/// Issue and short references with no address in the shown text.
/// Whether one resolves is the deployment's knowledge — short-ref
/// files, an issue template, configured id rules — so this counts the
/// shape and claims nothing about the target. Configured ids such as
/// `D123456` aren't here at all, because their patterns are
/// configuration this pure extractor never sees.
fn bare_spans(chars: &[char], masked: &[bool]) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if masked[i] {
            i += 1;
            continue;
        }
        // `:thread:123` and its kinds, exactly as short references
        // spell them.
        if chars[i] == ':' {
            let rest: String = chars[i..(i + 10).min(chars.len())].iter().collect();
            if let Some(kind) = [":thread:", ":email:", ":msg:", ":issue:"]
                .iter()
                .find(|kind| rest.starts_with(**kind))
            {
                let start = i + kind.len();
                let mut end = start;
                while end < chars.len() && !masked[end] && chars[end].is_ascii_digit() {
                    end += 1;
                }
                if end > start
                    && chars
                        .get(end)
                        .is_none_or(|c| !(c.is_alphanumeric() || *c == '_'))
                {
                    out.push((i, end, chars[i..end].iter().collect()));
                    i = end;
                    continue;
                }
            }
        }
        if chars[i] != '#' {
            i += 1;
            continue;
        }
        // A heading's marks aren't a reference, and a `#` inside a
        // word only counts as the repo form below.
        let mut end = i + 1;
        while end < chars.len() && !masked[end] && chars[end].is_ascii_digit() {
            end += 1;
        }
        let digits = end - i - 1;
        let after_ok = chars.get(end).is_none_or(|c| {
            !(c.is_alphanumeric() || *c == '_')
                && !(*c == '-'
                    && chars
                        .get(end + 1)
                        .is_some_and(|next| next.is_alphanumeric()))
        });
        if !(2..=7).contains(&digits) || !after_ok {
            i += 1;
            continue;
        }
        // The repo form (`agent-utils#3463`) keeps its prefix, since
        // the number alone would merge two trackers' issues.
        let mut start = i;
        if i > 0 && !masked[i - 1] && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '-') {
            while start > 0
                && !masked[start - 1]
                && (chars[start - 1].is_alphanumeric() || matches!(chars[start - 1], '-' | '_'))
            {
                start -= 1;
            }
            // `C#12` is a language beside a number, and a lone letter
            // in front of a hash rarely names a tracker.
            if i - start < 2 {
                i = end;
                continue;
            }
        } else if i > 0 && !masked[i - 1] && chars[i - 1] == '#' {
            i = end;
            continue;
        }
        if matches!(
            word_before(chars, masked, start).as_str(),
            "color" | "colour" | "background" | "hex"
        ) {
            i = end;
            continue;
        }
        out.push((start, end, chars[start..end].iter().collect()));
        i = end;
    }
    out
}

/// Closed-list deictic phrases, longest first at each place so "the
/// one mentioned above" isn't also "mentioned above". Word boundaries
/// on both sides keep "the aboveground lane" out of it.
fn deictic_in(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut phrases: Vec<&str> = DEICTIC_PHRASES.to_vec();
    phrases.sort_by_key(|phrase| std::cmp::Reverse(phrase.len()));
    let mut out = Vec::new();
    let mut at = 0;
    let mut previous: Option<char> = None;
    while at < lower.len() {
        let boundary_before =
            previous.is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '-'));
        let found = boundary_before.then(|| {
            phrases.iter().find(|phrase| {
                lower[at..].starts_with(**phrase)
                    && lower[at + phrase.len()..]
                        .chars()
                        .next()
                        .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '-'))
            })
        });
        match found {
            Some(Some(phrase)) => {
                out.push((*phrase).to_owned());
                previous = phrase.chars().last();
                at += phrase.len();
            }
            _ => {
                let held = lower[at..].chars().next();
                previous = held;
                at += held.map_or(1, char::len_utf8);
            }
        }
    }
    out
}

fn token_core(raw: &str) -> &str {
    let core = raw.trim_matches(|c: char| !c.is_alphanumeric());
    core.strip_suffix("'s")
        .or_else(|| core.strip_suffix("\u{2019}s"))
        .unwrap_or(core)
}

/// One acronym shape, canonicalised without its plural. A configured
/// id (`D123456`) isn't one: one letter may carry at most two digits,
/// which is what keeps `P0` and drops the trackers' ids. Length stops
/// at eight for the same reason a shouted sentence doesn't qualify
/// word by word, and the caller drops lines that mostly shout.
fn acronym(core: &str) -> Option<String> {
    let core = core
        .strip_suffix('s')
        .filter(|held| {
            held.len() >= 2
                && held
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        })
        .unwrap_or(core);
    let chars: Vec<char> = core.chars().collect();
    if !(2..=8).contains(&chars.len())
        || !(chars[0].is_ascii_uppercase()
            || (chars[0].is_ascii_digit() && chars[1].is_ascii_uppercase()))
        || !chars
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '-')
        || chars.first() == Some(&'-')
        || chars.last() == Some(&'-')
        || chars.windows(2).any(|pair| pair == ['-', '-'])
    {
        return None;
    }
    let letters = chars.iter().filter(|c| c.is_ascii_uppercase()).count();
    let digits = chars.iter().filter(|c| c.is_ascii_digit()).count();
    if letters == 0
        || (letters == 1 && !(1..=2).contains(&digits))
        || (chars[0].is_ascii_digit() && digits > 2)
    {
        return None;
    }
    if digits == 0 && ORDINARY_CAPS.contains(&core) {
        return None;
    }
    Some(core.to_owned())
}

/// The number or letter an ordinal label ends in: up to three digits
/// with an optional letter (`7`, `2b`), or one capital (`Family A`).
/// Four digits are a year until proven otherwise, and a decimal or a
/// clock never reaches here because its token carries the mark.
fn label_tail(core: &str, letter_ok: bool) -> Option<String> {
    let chars: Vec<char> = core.chars().collect();
    if letter_ok && chars.len() == 1 && chars[0].is_ascii_uppercase() {
        return Some(core.to_owned());
    }
    let digits = chars.iter().take_while(|c| c.is_ascii_digit()).count();
    if (1..=3).contains(&digits)
        && (chars.len() == digits
            || (chars.len() == digits + 1 && chars[digits].is_ascii_alphabetic()))
    {
        return Some(core.to_owned());
    }
    None
}

/// Whether `head` may open an ordinal label, and how the label spells
/// it. A closed head counts in any case, a capitalised word counts
/// where it isn't sentence grammar or a date, and an acronym counts
/// in front of a number (`PR 12`) without also counting as itself.
fn label_head(head: &str) -> Option<(String, bool)> {
    let lower = head.to_lowercase();
    if LABEL_HEADS.contains(&lower.as_str()) {
        let mut spelled = lower.clone();
        if let Some(first) = spelled.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        return Some((spelled, true));
    }
    if let Some(held) = acronym(head) {
        return Some((held, false));
    }
    let chars: Vec<char> = head.chars().collect();
    if chars.len() >= 3
        && chars[0].is_ascii_uppercase()
        && chars[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || *c == '-')
        && !chars[1..].iter().all(|c| *c == '-')
        && !NOT_LABEL_HEADS.contains(&lower.as_str())
    {
        return Some((head.to_owned(), true));
    }
    None
}

/// Label shapes in one line of prose. Ordinals eat their tokens first,
/// so `ROW 7` is one label rather than an acronym beside one, and a
/// line that mostly shouts contributes ordinals alone: caps there are
/// emphasis, and telling its one real acronym from the rest is
/// exactly the guess this module won't make.
fn labels_in_line(line: &str, out: &mut Vec<String>) {
    let raws: Vec<&str> = line.split_whitespace().collect();
    let cores: Vec<&str> = raws.iter().map(|raw| token_core(raw)).collect();
    let alpha = cores
        .iter()
        .filter(|core| core.chars().any(|c| c.is_alphabetic()))
        .count();
    let shouted = cores
        .iter()
        .filter(|core| {
            core.chars().filter(|c| c.is_alphabetic()).count() >= 2
                && core
                    .chars()
                    .filter(|c| c.is_alphabetic())
                    .all(|c| c.is_ascii_uppercase())
        })
        .count();
    let shouting = alpha >= 4 && shouted * 2 > alpha;
    let mut i = 0;
    while i < cores.len() {
        let core = cores[i];
        if core.is_empty() {
            i += 1;
            continue;
        }
        // A spaced ordinal, where the tail isn't a percentage or a
        // clock the core trimming already hid.
        if let (Some((head, letter_ok)), Some(next)) = (label_head(core), cores.get(i + 1)) {
            if !raws[i + 1].contains('%') {
                if let Some(tail) = label_tail(next, letter_ok) {
                    // A closed or capitalised head in front of a lone
                    // capital needs the capital to end the thought or
                    // carry punctuation; `Family A test` still counts,
                    // while `Plan I think` doesn't reach here because
                    // its tail is the pronoun.
                    if tail != "I" {
                        out.push(format!("{head} {tail}"));
                        i += 2;
                        continue;
                    }
                }
            }
        }
        // The hyphenated spelling of the same label.
        if let Some((head, tail)) = core.rsplit_once('-') {
            if let Some((spelled, letter_ok)) = label_head(head) {
                if let Some(tail) = label_tail(tail, letter_ok).filter(|tail| tail != "I") {
                    out.push(format!("{spelled} {tail}"));
                    i += 1;
                    continue;
                }
            }
        }
        if !shouting {
            // `I/O` and `A/B`: two single capitals around a slash are
            // one name, where each half alone would be grammar.
            let held: Vec<char> = core.chars().collect();
            if held.len() == 3
                && held[1] == '/'
                && held[0].is_ascii_uppercase()
                && held[2].is_ascii_uppercase()
            {
                out.push(core.to_owned());
            } else {
                for part in core.split('/') {
                    // `CPU-time` carries the acronym in front of an
                    // ordinary suffix; a caps suffix stays part of the
                    // name (`GPT-6` already left as an ordinal).
                    let part = part
                        .split_once('-')
                        .filter(|(_, rest)| {
                            rest.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                        })
                        .map_or(part, |(head, _)| head);
                    if let Some(held) = acronym(part) {
                        out.push(held);
                    }
                }
            }
        }
        i += 1;
    }
}

/// Every reference shape in `bodies`, with labels the glossary or the
/// model's unknown list already names left out.
///
/// `known` holds normalized terms. A known label is already a
/// candidate with a status of its own, so counting it here as well
/// would let one term look like two kinds of progress; what remains
/// is exactly the label nobody registered or reported. Case doesn't
/// reopen it, since a case-sensitive definition's wrong case is the
/// candidate extractor's business and this count shouldn't invent a
/// second opinion about it.
#[must_use]
pub fn reference_shapes(bodies: &[&str], known: &BTreeSet<String>) -> ReferenceShapes {
    let mut out = ReferenceShapes::default();
    for body in bodies {
        let chars: Vec<char> = body.chars().collect();
        let mut masked = crate::labels::code_and_channel_masked_positions(&chars);
        for (start, end, address) in linked_spans(&chars, &masked) {
            mask_span(&mut masked, start, end);
            out.linked.push(address);
        }
        for (start, end, reference) in bare_spans(&chars, &masked) {
            mask_span(&mut masked, start, end);
            out.bare.push(reference);
        }
        // Hashtags ride their own parser's spans, URLs and code
        // already masked beside the references above.
        let mut labels = Vec::new();
        for (start, end, slug) in crate::labels::hashtag_spans(&chars, &masked) {
            mask_span(&mut masked, start, end);
            labels.push(format!("#{slug}"));
        }
        let text = prose(&chars, &masked);
        out.deictic.extend(deictic_in(&text));
        for line in text.lines() {
            labels_in_line(line, &mut labels);
        }
        // Hashtags stood where they stood; the counts don't care, and
        // the fixtures compare multisets, so no span order survives.
        out.labels.extend(labels.into_iter().filter(|label| {
            !known.contains(&normalize(label))
                && !known.contains(&normalize(label.trim_start_matches('#')))
        }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// One labelled line. The labels judge the claimed shapes, not
    /// every way English can point at something: configured ids and
    /// ordinary pronouns are unmeasured classes, so their lines
    /// expect nothing and the record names them instead.
    struct Line {
        text: &'static str,
        labels: &'static [&'static str],
        linked: &'static [&'static str],
        bare: &'static [&'static str],
        deictic: &'static [&'static str],
    }

    const fn line(text: &'static str) -> Line {
        Line {
            text,
            labels: &[],
            linked: &[],
            bare: &[],
            deictic: &[],
        }
    }

    const CORPUS: &[Line] = &[
        Line { labels: &["CI", "KVM", "P0"], ..line("CI went green after the KVM fix, but P0 still blocks the merge") },
        Line { labels: &["Row 7", "Row 7"], ..line("Row 7 is the x-gate test and row 7 failed again") },
        Line { labels: &["Phase 2b", "Phase 4"], ..line("Phase 2b starts once phase 4 has a slot") },
        Line { labels: &["Family A", "Plan B"], ..line("Family A covers checkout; Plan B is the rollback") },
        Line { labels: &["#kvm", "#benchmarking"], ..line("#kvm #benchmarking notes are in the thread") },
        Line { labels: &["API", "JSON", "HTTPS", "SQL"], ..line("The APIs return JSON over HTTPS, and SQL stays local") },
        line("DONE: the build passed. NOTE: nothing else moved"),
        line("I said NOPE and closed the tab"),
        Line { labels: &["CI"], ..line("CI IS GREEN AND THE GATE PASSED TODAY") },
        line("December 25 is a holiday and Monday 5 pm is late"),
        line("Tests 3 failed in the first run"),
        Line { labels: &["Version 2", "Page 5"], ..line("Version 2 of the record carries Page 5 of the plan") },
        Line { labels: &["PR 12", "Gate 3", "CI", "CD"], ..line("PR 12 waits on Gate 3, and CI/CD both report") },
        Line { labels: &["UTF8", "SHA256"], ..line("UTF8 and SHA256 are fine; D123456 is a configured id") },
        Line { labels: &["ET"], ..line("e0644af2e7 landed at 5 PM ET") },
        line("`CI` in code, then\n```\nKVM #3463 https://example.com/x\n```\nafter it"),
        Line { labels: &["Test 3", "Row 7"], ..line("the x-gate test-3 lane owns row-7 now") },
        Line { labels: &["OAuth", "gRPC"], ..line("OAuth and gRPC need a look") },
        Line { labels: &["HERDR", "MUSE"], ..line("HERDR and MUSE both restarted") },
        Line { labels: &["Room 101", "Model 3", "Tier 4"], ..line("Room 101, Model 3 and Tier 4 hosts") },
        line("a 2.5x speedup in 2026, with 3 of 4 lanes green"),
        line("the build ran 3 times and passed 2"),
        Line { labels: &["Box 5", "Box 5"], ..line("Box 5 again, because Box 5 holds the cache") },
        Line { labels: &["I/O", "CPU", "GPU"], ..line("I/O waits on CPU and GPU") },
        line("TODO fix the WARNING in the ERROR log"),
        Line { labels: &["Slot 9", "Shard 2", "Wave 3"], ..line("Slot 9 took Shard 2, and Wave 3 started") },
        Line { labels: &["P1", "P2", "P0"], ..line("P1 and P2 wait behind P0") },
        Line { labels: &["API", "JSON", "CI"], ..line("the API's JSON and the CI's log") },
        Line { labels: &["#ci"], ..line("#CI is a hashtag here") },
        Line { labels: &["Version 5"], ..line("In 2026 the record moved to version 5") },
        Line { labels: &["Step 12", "Step 13"], ..line("Step 12 of 14, then step 13") },
        line("We have 3 lanes, 12 slots and 500 messages"),
        line("The gate passed and the splice landed before lunch"),
        Line { bare: &["#3463", "#42"], ..line("#3463 is scoped, and #42 landed") },
        line("the #1 reason is speed"),
        Line { linked: &["https://example.com/issues/3463?x=1#part"], ..line("see https://example.com/issues/3463?x=1#part for the thread") },
        Line { linked: &["https://example.com/plan", "https://chat.example.com/t/9"], ..line("[the plan](https://example.com/plan) and <https://chat.example.com/t/9|the thread>") },
        Line { bare: &[":thread:123", ":issue:3463"], ..line(":thread:123 and :issue:3463 point at it") },
        Line { bare: &["agent-utils#3463"], ..line("agent-utils#3463 crosses channels") },
        line("color #123456 is the background"),
        line("## 3463 is a heading"),
        line("#3463-foo is a branch slug"),
        line("C#12 is not a tracker"),
        line("https://x is an example, not a link"),
        line("the #99 bus was late again"),
        line("D123456 and T987654 live in configured rules"),
        Line { linked: &["http://localhost:8421/healthz"], ..line("http://localhost:8421/healthz answered") },
        Line { linked: &["https://example.com/a(b)"], ..line("see https://example.com/a(b) for it.") },
        Line { linked: &["https://example.com/plan"], ..line("the plan is at https://example.com/plan.") },
        line("`#3463` and `https://example.com` in code"),
        Line { deictic: &["the above", "the latter"], ..line("the above still holds, and the latter is cheaper") },
        Line { deictic: &["as mentioned earlier", "the same one"], ..line("as mentioned earlier, the same one failed") },
        Line { deictic: &["the previous", "the earlier"], ..line("the previous build used the earlier cache") },
        line("that lane is green because it finished"),
        line("the aboveground lane is new"),
        Line { deictic: &["as follows", "the other one"], ..line("as follows: one lane, then the other one") },
        Line { deictic: &["the aforementioned", "the one below"], ..line("the aforementioned slot and the one below") },
        line("this is fine and that is too"),
        Line { deictic: &["the following", "the former"], ..line("the following day, the former owner replied") },
        Line { labels: &["Row 7"], bare: &["#3463"], deictic: &["mentioned above"], ..line("mentioned above, Row 7 needs #3463") },
        Line { deictic: &["the one mentioned above"], ..line("the one mentioned above still waits") },
        line("it depends on that thing over there"),
        Line { labels: &["Python 3", "Node 22"], ..line("Python 3 and Node 22 both ship here") },
        Line { labels: &["Q3", "V2", "API"], ..line("Q3 results use V2 of the API") },
        Line { labels: &["3PAI", "GPT 6"], ..line("the 3PAI sandbox and GPT-6 both answered") },
        Line { labels: &["Phase 2B", "Gate 3"], ..line("Phase 2B waits on Gate #3") },
        Line { labels: &["CPU", "CI"], ..line("CPU-time fell, and the CI-only check stayed") },
        Line { labels: &["WTF", "FYI", "ASR"], ..line("WTF? FYI the ASR tier moved") },
        Line { labels: &["HW", "GiB"], ..line("316 HW threads and 256 GiB a slot") },
        Line { labels: &["P0", "P1"], ..line("P0/P1 work goes first, 24/7") },
        Line { labels: &["Row 7", "Row 8", "Row 9"], ..line("**Row 7**, (Row 8) and rows 9 and 10") },
        Line { labels: &["Wave three"], ..line("Wave three started after moonbase") },
        line("C0CAAAF16QK and U0CA580U056 and 0.40.3 and v6"),
        line("AGENTS.md, Cargo.toml and scripts/validate.py all changed"),
        Line { labels: &["README"], ..line("the README still says otherwise") },
        Line { bare: &["#3463", "#3462", "#3463"], ..line("issues #3463, #3462 and (#3463)") },
        Line { linked: &["www.example.com/plan"], ..line("www.example.com/plan has it") },
        Line { linked: &["HTTPS://EXAMPLE.COM/X"], ..line("HTTPS://EXAMPLE.COM/X answered, then stopped") },
        line("<@UADA00001> asked in <#C0CAAAF16QK|lead>"),
        line(":thread:abc and #12345678 name nothing here"),
        Line { deictic: &["see below", "that one"], ..line("see below; that one is cheaper") },
        Line { deictic: &["the same"], ..line("the same lane failed earlier today") },
        Line { deictic: &["this one", "the other"], ..line("this one fits, and the other lane doesn't") },
        line("the words \"the above\" are a grammar example"),
        Line { labels: &["2FA", "A/B", "Rule 1", "Section 8.5"], ..line("500MB, 2FA, A/B, Rule 1 and Section 8.5") },
    ];

    fn multiset(shapes: &[&str]) -> BTreeMap<String, usize> {
        let mut out = BTreeMap::new();
        for shape in shapes {
            *out.entry((*shape).to_owned()).or_default() += 1;
        }
        out
    }

    /// True positives, false positives and misses for one class over
    /// the whole corpus, occurrence by occurrence.
    fn score(
        expected: impl Fn(&Line) -> &'static [&'static str],
        got: impl Fn(&ReferenceShapes) -> &[String],
    ) -> (usize, usize, usize, Vec<String>) {
        let (mut hits, mut false_positives, mut misses) = (0, 0, 0);
        let mut detail = Vec::new();
        for held in CORPUS {
            let shapes = reference_shapes(&[held.text], &BTreeSet::new());
            let want = multiset(expected(held));
            let seen: Vec<&str> = got(&shapes).iter().map(String::as_str).collect();
            let seen = multiset(&seen);
            for (shape, count) in &want {
                let held_count = seen.get(shape).copied().unwrap_or(0);
                hits += (*count).min(held_count);
                if held_count < *count {
                    misses += count - held_count;
                    detail.push(format!("missed {shape:?} in {:?}", held.text));
                }
            }
            for (shape, count) in &seen {
                let want_count = want.get(shape).copied().unwrap_or(0);
                if *count > want_count {
                    false_positives += count - want_count;
                    detail.push(format!("invented {shape:?} in {:?}", held.text));
                }
            }
        }
        (hits, false_positives, misses, detail)
    }

    #[test]
    fn precision_fixtures_count_false_positives_and_misses() {
        // The exact counts are the measurement. Thresholds alone would
        // let a rule drift until it crossed one, so a change here has
        // to say what it did to each class in the same commit.
        let classes = [
            ("labels", score(|l| l.labels, |s| &s.labels)),
            ("linked", score(|l| l.linked, |s| &s.linked)),
            ("bare", score(|l| l.bare, |s| &s.bare)),
            ("deictic", score(|l| l.deictic, |s| &s.deictic)),
        ];
        for (name, (hits, false_positives, misses, detail)) in &classes {
            eprintln!(
                "{name}: {hits} hits, {false_positives} false positives, {misses} misses\n  {}",
                detail.join("\n  ")
            );
        }
        let counts: Vec<(usize, usize, usize)> = classes
            .iter()
            .map(|(_, (hits, false_positives, misses, _))| (*hits, *false_positives, *misses))
            .collect();
        assert_eq!(counts, vec![(73, 2, 7), (8, 0, 0), (9, 1, 0), (19, 1, 0)]);
    }

    #[test]
    fn known_labels_stay_out_and_counts_carry_no_names() {
        let known: BTreeSet<String> = ["ci", "row 7", "kvm"]
            .iter()
            .map(|term| (*term).to_owned())
            .collect();
        let shapes = reference_shapes(
            &["CI and Row 7 and #kvm, but KVM and Gate 3 and Gate 3"],
            &known,
        );
        assert_eq!(shapes.labels, ["Gate 3", "Gate 3"]);
        let counts = shapes.counts();
        assert_eq!((counts.labels, counts.label_occurrences), (1, 2));
        // A phrase can't join across bodies, and code isn't prose in
        // any class.
        let split = reference_shapes(&["the", "above still holds"], &BTreeSet::new());
        assert!(split.deictic.is_empty(), "{split:?}");
    }
}
