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
//! and two reviews of `#3463 glossary-reference-classes` each showed
//! a version of it stopping short. The first counted every
//! sentence-initial count, so an open capitalised head learned to
//! earn its capital. The second still invented a label from every
//! closed head used as a verb (`we test 3 lanes, run 4 checks`),
//! every person's initial (`Alice B`, `Mary K`), and every count a
//! comma or a dash separated (`update, Lanes 3 failed, Messages 12
//! arrived`), against a corpus that priced two verb cases and none
//! of the rest. Four ordinary lines produced more invented labels
//! than the corpus reported in total, which is exactly how a
//! precision number stops meaning what a reader takes it to mean.
//!
//! The rules now refuse those shapes and the corpus carries them in
//! quantity, so the numbers below include their cost. A digit with a
//! plural noun behind it quantifies that noun where the head hasn't
//! earned its capital, a subject or a modal settles a lowercase verb
//! head even where the noun went unsaid, a lone capital behind an
//! open head doesn't count at all, and every separator chat actually
//! uses opens a fragment. On the fixtures as they stand, labels read
//! 108 hits with 3 false positives and 26 misses, linked references
//! 12 with none of either, bare references 17 with a bus route and a
//! tilde fence invented, and deictic phrases 20 with a grammar
//! example invented. The false positives are a shout, a tilde fence
//! and a hex hash. The misses are the price, stated plainly:
//! mixed-case names, spelled numbers, plurals, a decimal and a
//! shouted line's acronym, beside real labels these rules give up —
//! one behind a comma, a dash, a pipe or a bracket, one with a plural
//! noun or a plural object behind it, and every open head with a lone
//! capital. Precision is what this class was asked for, and a label
//! nobody can tell from a count by shape alone is cheaper missed than
//! invented. Fixture precision still isn't live precision, because
//! synthetic lines can't say how often a real channel writes any of
//! these shapes.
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
pub const REFERENCE_EXTRACTOR: &str = "shown-reference-shapes/v3";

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
/// open from the text. A recognised scheme without slashes counts
/// nothing and masks whole, while an unrecognised word in front of a
/// colon isn't a scheme here, since `note:#3463` is a reference.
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

/// Schemes whose address carries no `//`. The list is closed on
/// purpose: any lowercase word in front of a colon can't qualify,
/// because `note:#3463` and `issue:#3462` are references a reader
/// made, and `API:JSON` is two acronyms. A scheme with a `+` in it
/// (`web+demo:`) qualifies without a list entry, since ordinary chat
/// doesn't write a word that way in front of a colon.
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
/// a recognised scheme whose address carries no slashes — where the
/// run doesn't touch a word before it. None of them earns a linked
/// count, but no fragment of one is a bare reference either:
/// `ftp://example.com/#42`, `mailto:alice@example.com/#42`,
/// `data:text/plain,CI#42` and `urn:isbn:123#42` all mask whole.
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
    let scheme: String = chars[i..end]
        .iter()
        .collect::<String>()
        .to_ascii_lowercase();
    (scheme.contains('+') || OPAQUE_SCHEMES.contains(&scheme.as_str())).then_some(end + 1 - i)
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

/// Whether the `#` at `at` stands in a stylesheet declaration that
/// takes a colour. A colour word right in front of the hex only
/// settles `color: #123456`; a real declaration puts a whole value
/// between them (`border: 1px solid #123456`, `box-shadow: 0 0 4px
/// #123456`, a gradient's second stop), so this reads the current
/// declaration instead. The property has to take a colour, and
/// everything between its colon and the hash has to read as a value —
/// lengths, keywords, functions and earlier hex stops, with no
/// article or conjunction — which is what keeps `border: 1px solid
/// #123456, and #3463 landed` counting the issue beside the colour.
fn stylesheet_colour(chars: &[char], masked: &[bool], at: usize) -> bool {
    let mut start = at;
    while start > 0 && at - start < 240 && !matches!(chars[start - 1], '\n' | ';' | '{' | '}') {
        start -= 1;
    }
    let Some(separator) = (start..at)
        .rev()
        .find(|&held| !masked[held] && matches!(chars[held], ':' | '='))
    else {
        return false;
    };
    let mut end = separator;
    while end > start && matches!(chars[end - 1], ' ' | '\t') {
        end -= 1;
    }
    let mut begin = end;
    while begin > start
        && !masked[begin - 1]
        && (chars[begin - 1].is_ascii_alphanumeric() || matches!(chars[begin - 1], '-' | '_'))
    {
        begin -= 1;
    }
    let property: String = chars[begin..end]
        .iter()
        .collect::<String>()
        .to_ascii_lowercase();
    let takes_a_colour = property.starts_with("--")
        || property.ends_with("color")
        || property.ends_with("colour")
        || property.contains("shadow")
        || ["border", "background", "outline", "column-rule"]
            .iter()
            .any(|head| property == *head || property.starts_with(&format!("{head}-")))
        || matches!(
            property.as_str(),
            "fill" | "stroke" | "hex" | "text-decoration" | "scrollbar" | "caret"
        );
    if !takes_a_colour {
        return false;
    }
    let value: String = (separator + 1..at)
        .filter(|&held| !masked[held])
        .map(|held| chars[held])
        .collect();
    value
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '(' | ')' | '/' | '"' | '\''))
        .filter(|token| !token.is_empty())
        .all(|token| {
            if let Some(hex) = token.strip_prefix('#') {
                return !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit());
            }
            if token.chars().any(|c| c.is_ascii_uppercase())
                || matches!(
                    token,
                    "and"
                        | "or"
                        | "but"
                        | "is"
                        | "was"
                        | "are"
                        | "were"
                        | "the"
                        | "a"
                        | "an"
                        | "that"
                        | "this"
                        | "it"
                        | "we"
                        | "they"
                        | "you"
                        | "its"
                        | "their"
                        | "our"
                        | "your"
                        | "my"
                )
            {
                return false;
            }
            // A length or a percentage (`1px`, `-2px`, `.5`, `90deg`,
            // `50%`), or a keyword, function or custom property
            // (`solid`, `linear-gradient`, `--brand`).
            let body = token.strip_prefix(['-', '+']).unwrap_or(token);
            let digits = body
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .count();
            (digits > 0
                && body[digits..]
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '%'))
                || (!body.is_empty()
                    && body
                        .trim_start_matches('-')
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                    && body.chars().any(|c| c.is_ascii_lowercase()))
        })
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
        if stylesheet_colour(chars, masked, i)
            || matches!(
                word_before(chars, masked, start).as_str(),
                "color"
                    | "colour"
                    | "background"
                    | "hex"
                    | "border"
                    | "fill"
                    | "stroke"
                    | "outline"
            )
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

