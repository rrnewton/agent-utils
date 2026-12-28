//! Proactive glossary for Discuss (`discuss-glossary-preamble`, simple version).
//!
//! The committed file `vibe-talk/prompts/discuss-glossary.md` is the source of
//! truth for definitions: one short line per term, human-reviewed, because a
//! wrong gloss is worse than an unknown term. Nothing here invents a
//! definition. This module parses and renders that file and measures it;
//! [`crate::glossary_calibration`] decides what a window's warm-up carries,
//! and the report below asks it rather than keeping a second selection.

use std::collections::BTreeMap;

use crate::unknown_terms_log::TermTally;

/// One glossary term and its one-line definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlossaryEntry {
    /// The term as written, e.g. `dagrun`.
    pub term: String,
    /// One line of meaning, without the term.
    pub definition: String,
    /// Only the exact case links in message text (`vibe-talk-glossary-case-sensitive`).
    pub case_sensitive: bool,
}

impl GlossaryEntry {
    /// The line the model sees: `- term — definition`.
    #[must_use]
    pub fn prompt_line(&self) -> String {
        format!("- {} — {}", self.term, self.definition)
    }

    /// The line stored in the committed file: `- **term**: definition`.
    #[must_use]
    pub fn file_line(&self) -> String {
        let mark = if self.case_sensitive {
            " [case-sensitive]"
        } else {
            ""
        };
        format!("- **{}**{}: {}", self.term, mark, self.definition)
    }
}

/// Parse glossary markdown into entries, in file order.
///
/// Accepted entry shapes (one per `- ` line): `- **term**: definition`,
/// `- term — definition`, `- term – definition`, and `- term: definition`.
/// Headings, blanks, and other lines are ignored. A repeated term (compared
/// case-insensitively) keeps its first definition, so parsing is deterministic
/// and a duplicate cannot silently replace a reviewed gloss.
#[must_use]
pub fn parse_glossary(text: &str) -> Vec<GlossaryEntry> {
    let mut entries: Vec<GlossaryEntry> = Vec::new();
    for raw_line in text.lines() {
        let Some(rest) = raw_line.trim().strip_prefix("- ") else {
            continue;
        };
        let Some((term, definition)) = split_entry(rest.trim()) else {
            continue;
        };
        let (term, case_sensitive) = match term.trim().strip_suffix("[case-sensitive]") {
            Some(rest) => (rest.trim(), true),
            None => (term, false),
        };
        let term = term
            .trim()
            .trim_matches('*')
            .trim()
            .trim_matches('`')
            .trim();
        let definition = definition.trim();
        if term.is_empty() || definition.is_empty() {
            continue;
        }
        if entries
            .iter()
            .any(|held: &GlossaryEntry| held.term.eq_ignore_ascii_case(term))
        {
            continue;
        }
        entries.push(GlossaryEntry {
            term: term.to_owned(),
            definition: definition.to_owned(),
            case_sensitive,
        });
    }
    entries
}

/// Split one entry body into `(term, definition)`, or `None` when it has no separator.
fn split_entry(body: &str) -> Option<(&str, &str)> {
    // Em dash first: it is the prompt form and never appears inside `**term**`.
    for separator in [" — ", " – ", " - "] {
        if let Some(at) = body.find(separator) {
            return Some((&body[..at], &body[at + separator.len()..]));
        }
    }
    // `**term**: definition` and `term: definition`.
    if let Some(at) = body.find("**:") {
        return Some((&body[..at + 2], &body[at + 3..]));
    }
    body.find(": ").map(|at| (&body[..at], &body[at + 2..]))
}

/// Render entries as the committed file body (without the `#` title).
#[must_use]
pub fn render_glossary_file(entries: &[GlossaryEntry]) -> String {
    let mut out = String::from("# glossary (Discuss warm-up)\n");
    for entry in entries {
        out.push('\n');
        out.push_str(&entry.file_line());
        out.push('\n');
    }
    out
}

/// Words in `text` (whitespace-separated), the count the owner asked for.
#[must_use]
pub fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

/// Estimated tokens in `text`.
///
/// vibe-talk carries no tokenizer dependency, so this is the standard English
/// estimate of one token per four characters, rounded up. It is an estimate,
/// not a tokenizer count; the report that uses it says so.
#[must_use]
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

/// Size of a glossary text: entries, words, characters, estimated tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlossaryStats {
    /// Parsed entries.
    pub entries: usize,
    /// Whitespace-separated words in the whole text.
    pub words: usize,
    /// Characters in the whole text.
    pub chars: usize,
    /// Estimated tokens ([`estimate_tokens`]).
    pub est_tokens: usize,
}

/// Measure `text` with its parsed `entries` count.
#[must_use]
pub fn glossary_stats(text: &str, entries: usize) -> GlossaryStats {
    GlossaryStats {
        entries,
        words: word_count(text),
        chars: text.chars().count(),
        est_tokens: estimate_tokens(text),
    }
}

