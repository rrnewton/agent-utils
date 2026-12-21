//! The grouped top level of `agentctl --help`.
//!
//! Clap can't group subcommands: `help_heading` groups arguments, and its
//! template language has one `{subcommands}` tag with no way to filter it.
//! So this module reads the built parser — every visible subcommand and the
//! about text clap itself would print — and renders the listing under the
//! headings below, as literal text inside a help template that still leaves
//! the about, the usage line and the examples to clap. Clap therefore keeps
//! owning `--help`, `-h`, `help`, `help chat run`, every subcommand's help,
//! error suggestions and exit codes, which is exactly the surface a hand-rolled
//! prescan would have to reimplement (and `chat help ID` is a real
//! command, so that prescan would have real traps in it).
//!
//! The table holds names and headings only. Summaries come from the parser,
//! so they can't drift into a second hand-written copy, and a CLI test holds
//! the table to the parser exactly: a new command fails that test until
//! somebody decides which heading it belongs under.

/// One heading and the commands under it, in display order.
pub(crate) type Group = (&'static str, &'static [&'static str]);

/// The top level, grouped by what a reader came to do. `help` is clap's own
/// and stands under "Learn more" where the built parser has it.
pub(crate) const GROUPS: &[Group] = &[
    (
        "Work with an agent",
        &[
            "start",
            "send",
            "replace",
            "stop",
            "attach",
            "adopt",
            "revive",
            "restart",
            "drain",
            "pause",
            "resume",
            "interrupt",
        ],
    ),
    (
        "Look at what's happening",
        &[
            "list",
            "status",
            "read",
            "wait",
            "doctor",
            "tree",
            "tail",
            "console",
            "history",
            "idle",
            "capabilities",
        ],
    ),
    (
        "Coordinate",
        &[
            "chat",
            "inbox",
            "hold",
            "profiles",
            "coordinator",
            "manage",
            "delegate",
            "org",
            "purpose",
            "set",
            "progress",
        ],
    ),
    (
        "Delivery evidence",
        &[
            "failed", "queue", "receipt", "prompts", "answer", "cancel", "requests", "pacing",
        ],
    ),
    (
        "Names and harnesses",
        &[
            "rename",
            "alias",
            "anchor",
            "promote",
            "move",
            "goal",
            "codex-goal",
            "compact",
            "set-effort",
            "set-model",
            "approvals",
            "approve",
            "deny",
            "bind-session",
            "bind-profile",
            "rebind-slot",
            "attach-self",
            "skill",
            "mcp",
        ],
    ),
    (
        "Operations",
        &[
            "watch",
            "watch-agents",
            "tabs",
            "health",
            "services",
            "install-units",
            "turnover",
            "run-headless",
            "shutdown",
            "redact",
            "kill-pid",
            "migrate",
            "migrate-layout",
            "retire-stale-registration",
        ],
    ),
    (
        "Recovery",
        &[
            "restore",
            "restore-teams",
            "team",
            "recovery",
            "start-recovery",
            "takeover",
            "handback",
            "handover",
            "reset",
            "repair",
        ],
    ),
    ("Learn more", &["quickstart", "userguide", "help"]),
];

/// The width the listing wraps at. Clap isn't wrapping to the terminal here
/// (`wrap_help` is off), so a fixed width keeps today's shape in a pipe and
/// in a pane alike.
const WIDTH: usize = 100;

/// The longest summary the top level shows, in characters. Some first
/// sentences run past 400 characters, and one of those isn't a list entry;
/// the command's own `--help` keeps the whole text.
const SUMMARY_CHARS: usize = 180;

/// What the top level says about the options it doesn't list, and about
/// finding a registry. The globals belong in each command's help, where
/// they're still documented in full — hiding one in the parser would hide it
/// there too, which is why this is prose rather than `hide = true`.
const OPTIONS_NOTE: &str = "Every other option lives in the command that takes it: --registry and \
    the other global options are documented in each \
    command's own help (agentctl status --help), and they work before the command as well \
    as after it. You rarely need --registry at all, because agentctl finds the nearest \
    .agentctl directory by walking up from the working directory, stopping before your \
    home directory.";

/// The root help template for a built parser: clap's about, usage and
/// examples around this module's options and grouped listing.
pub(crate) fn root_help_template(command: &clap::Command) -> String {
    format!(
        "{{about-with-newline}}\n{{usage-heading}} {{usage}}\n\n{}{}{{after-help}}\n",
        escape_template_literal(&options(command)),
        // `{after-help}` brings its own blank line.
        escape_template_literal(listing(command).trim_end_matches('\n')),
    )
}

/// The three options the top level shows, then [`OPTIONS_NOTE`]. `-C`'s text
/// comes from the parser so the two can't disagree; help and version get a
/// plain line each, because clap's own wording depends on whether the reader
/// typed `-h` or `--help` and this template is built before that is known.
fn options(command: &clap::Command) -> String {
    let chdir = command
        .get_arguments()
        .find(|argument| argument.get_long() == Some("chdir"))
        .and_then(|argument| argument.get_help())
        .map_or_else(String::new, |help| flatten(&help.to_string()));
    let mut out = String::from("Options:\n");
    for (spelling, text) in [
        ("-C, --chdir <DIR>", chdir.as_str()),
        ("-h, --help", "Print help"),
        ("-V, --version", "Print version"),
    ] {
        out.push_str(&entry(spelling, text, 18));
    }
    out.push('\n');
    out.push_str(&wrapped(OPTIONS_NOTE, 0, WIDTH));
    out.push_str("\n\n");
    out
}

/// Every group the parser can fill, in order. A name the parser doesn't have
/// is skipped rather than printed — clap's `help` is the expected case, and a
/// CLI test is what keeps the rest honest.
fn listing(command: &clap::Command) -> String {
    let visible: Vec<(&str, String)> = command
        .get_subcommands()
        .filter(|subcommand| !subcommand.is_hide_set())
        .map(|subcommand| {
            (
                subcommand.get_name(),
                subcommand
                    .get_about()
                    .map_or_else(String::new, |about| summary(&about.to_string())),
            )
        })
        .collect();
    // One column for every name, so the summaries line up down the whole
    // page instead of restarting at each heading.
    let column = visible
        .iter()
        .map(|(name, _)| name.chars().count())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for (heading, names) in GROUPS {
        let rows: Vec<&(&str, String)> = names
            .iter()
            .filter_map(|name| visible.iter().find(|(known, _)| known == name))
            .collect();
        if rows.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(heading);
        out.push_str(":\n");
        for (name, text) in rows {
            out.push_str(&entry(name, text, column));
        }
    }
    out
}

/// `  name  text`, with the text wrapped under itself.
fn entry(name: &str, text: &str, column: usize) -> String {
    let indent = 2 + column + 2;
    if text.is_empty() {
        return format!("  {name}\n");
    }
    let mut out = format!("  {name:<column$}  ");
    out.push_str(&wrapped(text, indent, WIDTH - indent));
    out.push('\n');
    out
}

/// `text` wrapped to `width`, with every line after the first indented by
/// `indent`. The caller has already written the first line's prefix.
fn wrapped(text: &str, indent: usize, width: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if line.is_empty() {
            line.push_str(word);
        } else if line.chars().count() + 1 + word.chars().count() <= width {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(std::mem::take(&mut line));
            line.push_str(word);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines.join(&format!("\n{}", " ".repeat(indent)))
}

fn flatten(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The about's first sentence, capped at [`SUMMARY_CHARS`].
///
/// A sentence ends at a full stop, bang or question mark that a space and a
/// likely sentence start follow. That keeps `settings.json`, `.agentctl`,
/// `30 seconds.` at the end, and an "e.g. this" inside a sentence intact,
/// while "`watch-agents` reads it" still counts as the next sentence.
fn summary(about: &str) -> String {
    let flat = flatten(about);
    let mut end = flat.len();
    let bytes = flat.as_bytes();
    for (at, byte) in bytes.iter().enumerate() {
        if !matches!(byte, b'.' | b'!' | b'?') || bytes.get(at + 1) != Some(&b' ') {
            continue;
        }
        let next = flat[at + 2..].chars().next();
        if next.is_some_and(|c| {
            c.is_uppercase() || c.is_ascii_digit() || matches!(c, '`' | '"' | '\'')
        }) {
            end = at + 1;
            break;
        }
    }
    let sentence = &flat[..end];
    if sentence.chars().count() <= SUMMARY_CHARS {
        return sentence.to_owned();
    }
    let capped: String = sentence.chars().take(SUMMARY_CHARS - 1).collect();
    let capped = match capped.rfind(' ') {
        Some(at) if at > 0 => &capped[..at],
        _ => &capped,
    };
    format!("{}…", capped.trim_end_matches([',', ';', ':']))
}

/// The tags clap expands inside a help template.
const TEMPLATE_TAGS: &[&str] = &[
    "name",
    "bin",
    "version",
    "author",
    "author-with-newline",
    "author-section",
    "about",
    "about-with-newline",
    "about-section",
    "usage-heading",
    "usage",
    "all-args",
    "options",
    "positionals",
    "subcommands",
    "tab",
    "after-help",
    "before-help",
];

/// Literal text that clap prints as written. Its template reader has no
/// escape: it expands a known tag, and it drops everything from an unmatched
/// `{` to the next one, so an about line naming `{usage}` or an opened brace
/// would silently rewrite or swallow part of the listing. An unknown tag
/// prints verbatim and stays; a brace clap would act on becomes the
/// fullwidth one, which reads the same and acts on nothing.
fn escape_template_literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let after = &rest[1..];
        let tag = after
            .find('}')
            .filter(|close| after.find('{').is_none_or(|open| *close < open))
            .map(|close| &after[..close]);
        if tag.is_some_and(|tag| !TEMPLATE_TAGS.contains(&tag)) {
            out.push('{');
        } else {
            out.push('｛');
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_is_the_first_sentence_and_no_longer() {
        assert_eq!(
            summary("Show the thing. Then a second sentence nobody needs here."),
            "Show the thing."
        );
        // A file name, a dotted directory and an abbreviation aren't ends,
        // and a sentence that opens with a command name still is one.
        assert_eq!(
            summary(
                "Read settings.json from the nearest .agentctl, e.g. the team's. `watch` follows."
            ),
            "Read settings.json from the nearest .agentctl, e.g. the team's."
        );
        assert_eq!(
            summary("No full stop at all in this one"),
            "No full stop at all in this one"
        );
        assert_eq!(
            summary("  Wrapped\n across   lines.  More."),
            "Wrapped across lines."
        );
        let long = format!("{} and then some more words. Second.", "word ".repeat(80));
        let capped = summary(&long);
        assert!(capped.chars().count() <= SUMMARY_CHARS, "{capped}");
        assert!(capped.ends_with('…'), "{capped}");
        assert!(!capped.contains("Second"), "{capped}");
    }

    #[test]
    fn a_brace_clap_would_act_on_does_not_reach_the_template() {
        assert_eq!(escape_template_literal("plain text"), "plain text");
        // An unknown tag prints verbatim, so it's left alone.
        assert_eq!(escape_template_literal("{agent} here"), "{agent} here");
        assert_eq!(escape_template_literal("{usage} here"), "｛usage} here");
        assert_eq!(escape_template_literal("{subcommands}"), "｛subcommands}");
        // An unmatched brace would swallow the rest of the listing.
        assert_eq!(
            escape_template_literal("open { and more\nnext line"),
            "open ｛ and more\nnext line"
        );
        assert_eq!(escape_template_literal("{a {usage} b}"), "｛a ｛usage} b}");
    }

    #[test]
    fn entries_wrap_under_themselves_at_the_page_width() {
        let text = entry("list", &"word ".repeat(40), 25);
        for line in text.lines() {
            assert!(line.chars().count() <= WIDTH, "{line:?}");
        }
        assert!(
            text.starts_with("  list                       word"),
            "{text}"
        );
        assert!(
            text.lines()
                .nth(1)
                .is_some_and(|line| line.starts_with(&" ".repeat(29))),
            "{text}"
        );
        assert_eq!(entry("bare", "", 25), "  bare\n");
    }
}
