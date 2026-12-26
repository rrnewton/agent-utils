//! `#3471 provider-name-from-backend`: no hardcoded chat-service name reaches a
//! user-visible surface.
//!
//! The page said "Slack is slow to confirm…" on a Discord channel, and its browser
//! test asserted those exact words, so nothing caught it. Wording about a channel
//! now takes its name from the backend trait that serves it
//! (`ChatClient::provider_name_for`, carried to the page as each described
//! provider's name), wording about the deployment takes the router's name, and
//! wording that knows neither stays generic. This guard keeps it that way: it reads
//! every string literal in the server and the page, plus the page's HTML and the
//! prompts, and a literal that names Slack, Discord or Google Chat fails unless an
//! allowlist rule below covers it.
//!
//! The allowlist covers trait and backend-specific surfaces only, and every rule
//! says why. Backend code may name its own service; Discord-protocol code gets no
//! such blanket, because a bridge serving Google Chat runs it too, so its rules
//! name the official API and the Gateway one by one. A rule that stops matching
//! fails as well, so the list can't rot into a set of standing permissions.
//! Internal identifiers and configuration keys aren't literals that name a service
//! to a reader — `ProviderKind::Slack`, `kind = "slack"`, the `"discord"` view —
//! and the one lowercase shape that did reach readers, a link or ref defaulting its
//! service to `"discord"` or `"slack"`, is checked separately.

use std::path::{Path, PathBuf};

/// One allowlisted surface: literals at `path` (a file, or a directory when it ends
/// in `/`) may name `name` when they carry `needle`, or when they are exactly
/// `needle` where `exact` stands.
struct Rule {
    name: &'static str,
    path: &'static str,
    needle: &'static str,
    exact: bool,
    why: &'static str,
}

const fn rule(
    name: &'static str,
    path: &'static str,
    needle: &'static str,
    why: &'static str,
) -> Rule {
    Rule {
        name,
        path,
        needle,
        exact: false,
        why,
    }
}

const fn exact(
    name: &'static str,
    path: &'static str,
    needle: &'static str,
    why: &'static str,
) -> Rule {
    Rule {
        name,
        path,
        needle,
        exact: true,
        why,
    }
}