/// Rank unknown-term tallies into candidate terms, most frequent first.
///
/// [`crate::unknown_terms_log::aggregate`] already sorts by count descending
/// then term ascending; this keeps that order, so ranking is deterministic.
#[must_use]
pub fn rank_candidates(tallies: &[TermTally]) -> Vec<String> {
    tallies.iter().map(|tally| tally.term.clone()).collect()
}

/// Build the generated glossary deterministically, inventing no definitions.
///
/// Order: `ranked_terms` that have a definition (from `base` or
/// `definitions`) in rank order, then every remaining `base` entry in term
/// order. A ranked term with no definition anywhere is omitted — it is a
/// candidate needing a reviewed definition, not an entry.
#[must_use]
pub fn build_glossary(
    base: &[GlossaryEntry],
    ranked_terms: &[String],
    definitions: &BTreeMap<String, String>,
) -> Vec<GlossaryEntry> {
    let lookup = |term: &str| -> Option<GlossaryEntry> {
        if let Some(held) = base.iter().find(|e| e.term.eq_ignore_ascii_case(term)) {
            return Some(held.clone());
        }
        definitions
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(term))
            .map(|(key, definition)| GlossaryEntry {
                term: key.clone(),
                definition: definition.clone(),
                case_sensitive: false,
            })
    };
    let mut out: Vec<GlossaryEntry> = Vec::new();
    for term in ranked_terms {
        if out
            .iter()
            .any(|e: &GlossaryEntry| e.term.eq_ignore_ascii_case(term))
        {
            continue;
        }
        if let Some(entry) = lookup(term) {
            out.push(entry);
        }
    }
    let mut rest: Vec<GlossaryEntry> = base
        .iter()
        .filter(|e| {
            !out.iter()
                .any(|held| held.term.eq_ignore_ascii_case(&e.term))
        })
        .cloned()
        .collect();
    rest.sort_by(|a, b| {
        a.term
            .to_lowercase()
            .cmp(&b.term.to_lowercase())
            .then_with(|| a.term.cmp(&b.term))
    });
    out.extend(rest);
    out
}

/// Parsed `glossary-report` options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlossaryReportOptions {
    /// Glossary markdown file to measure.
    pub glossary_path: std::path::PathBuf,
    /// Optional window text file for relevance and coverage counts.
    pub window_path: Option<std::path::PathBuf>,
    /// Warm-up budget in characters.
    pub max_chars: usize,
}

/// Parse `vibe-talk glossary-report` arguments. `Ok(None)` = help shown.
pub fn parse_glossary_report_args(
    args: impl Iterator<Item = String>,
) -> anyhow::Result<Option<GlossaryReportOptions>> {
    let mut max_chars: usize = 6_000;
    let mut window_path: Option<std::path::PathBuf> = None;
    let mut glossary_path: Option<std::path::PathBuf> = None;
    let mut it = args.peekable();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                print!(
                    "usage: vibe-talk glossary-report [--max-chars N] [--window FILE] <glossary.md>\n\
                     \n\
                     Measure a Discuss glossary: entries, words, characters, and estimated\n\
                     tokens (one token per four characters, rounded up — an estimate, as\n\
                     vibe-talk carries no tokenizer). With --window, also report how many\n\
                     entries relevance selection keeps within the budget, how many it\n\
                     drops, and the window terms covered before (none) and after.\n"
                );
                return Ok(None);
            }
            "--max-chars" => {
                let Some(value) = it.next() else {
                    anyhow::bail!("--max-chars needs a value");
                };
                max_chars = value
                    .parse()
                    .map_err(|_| anyhow::anyhow!("--max-chars must be a number"))?;
            }
            "--window" => {
                let Some(value) = it.next() else {
                    anyhow::bail!("--window needs a value");
                };
                window_path = Some(std::path::PathBuf::from(value));
            }
            _ if arg.starts_with("--max-chars=") => {
                max_chars = arg["--max-chars=".len()..]
                    .parse()
                    .map_err(|_| anyhow::anyhow!("--max-chars must be a number"))?;
            }
            _ if arg.starts_with("--window=") => {
                window_path = Some(std::path::PathBuf::from(&arg["--window=".len()..]));
            }
            _ if arg.starts_with('-') => anyhow::bail!("unknown option {arg}"),
            _ => {
                if glossary_path.is_some() {
                    anyhow::bail!("glossary-report takes one glossary path");
                }
                glossary_path = Some(std::path::PathBuf::from(arg));
            }
        }
    }
    let Some(glossary_path) = glossary_path else {
        anyhow::bail!(
            "usage: vibe-talk glossary-report [--max-chars N] [--window FILE] <glossary.md>"
        );
    };
    Ok(Some(GlossaryReportOptions {
        glossary_path,
        window_path,
        max_chars,
    }))
}

