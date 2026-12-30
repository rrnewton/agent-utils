//! Reference shapes in the bodies a summary was shown (`#3463`).
//!
//! The metric used to call acronyms, labels, direct references and
//! deictic references unmeasured, because no extractor found them and
//! a count nobody had checked would have been a guess with a number
//! on it. This module is the extractor, and its claim is deliberately
//! narrower than the classes' names suggest. It counts explicit
//! shapes in prose — an acronym or label outside the kept register, an address or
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
//! labels stays unmeasured until an operator labels real days.
//!
//! Ordinary English is what the corpus has to measure in quantity,
//! and three reviews of `#3463 glossary-reference-classes` each
//! showed a version of it stopping short. The first counted every
//! sentence-initial count. The second still invented a label from
//! every closed head used as a verb, every person's initial and
//! every count a comma separated. The third was the instructive
//! one: the exact lines from the second review passed, while an
//! aimed fifty-case set just outside them invented 38 labels and
//! missed 12, against a corpus reporting 108 hits, 3 invented and
//! 26 missed. A list of examples isn't a class. The corpus had
//! priced the previous review's spellings in quantity without yet
//! pricing the families they stood for.
//!
//! The rules close a family where a class really exists, and the
//! claim comes down to the mechanism where one doesn't. A plural
//! open or acronym head with a plain digit is chat's inverted count
//! in every position, which covers conjunctions, enumerations,
//! arrows and emoji without treating `and` as a separator and
//! losing the `Zephyr 2` beside it. Plurals answer to spelling, an
//! acronym's lowercase `s` included, so `schemas`, `replicas`,
//! `APIs` and `CPUs` quantify while `Physics 101` and `Atlas 3`
//! stand. Verb cues anchor on a listed pronoun or modal or on any
//! plural noun subject, looking back over negation and adverbs,
//! degree adverbs included, or on an auxiliary behind one subject
//! token (or a determiner and its noun) where a question inverted
//! them; an adverb alone still isn't an anchor, so `the nightly
//! build 5` keeps its label. Determiners and pronoun wholes really
//! are small sets, so those lists hold their ordinary members
//! rather than a sample of them, curly contractions included.
//! Partitives take a counted or spelled whole, a pronoun whole the
//! clause ends after or a known adverb follows, and `3 more of`,
//! and an adjective list keeps its commas or `and`, `but` or `or`
//! between adjectives. CSS really does own its vocabulary, so a
//! declaration answers to closed keywords, colours, units and
//! functions beside its own arity — one colour a layer for a list
//! property, custom properties excepted, and a CSS-wide keyword as
//! the whole value — and a letter hex there is a colour, which the
//! hashtag parser asks the declaration about instead of counting
//! `#fff` as a label.
//! and an unlisted scheme
//! qualifies by the address shape behind its colon rather than by
//! its name, with a colon straight in front of an issue reading as
//! a category every time.
//!
//! What shape can't tell apart stays priced rather than absorbed by
//! a longer list. `Python 3 ships today` reads exactly like `test 3
//! ships`, so predicate labels are misses in quantity, `Gate 3
//! checks failed` at a fragment's start included where the same
//! label mid-sentence still counts. Bare imperatives, collective
//! and coordinated subjects, elliptical plurals in front of a real
//! label, `Windows 11`, `Series 3`, hyphenated counts and
//! two-letter initials stand beside them, with anything that gives
//! the bounded rules no anchor or shape they know: a question whose
//! subject runs longer than a determiner and its noun, a wordier
//! partitive, a pronoun whole other content follows, and `News 3`
//! from the singular exception list. The conjunction walk pays the
//! other way too, since a plural in the next clause is reachable
//! through the punctuation and conjunctions it steps over, so
//! `build 5 landed and green lanes restarted` loses its label the
//! way the comma spelling already did. On the bare side the
//! remainder is one property rather than pictured shapes: an issue
//! is missed wherever the code still sees an unfilled colour slot
//! in a declaration it can read, whether CSS would really take a
//! colour there or something the code doesn't count as a colour
//! already stood in front of it, and a colour leaks wherever no
//! declaration the code can read claims it. `ref:agent-utils#3463` masks as an app link and a
//! capitalised `Intent:scan#42` doesn't.
//!
//! On the fixtures as they stand, labels read 151 hits with 29 false
//! positives and 59 misses, linked references 12 with none of
//! either, bare references 47 with 12 invented and 11 missed, and
//! deictic phrases 20 with a grammar example invented. Those are
//! fixture counts on a corpus aimed at the seams on purpose, so
//! they look worse than a friendlier corpus would make them and
//! they aren't an estimate of live precision either way: synthetic
//! lines can't say how often a real channel writes any of these
//! shapes. What they do say is that the families the rules claim
//! and the families they give up are both in the measurement,
//! which is the most this count should claim until an operator
//! labels real days.
//!
//! Direct references also cover less than the name suggests, and the
//! record says so rather than this comment alone: no configured ids,
//! no file paths, no commit hashes, no user mentions, and neither
//! the emoji nor the noun form of a short reference. A shouted list
//! such as `CI KVM API JSON`, non-ASCII capitals, and an IPv4-looking
//! host with impossible octets stay residuals of the same kind. The
//! shapes don't join the candidate denominator, spend a learning
//! budget, or ask a coding agent anything. Counting is the whole of
//! it for now.
//!
//! Code and channel markup aren't prose. Fences, inline code and
//! `<#C…>` references wear the hashtag parser's own mask, so a URL in
//! an example and a `#123` in a snippet don't read as references the
//! channel made, and both modules keep one idea of what code is.
//! Tilde fences and indented code aren't code to that parser, so
//! their contents still count here. Changing the shared mask would
//! move hashtag extraction everywhere, which is a bigger decision
//! than this metric should make on its own, so the corpus prices the
//! leak instead.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::glossary_dynamic::normalize;

/// The reference extractor a record's counts came from. A shape rule
/// that changes the counts moves this and the metric's series with
/// it, since an aggregate sums one series and mustn't pool two ideas
/// of what a label is.
pub const REFERENCE_EXTRACTOR: &str = "shown-reference-shapes/v6";

/// Every shape one set of shown bodies held, occurrences in the order
/// they stood. The metric stores counts alone; the names exist so the
/// fixtures can judge the extractor occurrence by occurrence.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReferenceShapes {
    /// Acronyms, ordinal labels and hashtags outside the kept
    /// register, canonicalised (`CI`, `Row 7`, `#kvm`).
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
    /// Distinct label shapes outside the kept register.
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
            // A path is case-sensitive, so `/A` and `/a` stay two
            // addresses rather than merging under a fold.
            linked_references: self.linked.iter().collect::<BTreeSet<_>>().len(),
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
    "above-mentioned",
    "below-mentioned",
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

/// Addresses the prose carried whole. A Slack
/// `<https://…|words>` ends at its bar and a Markdown target at its
/// bracket, while sentence punctuation behind a bare address belongs
/// to the sentence. The host has to look like one, or `https://x` in
/// an example would count beside a real link. Only `http`, `https`
/// and `www.` count, because those are the addresses a reader could
/// open from the text. A scheme without slashes counts nothing and
/// masks whole where its name is listed or the run behind its colon
/// carries an address's shape, while a colon straight in front of
/// an issue is a category in every case, since `note:#3463` and
/// `data:#3463` are references.
/// Every address-shaped run the scanner examines
/// gets masked either way, refused ones included,
/// since none of a malformed address's insides are prose the channel
/// wrote as words.
///
/// Every step either consumes a run or moves one character. That
/// guarantee is written down because the first version didn't have
/// it: `www.` carried a scheme length of 0, the refused-host branch
/// advanced by that length, and a body holding `www.` spun Daily's
/// worker forever (`#3463 glossary-reference-classes`).
fn linked_spans(chars: &[char], masked: &mut [bool]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let next = scan_address(chars, masked, i, &mut out);
        debug_assert!(next > i, "the address scanner must always advance");
        i = next.max(i + 1);
    }
    out
}

/// One scanner step at `i`, returning where the next one starts.
fn scan_address(chars: &[char], masked: &mut [bool], i: usize, out: &mut Vec<String>) -> usize {
    if masked[i] || !chars[i].is_ascii_alphabetic() {
        return i + 1;
    }
    let rest: String = chars[i..(i + 8).min(chars.len())]
        .iter()
        .collect::<String>()
        .to_ascii_lowercase();
    // `counted` separates the addresses a reader could open from a
    // run that only deserves hiding.
    let (scheme, counted) = if rest.starts_with("https://") {
        (8, true)
    } else if rest.starts_with("http://") {
        (7, true)
    } else if rest.starts_with("www.")
        && (i == 0 || !(chars[i - 1].is_alphanumeric() || matches!(chars[i - 1], '.' | '@' | '/')))
    {
        (0, true)
    } else if let Some(scheme) = generic_scheme(chars, masked, i) {
        (scheme, false)
    } else {
        return i + 1;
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
    // itself opened kept whole. The brackets get counted once,
    // because recounting the run for every bracket trimmed made a
    // body full of unbalanced `)` quadratic in the address length.
    let mut opens = [0usize; 3];
    let mut closes = [0usize; 3];
    for held in &chars[i..end] {
        match held {
            '(' => opens[0] += 1,
            ')' => closes[0] += 1,
            '[' => opens[1] += 1,
            ']' => closes[1] += 1,
            '{' => opens[2] += 1,
            '}' => closes[2] += 1,
            _ => {}
        }
    }
    let mut trimmed = end;
    while trimmed > i + scheme {
        let last = chars[trimmed - 1];
        let bracket = match last {
            ')' => Some(0),
            ']' => Some(1),
            '}' => Some(2),
            _ => None,
        };
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '\u{2019}') {
            trimmed -= 1;
        } else if let Some(kind) = bracket {
            if opens[kind] < closes[kind] {
                closes[kind] -= 1;
                trimmed -= 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    let address: String = chars[i..trimmed].iter().collect();
    if counted && host_looks_real(&address[scheme..]) {
        out.push(address);
    }
    mask_span(masked, i, end);
    end.max(i + 1)
}

/// Well-known schemes whose address carries no `//`, recognised
/// whatever follows the colon. The list can't stand in for the class,
/// since it was heavy on old schemes while chat pastes modern app
/// links that nobody registered anywhere this code could read
/// (`tg:resolve#45`, `chrome-extension:abc#44`,
/// `com.example.app:open#44`). Those qualify by shape in
/// `generic_scheme` instead. A scheme with a `+` in it (`web+demo:`)
/// also qualifies without a list entry, since ordinary chat doesn't
/// write a word that way in front of a colon.
const OPAQUE_SCHEMES: &[&str] = &[
    "about",
    "acap",
    "arxiv",
    "bitcoin",
    "blob",
    "chrome",
    "cid",
    "crid",
    "data",
    "dict",
    "dns",
    "doi",
    "ethereum",
    "file",
    "ftp",
    "geo",
    "git",
    "gopher",
    "h323",
    "http",
    "https",
    "iax",
    "isbn",
    "issn",
    "javascript",
    "magnet",
    "mailto",
    "mid",
    "news",
    "nntp",
    "pmid",
    "prospero",
    "sip",
    "sips",
    "slack",
    "sms",
    "spotify",
    "ssh",
    "tel",
    "telnet",
    "tn3270",
    "urn",
    "vbscript",
    "view-source",
    "vscode",
    "wais",
    "ws",
    "wss",
    "xmpp",
];

/// The length of a foreign scheme at `i` — a generic `scheme://`, or
/// an opaque scheme whose address carries no slashes — where the run
/// doesn't touch a word before it. None of them earns a linked count,
/// but no fragment of one is a bare reference either:
/// `ftp://example.com/#42`, `mailto:alice@example.com/#42`,
/// `data:text/plain,CI#42`, `urn:isbn:123#42` and a modern app link
/// such as `whatsapp:send#43` all mask whole.
///
/// An unlisted scheme qualifies by the address shape behind it, not by
/// its name: a lowercase scheme — hyphens and reverse-DNS dots
/// included — with an address's own punctuation in the run behind the
/// colon (a path, a query, an `@`, or a fragment standing behind some
/// content). That keeps the words chat puts in front of a colon for
/// other reasons. `status:green` and `owner:alice` carry no address
/// punctuation, `API:JSON` is two acronyms rather than a lowercase
/// scheme, and a stylesheet property is the declaration reader's,
/// parentheses included. The shape can't tell `ref:agent-utils#3463`
/// from an app link, and a capitalised `Intent:scan#42` isn't the
/// lowercase scheme apps write, so the corpus prices both.
///
/// One spelling is a category in every case: a colon straight in
/// front of `#` and digits (`note:#3463`, `data:#3463`,
/// `news:#3462`, `web+demo:#3463`). No opaque address consists of a
/// bare fragment, while chat writes categories that way all the time,
/// so a listed scheme word doesn't swallow the issue behind it
/// either.
fn generic_scheme(chars: &[char], masked: &[bool], i: usize) -> Option<usize> {
    if i > 0
        && !masked[i - 1]
        && (chars[i - 1].is_alphanumeric() || matches!(chars[i - 1], '_' | '+' | '-' | '.'))
    {
        return None;
    }
    let mut end = i + 1;
    while end < chars.len()
        && !masked[end]
        && (chars[end].is_ascii_alphanumeric() || matches!(chars[end], '+' | '-' | '.'))
    {
        end += 1;
    }
    let held: String = chars[end..(end + 3).min(chars.len())].iter().collect();
    if held == "://" {
        return Some(end + 3 - i);
    }
    if chars.get(end) != Some(&':')
        || chars
            .get(end + 1)
            .is_none_or(|next| next.is_whitespace() || masked[end + 1])
    {
        return None;
    }
    // A category in front of an issue, whatever the word is.
    if chars[end + 1] == '#' && chars.get(end + 2).is_some_and(|next| next.is_ascii_digit()) {
        return None;
    }
    let scheme: String = chars[i..end]
        .iter()
        .collect::<String>()
        .to_ascii_lowercase();
    if scheme.contains('+') || OPAQUE_SCHEMES.contains(&scheme.as_str()) {
        return Some(end + 1 - i);
    }
    // The unlisted class, by shape: a lowercase scheme behind which
    // the run carries an address's punctuation and no call's
    // parentheses, and which isn't a stylesheet property.
    let spelled = &chars[i..end];
    if spelled.len() < 2
        || !spelled[0].is_ascii_lowercase()
        || !spelled[spelled.len() - 1].is_ascii_alphanumeric()
        || !spelled
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '-' | '.'))
        || takes_a_colour(&scheme)
    {
        return None;
    }
    // The run is judged only so far in, or a body full of refused
    // colon words with no whitespace between them
    // (`ab:cd:ef:…(`) would rescan the whole tail from every word.
    // An app link whose first address punctuation stands further
    // in than this leaks, which the bound's test names.
    let mut rest = end + 1;
    while rest < chars.len()
        && rest - end <= 1024
        && !masked[rest]
        && !chars[rest].is_whitespace()
        && !matches!(chars[rest], '<' | '>' | '"' | '|' | '`')
    {
        rest += 1;
    }
    let held = &chars[end + 1..rest];
    (!held.contains(&'(')
        && held
            .iter()
            .enumerate()
            .any(|(at, c)| matches!(c, '/' | '?' | '=' | '@') || (at > 0 && *c == '#')))
    .then_some(end + 1 - i)
}

/// Whether an authority's host looks like one. A bracketed IPv6 host
/// is a real address, so it gets parsed as one before a colon can
/// mean a port; an IPv4-looking host with impossible octets such as
/// `999.999.999.999` still passes the dotted check beside it, which
/// stays a named residual rather than a second parser.
fn host_looks_real(rest: &str) -> bool {
    let authority = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .rsplit('@')
        .next()
        .unwrap_or_default();
    if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((host, port)) = bracketed.split_once(']') else {
            return false;
        };
        return host.parse::<std::net::Ipv6Addr>().is_ok()
            && (port.is_empty()
                || port.strip_prefix(':').is_some_and(|digits| {
                    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
                }));
    }
    let host = authority.split(':').next().unwrap_or_default();
    host.eq_ignore_ascii_case("localhost")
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
}