/// Plurals whose spelling doesn't end in a plain `s`, and words that
/// end in one without being plurals at all. The predicate verbs in
/// the second list (`waits`, `owns`, `remains`) are there because
/// `Gate 3 waits` is a label doing something, where `checks` and
/// `hosts` stay plural nouns: `run 4 checks` is the shape being
/// refused, and a label in front of one of those is a priced miss.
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

fn plural_word(core: &str) -> bool {
    let lower = core.to_lowercase();
    let word = lower.rsplit('-').next().unwrap_or(&lower);
    if IRREGULAR_PLURALS.contains(&word) {
        return true;
    }
    !NOT_PLURALS.contains(&word)
        && word.len() >= 3
        && word.chars().all(|c| c.is_ascii_lowercase())
        && word.ends_with('s')
        && !["ss", "us", "is", "as", "os"]
            .iter()
            .any(|ending| word.ends_with(ending))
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
];

fn raw_prefix<'a>(raw: &'a str, core: &str) -> &'a str {
    &raw[..raw.find(core).unwrap_or(0)]
}

fn raw_suffix<'a>(raw: &'a str, core: &str) -> &'a str {
    let at = raw.find(core).unwrap_or(0) + core.len();
    raw.get(at..).unwrap_or_default()
}

/// Whether the digit at `tail` quantifies a noun behind it.
/// `we test 3 lanes` is the plain shape, but chat puts modifiers in
/// the way just as often (`3 new lanes`, `4 more checks`, `5 CI
/// images`, `3 very new x-gate lanes`), and a partitive says it with
/// `of` (`3 of the lanes`, `4 of them`). A digit whose phrase a comma
/// or a full stop already ended quantifies nothing behind it, and a
/// function word ends the search, which is what keeps `Box 5 again`,
/// `Slot 9 took Shard 2` and `Step 12 of 14` standing.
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
    let Some(first) = cores.get(tail + 1) else {
        return false;
    };
    if first.eq_ignore_ascii_case("of") {
        for core in cores.iter().skip(tail + 2).take(4) {
            let core = *core;
            let lower = core.to_lowercase();
            if lower == "them" || plural_word(core) {
                return true;
            }
            if !matches!(
                lower.as_str(),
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
            ) && !modifier(core)
            {
                return false;
            }
        }
        return false;
    }
    for at in tail + 1..=(tail + 4).min(cores.len().saturating_sub(1)) {
        let core = cores[at];
        if plural_word(core) {
            return true;
        }
        if at == tail + 4
            || !modifier(core)
            || raw_suffix(raws[at], core)
                .chars()
                .any(|c| matches!(c, ',' | '.' | ';' | ':' | '!' | '?' | '|' | '/'))
        {
            return false;
        }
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
                    // keep their labels, since `Gate 3 checks failed`
                    // and `PR 12 checks failed` are what a capital is
                    // for; `Python 3 packages broke` is the priced
                    // miss on the open side.
                    let quantified = plain
                        && (kind == HeadKind::Open
                            || (kind == HeadKind::Closed && (lowercase || opens)))
                        && quantified_noun(&raws, &cores, i + 1);
                    // A subject, a modal or an imperative adverb in
                    // front of a lowercase verb head settles it even
                    // where the noun went unsaid.
                    let verb = plain
                        && kind == HeadKind::Closed
                        && lowercase
                        && VERB_HEADS.contains(&core.to_lowercase().as_str())
                        && i > 0
                        && VERB_CUES.contains(&cores[i - 1].to_lowercase().as_str());
                    // A lone capital behind an open head is a person's
                    // initial as often as a label, and shape can't tell
                    // `Alice B replied` from `Moonbase B is next`. The
                    // closed heads keep the tail that exists for them
                    // (`Plan B`, `Family A`, `Model S`), a hyphen keeps
                    // `Zephyr-B`, and the corpus prices the open labels
                    // this gives up beside the initials it stops
                    // inventing.
                    let initial = !digits && kind == HeadKind::Open;
                    if tail != "I"
                        && clean_gap(&raws, &cores, i)
                        && !counted
                        && !quantified
                        && !verb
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
/// cost is a small undercount where the cap happened to land on a
/// space, and the record already carries `shown_bodies_cut` for a
/// reader who wants to know how much of the day was clipped.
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
    // (`#3463`): sentence starts, headings, bullets and clocks, then
    // closed heads used as verbs, person initials, comma- and
    // dash-separated counts, schemes without slashes and stylesheet
    // values, each in enough spellings that one example can't stand
    // in for the shape. Every line expects what English means rather
    // than what the rules find, so a real label behind a separator, a
    // plural noun or a lone capital reads as the miss it is. Malformed,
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
            vec![(108, 3, 26), (12, 0, 0), (17, 2, 0), (20, 1, 0)]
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
}