const RULES: &[Rule] = &[
    // The Slack backend itself. Its errors are wrapped with the trait name on the
    // way out, and the details describe Slack's own API, ids and scopes.
    rule(
        "Slack",
        "src/slack/",
        "Slack",
        "the Slack backend naming its own API",
    ),
    // The Discord protocol, one official surface at a time: a bridge runs this
    // code too, so nothing here may name Discord as whoever answered.
    rule(
        "Discord",
        "src/discord/gateway.rs",
        "Discord Gateway",
        "the Gateway is Discord's own; a bridge has none",
    ),
    rule(
        "Discord",
        "src/discord/http.rs",
        "Discord's official API",
        "a refusal about the official API itself",
    ),
    exact(
        "Discord",
        "src/discord/fake.rs",
        "Discord",
        "the in-memory fake's trait name",
    ),
    // Configuration: the trait names' defaults, and errors about one kind's own
    // settings, which the operator wrote under that kind.
    exact(
        "Discord",
        "src/config.rs",
        "Discord",
        "the Discord kind's default trait name",
    ),
    exact(
        "Slack",
        "src/config.rs",
        "Slack",
        "the Slack kind's default trait name",
    ),
    rule(
        "Discord",
        "src/config.rs",
        "Discord's official API base",
        "registration against the official base",
    ),
    exact(
        "Discord",
        "src/config.rs",
        "Discord accepts",
        "the official API's message ceiling",
    ),
    exact(
        "Google Chat",
        "src/config.rs",
        "Google Chat accepts",
        "a Google Chat bridge's message ceiling",
    ),
    rule(
        "Discord",
        "src/config.rs",
        "Discord server (guild)",
        "a guild id is Discord's own setting",
    ),
    exact(
        "Slack",
        "src/config.rs",
        "Slack keeps",
        "Slack's own retention wording",
    ),
    rule(
        "Slack",
        "src/config.rs",
        "Slack Web API method",
        "a Slack call budget names Slack methods",
    ),
    rule(
        "Discord",
        "src/config.rs",
        "Discord snowflake",
        "an example of an account id as its provider writes it",
    ),
    // The startup probe's Discord advice, reached only when the channel's backend
    // calls itself Discord; every other service gets the generic advice.
    exact(
        "Discord",
        "src/probe.rs",
        "Discord",
        "the gate on Discord's own setup steps",
    ),
    rule(
        "Discord",
        "src/probe.rs",
        "MESSAGE CONTENT INTENT",
        "Discord's intent toggle",
    ),
    rule(
        "Discord",
        "src/probe.rs",
        "Reset Token",
        "Discord's bot token",
    ),
    rule("Discord", "src/probe.rs", "OAuth2", "Discord's bot invite"),
    rule(
        "Discord",
        "src/probe.rs",
        "Copy Channel ID",
        "Discord's developer mode",
    ),
    rule(
        "Discord",
        "src/main.rs",
        "in-memory Discord",
        "--fake-discord serves a fake Discord",
    ),
    rule(
        "Discord",
        "src/main.rs",
        "IN-MEMORY Discord",
        "--fake-discord announcing itself",
    ),
    // The page: themes named after the services they imitate, the one setting that
    // is about Slack links alone, and help that says which service it means.
    rule(
        "Discord",
        "web/src/core/settings/themeconfig.ts",
        "Discord-like",
        "a theme the reader chooses by what it imitates",
    ),
    rule(
        "Slack",
        "web/src/core/settings/themeconfig.ts",
        "Slack-like",
        "a theme the reader chooses by what it imitates",
    ),
    rule(
        "Slack",
        "web/src/view/settings/readouts.ts",
        "Open in Slack",
        "the Slack app-link setting's own readout",
    ),
    rule(
        "Slack",
        "web/voice.html",
        "Open Slack links in",
        "the Slack app-link setting",
    ),
    rule(
        "Slack",
        "web/voice.html",
        "Slack app —",
        "the Slack app-link setting's choice",
    ),
    rule(
        "Slack",
        "web/voice.html",
        "not made in a Slack channel",
        "help stating a Slack-only exception",
    ),
    rule(
        "Slack",
        "web/voice.html",
        "Slack's channels carry",
        "help stating a Slack-only exception",
    ),
    rule(
        "Slack",
        "web/voice.html",
        "In a Slack channel",
        "help conditioned on Slack",
    ),
    rule(
        "Slack",
        "web/voice.html",
        "on Slack that is",
        "help conditioned on Slack",
    ),
    rule(
        "Slack",
        "web/voice.html",
        "All Slack channels</strong> for example",
        "an example of a per-service control",
    ),
    rule(
        "Google Chat",
        "web/voice.html",
        "for Google Chat while",
        "help stating Google Chat's deletion timing",
    ),
    rule(
        "Slack",
        "web/voice.html",
        "Slack included",
        "help stating that Slack follows the general timing",
    ),
];

/// The chat services a literal may not name on its own authority.
fn names_in(text: &str) -> Vec<&'static str> {
    let mut found = Vec::new();
    for name in ["Slack", "Discord"] {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let mut rest = text;
        while let Some(at) = rest.find(name) {
            let before = rest[..at].chars().next_back();
            let after = rest[at + name.len()..].chars().next();
            if !before.is_some_and(word) && !after.is_some_and(word) {
                found.push(name);
                break;
            }
            rest = &rest[at + name.len()..];
        }
    }
    if text.contains("Google Chat") {
        found.push("Google Chat");
    }
    found
}

fn covering(path: &str, name: &str, literal: &str) -> Option<usize> {
    RULES.iter().position(|rule| {
        rule.name == name
            && (path == rule.path || (rule.path.ends_with('/') && path.starts_with(rule.path)))
            && if rule.exact {
                literal == rule.needle
            } else {
                literal.contains(rule.needle)
            }
    })
}