/// The word in front of `at`, folded, where one stands on the same
/// line. A colour's hex is the bare-reference false positive a
/// context word can actually settle. The lookback steps over spaces,
/// a colon and an equals sign, because `background:#123456` and
/// `color: #654321` are how a stylesheet actually writes it; the
/// helper only ever answers whether the word was a colour word, so
/// stepping over that furniture can't hide anything else.
fn word_before(chars: &[char], masked: &[bool], at: usize) -> String {
    let mut end = at;
    while end > 0 && (masked[end - 1] || matches!(chars[end - 1], ' ' | '\t' | ':' | '=')) {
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

/// The CSS named colours, whole. Unlike English, this vocabulary
/// really is closed, which is why a list is the class here rather than
/// a sample of one: `red` in a value is a colour and `tracked` never
/// is, however the sentence around it runs.
const CSS_COLOURS: &[&str] = &[
    "aliceblue",
    "antiquewhite",
    "aqua",
    "aquamarine",
    "azure",
    "beige",
    "bisque",
    "black",
    "blanchedalmond",
    "blue",
    "blueviolet",
    "brown",
    "burlywood",
    "cadetblue",
    "chartreuse",
    "chocolate",
    "coral",
    "cornflowerblue",
    "cornsilk",
    "crimson",
    "cyan",
    "darkblue",
    "darkcyan",
    "darkgoldenrod",
    "darkgray",
    "darkgreen",
    "darkgrey",
    "darkkhaki",
    "darkmagenta",
    "darkolivegreen",
    "darkorange",
    "darkorchid",
    "darkred",
    "darksalmon",
    "darkseagreen",
    "darkslateblue",
    "darkslategray",
    "darkslategrey",
    "darkturquoise",
    "darkviolet",
    "deeppink",
    "deepskyblue",
    "dimgray",
    "dimgrey",
    "dodgerblue",
    "firebrick",
    "floralwhite",
    "forestgreen",
    "fuchsia",
    "gainsboro",
    "ghostwhite",
    "gold",
    "goldenrod",
    "gray",
    "green",
    "greenyellow",
    "grey",
    "honeydew",
    "hotpink",
    "indianred",
    "indigo",
    "ivory",
    "khaki",
    "lavender",
    "lavenderblush",
    "lawngreen",
    "lemonchiffon",
    "lightblue",
    "lightcoral",
    "lightcyan",
    "lightgoldenrodyellow",
    "lightgray",
    "lightgreen",
    "lightgrey",
    "lightpink",
    "lightsalmon",
    "lightseagreen",
    "lightskyblue",
    "lightslategray",
    "lightslategrey",
    "lightsteelblue",
    "lightyellow",
    "lime",
    "limegreen",
    "linen",
    "magenta",
    "maroon",
    "mediumaquamarine",
    "mediumblue",
    "mediumorchid",
    "mediumpurple",
    "mediumseagreen",
    "mediumslateblue",
    "mediumspringgreen",
    "mediumturquoise",
    "mediumvioletred",
    "midnightblue",
    "mintcream",
    "mistyrose",
    "moccasin",
    "navajowhite",
    "navy",
    "oldlace",
    "olive",
    "olivedrab",
    "orange",
    "orangered",
    "orchid",
    "palegoldenrod",
    "palegreen",
    "paleturquoise",
    "palevioletred",
    "papayawhip",
    "peachpuff",
    "peru",
    "pink",
    "plum",
    "powderblue",
    "purple",
    "rebeccapurple",
    "red",
    "rosybrown",
    "royalblue",
    "saddlebrown",
    "salmon",
    "sandybrown",
    "seagreen",
    "seashell",
    "sienna",
    "silver",
    "skyblue",
    "slateblue",
    "slategray",
    "slategrey",
    "snow",
    "springgreen",
    "steelblue",
    "tan",
    "teal",
    "thistle",
    "tomato",
    "turquoise",
    "violet",
    "wheat",
    "white",
    "whitesmoke",
    "yellow",
    "yellowgreen",
    "transparent",
    "currentcolor",
    "canvas",
    "canvastext",
    "linktext",
    "visitedtext",
    "activetext",
    "buttonface",
    "buttontext",
    "buttonborder",
    "field",
    "fieldtext",
    "highlight",
    "highlighttext",
    "selecteditem",
    "selecteditemtext",
    "mark",
    "marktext",
    "graytext",
    "accentcolor",
    "accentcolortext",
];

/// The keywords a colour-taking declaration's value may carry besides
/// a colour: border and decoration styles, positions and repeats,
/// gradient shapes and colour spaces, mask modes, and the words every
/// property takes. CSS owns this vocabulary, so closing it stops
/// ordinary prose reading as a value — the permissive check this
/// replaces accepted any lowercase word, and `color: red see #3463`
/// swallowed the issue because `see` looked like a keyword to it. A
/// rarer keyword or function outside these sets leaks its colour
/// instead, which is the safe side for a reference count and a named
/// residual rather than a parser.
const CSS_KEYWORDS: &[&str] = &[
    "none",
    "hidden",
    "dotted",
    "dashed",
    "solid",
    "double",
    "groove",
    "ridge",
    "inset",
    "outset",
    "thin",
    "medium",
    "thick",
    "auto",
    "normal",
    "inherit",
    "initial",
    "unset",
    "revert",
    "revert-layer",
    "important",
    "top",
    "bottom",
    "left",
    "right",
    "center",
    "cover",
    "contain",
    "repeat",
    "no-repeat",
    "repeat-x",
    "repeat-y",
    "space",
    "round",
    "fixed",
    "scroll",
    "local",
    "border-box",
    "padding-box",
    "content-box",
    "margin-box",
    "text",
    "underline",
    "overline",
    "line-through",
    "blink",
    "wavy",
    "straight",
    "from-font",
    "under",
    "over",
    "inter-word",
    "filled",
    "open",
    "dot",
    "circle",
    "ellipse",
    "closest-side",
    "farthest-side",
    "closest-corner",
    "farthest-corner",
    "srgb",
    "srgb-linear",
    "display-p3",
    "a98-rgb",
    "prophoto-rgb",
    "rec2020",
    "xyz",
    "xyz-d50",
    "xyz-d65",
    "hsl",
    "hwb",
    "lab",
    "lch",
    "oklab",
    "oklch",
    "longer",
    "shorter",
    "increasing",
    "decreasing",
    "hue",
    "alpha",
    "luminance",
    "match-source",
    "no-clip",
    "add",
    "subtract",
    "intersect",
    "exclude",
    "nonzero",
    "evenodd",
    "stretch",
    "clone",
    "slice",
    "safe-area-inset-top",
    "safe-area-inset-right",
    "safe-area-inset-bottom",
    "safe-area-inset-left",
];

/// The functions such a value may call. `url`, `src` and `image` are
/// here with their arguments left unjudged by the caller, since a path
/// isn't CSS vocabulary; everything else still answers token by token.
const CSS_FUNCTIONS: &[&str] = &[
    "var",
    "env",
    "attr",
    "calc",
    "min",
    "max",
    "clamp",
    "round",
    "mod",
    "rem",
    "sin",
    "cos",
    "tan",
    "asin",
    "acos",
    "atan",
    "atan2",
    "pow",
    "sqrt",
    "hypot",
    "log",
    "exp",
    "abs",
    "sign",
    "rgb",
    "rgba",
    "hsl",
    "hsla",
    "hwb",
    "lab",
    "lch",
    "oklab",
    "oklch",
    "color",
    "color-mix",
    "light-dark",
    "linear-gradient",
    "radial-gradient",
    "conic-gradient",
    "repeating-linear-gradient",
    "repeating-radial-gradient",
    "repeating-conic-gradient",
    "image",
    "image-set",
    "cross-fade",
    "url",
    "src",
    "element",
    "paint",
];

/// Whether a property takes a colour, in any of the spellings a page
/// team pastes: kebab-case, React's camelCase, or a quoted JSON key
/// whose quotes the caller has already stepped over. Folding case and
/// dropping the joins turns all three into one name, so `border-top`,
/// `borderTop` and `"borderTop"` answer together, and `mask-image`
/// stands beside `background-image` where it belongs.
fn folded_property(property: &str) -> String {
    let folded: String = property
        .chars()
        .filter(|c| !matches!(c, '-' | '_'))
        .collect::<String>()
        .to_ascii_lowercase();
    // A vendor prefix isn't a different property: `-webkit-mask-image`
    // is the spelling a page team still pastes for a mask.
    // Only where the prefix was written as one, or `outline` would
    // lose its first letter to Opera.
    let lower = property.to_ascii_lowercase();
    for vendor in ["-webkit-", "-moz-", "-ms-", "-o-", "webkit", "moz"] {
        if lower.starts_with(vendor) {
            let name: String = vendor.chars().filter(char::is_ascii_alphabetic).collect();
            if let Some(rest) = folded.strip_prefix(&name) {
                if !rest.is_empty() {
                    return rest.to_owned();
                }
            }
        }
    }
    folded
}

fn takes_a_colour(property: &str) -> bool {
    let folded = folded_property(property);
    // The properties are named rather than prefixed, or
    // `border-width: 1px #3463` and `background-repeat: repeat
    // #3463` would swallow an issue into a property that never
    // took a colour, and `background-color` would borrow the
    // shorthand's comma list.
    property.starts_with("--")
        || folded.ends_with("color")
        || folded.ends_with("colour")
        || folded.contains("shadow")
        || matches!(
            folded.as_str(),
            "border"
                | "bordertop"
                | "borderbottom"
                | "borderleft"
                | "borderright"
                | "borderblock"
                | "borderinline"
                | "borderblockstart"
                | "borderblockend"
                | "borderinlinestart"
                | "borderinlineend"
                | "borderimage"
                | "borderimagesource"
                | "background"
                | "backgroundimage"
                | "mask"
                | "maskimage"
                | "outline"
                | "columnrule"
                | "fill"
                | "stroke"
                | "hex"
                | "textdecoration"
                | "textemphasis"
                | "textstroke"
                | "scrollbar"
                | "caret"
        )
}

/// A hex colour's digits: three, four, six or eight, and nothing else.
/// `#42` and `#12345` aren't colours in any declaration, so whatever
/// stands in front of them they're references.
fn hex_colour(body: &str) -> bool {
    matches!(body.len(), 3 | 4 | 6 | 8) && body.chars().all(|c| c.is_ascii_hexdigit())
}

/// A number, length, angle or percentage (`1px`, `-2px`, `.5`,
/// `90deg`, `50%`, `2PX` folded). The unit has to come from CSS's own
/// closed set, or `3lanes` would read as a length.
fn css_number(token: &str) -> bool {
    let body = token.strip_prefix(['-', '+']).unwrap_or(token);
    let digits = body
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .count();
    digits > 0
        && body[..digits].chars().any(|c| c.is_ascii_digit())
        && body[..digits].matches('.').count() <= 1
        && matches!(
            &body[digits..],
            "" | "%"
                | "px"
                | "em"
                | "rem"
                | "ex"
                | "ch"
                | "cap"
                | "ic"
                | "lh"
                | "rlh"
                | "vw"
                | "vh"
                | "vmin"
                | "vmax"
                | "vi"
                | "vb"
                | "svw"
                | "svh"
                | "lvw"
                | "lvh"
                | "dvw"
                | "dvh"
                | "cqw"
                | "cqh"
                | "cqi"
                | "cqb"
                | "cqmin"
                | "cqmax"
                | "cm"
                | "mm"
                | "q"
                | "in"
                | "pt"
                | "pc"
                | "deg"
                | "grad"
                | "rad"
                | "turn"
                | "s"
                | "ms"
                | "fr"
                | "dpi"
                | "dpcm"
                | "dppx"
                | "x"
                | "hz"
                | "khz"
        )
}

/// Whether the `#` at `at` stands in a stylesheet declaration that
/// takes a colour. A colour word right in front of the hex only
/// settles `color: #123456`; a real declaration puts a whole value
/// between them (`border: 1px solid #123456`, `box-shadow: 0 0 4px
/// #123456`, a gradient's second stop), so this reads the current
/// declaration instead.
///
/// The property has to take a colour, and everything between its colon
/// and the hash has to be CSS: lengths, the closed keyword and colour
/// vocabularies, functions, custom properties and earlier hex stops,
/// case-insensitively, since `border: 1px SOLID #123456` is still a
/// declaration. The words a gradient borrows from English (`to`, `at`,
/// `from`, `in`) count only where a gradient or a colour mix stands
/// inside its call, as a relative colour's `from` and channel
/// letters do, and arithmetic signs only inside a calculation.
/// Arity matters beside vocabulary. Most properties take one colour
/// and no comma outside parentheses, so `border: 1px solid #123456,
/// #3463 landed` and `border: 1px solid red #3463` keep the issue,
/// while `border-color` still takes its four. A background, a mask
/// or a shadow really does take a comma list, but each layer takes
/// one colour of its own: the comma is what earns another, so
/// `background: red #3463`, `background: red, blue #3463` and a
/// shadow's second colour with no comma behind it keep the issue.
/// What still goes missing is a property of this reader rather than
/// a pictured list: an issue wherever the code still sees an
/// unfilled colour slot in a declaration it can read. A `var()`
/// doesn't count as a colour stood, because it may hold a length
/// as readily as a colour, and the property set includes image
/// properties whose top level takes no colour at all, so both
/// leave a slot open beside the honest comma and gradient cases;
/// the corpus prices each spelling rather than this code pretending
/// to a rule it doesn't have. A custom property is the
/// exception, since `--palette: #111111 #222222` is legitimate,
/// and a CSS-wide keyword (`inherit`, `initial`, `unset`,
/// `revert`, `revert-layer`) is a complete value, so no colour
/// stands behind one.
///
/// The lookback crosses a line only where the declaration visibly
/// continues — an open parenthesis, a comma, the colon itself — which
/// covers a formatted gradient without letting yesterday's declaration
/// claim the next line's issue. A plain wrap with no punctuation
/// leaks, and so does a declaration longer than the bounded lookback;
/// a twenty-stop gradient fits inside it, and the corpus prices the
/// wrap beside a query string whose `=` misnames the property, an
/// unknown variable (`$brand:`, `theme:`) and a Tailwind arbitrary
/// value (`bg-[#123456]`), none of which is a declaration this
/// reader can see.
fn stylesheet_colour(chars: &[char], masked: &[bool], at: usize) -> bool {
    // The hash itself has to be a colour's shape first, letters
    // included: `#fff` and `#abcdef` are colours where a colour may
    // stand, and the hashtag parser asks this same question rather
    // than counting them as labels. A longer word behind the hex
    // (`#abcdefg`, `#abc-def`) isn't the colour it starts with.
    let digits: String = chars[at + 1..]
        .iter()
        .take_while(|c| c.is_ascii_hexdigit())
        .collect();
    let behind = at + 1 + digits.len();
    if !hex_colour(&digits)
        || chars.get(behind).is_some_and(|c| {
            c.is_ascii_alphanumeric()
                || *c == '_'
                || (*c == '-'
                    && chars
                        .get(behind + 1)
                        .is_some_and(char::is_ascii_alphanumeric))
        })
    {
        return false;
    }
    let mut start = at;
    while start > 0 && at - start < 1024 {
        let held = chars[start - 1];
        if matches!(held, ';' | '{' | '}') {
            break;
        }
        if held == '\n' {
            // Cross the line only where punctuation says the
            // declaration continues: `linear-gradient(`, a stop's
            // comma, or `border:` with its value on the next line.
            let mut before = start - 1;
            while before > 0 && matches!(chars[before - 1], ' ' | '\t' | '\r') {
                before -= 1;
            }
            if before == 0 || !matches!(chars[before - 1], '(' | ',' | ':' | '=' | '/') {
                break;
            }
        }
        start -= 1;
    }
    let Some(separator) = (start..at)
        .rev()
        .find(|&held| !masked[held] && matches!(chars[held], ':' | '='))
    else {
        return false;
    };
    let mut end = separator;
    // A quoted key keeps its closing quote in front of the colon.
    while end > start && matches!(chars[end - 1], ' ' | '\t' | '\n' | '"' | '\'') {
        end -= 1;
    }
    let mut begin = end;
    while begin > start
        && !masked[begin - 1]
        && (chars[begin - 1].is_ascii_alphanumeric() || matches!(chars[begin - 1], '-' | '_'))
    {
        begin -= 1;
    }
    let property: String = chars[begin..end].iter().collect();
    if !takes_a_colour(&property) {
        return false;
    }
    let folded = folded_property(&property);
    // Properties that really take a comma list of colours, and the
    // few that take several colours with no commas at all.
    let custom = property.starts_with("--");
    let list = custom
        || folded.contains("shadow")
        || matches!(
            folded.as_str(),
            "background" | "backgroundimage" | "mask" | "maskimage"
        );
    // How many colours stand outside parentheses before one more
    // hash stops being part of the declaration. `border-color`
    // takes four and its block and inline kin two, so a fifth hash
    // is somebody's next thought the way a second one is elsewhere.
    let arity = match folded.as_str() {
        "bordercolor" => 4,
        "borderblockcolor" | "borderinlinecolor" | "scrollbarcolor" => 2,
        _ => 1,
    };
    let value: Vec<char> = (separator + 1..at)
        .filter(|&held| !masked[held])
        .map(|held| chars[held])
        .collect();
    // Tokens with the parenthesis depth they stood at, so a comma or a
    // colour inside `color-mix(…)` isn't the declaration's own, and
    // a `url(…)` path doesn't answer to CSS vocabulary.
    let mut tokens: Vec<(String, usize, bool)> = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut top_comma = false;
    let mut held = String::new();
    let flush = |held: &mut String, stack: &[String], tokens: &mut Vec<(String, usize, bool)>| {
        if !held.is_empty() {
            tokens.push((
                std::mem::take(held).to_ascii_lowercase(),
                stack.len(),
                stack
                    .iter()
                    .any(|name| matches!(name.as_str(), "url" | "src")),
            ));
        }
    };
    for c in value {
        if c.is_whitespace() || matches!(c, ',' | '(' | ')' | '/' | '"' | '\'' | '`') {
            flush(&mut held, &stack, &mut tokens);
            match c {
                ',' if stack.is_empty() => {
                    top_comma = true;
                    // The comma is what earns a list property
                    // another colour, so it stands in the token
                    // run where it fell.
                    tokens.push((",".to_owned(), 0, false));
                }
                '(' => stack.push(
                    tokens
                        .last()
                        .map(|(token, _, _)| token.clone())
                        .unwrap_or_default(),
                ),
                ')' => {
                    stack.pop();
                }
                _ => {}
            }
        } else {
            held.push(c);
        }
    }
    flush(&mut held, &stack, &mut tokens);
    // A hash inside parentheses belongs to its function, so the
    // declaration's own arity doesn't judge `color-mix(…)`'s stops.
    let inside_a_call = !stack.is_empty();
    if top_comma && !list && !inside_a_call {
        return false;
    }
    let gradient = tokens
        .iter()
        .any(|(token, _, _)| token.contains("gradient") || token == "color-mix");
    let calculation = tokens
        .iter()
        .any(|(token, _, _)| matches!(token.as_str(), "calc" | "min" | "max" | "clamp"));
    // A relative colour borrows `from` and its channel letters
    // (`rgb(from #123456 r g b)`), inside the call alone.
    let relative = tokens.iter().any(|(token, _, _)| {
        matches!(
            token.as_str(),
            "rgb" | "rgba" | "hsl" | "hsla" | "hwb" | "lab" | "lch" | "oklab" | "oklch" | "color"
        )
    });
    let mut colours_stood = 0;
    let mut layer_colours = 0;
    for (token, depth, in_url) in &tokens {
        if *in_url {
            continue;
        }
        if token == "," {
            layer_colours = 0;
            continue;
        }
        // A CSS-wide keyword is the whole value, so a hash behind
        // one at the top level is somebody's next thought.
        if *depth == 0
            && matches!(
                token.as_str(),
                "inherit" | "initial" | "unset" | "revert" | "revert-layer"
            )
        {
            return false;
        }
        let token = token.strip_prefix('!').unwrap_or(token);
        // A hash that isn't a colour's shape ends the declaration
        // outright, rather than merely not being a colour.
        if token.strip_prefix('#').is_some_and(|hex| !hex_colour(hex)) {
            return false;
        }
        let colour = if token.starts_with('#')
            || CSS_COLOURS.contains(&token)
            || matches!(
                token,
                "rgb"
                    | "rgba"
                    | "hsl"
                    | "hsla"
                    | "hwb"
                    | "lab"
                    | "lch"
                    | "oklab"
                    | "oklch"
                    | "color"
                    | "color-mix"
                    | "light-dark"
            ) {
            true
        } else if CSS_KEYWORDS.contains(&token)
            || CSS_FUNCTIONS.contains(&token)
            || css_number(token)
            || (token.starts_with("--")
                && token.len() > 2
                && token[2..]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
            || (*depth > 0
                && ((gradient && matches!(token, "to" | "at" | "from" | "in"))
                    || (calculation && matches!(token, "+" | "-" | "*"))
                    || (relative
                        && matches!(
                            token,
                            "from"
                                | "r"
                                | "g"
                                | "b"
                                | "h"
                                | "s"
                                | "l"
                                | "c"
                                | "a"
                                | "x"
                                | "y"
                                | "z"
                                | "w"
                        ))))
        {
            false
        } else {
            return false;
        };
        if colour && *depth == 0 {
            colours_stood += 1;
            layer_colours += 1;
        }
    }
    inside_a_call
        || custom
        || if list {
            layer_colours < 1
        } else {
            colours_stood < arity
        }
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
        // `:thread:123` and its kinds, under the renderer's own
        // grammar (`render::short_ref_tokens`) rather than a looser
        // idea of it: nothing alphanumeric, `_` or `:` glued in
        // front, a thread number zero-padded to three digits and
        // never zero, every other kind in plain decimal with no
        // leading zero. A refused tagged run gets skipped whole, as
        // the renderer skips it, so its digits can't come back as
        // something else. `:thread:123456789012345` counts, because
        // the renderer treats it as an unresolved token, and
        // agreeing with the page is worth more than an invented
        // digit cap. `x:thread:123` doesn't.
        if chars[i] == ':'
            && (i == 0
                || masked[i - 1]
                || !(chars[i - 1].is_ascii_alphanumeric() || matches!(chars[i - 1], '_' | ':')))
        {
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
                if end > start {
                    let digits: String = chars[start..end].iter().collect();
                    let canonical = digits.parse::<u64>().is_ok_and(|number| {
                        number != 0
                            && if *kind == ":thread:" {
                                digits == format!("{number:03}")
                            } else {
                                digits == number.to_string()
                            }
                    });
                    if canonical {
                        out.push((i, end, chars[i..end].iter().collect()));
                    }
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
        // A declaration settles its own colours. A bare colour word
        // with no colon (`color #123456 is the background`) settles
        // only a canonical three- or six-digit hex, since `the border
        // #3463 landed` is an issue standing beside a noun; a
        // four-digit colour written that way is the priced leak.
        if stylesheet_colour(chars, masked, i)
            || (matches!(digits, 3 | 6)
                && matches!(
                    word_before(chars, masked, start).as_str(),
                    "color"
                        | "colour"
                        | "background"
                        | "hex"
                        | "border"
                        | "fill"
                        | "stroke"
                        | "outline"
                ))
        {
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

/// Which kind of head opened a label. Capitalisation only means
/// something in the middle of a sentence, so the caller has to know
/// whether a head earned its place from a list, from its own caps,
/// or from a capital English may have supplied for free.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HeadKind {
    Closed,
    Acronym,
    Open,
}

impl HeadKind {
    fn letter_ok(self) -> bool {
        self != Self::Acronym
    }
}

/// Words a number quantifies rather than labels. `Alice 3 times`
/// and `Team 5 people` aren't labels in any position, and neither
/// is `we test 3 times`, where a closed head used as a verb would
/// otherwise invent one.
const COUNT_WORDS: &[&str] = &[
    "times",
    "people",
    "persons",
    "second",
    "seconds",
    "minute",
    "minutes",
    "hour",
    "hours",
    "day",
    "days",
    "week",
    "weeks",
    "month",
    "months",
    "year",
    "years",
    "millisecond",
    "milliseconds",
    "ms",
];

/// Whether `head` may open an ordinal label, and how the label spells
/// it. A closed head counts in any case, a capitalised word counts
/// where it isn't sentence grammar or a date, and an acronym counts
/// in front of a number (`PR 12`) without also counting as itself.
fn label_head(head: &str) -> Option<(String, HeadKind)> {
    let lower = head.to_lowercase();
    if LABEL_HEADS.contains(&lower.as_str()) {
        let mut spelled = lower.clone();
        if let Some(first) = spelled.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        return Some((spelled, HeadKind::Closed));
    }
    if let Some(held) = acronym(head) {
        return Some((held, HeadKind::Acronym));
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
        return Some((head.to_owned(), HeadKind::Open));
    }
    None
}

/// Closed heads that are ordinary verbs as readily as nouns. A
/// subject, a modal or an imperative adverb in front of one of these
/// in lowercase settles which one it is, whatever follows the digit:
/// `we test 3 today` and `then run 4` hold no label, while `the
/// test 3 failed` and a capitalised `Test 3` mid-sentence keep
/// theirs.
const VERB_HEADS: &[&str] = &[
    "attempt", "batch", "box", "bucket", "build", "check", "class", "figure", "gate", "group",
    "level", "line", "model", "page", "pass", "plan", "release", "room", "round", "run", "section",
    "seed", "shard", "slice", "slot", "sprint", "stage", "table", "task", "test", "track", "type",
    "wave",
];

/// Words that put a lowercase verb head to work as a verb.
const VERB_CUES: &[&str] = &[
    "i",
    "we",
    "you",
    "they",
    "he",
    "she",
    "it",
    "who",
    "can",
    "could",
    "will",
    "would",
    "shall",
    "should",
    "may",
    "might",
    "must",
    "to",
    "do",
    "did",
    "does",
    "don't",
    "didn't",
    "doesn't",
    "can't",
    "couldn't",
    "won't",
    "wouldn't",
    "shouldn't",
    "mustn't",
    "cannot",
    "please",
    "let's",
    "lets",
    "we'll",
    "they'll",
    "you'll",
    "i'll",
    "gonna",
    "wanna",
    "gotta",
    "let",
    "help",
    "then",
    "also",
    "just",
    "now",
    "first",
    "next",
    "finally",
    "quickly",
    "manually",
    "always",
    "never",
    "often",
    "usually",
    "really",
    "simply",
];

/// Plurals whose spelling doesn't end in a plain `s`, singular words
/// that end in one, and a short run of predicate verbs. The verbs
/// (`waits`, `owns`, `remains`) are there because `Gate 3 waits` is a
/// label doing something, where `checks` and `hosts` stay plural
/// nouns: `run 4 checks` is the shape being refused, and a label in
/// front of one of those is a priced miss. That list is a sample of
/// intransitive verbs rather than the class, and it's deliberately not
/// grown by whoever reviews it next — `Python 3 ships today` and
/// `Zephyr 2 blocks lanes` read exactly like `test 3 ships` and
/// `test 3 sports cars` by shape, so the corpus prices predicate
/// labels in quantity instead of the list quietly absorbing every
/// verb somebody happened to probe.
const IRREGULAR_PLURALS: &[&str] = &[
    "people",
    "children",
    "men",
    "women",
    "feet",
    "teeth",
    "geese",
    "mice",
    "series",
    "species",
    "data",
    "media",
    "criteria",
    "phenomena",
    "indices",
    "matrices",
    "vertices",
    "oxen",
    "deer",
    "sheep",
    "fish",
    "aircraft",
    "staff",
];
const NOT_PLURALS: &[&str] = &[
    "does",
    "yes",
    "always",
    "afterwards",
    "besides",
    "towards",
    "perhaps",
    "news",
    "waits",
    "owns",
    "remains",
    "stands",
    "belongs",
    "depends",
    "seems",
    "exists",
    "continues",
    "begins",
    "goes",
    "comes",
    "sits",
    "lies",
    "matters",
    "happens",
    "arrives",
    "carries",
    "holds",
    "covers",
    "takes",
    "makes",
    "gives",
    "shows",
    "keeps",
    "leaves",
    "moves",
    "looks",
    "feels",
    "grows",
    "rises",
    "starts",
    "works",
    "needs",
];

/// Singular words whose spelling ends in `s`, where spelling alone
/// doesn't settle it: function words, Latin `-us` and Greek `-as`/`-os`
/// nouns, and the `-ics` disciplines. This list stays small because
/// it's the exception, not the rule — a word nobody listed reads as
/// the regular plural its spelling most often is, and an unlisted
/// singular in one of these families is a residual the changelog
/// names rather than a suffix rule that declares a whole family
/// singular by fiat.
const SINGULAR_S: &[&str] = &[
    "this",
    "his",
    "its",
    "thus",
    "plus",
    "minus",
    "news",
    "lens",
    "gas",
    "canvas",
    "atlas",
    "alias",
    "bias",
    "christmas",
    "texas",
    "kansas",
    "chaos",
    "cosmos",
    "ethos",
    "pathos",
    "rhinoceros",
    "bus",
    "status",
    "apparatus",
    "census",
    "consensus",
    "campus",
    "virus",
    "focus",
    "bonus",
    "corpus",
    "genus",
    "syllabus",
    "prospectus",
    "octopus",
    "hippopotamus",
    "nucleus",
    "cactus",
    "fungus",
    "rhombus",
    "terminus",
    "stimulus",
    "opus",
    "iris",
    "chassis",
    "debris",
    "physics",
    "mathematics",
    "economics",
    "linguistics",
    "phonetics",
    "semantics",
    "pragmatics",
    "gymnastics",
    "athletics",
    "electronics",
    "robotics",
    "mechanics",
    "thermodynamics",
];

/// Whether a word reads as a plural, by how English spells one.
///
/// An acronym with a lowercase `s` behind it (`APIs`, `CPUs`, `UIs`,
/// `P0s`) is unambiguous, so it's judged before lowercasing erases
/// the evidence. A regular plural then counts whatever vowel stands
/// in front of its `s` — `schemas`, `replicas`, `menus`, `photos`,
/// lowercase `apis`, and the `-es` spellings `buses` and `classes`
/// alike — because the suffix rule this replaces rejected every
/// `-as`, `-us`, `-is` and `-os` word and so invented a label from
/// half the technical nouns chat counts. What spelling excludes is
/// narrower and real: no regular plural ends in `ss` (`class` takes
/// `-es`), and Greek `-sis`/`-xis` nouns (`analysis`, `crisis`,
/// `axis`) aren't plurals either. The singulars spelling can't
/// settle live in `SINGULAR_S`, which keeps `Physics 101`,
/// `Atlas 3` and `Status 4` standing.
fn plural_word(core: &str) -> bool {
    let segment = core.rsplit('-').next().unwrap_or(core);
    if let Some(base) = segment.strip_suffix('s') {
        if base.len() >= 2
            && base.chars().any(|c| c.is_ascii_uppercase())
            && base
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            return true;
        }
    }
    let lower = core.to_lowercase();
    let word = lower.rsplit('-').next().unwrap_or(&lower);
    if IRREGULAR_PLURALS.contains(&word) {
        return true;
    }
    !NOT_PLURALS.contains(&word)
        && !SINGULAR_S.contains(&word)
        && word.len() >= 3
        && word.chars().all(|c| c.is_ascii_lowercase())
        && word.ends_with('s')
        && !word.ends_with("ss")
        && !word.ends_with("sis")
        && !word.ends_with("xis")
}

/// Words that can't stand between a digit and the noun it quantifies,
/// because each one ends the noun phrase or starts something else.
const NOUN_PHRASE_STOPS: &[&str] = &[
    "a",
    "an",
    "the",
    "and",
    "or",
    "but",
    "if",
    "when",
    "while",
    "before",
    "after",
    "because",
    "so",
    "then",
    "than",
    "that",
    "which",
    "who",
    "whom",
    "whose",
    "where",
    "why",
    "how",
    "is",
    "was",
    "are",
    "were",
    "be",
    "been",
    "being",
    "has",
    "have",
    "had",
    "do",
    "does",
    "did",
    "will",
    "would",
    "can",
    "could",
    "should",
    "may",
    "might",
    "must",
    "not",
    "no",
    "yes",
    "in",
    "on",
    "at",
    "for",
    "with",
    "from",
    "by",
    "to",
    "into",
    "onto",
    "over",
    "under",
    "about",
    "between",
    "through",
    "during",
    "per",
    "via",
    "as",
    "like",
    "near",
    "behind",
    "beside",
    "again",
    "now",
    "today",
    "yesterday",
    "tomorrow",
    "here",
    "there",
    "first",
    "next",
    "it",
    "they",
    "we",
    "you",
    "he",
    "she",
    "i",
    "this",
    "these",
    "those",
    "them",
    "him",
    "her",
    "us",
    "me",
    "its",
    "their",
    "our",
    "your",
    "my",
    "his",
    "once",
    "still",
    "already",
    "just",
    "also",
    "only",
    "even",
    "back",
    "up",
    "down",
    "out",
    "off",
    "away",
    "together",
    "since",
    "unless",
    "until",
    "although",
    "though",
    "whether",
    "whereas",
    "against",
    "without",
    "within",
    "upon",
    "among",
    "across",
    "along",
    "around",
    "beyond",
    "despite",
    "except",
    "toward",
    "towards",
    "instead",
];

fn raw_prefix<'a>(raw: &'a str, core: &str) -> &'a str {
    &raw[..raw.find(core).unwrap_or(0)]
}

fn raw_suffix<'a>(raw: &'a str, core: &str) -> &'a str {
    let at = raw.find(core).unwrap_or(0) + core.len();
    raw.get(at..).unwrap_or_default()
}

/// Spelled cardinals, for a partitive that spells its whole
/// (`3 out of five lanes`). Numbers are a closed class the way CSS
/// keywords are, so the list is whole rather than sampled.
const NUMBER_WORDS: &[&str] = &[
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
    "twenty",
    "thirty",
    "forty",
    "fifty",
    "sixty",
    "seventy",
    "eighty",
    "ninety",
    "hundred",
    "thousand",
    "dozen",
    "million",
    "billion",
];

/// A word English slips between the parts of a clause, which the
/// verb lookback steps over and a pronoun whole may end in front of:
/// negation and its kin, the degree adverbs chat uses most, `please`,
/// and any lowercase `-ly` word. Adverbs aren't a closed class, so
/// this names the ones the code knows rather than the class, and one
/// it doesn't know stays part of the priced remainder wherever this
/// is asked.
fn steps_aside(core: &str) -> bool {
    matches!(
        core.to_lowercase().as_str(),
        "not"
            | "all"
            | "both"
            | "even"
            | "still"
            | "perhaps"
            | "maybe"
            | "indeed"
            | "ever"
            | "too"
            | "rather"
            | "soon"
            | "again"
            | "later"
            | "once"
            | "twice"
            | "together"
            | "instead"
            | "meanwhile"
            | "please"
            | "very"
            | "quite"
            | "so"
            | "pretty"
            | "more"
            | "most"
            | "less"
            | "least"
            | "much"
            | "almost"
            | "well"
    ) || (core.len() >= 4 && core.ends_with("ly") && core.chars().all(|c| c.is_ascii_lowercase()))
}

/// Whether the digit at `tail` quantifies a noun behind it.
/// `we test 3 lanes` is the plain shape, but chat puts modifiers in
/// the way just as often (`3 new lanes`, `4 more checks`, `5 CI
/// images`, `3 brand new freshly created gate lanes`), commas inside
/// an adjective list included (`3 new, fast lanes`, and the same
/// list joined by `and`, `but` or `or` where an adjective stands
/// on both sides), and a partitive says it with `of` or `out of`
/// (`3 of the lanes`, `3 of 5 lanes`, `3 out of five small hosts`,
/// `4 of them`, a pronoun whole in `3 of those` or `3 of mine`
/// where the clause ends or a known adverb follows, `3 more of the
/// lanes`, and a grouped whole in `3 of 5,000 lanes`). Anything
/// that gives this shape no anchor it knows stays priced — a
/// wordier partitive (`3 out of a total of five lanes`), or a
/// pronoun whole other content follows (`3 of those failed`, where
/// the verb reads as a modifier with no noun behind it) —
/// since growing the shape list is what this rule exists to avoid. A digit whose own
/// phrase a comma or a full stop already ended quantifies nothing
/// behind it, which isn't the same comma as the adjective list's, and
/// a function word ends the search. That's what keeps `Box 5 again`,
/// `Slot 9 took Shard 2`, `Step 12 of 14` and `Version 2 of the
/// record` standing, while the partitive's stricter shape — an
/// optional determiner run, one optional number, a few modifiers, then
/// the plural — keeps `Version 2 of the record carries Page 5` from
/// borrowing a noun out of the next clause. A real label with a whole
/// behind it pays for all of this (`Step 12 of 14 checks passed`), and
/// so does one whose next clause puts a plural within reach of the
/// punctuation and conjunctions this walk steps over (`build 5
/// landed, green lanes restarted`, and the same line joined by
/// `and`, `but` or `or`); the corpus prices both sides, beside
/// the comma-then-plural clause the rule doesn't borrow from. The search stays bounded
/// at a handful of tokens, so a longer modifier run than that is a
/// residual rather than a scan.
fn quantified_noun(raws: &[&str], cores: &[&str], tail: usize) -> bool {
    if raw_suffix(raws[tail], cores[tail]).chars().any(|c| {
        matches!(
            c,
            ',' | '.' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '|' | '/'
        )
    }) {
        return false;
    }
    let modifier = |core: &str| {
        !core.is_empty()
            && core.chars().any(|c| c.is_alphabetic())
            && !NOUN_PHRASE_STOPS.contains(&core.to_lowercase().as_str())
    };
    // Punctuation that ends a noun phrase. A comma isn't here, since an
    // adjective list carries its own.
    let ends = |at: usize| {
        raw_suffix(raws[at], cores[at])
            .chars()
            .any(|c| matches!(c, '.' | ';' | ':' | '!' | '?' | '|' | '/' | ')' | ']' | '}'))
    };
    let Some(first) = cores.get(tail + 1) else {
        return false;
    };
    // `3 more of the lanes` puts its comparison in front of the
    // partitive rather than behind it.
    let lead = if matches!(first.to_lowercase().as_str(), "more" | "less" | "fewer")
        && !ends(tail + 1)
        && cores
            .get(tail + 2)
            .is_some_and(|held| held.eq_ignore_ascii_case("of") || held.eq_ignore_ascii_case("out"))
    {
        tail + 2
    } else {
        tail + 1
    };
    let partitive = if cores[lead].eq_ignore_ascii_case("of") {
        Some(lead + 1)
    } else if cores[lead].eq_ignore_ascii_case("out")
        && !ends(lead)
        && cores
            .get(lead + 1)
            .is_some_and(|held| held.eq_ignore_ascii_case("of"))
    {
        Some(lead + 2)
    } else {
        None
    };
    if let Some(mut at) = partitive {
        // A pronoun is the whole on its own (`3 of those`, `3 of
        // mine`, `3 of all of them`'s shorter kin), where the clause
        // ends or a function word or a known adverb follows. A noun
        // behind it makes it a determiner instead, which the run
        // below reads, and other content behind it (`3 of those
        // failed`) is the priced remainder: shape can't tell that
        // verb from a modifier whose noun never came, and adverbs
        // aren't a closed class this could finish.
        {
            let pronoun = if cores
                .get(at)
                .is_some_and(|held| held.eq_ignore_ascii_case("all"))
                && cores.get(at + 1).is_some_and(|held| {
                    matches!(held.to_lowercase().as_str(), "those" | "these" | "them")
                }) {
                at + 1
            } else {
                at
            };
            if cores.get(pronoun).is_some_and(|held| {
                matches!(
                    held.to_lowercase().as_str(),
                    "those"
                        | "these"
                        | "them"
                        | "all"
                        | "both"
                        | "each"
                        | "either"
                        | "neither"
                        | "us"
                        | "you"
                        | "mine"
                        | "yours"
                        | "his"
                        | "hers"
                        | "ours"
                        | "theirs"
                )
            }) && cores.get(pronoun + 1).is_none_or(|next| {
                NOUN_PHRASE_STOPS.contains(&next.to_lowercase().as_str())
                    || steps_aside(next)
                    || ends(pronoun)
                    || raw_suffix(raws[pronoun], cores[pronoun]).contains(',')
            }) {
                return true;
            }
        }
        // Determiners, then one number where the whole is spelled or
        // counted out. A comma on either ends the partitive, which is
        // how `Step 12 of 14, then step 13` keeps its label.
        for _ in 0..2 {
            let Some(core) = cores.get(at) else {
                return false;
            };
            if !matches!(
                core.to_lowercase().as_str(),
                "the"
                    | "these"
                    | "those"
                    | "our"
                    | "their"
                    | "your"
                    | "my"
                    | "his"
                    | "her"
                    | "its"
                    | "all"
                    | "both"
            ) {
                break;
            }
            if ends(at) || raw_suffix(raws[at], core).contains(',') {
                return false;
            }
            at += 1;
        }
        if let Some(core) = cores.get(at) {
            let grouped = core.split_once(',').is_some_and(|(lead, rest)| {
                (1..=3).contains(&lead.len())
                    && lead.chars().all(|c| c.is_ascii_digit())
                    && rest
                        .split(',')
                        .all(|group| group.len() == 3 && group.chars().all(|c| c.is_ascii_digit()))
            });
            let number = grouped
                || (!core.is_empty() && core.chars().all(|c| c.is_ascii_digit()))
                || NUMBER_WORDS.contains(&core.to_lowercase().as_str());
            if number {
                if ends(at) || raw_suffix(raws[at], core).contains(',') {
                    return false;
                }
                at += 1;
            }
        }
        let mut comma = false;
        for seen in 0.. {
            let Some(core) = cores.get(at) else {
                return false;
            };
            if core.eq_ignore_ascii_case("them") || plural_word(core) {
                // An adjective list's comma wants another adjective
                // behind it (`3 of the new, fast lanes`). A plural
                // straight behind a comma opens the next clause
                // instead (`Version 2 of the record, lanes moved`),
                // and borrowing it would cost the label.
                return !comma;
            }
            // An adjective list joined by a conjunction, with an
            // adjective on both sides of it.
            if seen > 0
                && !comma
                && matches!(core.to_lowercase().as_str(), "and" | "but" | "or")
                && !ends(at)
                && cores
                    .get(at + 1)
                    .is_some_and(|next| modifier(next) && !plural_word(next))
            {
                at += 1;
                continue;
            }
            if seen == 3 || !modifier(core) || ends(at) {
                return false;
            }
            comma = raw_suffix(raws[at], core).contains(',');
            at += 1;
        }
        return false;
    }
    let mut comma = false;
    let mut seen = 0;
    let mut at = tail + 1;
    while at < cores.len() && at <= tail + 8 {
        let core = cores[at];
        if plural_word(core) {
            return !comma;
        }
        if seen > 0
            && !comma
            && matches!(core.to_lowercase().as_str(), "and" | "but" | "or")
            && !ends(at)
            && cores
                .get(at + 1)
                .is_some_and(|next| modifier(next) && !plural_word(next))
        {
            at += 1;
            continue;
        }
        if seen == 5 || !modifier(core) || ends(at) {
            return false;
        }
        comma = raw_suffix(raws[at], core).contains(',');
        seen += 1;
        at += 1;
    }
    false
}

/// Whether something in front of a lowercase verb head puts it to
/// work as a verb, looking back over the words English slips between
/// a subject and its verb.
///
/// The anchor can be a listed cue — a pronoun, a modal, `please`,
/// `then` — or any plural noun, since `teams test 3` and `operators
/// check 8` use the head the same way `we test 3` does and a list of
/// subjects would only sample them. Negation, `all` and adverbs stand
/// in the way as often as not, so the lookback steps over `not`, `all`,
/// `both`, their kin and any lowercase `-ly` word: `we do not test 3`,
/// `we can safely test 3`, `please carefully check 8`, `let's all test
/// 3` and `our teams regularly test 3` all reach their anchor, and
/// the degree adverbs chat uses most are transparent beside the
/// `-ly` ones (`we can very carefully test 3`, `quite`, `so`,
/// `pretty`, `more`). A question inverts its auxiliary and its
/// subject, so a singular subject reaches a base verb there and
/// almost nowhere else: an auxiliary behind one subject token, or
/// behind a determiner and its noun, anchors `can someone test 3`,
/// `will Bob build 5` and `does the team test 3`; determiners are
/// a small closed set, so the list holds the ordinary ones whole
/// (`can each lane test 3`, `will no gate check 8`, `will which
/// lane run 4`), and a curly contraction or an apostrophe in a name
/// is the same token. A subject that
/// runs longer (`can the team in Berlin test 3`, `can Alice and
/// Bob test 3`) is priced rather than parsed. An
/// adverb alone isn't an anchor, though, and that line is what keeps
/// `the nightly build 5 failed` a label instead of a verb with an
/// adjective in front of it. The price stands beside it: a bare
/// imperative has no anchor at all (`test 3, run 4 and build 5 before
/// lunch`, `carefully check 8`), a coordinated or collective subject
/// isn't plural in spelling (`Alice and Bob test 3`, `the crew check
/// 8`), and a plural noun in front of a real label in chat's elliptical
/// register reads as its subject. Refusing fragment-start verb heads
/// whole would close the imperatives and take `build 5 is green` with
/// them, so the corpus prices these inventions instead. A separator
/// ends the lookback, because `lanes, test 3 is red` is a list rather
/// than a clause.
fn verb_cued(raws: &[&str], cores: &[&str], head: usize) -> bool {
    let mut at = head;
    let mut skipped = 0;
    while at > 0 {
        at -= 1;
        let core = cores[at];
        if core.is_empty() {
            return false;
        }
        let lower = core.to_lowercase();
        if VERB_CUES.contains(&lower.as_str()) {
            // `then, test 3` keeps its cue; a sentence that already
            // ended doesn't lend one to the next.
            return !raw_suffix(raws[at], core)
                .chars()
                .any(|c| matches!(c, '.' | '!' | '?' | ';'));
        }
        let transparent = steps_aside(core);
        if transparent && skipped < 4 && !opens_fragment_after(raws[at]) {
            skipped += 1;
            continue;
        }
        if plural_word(core) {
            return !opens_fragment_after(raws[at]);
        }
        // A question: the auxiliary stands behind its subject
        // rather than in front of the verb. One subject token, or a
        // determiner and its noun, is the whole of the rule, and no
        // separator may stand inside it.
        let auxiliary = |at: usize| {
            // A curly apostrophe is the same contraction.
            matches!(
                cores[at].to_lowercase().replace('\u{2019}', "'").as_str(),
                "can"
                    | "could"
                    | "will"
                    | "would"
                    | "shall"
                    | "should"
                    | "may"
                    | "might"
                    | "must"
                    | "do"
                    | "does"
                    | "did"
                    | "cannot"
                    | "can't"
                    | "couldn't"
                    | "won't"
                    | "wouldn't"
                    | "shouldn't"
                    | "mustn't"
                    | "don't"
                    | "doesn't"
                    | "didn't"
            ) && !opens_fragment_after(raws[at])
        };
        let word = |at: usize| {
            !cores[at].is_empty()
                && cores[at]
                    .chars()
                    .all(|c| c.is_ascii_alphabetic() || matches!(c, '-' | '\'' | '\u{2019}'))
                && !opens_fragment_after(raws[at])
        };
        if opens_fragment_after(raws[at]) || !word(at) {
            return false;
        }
        if at >= 1 && auxiliary(at - 1) {
            return true;
        }
        return at >= 2
            && matches!(
                cores[at - 1].to_lowercase().as_str(),
                "the"
                    | "a"
                    | "an"
                    | "this"
                    | "that"
                    | "these"
                    | "those"
                    | "our"
                    | "your"
                    | "my"
                    | "his"
                    | "her"
                    | "its"
                    | "their"
                    | "each"
                    | "every"
                    | "any"
                    | "another"
                    | "one"
                    | "some"
                    | "no"
                    | "either"
                    | "neither"
                    | "both"
                    | "all"
                    | "which"
                    | "what"
                    | "whose"
            )
            && word(at - 1)
            && auxiliary(at - 2);
    }
    false
}

/// Whether the token behind `raw` opens a fragment. A full stop is
/// only one of the ways chat separates one status from the next, and
/// treating it as the only one left the commonest register counting
/// its counts: `update, Lanes 3 failed, Messages 12 arrived` and
/// `status — Lanes 3 failed — Messages 12 arrived` invented every
/// label in them. Commas, dashes, pipes, slashes, bullets, colons and
/// semicolons therefore open a fragment the way a heading colon
/// already did. The loss is a real label behind one of them — the
/// `Zephyr 2` in a comma list, `Phase: Python 3 landed` — and the
/// corpus prices each shape rather than hiding it. Closing quotes
/// and brackets come off first, so `"Lanes 3 failed." Messages 12`
/// still sees the boundary.
fn opens_fragment_after(raw: &str) -> bool {
    raw.trim_end_matches(['"', '\'', '\u{201d}', '\u{2019}', ')', ']', '}', '*', '_'])
        .chars()
        .last()
        .is_some_and(|c| {
            matches!(
                c,
                '.' | '!'
                    | '?'
                    | ';'
                    | ':'
                    | ','
                    | '|'
                    | '/'
                    | '-'
                    | '\u{2014}'
                    | '\u{2013}'
                    | '\u{2022}'
                    | '\u{00b7}'
                    | '\u{2026}'
            )
        })
}

/// Whether a token's own opening punctuation puts it at a fragment's
/// start: a quoted or bracketed status, or a dash glued to the word
/// behind it. Emphasis isn't here, since `**Row 7**` is the same
/// label with its coat on.
fn opens_its_own_fragment(raw: &str, core: &str) -> bool {
    raw_prefix(raw, core).chars().any(|c| {
        matches!(
            c,
            '(' | '['
                | '{'
                | '"'
                | '\''
                | '\u{201c}'
                | '\u{2018}'
                | '\u{2014}'
                | '\u{2013}'
                | '-'
                | '|'
                | '/'
                | '\u{2022}'
                | '\u{00b7}'
                | '>'
        )
    })
}

/// Whether a head and its tail stand cleanly beside each other. A
/// colon or an equals sign on the head makes it a heading whose value
/// is a count (`Lanes: 3 failed and Messages: 12 arrived`), and a
/// comma between them isn't how anybody writes a label. Emphasis and
/// the `#` of `Gate #3` stay.
fn clean_gap(raws: &[&str], cores: &[&str], head: usize) -> bool {
    raw_suffix(raws[head], cores[head])
        .chars()
        .all(|c| matches!(c, '*' | '_' | '~' | '"' | '\'' | '\u{201d}' | '\u{2019}'))
        && raw_prefix(raws[head + 1], cores[head + 1])
            .chars()
            .all(|c| {
                matches!(
                    c,
                    '*' | '_' | '~' | '#' | '"' | '\'' | '\u{201c}' | '\u{2018}'
                )
            })
}

/// Label shapes in one line of prose. Ordinals eat their tokens first,
/// so `ROW 7` is one label rather than an acronym beside one, and a
/// line that mostly shouts contributes ordinals alone: caps there are
/// emphasis, and telling its one real acronym from the rest is
/// exactly the guess this module won't make.
///
/// An open capitalised head has to earn its capital
/// (`#3463 glossary-reference-classes`). In the middle of a sentence
/// `Python 3` and `Zephyr 2` are labels, while at the start of a
/// fragment English capitalises whatever stands there, and the first
/// version counted `Lanes 3`, `Messages 12`, `People 5` and
/// `Errors 3` from one ordinary line of counts. A spaced digit tail
/// behind an open head therefore counts only where no separator put
/// the head first. A hyphenated label such as `Zephyr-2` counts
/// anywhere, since nobody writes a count that way, but a letter tail
/// no longer does: `Moonbase B` and `Alice B` are the same shape, and
/// only the closed heads keep it.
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
    let mut fragment_start = true;
    while i < cores.len() {
        let core = cores[i];
        if core.is_empty() {
            // An empty core mustn't clear the flag, or a bullet or a
            // heading mark would launder the token behind it. It may
            // still open a sentence, as a lone ellipsis does.
            fragment_start = fragment_start || opens_fragment_after(raws[i]);
            i += 1;
            continue;
        }
        let opens = fragment_start || opens_its_own_fragment(raws[i], core);
        fragment_start = opens_fragment_after(raws[i]);
        // A token that opens with `#` isn't prose for this scan. The
        // hashtag parser refused `#PINNED`, and it shouldn't return
        // here as the acronym `PINNED`.
        if raws[i][..raws[i].find(core).unwrap_or(0)].contains('#') {
            i += 1;
            continue;
        }
        // A spaced ordinal, where the tail isn't a percentage or a
        // clock the core trimming already hid.
        if let (Some((head, kind)), Some(next)) = (label_head(core), cores.get(i + 1)) {
            if !raws[i + 1].contains('%') {
                if let Some(tail) = label_tail(next, kind.letter_ok()) {
                    let digits = tail.chars().next().is_some_and(|c| c.is_ascii_digit());
                    // A plain digit is the ambiguous tail. `2b`
                    // carries its own evidence, and nobody quantifies
                    // a noun with it.
                    let plain = digits && tail.chars().all(|c| c.is_ascii_digit());
                    let lowercase = !core.chars().any(|c| c.is_ascii_uppercase());
                    // A number in front of a count word quantifies
                    // that word, for any head.
                    let counted = digits
                        && cores.get(i + 2).is_some_and(|held| {
                            COUNT_WORDS.contains(&held.to_lowercase().as_str())
                        });
                    // A digit with a plural noun behind it quantifies
                    // that noun, where the head hasn't already earned
                    // its capital. A closed head in lowercase or at a
                    // fragment's start is a verb or a status until
                    // proven otherwise (`we test 3 lanes`, `Run 4
                    // checks`), and an open head is a common noun as
                    // readily as a name (`Team 5 members`). A closed
                    // head capitalised mid-sentence and an acronym
                    // keep their labels, since `we saw Gate 3 checks
                    // fail` and `PR 12 checks failed` are what a
                    // capital is for. At a fragment's start the same
                    // `Gate 3 checks failed` hasn't earned it and reads
                    // as a count, which the corpus prices rather than
                    // an example quietly implying both positions work;
                    // `Python 3 packages broke` is the priced miss on
                    // the open side, beside the predicate labels.
                    let quantified = plain
                        && (kind == HeadKind::Open
                            || (kind == HeadKind::Closed && (lowercase || opens)))
                        && quantified_noun(&raws, &cores, i + 1);
                    // A subject or a modal in front of a lowercase
                    // verb head settles it even where the noun went
                    // unsaid, over whatever English slips between them.
                    let verb = plain
                        && kind == HeadKind::Closed
                        && lowercase
                        && VERB_HEADS.contains(&core.to_lowercase().as_str())
                        && verb_cued(&raws, &cores, i);
                    // A plural open head with a plain digit behind it
                    // is chat's inverted count register, in every
                    // position. Separators were the wrong place to
                    // close it, since chat joins status clauses with
                    // `and`, `but`, `while`, `so` and `then`, numbers
                    // them `1) 2)`, and splits them with arrows, plus
                    // signs, check marks and emoji just as readily as
                    // with commas — while treating `and` as a separator
                    // would give up the `Zephyr 2` in `we use Python 3
                    // and Zephyr 2` beside it. The head itself carries
                    // the distinction: `Lanes`, `Messages`, `Errors`,
                    // `Hosts` and `People` are plural common nouns where
                    // most open label heads aren't. `Windows 11` is the
                    // obvious price, and the corpus carries it beside
                    // conjunction-joined labels that still count, so
                    // neither side is a claim without its neighbour.
                    // A plural acronym is the same register (`APIs 3
                    // failed` keeps `API`, not `API 3`), while a
                    // hyphen keeps `Windows-11`, since nobody writes a
                    // count that way — and so invents `Lanes-3`, which
                    // the corpus prices beside it.
                    let plural_count = plain && kind != HeadKind::Closed && plural_word(core);
                    // A lone capital behind an open head is a person's
                    // initial as often as a label, and shape can't tell
                    // `Alice B replied` from `Moonbase B is next`. The
                    // closed heads keep the tail that exists for them
                    // (`Plan B`, `Family A`, `Model S`), a hyphen keeps
                    // `Zephyr-B`, and the corpus prices the open labels
                    // this gives up beside the lone-capital initials it
                    // stops inventing. Two-letter initials (`Alice BK`)
                    // still read as acronyms, since that's what the
                    // shape is, and they're priced as inventions.
                    let initial = !digits && kind == HeadKind::Open;
                    if tail != "I"
                        && clean_gap(&raws, &cores, i)
                        && !counted
                        && !quantified
                        && !verb
                        && !plural_count
                        && !initial
                        && !(kind == HeadKind::Open && opens && digits)
                    {
                        out.push(format!("{head} {tail}"));
                        fragment_start = opens_fragment_after(raws[i + 1]);
                        i += 2;
                        continue;
                    }
                }
            }
        }
        // The hyphenated spelling of the same label, in any position.
        if let Some((head, tail)) = core.rsplit_once('-') {
            if let Some((spelled, kind)) = label_head(head) {
                if let Some(tail) = label_tail(tail, kind.letter_ok()).filter(|tail| tail != "I") {
                    out.push(format!("{spelled} {tail}"));
                    i += 1;
                    continue;
                }
            }
        }
        if !shouting {
            // Commas, semicolons and colons join acronyms in chat
            // (`CI,KVM;`, `API:JSON`), so each segment answers for
            // itself before slashes get a say.
            for segment in core.split([',', ';', ':']) {
                // `I/O` and `A/B`: two single capitals around a slash
                // are one name, where each half alone would be
                // grammar.
                let held: Vec<char> = segment.chars().collect();
                if held.len() == 3
                    && held[1] == '/'
                    && held[0].is_ascii_uppercase()
                    && held[2].is_ascii_uppercase()
                {
                    out.push(segment.to_owned());
                    continue;
                }
                // Slash parts count only where every part looks like
                // part of a name. `CI/CD` and `P0/P1` do; `src/CI`
                // is a path, and its last part isn't a label the
                // channel used.
                let parts: Vec<Option<String>> = segment
                    .split('/')
                    .map(|part| {
                        // `CPU-time` carries the acronym in front of
                        // an ordinary suffix; a caps suffix stays part
                        // of the name (`GPT-6` already left as an
                        // ordinal).
                        let part = part
                            .split_once('-')
                            .filter(|(_, rest)| {
                                rest.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                            })
                            .map_or(part, |(head, _)| head);
                        acronym(part)
                    })
                    .collect();
                if parts.iter().all(Option::is_some) {
                    out.extend(parts.into_iter().flatten());
                }
            }
        }
        i += 1;
    }
}