/// Run the glossary report. Pure over file contents, so tests need no clock.
#[must_use]
pub fn run_glossary_report(options: &GlossaryReportOptions) -> String {
    let text = std::fs::read_to_string(&options.glossary_path)
        .unwrap_or_else(|error| format!("<unreadable: {error}>"));
    let entries = parse_glossary(&text);
    let stats = glossary_stats(&text, entries.len());
    let fits = stats.chars <= options.max_chars;
    let mut out =
        format!(
        "glossary {}: {} entries, {} words, {} chars, ~{} tokens (estimate: 1 token / 4 chars)\n\
         budget {} chars: {}\n",
        options.glossary_path.display(),
        stats.entries,
        stats.words,
        stats.chars,
        stats.est_tokens,
        options.max_chars,
        if fits { "fits whole" } else { "does not fit whole" },
    );
    if let Some(window_path) = &options.window_path {
        let window = std::fs::read_to_string(window_path).unwrap_or_default();
        // The real assembly, reviewed entries alone: a term whose
        // closure doesn't fit whole drops
        // here exactly as it would for Discuss.
        let files = if entries.is_empty() {
            Vec::new()
        } else {
            vec![crate::glossary_calibration::WarmupFile {
                name: options
                    .glossary_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| options.glossary_path.display().to_string()),
                text: text.clone(),
            }]
        };
        let definitions: Vec<crate::glossary_resolver::Definition> = entries
            .iter()
            .map(|entry| crate::glossary_resolver::Definition {
                term: entry.term.clone(),
                definition: entry.definition.clone(),
                origin: crate::glossary_resolver::Origin::Reviewed,
                sourced: true,
                case_sensitive: entry.case_sensitive,
                source: None,
                dependencies: Vec::new(),
            })
            .collect();
        let warmup = crate::glossary_calibration::assemble_warmup(
            &files,
            &definitions,
            &window,
            options.max_chars,
            0,
        );
        let present = entries
            .iter()
            .filter(|entry| {
                crate::glossary_resolver::occurrences(&window, &entry.term, entry.case_sensitive)
                    > 0
            })
            .count();
        out.push_str(&format!(
            "window {}: {} of {} glossary terms appear; kept {}, dropped {}; \
             covered before 0, after {}; warm-up {} chars\n",
            window_path.display(),
            present,
            entries.len(),
            warmup.kept.len(),
            warmup.omitted.len(),
            warmup
                .kept
                .iter()
                .filter(|term| term.occurrences > 0)
                .count(),
            warmup.text.chars().count(),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(term: &str, definition: &str) -> GlossaryEntry {
        GlossaryEntry {
            term: term.to_owned(),
            definition: definition.to_owned(),
            case_sensitive: false,
        }
    }

    #[test]
    fn parses_every_entry_shape_and_keeps_the_first_duplicate() {
        let text = "# title\n\n- **dagrun**: the validation runner.\n- lane — one agent workstream.\n- slot – an isolated worktree.\n- gate: the validation gate.\n- **dagrun**: a second gloss that must lose.\nnot an entry\n";
        let entries = parse_glossary(text);
        assert_eq!(entries.len(), 4, "{entries:?}");
        assert_eq!(entries[0], entry("dagrun", "the validation runner."));
        assert_eq!(entries[1].term, "lane");
        assert_eq!(entries[2].term, "slot");
        assert_eq!(entries[3].term, "gate");
    }

    #[test]
    fn a_case_sensitive_mark_parses_and_renders() {
        let entries =
            parse_glossary("- **Discuss** [case-sensitive]: the agent.\n- **jitter**: delay.\n");
        assert!(entries[0].case_sensitive && entries[0].term == "Discuss");
        assert!(!entries[1].case_sensitive);
        assert_eq!(
            entries[0].file_line(),
            "- **Discuss** [case-sensitive]: the agent."
        );
    }

    #[test]
    fn generation_invents_no_definition_and_is_deterministic() {
        let base = vec![entry("lane", "one workstream."), entry("gate", "the gate.")];
        let ranked = vec!["gate".to_owned(), "mystery".to_owned(), "lane".to_owned()];
        let built = build_glossary(&base, &ranked, &BTreeMap::new());
        // `mystery` has no definition anywhere, so it is omitted, not glossed.
        assert_eq!(
            built.iter().map(|e| e.term.as_str()).collect::<Vec<_>>(),
            vec!["gate", "lane"]
        );
        assert_eq!(built, build_glossary(&base, &ranked, &BTreeMap::new()));
        let file = render_glossary_file(&built);
        assert_eq!(parse_glossary(&file), built);
    }

    #[test]
    fn stats_count_words_and_estimate_tokens() {
        let text = "- lane — one workstream.\n- gate — the gate.\n";
        let stats = glossary_stats(text, 2);
        assert_eq!(stats.entries, 2);
        assert_eq!(stats.words, word_count(text));
        assert_eq!(stats.est_tokens, estimate_tokens(text));
        assert!(stats.est_tokens > 0);
    }
}