/// Every string literal in `text`, with the line it opens on.
///
/// Comments don't count, since a comment explaining Discord's API reaches nobody
/// reading the page. The scanner knows the shapes this tree writes: Rust raw and
/// byte strings, char literals beside lifetimes, nested block comments, and on
/// the page side template literals and regexes, whose bodies it treats as
/// literals too rather than letting a name hide in a pattern.
fn literals(text: &str, rust: bool) -> Vec<(usize, String)> {
    let chars: Vec<char> = text.chars().collect();
    let at = |i: usize| chars.get(i).copied();
    let starts = |i: usize, word: &str| word.chars().enumerate().all(|(n, c)| at(i + n) == Some(c));
    let newlines: Vec<usize> = chars
        .iter()
        .enumerate()
        .filter_map(|(i, c)| (*c == '\n').then_some(i))
        .collect();
    let line_of = |i: usize| newlines.partition_point(|n| *n < i) + 1;
    let mut out = Vec::new();
    let mut i = 0;
    // The last significant token, for telling a regex from a division.
    let mut previous = String::new();
    while i < chars.len() {
        let c = chars[i];
        if starts(i, "//") {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if starts(i, "/*") {
            let mut depth = 1;
            i += 2;
            while i < chars.len() && depth > 0 {
                if rust && starts(i, "/*") {
                    depth += 1;
                    i += 2;
                } else if starts(i, "*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if rust
            && matches!(c, 'r' | 'b' | 'c')
            && !at(i.wrapping_sub(1)).is_some_and(|p| p.is_alphanumeric() || p == '_')
        {
            // A raw string: r"…" or r#"…"#, with an optional b or c in front.
            let mut j = i;
            if chars[j] != 'r' {
                j += 1;
            }
            if at(j) == Some('r') {
                let mut hashes = 0;
                while at(j + 1 + hashes) == Some('#') {
                    hashes += 1;
                }
                if at(j + 1 + hashes) == Some('"') {
                    let start = j + 2 + hashes;
                    let mut end = start;
                    while end < chars.len()
                        && !(chars[end] == '"' && (0..hashes).all(|n| at(end + 1 + n) == Some('#')))
                    {
                        end += 1;
                    }
                    out.push((
                        line_of(i),
                        chars[start..end.min(chars.len())].iter().collect(),
                    ));
                    i = end + 1 + hashes;
                    previous = "\"".to_owned();
                    continue;
                }
            }
        }
        if c == '"' || (!rust && matches!(c, '\'' | '`')) {
            let start = i;
            i += 1;
            let mut body = String::new();
            while i < chars.len() && chars[i] != c {
                if chars[i] == '\\' {
                    body.extend(&chars[i..(i + 2).min(chars.len())]);
                    i += 2;
                } else {
                    body.push(chars[i]);
                    i += 1;
                }
            }
            i += 1;
            out.push((line_of(start), body));
            previous = "\"".to_owned();
            continue;
        }
        if rust && c == '\'' {
            // A char literal, as against a lifetime: 'x', '\n', '\u{2060}'.
            let mut j = i + 1;
            if at(j) == Some('\\') {
                j += 1;
                match at(j) {
                    Some('x') => j += 3,
                    Some('u') => {
                        while j < chars.len() && chars[j] != '}' {
                            j += 1;
                        }
                        j += 1;
                    }
                    _ => j += 1,
                }
            } else if at(j).is_some_and(|c| c != '\'' && c != '\n') {
                j += 1;
            }
            if at(j) == Some('\'') && j > i + 1 {
                i = j + 1;
                previous = "\"".to_owned();
                continue;
            }
            i += 1;
            continue;
        }
        if !rust && c == '/' {
            let expression = matches!(
                previous.as_str(),
                "" | "="
                    | "("
                    | "["
                    | "{"
                    | ","
                    | ";"
                    | ":"
                    | "!"
                    | "&"
                    | "|"
                    | "?"
                    | "+"
                    | "-"
                    | "*"
                    | "%"
                    | "<"
                    | ">"
                    | "return"
                    | "case"
                    | "typeof"
                    | "in"
                    | "of"
            );
            if expression {
                let mut j = i + 1;
                let mut class = false;
                let mut closed = false;
                while j < chars.len() && chars[j] != '\n' {
                    match chars[j] {
                        '\\' => j += 1,
                        '[' => class = true,
                        ']' => class = false,
                        '/' if !class => {
                            closed = true;
                            break;
                        }
                        _ => {}
                    }
                    j += 1;
                }
                if closed {
                    out.push((line_of(i), chars[i + 1..j].iter().collect()));
                    i = j + 1;
                    while i < chars.len() && chars[i].is_alphabetic() {
                        i += 1;
                    }
                    previous = "\"".to_owned();
                    continue;
                }
            }
            i += 1;
            previous = "/".to_owned();
            continue;
        }
        if c.is_alphanumeric() || matches!(c, '_' | '$') {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || matches!(chars[i], '_' | '$')) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            previous = if matches!(word.as_str(), "return" | "case" | "typeof" | "in" | "of") {
                word
            } else {
                "x".to_owned()
            };
            continue;
        }
        if !c.is_whitespace() {
            previous = c.to_string();
        }
        i += 1;
    }
    out
}

/// The production part of a Rust file: everything before its test module, which
/// this tree puts last. A test may name the service its fixture serves.
fn production(text: &str) -> &str {
    let mut rest = text;
    while let Some(at) = rest.find("\n#[cfg(test)]\n") {
        let after = &rest[at + 1..];
        let line = after.lines().nth(1).unwrap_or_default();
        if (line.starts_with("mod ") || line.starts_with("pub(crate) mod ")) && line.ends_with(" {")
        {
            return &text[..text.len() - rest.len() + at];
        }
        rest = &rest[at + 1..];
    }
    text
}

fn files_under(root: &Path, dir: &str, extensions: &[&str]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.join(dir)];
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            panic!("{} could not be read", path.display());
        };
        for entry in entries {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .is_some_and(|e| extensions.iter().any(|wanted| e == *wanted))
            {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// A link or ref whose service defaults to one kind, in the shapes this tree wrote
/// them: `service: "discord"`, `?? "discord"`, `unwrap_or_else(|| "discord"…)`.
/// Configuration kinds and the `"discord"` view don't take these shapes.
fn service_defaults(text: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") || trimmed.starts_with('*') {
            continue;
        }
        for quoted in ["\"discord\"", "\"slack\"", "'discord'", "'slack'"] {
            let Some(at) = line.find(quoted) else {
                continue;
            };
            let before = &line[..at];
            if before.ends_with("service: ")
                || before.ends_with("provider: ")
                || before.ends_with("?? ")
                || before.contains("unwrap_or")
            {
                found.push((n + 1, trimmed.to_owned()));
            }
        }
    }
    found
}

/// The one lowercase default that stays: the short-ref numbers are the Slack
/// bridge's own, as the renderer marks them, so a ref resolved by number really is
/// a Slack ref. Thread slugs, which this server names on every service, carry
/// their channel's provider instead.
const SERVICE_DEFAULT_ALLOWLIST: &[(&str, &str)] = &[("src/ops.rs", "service: \"slack\"")];

#[test]
fn no_hardcoded_service_name_reaches_a_reader() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut problems = Vec::new();
    let mut used = vec![0_usize; RULES.len()];
    let mut scanned = 0;
    let check = |path: &str,
                 line: usize,
                 literal: &str,
                 problems: &mut Vec<String>,
                 used: &mut Vec<usize>| {
        for name in names_in(literal) {
            match covering(path, name, literal) {
                Some(rule) => used[rule] += 1,
                None => problems.push(format!(
                    "{path}:{line} names {name} on its own authority: {:?}",
                    literal.chars().take(160).collect::<String>()
                )),
            }
        }
    };
    for (dir, extensions, rust) in [
        ("src", &["rs"][..], true),
        ("web/src", &["ts", "js"][..], false),
    ] {
        for file in files_under(root, dir, extensions) {
            let path = file
                .strip_prefix(root)
                .expect("under the crate")
                .to_string_lossy()
                .replace('\\', "/");
            if path.contains("validators") || path.ends_with("_tests.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&file).expect("source");
            let text = if rust { production(&text) } else { &text };
            scanned += 1;
            for (line, literal) in literals(text, rust) {
                check(&path, line, &literal, &mut problems, &mut used);
            }
            for (line, default) in service_defaults(text) {
                let allowed = SERVICE_DEFAULT_ALLOWLIST
                    .iter()
                    .any(|(where_, needle)| path == *where_ && default.contains(needle));
                // The Slack backend's own rate-limit key isn't a default.
                if !allowed && !path.starts_with("src/slack/") {
                    problems.push(format!("{path}:{line} defaults a service: {default}"));
                }
            }
        }
    }
    // The page's HTML and the prompts, line by line, comments out.
    let html = std::fs::read_to_string(root.join("web/voice.html")).expect("page");
    let mut text = String::with_capacity(html.len());
    let mut rest = html.as_str();
    while let Some(at) = rest.find("<!--") {
        text.push_str(&rest[..at]);
        let end = rest[at..].find("-->").map_or(rest.len(), |n| at + n + 3);
        text.extend(rest[at..end].chars().filter(|c| *c == '\n'));
        rest = &rest[end..];
    }
    text.push_str(rest);
    for (n, line) in text.lines().enumerate() {
        check("web/voice.html", n + 1, line, &mut problems, &mut used);
    }
    for line in std::fs::read_to_string(root.join("web/manifest.webmanifest"))
        .expect("manifest")
        .lines()
    {
        check(
            "web/manifest.webmanifest",
            1,
            line,
            &mut problems,
            &mut used,
        );
    }
    for file in files_under(root, "prompts", &["md", "txt"]) {
        let path = file
            .strip_prefix(root)
            .expect("under the crate")
            .to_string_lossy()
            .replace('\\', "/");
        for (n, line) in std::fs::read_to_string(&file)
            .expect("prompt")
            .lines()
            .enumerate()
        {
            check(&path, n + 1, line, &mut problems, &mut used);
        }
    }
    assert!(scanned > 200, "the guard scanned only {scanned} files");
    for (rule, count) in RULES.iter().zip(&used) {
        if *count == 0 {
            problems.push(format!(
                "the allowlist rule for {} at {} ({:?}, {}) matches nothing; take it out",
                rule.name, rule.path, rule.needle, rule.why
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "a chat service's name comes from the backend that serves the channel or \
         the deployment, or the words stay generic (`#3471`):\n{}",
        problems.join("\n")
    );
}

#[test]
fn the_guard_catches_a_planted_name_and_leaves_comments_alone() {
    // The exact regression, planted in presentation code.
    let page = "return \"Sending… Slack is slow to confirm…\";";
    let found = literals(page, false);
    assert_eq!(names_in(&found[0].1), ["Slack"]);
    assert_eq!(
        covering("web/src/present/notices/outgoing.ts", "Slack", &found[0].1),
        None
    );
    // A Discord-protocol file gets no blanket, and the Slack backend may not name
    // another service either.
    assert_eq!(
        covering("src/discord/http.rs", "Discord", "Discord refused the post"),
        None
    );
    assert_eq!(
        covering("src/slack/client.rs", "Discord", "Discord refused"),
        None
    );
    assert!(covering("src/slack/client.rs", "Slack", "Slack refused").is_some());
    // Comments, identifiers and lifetimes aren't literals; raw strings,
    // templates and regexes are.
    let rust = "// Slack\nfn f<'a>(x: &'a str) -> &'a str { let _ = '\"'; r#\"Discord\"# }";
    assert_eq!(
        literals(rust, true)
            .iter()
            .map(|(_, l)| l.as_str())
            .collect::<Vec<_>>(),
        ["Discord"]
    );
    let page = "/* Slack */ const a = `Discord ${x}`; const b = /Google Chat/; const c = 1 / 2;";
    assert_eq!(
        literals(page, false)
            .iter()
            .map(|(_, l)| l.as_str())
            .collect::<Vec<_>>(),
        ["Discord ${x}", "Google Chat"]
    );
    assert_eq!(names_in("slacklike and Discordia"), Vec::<&str>::new());
    assert_eq!(
        service_defaults("service: \"discord\",\nconst s = x ?? \"slack\";\n// service: \"slack\"")
            .len(),
        2
    );
    assert_eq!(
        production("fn a() {}\n#[cfg(test)]\nmod tests {\n\"Slack\"\n}"),
        "fn a() {}"
    );
}