/// The key shapes compare under: normalized, with hyphens and
/// underscores read as spaces. A registered `row-7` and `GPT-6`
/// should quiet the `Row 7` and `GPT 6` this extractor spells.
fn shape_key(term: &str) -> String {
    normalize(&term.replace(['-', '_'], " "))
}

/// Every reference shape in `bodies`, each beside whether a cap cut
/// it, with labels the kept register already names left out.
///
/// `known` holds normalized terms: the definition keys and the
/// unknowns the parser kept. That set is the kept register rather
/// than everything anybody reported, because the parser truncates
/// its unknown list and a label in the cut tail never reaches here;
/// the record names that remainder on a capped or missing day
/// instead of this count claiming more than it checked. A known
/// label is already a candidate with a status of its own, so
/// counting it here as well would let one term look like two kinds
/// of progress. Slash components join the set too, since the
/// extractor splits `CI/CD` into two labels and a registered
/// `ci/cd` should quiet both. Case doesn't reopen any of it, since
/// a case-sensitive definition's wrong case is the candidate
/// extractor's business and this count shouldn't invent a second
/// opinion about it.
///
/// A cut body doesn't offer its last token. The cap can end inside
/// `www.example.com/plan` and leave `www.example.co`, which looks
/// like a perfectly good host the text never carried whole, and it
/// can leave `#34` from an issue number or `www.` from an ordinary
/// address. The last token is the only one whose completeness
/// nobody knows, so dropping it protects every class at once. The
/// cost is a small undercount whatever the cap landed on: a whole
/// last token goes where the cap found a space, and so does any label
/// or deictic phrase that spanned that token. The record already
/// carries `shown_bodies_cut` for a reader who wants to know how much
/// of the day was clipped.
#[must_use]
pub fn reference_shapes(bodies: &[(&str, bool)], known: &BTreeSet<String>) -> ReferenceShapes {
    let known: BTreeSet<String> = known
        .iter()
        .flat_map(|term| std::iter::once(shape_key(term)).chain(term.split('/').map(shape_key)))
        .filter(|key| !key.is_empty())
        .collect();
    let mut out = ReferenceShapes::default();
    for &(body, cut) in bodies {
        let body = if cut {
            let trimmed = body.trim_end();
            match trimmed.rfind(char::is_whitespace) {
                Some(at) => &trimmed[..at],
                None => "",
            }
        } else {
            body
        };
        let chars: Vec<char> = body.chars().collect();
        let mut masked = crate::labels::code_and_channel_masked_positions(&chars);
        out.linked.extend(linked_spans(&chars, &mut masked));
        for (start, end, reference) in bare_spans(&chars, &masked) {
            mask_span(&mut masked, start, end);
            out.bare.push(reference);
        }
        // Hashtags ride their own parser's spans, URLs and code
        // already masked beside the references above.
        let mut labels = Vec::new();
        for (start, end, slug) in crate::labels::hashtag_spans(&chars, &masked) {
            // Masked either way, so a colour doesn't return as prose;
            // only a hash no declaration claims is a hashtag label.
            let colour = stylesheet_colour(&chars, &masked, start);
            mask_span(&mut masked, start, end);
            if !colour {
                labels.push(format!("#{slug}"));
            }
        }
        let text = prose(&chars, &masked);
        out.deictic.extend(deictic_in(&text));
        for line in text.lines() {
            labels_in_line(line, &mut labels);
        }
        // Hashtags stood where they stood; the counts don't care, and
        // the fixtures compare multisets, so no span order survives.
        out.labels.extend(labels.into_iter().filter(|label| {
            !known.contains(&shape_key(label))
                && !known.contains(&shape_key(label.trim_start_matches('#')))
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
        cut: bool,
        labels: &'static [&'static str],
        linked: &'static [&'static str],
        bare: &'static [&'static str],
        deictic: &'static [&'static str],
    }

    const fn line(text: &'static str) -> Line {
        Line {
            text,
            cut: false,
            labels: &[],
            linked: &[],
            bare: &[],
            deictic: &[],
        }
    }

    // The tail of the corpus carries ordinary English in quantity
    // (`#3463`), and it's aimed at the rules' seams on purpose:
    // sentence starts, headings, bullets and clocks, closed heads
    // used as verbs, person initials, counts joined by punctuation
    // and by words, regular plurals and partitives, predicate
    // labels, schemes without slashes and stylesheet values in the
    // spellings a page team pastes. Each family carries both sides,
    // because a list of examples isn't a class and a corpus holding
    // only the spellings a rule was written for prices the last
    // review rather than the family it stood for. Every line expects
    // what English means rather than what the rules find, so the
    // counts look worse than a friendlier corpus would make them;
    // that is the point, and they still aren't a live-precision
    // estimate. Malformed,
    // foreign-scheme and cut addresses don't leak their insides while
    // a real bracketed host still counts, and a hex hash and a tilde
    // fence stay priced residuals.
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
        Line { labels: &["Row 7", "Row 8", "Row 9", "Row 10"], ..line("**Row 7**, (Row 8) and rows 9 and 10") },
        Line { labels: &["Wave three"], ..line("Wave three started after moonbase") },
        line("C0123456789 and U0123456789 and 0.40.3 and v6"),
        line("AGENTS.md, Cargo.toml and scripts/validate.py all changed"),
        Line { labels: &["README"], ..line("the README still says otherwise") },
        Line { bare: &["#3463", "#3462", "#3463"], ..line("issues #3463, #3462 and (#3463)") },
        Line { linked: &["www.example.com/plan"], ..line("www.example.com/plan has it") },
        Line { linked: &["HTTPS://EXAMPLE.COM/X"], ..line("HTTPS://EXAMPLE.COM/X answered, then stopped") },
        line("<@U01234567> asked in <#C0123456789|lead>"),
        line(":thread:abc and #12345678 name nothing here"),
        Line { deictic: &["see below", "that one"], ..line("see below; that one is cheaper") },
        Line { deictic: &["the same"], ..line("the same lane failed earlier today") },
        Line { deictic: &["this one", "the other"], ..line("this one fits, and the other lane doesn't") },
        line("the words \"the above\" are a grammar example"),
        Line { labels: &["2FA", "A/B", "Rule 1", "Section 8.5"], ..line("500MB, 2FA, A/B, Rule 1 and Section 8.5") },
        line("Lanes 3 failed. Messages 12 arrived. People 5 joined. Errors 3 remained"),
        line("Team 5 people joined, and Alice 3 times asked"),
        line("we are Team 5 people and I told Alice 3 times"),
        line("Alice 3 times asked. Team 5 people joined."),
        line("Notes: Lanes 3 failed; Errors 3 remained"),
        line("- Lanes 3 failed\n- Messages 12 arrived\n- Errors 3 remained"),
        line("People 5 joined the call. Users 12 replied. Hosts 3 restarted. Slots 9 freed"),
        line("Errors 3 remained? Lanes 2 failed! Messages 9 arrived"),
        line("\"Lanes 3 failed.\" Messages 12 arrived"),
        line("Lanes: 3 failed and Messages: 12 arrived"),
        line("On December 25 at 5:30 pm and Monday 9 am we stopped"),
        line("we test 3 lanes and run 2 checks"),
        line("we test 3 times a day and wait 2 hours"),
        Line { labels: &["Python 3", "Zephyr 2", "Windows 11"], ..line("we run Python 3 and Zephyr 2, plus Windows 11 here") },
        Line { labels: &["Python 3"], ..line("Phase: Python 3 landed") },
        Line { labels: &["Zephyr 2", "Moonbase B"], ..line("Zephyr-2 landed. Moonbase B is next") },
        line("see www. for it, www.!! and www.#3463"),
        line("https://x/#3463 and https://x/CI and ftp://example.com/#42"),
        Line { linked: &["http://[::1]:8421/#3463"], ..line("http://[::1]:8421/#3463 answered") },
        Line { labels: &["CI"], ..line("[the plan](https://x/#42) and <https://x/#42|the CI lane>") },
        Line { labels: &["Row 7"], cut: true, ..line("Row 7 is at www.example.co") },
        Line { cut: true, ..line("the issue is #34") },
        Line { labels: &["Gate 3"], cut: true, ..line("Gate 3 needs https://example.com/pl") },
        Line { linked: &["www.example.com/plan"], ..line("www.example.com/plan, then www.") },
        Line { linked: &["https://example.com/A", "https://example.com/a"], ..line("https://example.com/A and https://example.com/a differ") },
        line("background:#123456 and color: #654321 and hex = #123456"),
        Line { bare: &["#2026"], ..line("#2026 is an issue here, not only a year") },
        Line { bare: &[":thread:012"], ..line("x:thread:123 and a:issue:99 and :thread:12 and :issue:012 and :thread:000 and :msg:0, but :thread:012") },
        Line { bare: &[":thread:123456789012345"], ..line(":thread:123456789012345 is unresolved, as the page draws it") },
        line("#PINNED and src/CI and scripts/validate.py"),
        Line { labels: &["CI", "KVM", "API", "JSON"], ..line("CI,KVM; API:JSON all moved") },
        Line { deictic: &["above-mentioned"], ..line("the above-mentioned lane still waits") },
        line("~~~\nCI #3463 in a tilde fence\n~~~"),
        line("the DEADBEEF hash and thread 216 and a file path stay unmeasured"),

        // Closed heads used as verbs, in quantity (`#3463` delta
        // review): the review's own line first, then imperatives,
        // modifiers in the way, the rest of the verb heads, an
        // unsaid noun behind a subject or a modal, and partitives.
        // The labels behind them are what the rule keeps and what it
        // gives up, both priced.
        line("we test 3 lanes, run 4 checks, build 5 images, stage 2 releases, batch 6 messages, slice 7 files, check 8 hosts"),
        line("Test 3 lanes before merging. Run 4 checks. Build 5 images. Check 8 hosts."),
        Line { labels: &["CI"], ..line("we test 3 new lanes, run 4 more checks, build 5 CI images and stage 2 extra releases") },
        line("they plan 3 lanes, track 4 hosts, release 2 builds, group 5 messages, seed 6 hosts and shard 3 tables"),
        line("please page 3 operators, box 4 servers, bucket 5 messages, slot 6 lanes and table 2 proposals"),
        line("we test 3 today, they run 4, I build 5 and we can check 8"),
        line("to test 3, then run 4, also build 5 and just check 8"),
        line("Test 3 of the lanes. Run 4 of these checks. Build 5 of them."),
        line("we round 3 numbers, wave 4 flags, line 5 lanes, level 6 hosts and attempt 7 retries"),
        line("we page 3 people, check 4 series and build 5 data sets"),
        line("we are Team 5 members and Alice 3 children joined"),
        Line { labels: &["Test 3", "Run 4", "Build 5", "Gate 3"], ..line("Test 3 failed. Run 4 landed. Build 5 is green. Gate 3 waits.") },
        Line { labels: &["Test 3", "Gate 3", "Row 7"], ..line("the test 3 failed and the gate 3 waits, while row 7 is red") },
        Line { labels: &["Test 3", "Gate 3", "Phase 2"], ..line("test 3 checks failed, gate 3 checks failed and phase 2 hosts moved") },
        Line { labels: &["Gate 3", "PR 12"], ..line("we saw Gate 3 checks fail and PR 12 checks fail") },
        Line { labels: &["Python 3", "Windows 11"], ..line("we run Python 3 packages and Windows 11 hosts here") },
        Line { labels: &["Row 7"], ..line("row 7 blocked several lanes") },
        Line { labels: &["Phase 2b", "Test 3"], ..line("Phase 2b lanes moved and test-3 lanes failed") },
        // Person initials beside the letter tails that stay. An open
        // head's lone capital goes whole, so the real open labels in
        // that shape are misses here rather than a claim.
        line("I told Alice B yesterday; John D Smith and Mary K replied"),
        line("Alice B. Smith, John D. Smith and Mary K. replied"),
        line("I told Priya S yesterday; Tomas R and Elena M replied, and Sam J agreed"),
        line("Dr Alice B, Prof John D and Mary K joined the call"),
        Line { labels: &["Moonbase B", "Galaxy S", "Zephyr C"], ..line("Moonbase B is next, Galaxy S landed and Zephyr C waits") },
        Line { labels: &["Plan B", "Family A", "Model S", "Type C"], ..line("Plan B, Family A, Model S and Type C all stand") },
        Line { labels: &["Zephyr B", "Moonbase C"], ..line("Zephyr-B and Moonbase-C landed") },
        // Separated counts in chat's ordinary register, with the
        // real labels a separator costs priced behind them.
        line("update, Lanes 3 failed, Messages 12 arrived, Errors 3 remained"),
        line("status — Lanes 3 failed — Messages 12 arrived – Errors 3 remained"),
        line("status | Lanes 3 failed | Messages 12 arrived / Errors 3 remained • Users 9 replied"),
        line("Lanes: 3 failed and Messages: 12 arrived and Errors: 3 remained"),
        line("he said \"Lanes 3 failed\" and (Messages 12 arrived) and [Errors 3 remained]"),
        line("status —Lanes 3 failed —Messages 12 arrived"),
        line("Notes: Lanes 3 failed; Messages 12 arrived; Errors 3 remained"),
        Line { labels: &["Python 3", "Zephyr 2", "Windows 11"], ..line("we run Python 3, Zephyr 2 and Windows 11 here") },
        Line { labels: &["Python 3", "Zephyr 2", "Moonbase 4"], ..line("we run Python 3 — Zephyr 2 landed — Moonbase 4 waited") },
        Line { labels: &["Python 3", "Zephyr 2"], ..line("the cache (Python 3) and Zephyr 2 both ship") },
        Line { labels: &["Python 3", "Zephyr 2", "Moonbase 4"], ..line("we run Python 3 | Zephyr 2 | Moonbase 4") },
        // Schemes without slashes and stylesheet values, beside the
        // references that stand next to them.
        line("mailto:alice@example.com/#42 and data:text/plain,CI#43 and urn:isbn:123#44"),
        line("tel:+1-555-0100#45 sms:123#46 geo:37.7,-122.4#47 about:blank#48"),
        line("blob:https://example.com/#49 javascript:run(1)#50 web+demo:thing#51"),
        line("doi:10.1000/xyz#52 magnet:?xt=urn:btih:abc#53 file:notes#54 https:example.com#55"),
        Line { labels: &["API", "JSON"], bare: &["#3463", "#3462"], ..line("note:#3463 and issue:#3462 and API:JSON") },
        line("border: 1px solid #123456; box-shadow: 0 0 4px #654321; outline: 2px dashed #111111"),
        line("background: linear-gradient(#111111, #222222); text-shadow: 1px 1px 2px #333333"),
        line("caret-color: #111111; column-rule: 1px solid #222222; scrollbar-color: #333333 #444444"),
        line("style=\"color: red; border: 1px solid #123456\" and fill=\"#654321\" and --brand: #111111"),
        Line { bare: &["#3463"], ..line("border: 1px solid #123456, and #3463 landed") },
        Line { bare: &["#3463", "#3462"], ..line("the border is red; #3463 landed and color: #123456 was #3462") },
        line("background: linear-gradient(90deg, #111111 0%, #222222 50%, #333333 100%)"),

        // The families behind the last review's examples (`#3463`
        // delta review of 760c), each with both sides in quantity.
        // A list of spellings isn't a class, so these lines aim at
        // the seams: what the mechanism closes stands beside what
        // it gives up, and the counts below price the remainder
        // rather than a claim covering it. Counts joined by words
        // first, since chat joins status clauses with `and` at
        // least as often as it uses a comma.
        line("Lanes 3 failed and Messages 12 arrived and Errors 3 remained"),
        line("the update says Lanes 3 failed but Messages 12 arrived while Errors 3 remained"),
        line("status: Lanes 3 failed so Messages 12 waited then Errors 3 cleared"),
        line("1) Lanes 3 failed 2) Messages 12 arrived 3) Errors 3 remained"),
        line("status -> Lanes 3 failed -> Messages 12 arrived & Errors 3 remained + Users 9 replied"),
        line("status ✅ Lanes 3 failed ✓ Messages 12 arrived"),
        Line { labels: &["API", "CPU", "PR"], ..line("APIs 3 failed and CPUs 8 restarted while PRs 12 waited") },
        Line { labels: &["Python 3", "Zephyr 2", "Windows 11", "Windows 11"], ..line("we use Python 3 and Zephyr 2 and Windows 11 and Windows-11 here") },
        Line { labels: &["Python 3", "Zephyr 2", "Moonbase 4", "Galaxy 5"], ..line("1) Python 3 landed 2) Zephyr 2 waited -> Moonbase 4 shipped & Galaxy 5 stayed") },
        Line { labels: &["Physics 101", "Atlas 3", "Status 4", "Canvas 2", "Analysis 3", "Business 3"], ..line("we run Physics 101 and Atlas 3 and Status 4 and Canvas 2 and Analysis 3 and Business 3 here") },
        Line { labels: &["Series 3", "Data 5"], ..line("we saw Series 3 and Data 5 here") },
        line("Lanes-3 failed and Errors-3 remained"),
        // Regular plurals in every vowel, acronym plurals, and the
        // partitives and adjective lists that stand in the way.
        line("Test 3 schemas, check 8 replicas and build 5 quotas"),
        Line { labels: &["API", "CPU", "UI"], ..line("Test 3 APIs, check 8 CPUs and stage 2 UIs") },
        line("Test 3 menus, plan 4 ideas, slice 5 cameras and check 6 deltas"),
        line("Test 3 photos, run 4 videos, check 5 buses and build 6 classes"),
        Line { labels: &["API"], ..line("Test 3 of the schemas. Check 8 of those APIs. Run 4 of the replicas.") },
        Line { labels: &["P0", "GPU"], ..line("Test 3 P0s and check 4 GPUs") },
        line("Test 3 of 5 lanes, run 4 of 8 checks and build 2 of 9 images"),
        line("Test 3 out of five lanes and check 4 out of eight hosts"),
        line("Test 3 of the 5 lanes, run 4 out of the eight hosts and build 1 of them"),
        line("Test 3 of twenty five lanes and check 4 of all the hosts"),
        line("Test 3 new, fast lanes and check 4 small, cheap hosts"),
        line("Test 3 new, fast, cheap lanes and check 4 brand new freshly created gate lanes"),
        line("check 4 very very very very very fast lanes"),
        Line { labels: &["Step 12", "Version 2", "Page 5"], ..line("Step 12 of 14 checks passed and Version 2 of the record carries Page 5") },
        Line { labels: &["Build 5", "Python 3"], ..line("we saw build 5 landed, green lanes restarted and Python 3 landed, lanes restarted") },
        Line { labels: &["Version 2", "Build 5"], ..line("Version 2 of the record, lanes restarted and build 5 green, lanes restarted") },
        // Verb cues over a noun subject, negation and adverbs, with
        // the anchorless imperatives and the subjects spelling
        // can't see priced as inventions beside them.
        line("teams test 3, engineers build 5 and operators check 8"),
        line("we can safely test 3 and should probably build 5"),
        line("please carefully check 8, then immediately build 5"),
        line("we do not test 3 before lunch and let's all build 5 today"),
        line("we cannot test 3, teams soon build 5 and they again check 8"),
        line("our teams regularly test 3 and operators all check 8 and teams together build 5"),
        line("we should never really test 3 and they all still build 5"),
        Line { labels: &["API", "CI"], ..line("APIs test 3 and CI lanes check 8") },
        line("test 3, run 4 and build 5 before lunch"),
        line("carefully check 8, then test 3, run 4 and build 5 before lunch"),
        line("the teams in Berlin test 3 and Alice and Bob build 5 and the crew check 8"),
        Line { labels: &["Build 5", "Build 5"], ..line("the nightly build 5 failed and the hosts build 5 runs on are new") },
        Line { labels: &["Test 3"], ..line("lanes, test 3 is red and engineers and operators check 8") },
        Line { labels: &["Build 5", "Test 3"], ..line("build 5 is green, test 3 is red") },
        // Predicate labels in quantity. Shape can't tell `Python 3
        // ships` from `test 3 ships`, so these are the price rather
        // than a longer verb list, and the listed intransitives
        // that still work stand beside them to show the boundary.
        Line { labels: &["Python 3", "Zephyr 2", "Moonbase 4", "Galaxy 5"], ..line("we saw Python 3 ships today, Zephyr 2 blocks lanes, Moonbase 4 crashes and Galaxy 5 fails") },
        Line { labels: &["Python 3", "Zephyr 2", "Moonbase 4"], ..line("we saw Python 3 lands tomorrow and Zephyr 2 breaks builds and Moonbase 4 passes checks") },
        Line { labels: &["Row 7", "Gate 3", "Phase 2", "Build 5"], ..line("row 7 blocked lanes, gate 3 shipped fixes, phase 2 moved hosts and build 5 fixed bugs") },
        Line { labels: &["Gate 3", "Test 3", "Gate 3"], ..line("Gate 3 checks failed. Test 3 checks passed. we saw Gate 3 checks fail") },
        Line { labels: &["Gate 3", "PR 12"], ..line("Gate 3 checks failed and PR 12 checks failed") },
        Line { labels: &["Python 3", "Zephyr 2", "Moonbase 4"], ..line("we saw Python 3 waits and Zephyr 2 holds and Moonbase 4 remains") },
        Line { labels: &["Python 3", "Zephyr 2"], ..line("we saw Python 3 packages and Zephyr 2 hosts") },
        Line { labels: &["PlayStation 5", "iPhone 15", "OAuth", "gRPC"], ..line("we use PlayStation 5, iPhone 15, OAuth and gRPC") },
        line("I told Alice BK yesterday; John DS and Mary KL replied"),
        // Stylesheets in the spellings a page team pastes, issues
        // standing beside colours, and the comma lists and wraps
        // that still lose one. CSS owns its vocabulary, so the
        // value answers to a closed set here in a way English
        // never could above.
        line("borderTop: '1px solid #123456', borderBottom: '2px dashed #654321'"),
        line("backgroundImage: 'linear-gradient(#111111, #222222)'"),
        line("mask-image: linear-gradient(#111111, #222222); -webkit-mask-image: linear-gradient(#333333, #444444)"),
        line("background: linear-gradient(\n  #111111,\n  #222222)"),
        line("background: linear-gradient(\n  #111111 0%,\n  #222222 50%,\n  #333333 100%)"),
        line("\"borderColor\": \"#123456\", \"backgroundColor\": \"#654321\""),
        line("border: 1px SOLID #123456; outline: 2PX dashed #654321; BORDER-TOP: 1PX SOLID #111111"),
        line("background: conic-gradient(from 90deg at center, #111111, #222222); border-image: linear-gradient(#111111, #222222) 30"),
        line("color: var(--brand, #123456); border: 1px solid color-mix(in srgb, #111111 50%, #222222)"),
        line("border: calc(1px + 2px) solid #123456; background: no-repeat center/cover #654321"),
        line("border-color: CanvasText #123456; color: light-dark(#111111, #222222); stop-color: #333333"),
        line("color: rgb(from #123456 r g b); background: radial-gradient(circle at center, #111111, #222222)"),
        line("border-block-start: 1px solid #123456; text-stroke: 1px #654321"),
        line("background: linear-gradient(#110011 0%, #110111 5%, #110211 10%, #110311 15%, #110411 20%, #110511 25%, #110611 30%, #110711 35%, #110811 40%, #110911 45%, #111011 50%, #111111 55%, #111211 60%, #111311 65%, #111411 70%, #111511 75%, #111611 80%, #111711 85%, #111811 90%, #111911 95%)"),
        Line { bare: &["#3463"], ..line("border: 1px solid #123456, #3463 landed") },
        Line { bare: &["#3463", "#3462", "#3461"], ..line("background: blue fix #3463 today; color: red see #3462; border: 1px solid red #3461") },
        Line { bare: &["#3463", "#3462"], ..line("border: 1px solid #123456; #3463 landed; background-color: #123456 #3462") },
        Line { bare: &["#3463", "#3462", "#3461"], ..line("border-width: 1px #3463; background-repeat: repeat #3462; border-style: solid #3461") },
        Line { bare: &["#3463", "#3462"], ..line("border-color: #111111 #222222 #333333 #444444 #3463 landed; color: red to #3462") },
        Line { bare: &["#3462"], ..line("border-image: linear-gradient(#111111, #222222), #3462") },
        Line { bare: &["#3463"], ..line("background: #123456, #3463 landed") },
        Line { bare: &["#3463"], ..line("box-shadow: 0 0 4px #123456, #3463 landed") },
        Line { bare: &["#3463"], ..line("mask: linear-gradient(#111111, #222222), #3463 landed") },
        Line { bare: &["#3463"], ..line("--brand: #123456, #3463 landed") },
        line("border: 1px solid\n  #123456 and color:\n  #654321"),
        line("$brand: #123456; theme: #654321; color #3463 is ours"),
        line("background: url(x.png?v=1) #123456; background: url(data:image/png,abc) #654321"),
        Line { bare: &["#3463"], ..line("bg-[#123456] and text-[#654321] and #3463") },
        // App links by address shape rather than by name, beside
        // the categories and the two shapes that collide with them.
        line("intent:scan#42 chrome-extension:abc#44 tg:resolve#45 whatsapp:send#43 skype:alice#44 zoommtg:join#42"),
        line("com.example.app:open#44 app2:open#45 slack://channel#46 web+demo:thing#51 key:id=7#42"),
        line("MAILTO:alice@example.com/#42 DATA:text/plain,CI#43"),
        Line { bare: &["#3463", "#3462", "#3461", "#3460", "#3459"], ..line("note:#3463 issue:#3462 data:#3461 news:#3460 web+demo:#3459") },
        Line { labels: &["API", "JSON"], bare: &["agent-utils#3463"], ..line("ref:agent-utils#3463 Intent:scan#42 status:green owner:alice API:JSON") },
        // A list property's layers, questions and degree adverbs,
        // and the partitive neighbours (`#3463` delta review of
        // 472e). The comma is what earns a layer another colour, so
        // a colour already standing with no comma behind it keeps
        // the issue in every list property, a CSS-wide keyword ends
        // the value, and the priced side stands beside them: an
        // issue where a gradient's own colour would go, a custom
        // property's palette, and a rarer keyword leaking its
        // colour.
        Line { bare: &["#3463", "#3462"], ..line("background: red #3463; background: #123456 #3462 landed") },
        Line { bare: &["#3463", "#3462"], ..line("box-shadow: 0 0 4px red #3463; text-shadow: 1px 1px red #3462") },
        Line { bare: &["#3463", "#3462"], ..line("background: linear-gradient(#111111, #222222) red #3463; background: red, blue #3462") },
        Line { bare: &["#3463", "#3462"], ..line("box-shadow: 0 0 4px #111111, 0 0 4px #222222 #3463; background: url(x.png) red #3462") },
        Line { bare: &["#3463", "#3462", "#3461"], ..line("color: inherit #3463; border: initial #3462; background: unset #3461 landed") },
        Line { bare: &["#3463"], ..line("mask: linear-gradient(#111111, #222222) blue #3463 landed") },
        line("--palette: #111111 #222222 #333333; background: linear-gradient(#111111, #222222) #333333"),
        line("box-shadow: 0 0 4px red, 0 0 8px #123456; background: red, linear-gradient(#111111, #222222) #654321"),
        Line { bare: &["#3463", "#3462"], ..line("background: linear-gradient(#111111, #222222) #3463; mask: linear-gradient(#333333, #444444) #3462") },
        line("text-decoration: spelling-error #123456; text-decoration: grammar-error #654321"),
        // Degree adverbs and inverted questions, with the labels
        // an adverb or a capital still keeps and the longer
        // subjects the rule doesn't parse.
        line("we can very carefully test 3 and we quite safely build 5"),
        line("we should so test 3, we pretty much check 8 and they more carefully build 5"),
        line("they most carefully test 3, we less carefully build 5 and they almost safely check 8"),
        Line { labels: &["Build 5", "Test 3"], ..line("the very nightly build 5 failed and our weekly test 3 waits") },
        line("can someone test 3 before lunch? could Alice check 8 today?"),
        line("will Bob build 5? should anyone run 4? does the team test 3?"),
        line("can someone very carefully test 3? did our gate check 8? may I build 5?"),
        line("couldn't anyone run 4? does this lane test 3? would Tomas stage 2?"),
        Line { labels: &["Gate 3", "Build 5"], ..line("can someone check Gate 3 before lunch? will Bob watch Build 5?") },
        line("can the team in Berlin test 3? can Alice and Bob build 5?"),
        line("can someone from support check 8? will the crew on call run 4?"),
        // Pronoun and grouped partitives and conjunction
        // adjectives, beside the wordier spellings that stay priced
        // and a singular the exception list keeps.
        line("Test 3 of those and check 4 of these and build 2 of all"),
        line("Test 3 of all those, run 4 of them today and check 8 of those before lunch"),
        line("Test 3 more of the lanes, check 4 fewer of the hosts and run 2 of 5,000 lanes"),
        line("Test 3 of 1,000,000 lanes and check 4 of those new lanes"),
        line("Test 3 new and fast lanes and check 4 old but slow hosts"),
        line("Test 3 of the new and fast lanes, run 4 small and cheap and quiet hosts"),
        Line { labels: &["Step 3", "Version 4"], ..line("Step 3 of 9 and Version 4 of the record stand") },
        line("Test 3 out of a total of five lanes and check 4 out of a possible eight hosts"),
        line("Test 3 of those failed and check 4 of these broke"),
        line("update and News 3 arrived and Errors 2 remained"),
        // The 8d46 delta review's families. Determiners and pronoun
        // wholes really are small sets, `or` joins an adjective list
        // the way `and` does, a known adverb may follow a pronoun
        // whole, and a letter hex in a declaration is a colour
        // rather than a hashtag. The priced side stands beside
        // them: an issue wherever the code still sees a colour slot,
        // a colour no declaration claims, and the predicate labels
        // the conjunction walk borrows a plural from.
        line("color: #fff; --brand: #abcdef; background: linear-gradient(#abcdef, #fff); border: 1px solid #a1b2c3"),
        line("the colour #abcdef and a #fff swatch"),
        Line { bare: &["#3462", "#3463"], ..line("color: var(--brand) #3462; box-shadow: 0 0 4px var(--shadow) #3463") },
        Line { bare: &["#3463", "#3462"], ..line("background-image: url(a.png) #3463 landed; mask-image: none #3462") },
        line("can each lane test 3? will every gate check 8? does any lane run 4?"),
        line("will another team check 8? can one lane test 3? can some lane run 4?"),
        line("will no lane test 3? can either lane check 8? will neither gate run 4?"),
        line("can\u{2019}t Priya test 3? can O'Brien check 8? will which lane run 4?"),
        line("Test 3 of those later and check 4 of these soon and build 2 of those please"),
        line("Test 3 of those quickly and check 4 of these manually"),
        line("Test 3 of mine, check 2 of both, run 3 of each and test 3 of his"),
        line("Test 3 of ours and check 3 of us and run 2 of theirs"),
        line("Test 3 new or fast lanes and check 4 of the new or fast hosts"),
        Line { labels: &["Build 5", "Python 3"], ..line("we saw build 5 landed and green lanes restarted and Python 3 landed and green lanes restarted") },
        Line { labels: &["Build 5", "Zephyr 2"], ..line("we saw build 5 waited or green lanes restarted and Zephyr 2 landed but green lanes restarted") },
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
            let shapes = reference_shapes(&[(held.text, held.cut)], &BTreeSet::new());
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
        assert_eq!(
            counts,
            vec![(151, 29, 59), (12, 0, 0), (47, 12, 11), (20, 1, 0)]
        );
    }

    #[test]
    fn known_labels_stay_out_and_counts_carry_no_names() {
        let known: BTreeSet<String> = ["ci", "row 7", "kvm"]
            .iter()
            .map(|term| (*term).to_owned())
            .collect();
        let shapes = reference_shapes(
            &[(
                "CI and Row 7 and #kvm, but KVM and Gate 3 and Gate 3",
                false,
            )],
            &known,
        );
        assert_eq!(shapes.labels, ["Gate 3", "Gate 3"]);
        let counts = shapes.counts();
        assert_eq!((counts.labels, counts.label_occurrences), (1, 2));
        // A phrase can't join across bodies, and code isn't prose in
        // any class.
        let split = reference_shapes(
            &[("the", false), ("above still holds", false)],
            &BTreeSet::new(),
        );
        assert!(split.deictic.is_empty(), "{split:?}");

        // The kept register's own spellings quiet the shapes: a
        // hyphen or an underscore reads as the space the extractor
        // spells, a slash term covers both halves, and a hashtag
        // whose registered spelling carries a hyphen stays known.
        let known: BTreeSet<String> = ["row-7", "ci/cd", "gpt-6", "slot_9", "x-gate"]
            .iter()
            .map(|term| (*term).to_owned())
            .collect();
        let shapes = reference_shapes(
            &[(
                "Row 7 and row-7 and CI/CD and GPT-6 and GPT 6 and Slot 9 and #x-gate, \
                 but Gate 3",
                false,
            )],
            &known,
        );
        assert_eq!(shapes.labels, ["Gate 3"], "{shapes:?}");
        // A path is case-sensitive.
        let shapes = reference_shapes(
            &[("https://example.com/A https://example.com/a", false)],
            &BTreeSet::new(),
        );
        assert_eq!(shapes.counts().linked_references, 2);
    }

    #[test]
    fn malformed_and_cut_addresses_terminate_and_stay_out() {
        // `#3463 glossary-reference-classes`, the hang itself: `www.`
        // carried a scheme length of 0 and the refused branch
        // advanced by it, so each of these bodies spun the scanner
        // on the same character forever, Daily's synchronous record
        // included. A cap cutting an ordinary address manufactures
        // the first shape without the channel writing anything
        // exotic. No timing stands here, because the shapes are the
        // regression and a wall clock on a hot machine would only
        // add its own failures.
        for body in [
            "see www. for it",
            "www.!! and www.#3463 and www.",
            "https://x/#3463 and https://x/CI and ftp://example.com/#42",
        ] {
            let shapes = reference_shapes(&[(body, false)], &BTreeSet::new());
            assert_eq!(shapes, ReferenceShapes::default(), "{body:?}");
        }
        // A cut body drops only its last token. What stood whole
        // before the cap still counts, while the clipped host, issue
        // number and address don't count as shapes the text carried.
        let shapes = reference_shapes(
            &[
                ("Row 7 is at www.example.co", true),
                ("the issue is #34", true),
                ("www.example.co", true),
                ("Gate 3, then www.", true),
            ],
            &BTreeSet::new(),
        );
        assert_eq!(shapes.labels, ["Row 7", "Gate 3"], "{shapes:?}");
        assert!(
            shapes.linked.is_empty() && shapes.bare.is_empty(),
            "{shapes:?}"
        );
    }
    #[test]
    fn lookbacks_stay_bounded_and_name_what_the_bound_loses() {
        // Every new lookback answers from a fixed window, so none of
        // these bodies can cost the square of its own length: the
        // stylesheet reader reads at most 1,024 characters behind a
        // hash, the scheme reader judges at most that many behind a
        // colon, the verb cues step over at most four words beside
        // one subject, and the quantified noun looks a handful of
        // tokens ahead. No timing
        // stands here either; the shapes are the regression, and the
        // losses at each bound are asserted rather than hidden.
        let gradient = |stops: usize| {
            format!(
                "background: linear-gradient({})",
                (0..stops)
                    .map(|at| format!("#11{at:02}11 {at}%"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        // Twenty stops fit inside the window whole. Eighty don't,
        // and the stops the colon no longer reaches leak as bare
        // references, which is the declared price of the bound.
        assert!(
            reference_shapes(&[(&gradient(20), false)], &BTreeSet::new())
                .bare
                .is_empty()
        );
        assert!(
            !reference_shapes(&[(&gradient(80), false)], &BTreeSet::new())
                .bare
                .is_empty()
        );
        // An app link whose first address punctuation stands past
        // the scheme window leaks the same way, where an ordinary
        // one masks whole.
        let far = format!("app:{}#42", "x".repeat(1100));
        assert_eq!(
            reference_shapes(&[(&far, false)], &BTreeSet::new())
                .bare
                .len(),
            1
        );
        assert!(
            reference_shapes(&[("app:open#42", false)], &BTreeSet::new())
                .bare
                .is_empty()
        );
        // Many hashes, many refused colon words with no whitespace
        // between them, and a long modifier run all finish, each
        // hash and each colon word paying only for its own window.
        let hashes = format!(
            "background: linear-gradient({}) and #3463",
            "#111111, ".repeat(2000)
        );
        assert!(reference_shapes(&[(&hashes, false)], &BTreeSet::new())
            .bare
            .contains(&"#3463".to_owned()));
        let colons = format!("{}(", "ab:".repeat(5000));
        assert!(reference_shapes(&[(&colons, false)], &BTreeSet::new())
            .bare
            .is_empty());
        let modifiers = format!(
            "we test 3 {}lanes and teams {}test 3",
            "very ".repeat(2000),
            "safely ".repeat(2000)
        );
        let _ = reference_shapes(&[(&modifiers, false)], &BTreeSet::new());
    }
}
