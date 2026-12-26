//! `#3471 provider-name-from-backend`: no hardcoded chat-service name reaches a
//! user-visible surface.
//!
//! The page said "Slack is slow to confirm…" on a Discord channel, and its browser
//! test asserted those exact words, so nothing caught it. Wording about a channel
//! now takes its name from the backend trait that serves it
//! (`ChatClient::provider_name_for`, carried to the page as each described
//! provider's name), wording about the deployment takes the router's name, and
//! wording that knows neither stays generic. This guard keeps it that way for the
//! shapes this tree writes: a service named plainly in a literal, a link or ref
//! defaulting its service, and a deployment-name caller under its known names.
//!
//! It's a lexical guard, not a parser, and its residuals are accepted rather than
//! hidden. An allowlisted needle still covers the same name claimed later in its own
//! sentence; a lowercase possessive, or a lowercase "google chat" before a comma,
//! slips through; an aliased router, a bare `display_name.clone()`, or a caller
//! swapped for another under the same marker doesn't move the count; and a name
//! assembled by concatenation, an exotic default shape, or a regex the division
//! heuristic rejects won't be seen, the top-level stylesheet lacks the styles
//! directory's url protection and the top-level `.mjs` files don't go through the
//! service-default check, and the short-ref allowlist counts defaults rather than
//! pinning its line. A `#[cfg(all(test, …))]` item is scanned as production, which
//! fails safe, and generated validators stay out beside the contract they restate.
//! None of those is a current surface, which the reviews checked — but this header
//! shouldn't promise more than that.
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
        "",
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
    rule(
        "Discord",
        "src/config.rs",
        "choose discord or slack",
        "the configuration kinds an operator may write",
    ),
    rule(
        "Slack",
        "src/config.rs",
        "choose discord or slack",
        "the configuration kinds an operator may write",
    ),
    rule(
        "Discord",
        "src/config.rs",
        "is also set as discord",
        "a configuration section's own name",
    ),
    // The startup probe's Discord advice, reached only when the channel's backend
    // talks to Discord's own API; every other service gets the generic advice.
    rule(
        "Discord",
        "src/probe.rs",
        "MESSAGE CONTENT INTENT",
        "Discord's intent toggle",
    ),
    rule(
        "Discord",
        "src/probe.rs",
        "Without it Discord returns",
        "Discord's intent toggle, continued",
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
        "All Slack channels",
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
    // Operator scripts: conditional Discord advice, the Slack emoji table, and
    // fakes that say which protocol they speak.
    rule(
        "Discord",
        "scripts/verify-deployment.sh",
        "On Discord",
        "conditional Discord advice",
    ),
    rule(
        "Discord",
        "scripts/smoke-agent.py",
        "On Discord",
        "conditional Discord advice",
    ),
    rule(
        "Slack",
        "scripts/slack_emoji_names.py",
        "Slack",
        "the Slack emoji table's own generator",
    ),
    rule(
        "Slack",
        "scripts/local_clone.py",
        "Slack's `auth",
        "a Slack call the cache doesn't serve",
    ),
    rule(
        "Discord",
        "scripts/energy_profile.py",
        "Discord-compatible bridge",
        "the profile fake's protocol",
    ),
    exact(
        "Google Chat",
        "scripts/energy_profile.py",
        "provider_name = \"Google Chat\"",
        "the profile fake's configured provider",
    ),
    rule(
        "Discord",
        "scripts/live-relay-check.py",
        "Discord REST protocol",
        "the relay fake's protocol",
    ),
];

/// A literal with its escapes read, so `\\u0053lack` and `\\x53lack` can't hide a name.
fn decoded(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            let hex = |from: usize, n: usize| -> Option<char> {
                let digits: String = chars.get(from..from + n)?.iter().collect();
                char::from_u32(u32::from_str_radix(&digits, 16).ok()?)
            };
            match chars[i + 1] {
                'u' if chars.get(i + 2) == Some(&'{') => {
                    if let Some(end) = chars[i..].iter().position(|c| *c == '}') {
                        let digits: String = chars[i + 3..i + end].iter().collect();
                        if let Some(c) = u32::from_str_radix(&digits, 16)
                            .ok()
                            .and_then(char::from_u32)
                        {
                            out.push(c);
                            i += end + 1;
                            continue;
                        }
                    }
                }
                'u' => {
                    if let Some(c) = hex(i + 2, 4) {
                        out.push(c);
                        i += 6;
                        continue;
                    }
                }
                'x' => {
                    if let Some(c) = hex(i + 2, 2) {
                        out.push(c);
                        i += 4;
                        continue;
                    }
                }
                _ => {}
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// The chat services a literal may not name on its own authority. A shouted name
/// counts too; a lowercase kind (`"slack"`) is an identifier, checked separately
/// where it can reach a reader as a link's service.
fn names_in(text: &str) -> Vec<&'static str> {
    let text = &decoded(text);
    let mut found = Vec::new();
    for (canonical, shouted) in [("Slack", "SLACK"), ("Discord", "DISCORD")] {
        for name in [canonical, shouted] {
            let word = |c: char| c.is_alphanumeric() || c == '_';
            let mut rest = text.as_str();
            while let Some(at) = rest.find(name) {
                let before = rest[..at].chars().next_back();
                let after = rest[at + name.len()..].chars().next();
                if !before.is_some_and(word) && !after.is_some_and(word) {
                    found.push(canonical);
                    break;
                }
                rest = &rest[at + name.len()..];
            }
        }
    }
    // A lowercase sentence names the service too ("slack is slow"); a bare kind
    // ("slack", "view=discord") doesn't, because it carries no sentence around it.
    for (canonical, lower) in [("Slack", "slack"), ("Discord", "discord")] {
        let mut rest = text.as_str();
        while let Some(at) = rest.find(lower) {
            let before = rest[..at].chars().next_back();
            let after = rest[at + lower.len()..].chars().next();
            let word = |c: char| c.is_alphanumeric() || c == '_';
            if !before.is_some_and(word)
                && !after.is_some_and(word)
                && !matches!(
                    before,
                    Some('=' | '.' | '/' | '-' | ':' | '[' | '\'' | '"' | '#')
                )
                && !matches!(after, Some('=' | '.' | '/' | '-' | ':' | ']' | '\'' | '"'))
                && text.contains(' ')
            {
                found.push(canonical);
                break;
            }
            rest = &rest[at + lower.len()..];
        }
    }
    if text.contains("google chat ") || text.contains(" google chat") {
        found.push("Google Chat");
    }
    found.sort_unstable();
    found.dedup();
    if text.contains("Google Chat") || text.contains("GOOGLE CHAT") {
        found.push("Google Chat");
    }
    found
}

fn covering(path: &str, name: &str, literal: &str) -> Option<usize> {
    let literal = &decoded(literal);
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
    scanned_text(text, rust).0
}

/// The literals, and the text with comments and literals blanked out — what
/// brace matching and caller inventories read, so neither can be fooled by a
/// brace or a call written inside a string.
fn scanned_text(text: &str, rust: bool) -> (Vec<(usize, String)>, String) {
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
    let mut masked = chars.clone();
    let blank = |masked: &mut Vec<char>, from: usize, to: usize| {
        let end = to.min(masked.len());
        for c in &mut masked[from..end] {
            if *c != '\n' {
                *c = ' ';
            }
        }
    };
    let mut i = 0;
    // The last significant token, for telling a regex from a division.
    let mut previous = String::new();
    while i < chars.len() {
        let c = chars[i];
        if starts(i, "//") {
            let start = i;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            blank(&mut masked, start, i);
            continue;
        }
        if starts(i, "/*") {
            let start = i;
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
            blank(&mut masked, start, i);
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
                    blank(&mut masked, i, end + 1 + hashes);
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
            // A template's substitutions may hold strings and templates of their
            // own; the whole span is one literal here, so a name in a nested
            // template can't end the outer one early and slip past.
            let mut depth = 0_usize;
            while i < chars.len() && !(depth == 0 && chars[i] == c) {
                if chars[i] == '\\' {
                    body.extend(&chars[i..(i + 2).min(chars.len())]);
                    i += 2;
                } else if c == '`' && starts(i, "${") {
                    depth += 1;
                    body.extend(&chars[i..i + 2]);
                    i += 2;
                } else if c == '`' && depth > 0 && matches!(chars[i], '"' | '\'' | '`') {
                    let quote = chars[i];
                    body.push(quote);
                    i += 1;
                    let mut nested = 0_usize;
                    while i < chars.len() && !(nested == 0 && chars[i] == quote) {
                        if chars[i] == '\\' {
                            body.extend(&chars[i..(i + 2).min(chars.len())]);
                            i += 2;
                            continue;
                        }
                        if quote == '`' && starts(i, "${") {
                            nested += 1;
                        } else if quote == '`' && nested > 0 && chars[i] == '}' {
                            nested -= 1;
                        }
                        body.push(chars[i]);
                        i += 1;
                    }
                    if i < chars.len() {
                        body.push(chars[i]);
                        i += 1;
                    }
                } else {
                    if c == '`' && depth > 0 && chars[i] == '}' {
                        depth -= 1;
                    }
                    body.push(chars[i]);
                    i += 1;
                }
            }
            i += 1;
            blank(&mut masked, start, i);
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
                blank(&mut masked, i, j + 1);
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
                    | "else"
                    | "throw"
                    | "yield"
                    | "do"
                    | "default"
                    | "~"
                    | "^"
            );
            if expression || matches!(previous.as_str(), ")" | "}") {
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
                // After `)` or `}` a slash is usually division; a body with no
                // statement or string in it is read as a pattern anyway, since
                // treating `a / b / c` as one loses no literal.
                let body: String = chars[i + 1..j.min(chars.len())].iter().collect();
                if closed
                    && (expression
                        || !body.contains([';', '"', '\'', '`'])
                        || chars.get(j + 1) == Some(&'.'))
                {
                    out.push((line_of(i), chars[i + 1..j].iter().collect()));
                    blank(&mut masked, i, j + 1);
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
            previous = if matches!(
                word.as_str(),
                "return"
                    | "case"
                    | "typeof"
                    | "in"
                    | "of"
                    | "else"
                    | "throw"
                    | "yield"
                    | "do"
                    | "default"
            ) {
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
    (out, masked.into_iter().collect())
}

/// A Rust file with its test items blanked out, wherever they stand.
///
/// `#3471`, the cold review's high finding: this used to cut each file at its
/// first test module, and `http/api.rs` resumes production after one, so the
/// directory and the whole channel-add flow went unscanned. Each `#[cfg(test)]`
/// item is now brace-matched on the masked text — a module, a helper function,
/// an impl — or taken to its semicolon where it has no body, and everything
/// around it stays. A test may name the service its fixture serves; a
/// `#[cfg(any(test, …))]` item is production too and stays.
fn production(text: &str) -> String {
    let masked: Vec<char> = scanned_text(text, true).1.chars().collect();
    let mut kept: Vec<char> = text.chars().collect();
    let marker: Vec<char> = "#[cfg(test)]".chars().collect();
    let mut i = 0;
    while i + marker.len() <= masked.len() {
        if masked[i..i + marker.len()] != marker[..] {
            i += 1;
            continue;
        }
        // The item: any further attributes, then a body or a semicolon.
        let mut j = i + marker.len();
        let mut depth = 0_usize;
        let mut parens = 0_usize;
        let mut end = None;
        while j < masked.len() {
            match masked[j] {
                // Angles aren't delimiters here: `1 << 4;` must end at its semicolon,
                // and a generic field ending early only scans a little more test code.
                '(' | '[' if depth == 0 => parens += 1,
                ')' | ']' if depth == 0 => parens = parens.saturating_sub(1),
                '{' => depth += 1,
                '}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end = Some(j + 1);
                        break;
                    }
                }
                // A field or a variant ends at its comma, a declaration at its semicolon.
                ';' | ',' if depth == 0 && parens == 0 => {
                    end = Some(j + 1);
                    break;
                }
                _ => {}
            }
            j += 1;
        }
        let end = end.unwrap_or(masked.len());
        for c in &mut kept[i..end] {
            if *c != '\n' {
                *c = ' ';
            }
        }
        i = end;
    }
    kept.into_iter().collect()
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
    // One squashed stream, comments out, so a line break, a blank line or a
    // comment between the colon and the kind can't hide the shape, and every
    // occurrence counts rather than the first on a line.
    let mut squashed = String::new();
    let mut lines = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split("//").next().unwrap_or_default();
        for c in line.chars().filter(|c| !c.is_whitespace()) {
            squashed.push(if c.is_ascii() { c } else { 'x' });
            lines.push(n + 1);
        }
    }
    let mut found = Vec::new();
    for quoted in [
        "\"discord\"",
        "\"slack\"",
        "'discord'",
        "'slack'",
        "`discord`",
        "`slack`",
    ] {
        let mut rest = squashed.as_str();
        let mut offset = 0;
        while let Some(at) = rest.find(quoted) {
            let before = &squashed[..offset + at];
            let tail = |marker: &str| before.rsplit(marker).next().unwrap_or_default();
            if ["service:", "provider:", "service=", "provider=", "??", "||"]
                .iter()
                .any(|marker| {
                    before.ends_with(marker)
                        || before.ends_with(&format!("{marker}Some("))
                        || before.ends_with(&format!("{marker}Some(\""))
                })
                || before.ends_with("service:&str=")
                || before.ends_with("provider:&str=")
                || (before.contains("unwrap_or") && !tail("unwrap_or").contains(['{', ';']))
                || (before.contains("service:Some(") && !tail("service:").contains(';'))
                || (before.contains("provider:Some(") && !tail("provider:").contains(';'))
            {
                found.push((
                    lines[offset + at],
                    squashed[offset + at..(offset + at + quoted.len()).min(squashed.len())]
                        .to_owned(),
                ));
            }
            offset += at + quoted.len();
            rest = &squashed[offset..];
        }
    }
    found.sort();
    found
}
/// The one lowercase default that stays: the short-ref numbers are the Slack
/// bridge's own, as the renderer marks them, so a ref resolved by number really is
/// a Slack ref. Thread slugs, which this server names on every service, carry
/// their channel's provider instead.
const SERVICE_DEFAULT_ALLOWLIST: &[(&str, &str)] = &[("src/ops.rs", "\"slack\"")];

/// Every caller that takes the deployment-wide name, counted exactly by path
/// and marker.
///
/// `#3471`: a literal scan can't see the router's list standing where one
/// channel belongs, and that's the shape every server surface in this fix had.
/// Callers are read from one squashed stream, so a chain split across lines
/// counts, and the markers cover the router's other names — `router.`,
/// `self.display_name`, a destructured or optional `chat_provider_name`, a bare
/// `providerName()`. Counts are compared as a multiset: a duplicate identical
/// caller fails, and so does one going away. Per-entry and per-channel calls
/// aren't markers, because those are the fix.
const DEPLOYMENT_NAME_CALLERS: &[(&str, &str, usize, &str)] = &[
    ("src/http/api.rs", "chat.provider_name()", 5, "client-config, voice profile, single-service directory and addition, and the list on purpose"),
    ("src/http/api.rs", "chat_provider_name", 1, "client-config's field"),
    ("src/main.rs", "chat.provider_name()", 1, "the startup log's deployment"),
    ("src/providers.rs", "self.display_name", 2, "the router's own name and its no-provider refusal, which is about all of them"),
    ("src/contract.rs", "chat_provider_name", 1, "the wire field"),
    ("src/voice_agent.rs", "chat_provider_name", 4, "the voice profile's deployment"),
    ("web/src/view/shell/channeldirectory.ts", "providerName()", 2, "the declaration and chatServiceName, generic with several"),
    ("web/src/view/shell/navigation.ts", "providerName()", 2, "the declaration and a link's fallback, wired to chatServiceName"),
    ("web/src/view/settings/clientconfig.ts", "providerName()", 2, "the declaration and the deployment headings"),
    ("web/src/view/settings/clientconfig.ts", "chat_provider_name", 4, "the type, the push banner unnamed with several, and learning the name"),
    ("web/src/core/channels/directory.ts", "providerName()", 1, "the declaration"),
    ("web/src/core/speech/format.ts", "providerName()", 1, "a speech provider, not a chat service"),
];

/// Deployment-name markers in one squashed stream, comments out, so line breaks
/// inside a chain don't matter and template substitutions still count.
fn deployment_callers(original: &str) -> Vec<&'static str> {
    let squashed: String = original
        .lines()
        .map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with("//") || trimmed.starts_with('*') {
                ""
            } else {
                line
            }
        })
        .collect::<String>()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let mut found = Vec::new();
    for marker in [
        "chat.provider_name()",
        "router.provider_name()",
        "providers.provider_name()",
        "self.display_name",
        "providerName()",
        "chat_provider_name",
    ] {
        found.extend(std::iter::repeat_n(
            marker,
            squashed.matches(marker).count(),
        ));
    }
    found
}
/// Everything one tree says wrong, with the rule counts and the file count. A
/// planted tree runs through this too, so the regression test exercises the
/// walker rather than the pieces under it.
fn scan(root: &Path) -> (Vec<String>, Vec<usize>, usize) {
    let mut problems = Vec::new();
    let mut used = vec![0_usize; RULES.len()];
    let mut scanned = 0;
    let mut callers: Vec<(String, String)> = Vec::new();
    let mut defaults_allowed = 0;
    let check = |path: &str,
                 line: usize,
                 literal: &str,
                 problems: &mut Vec<String>,
                 used: &mut Vec<usize>| {
        // Sentence by sentence: an allowlisted needle in one sentence can't
        // cover the same name claimed in the next.
        for literal in literal
            .split(['.', '!', '?'])
            .filter(|s| !s.trim().is_empty())
        {
            for name in names_in(literal) {
                match covering(path, name, literal.trim()) {
                    Some(rule) => used[rule] += 1,
                    None => problems.push(format!(
                        "{path}:{line} names {name} on its own authority: {:?}",
                        literal.chars().take(160).collect::<String>()
                    )),
                }
            }
        }
    };
    for (dir, extensions, rust) in [
        ("src", &["rs"][..], true),
        ("web/src", &["ts", "js"][..], false),
        ("web/styles", &["css"][..], false),
    ] {
        for file in files_under(root, dir, extensions) {
            let path = file
                .strip_prefix(root)
                .expect("under the crate")
                .to_string_lossy()
                .replace('\\', "/");
            if path.contains("validators")
                || path.ends_with("_tests.rs")
                || path == "src/testing.rs"
            {
                continue;
            }
            let text = std::fs::read_to_string(&file).expect("source");
            let text = if rust {
                production(&text)
            } else if path.ends_with(".css") {
                // CSS has no line comments, so an unquoted url(http://…) must not
                // blank the rest of its line.
                text.replace("://", ":XX")
            } else {
                text
            };
            scanned += 1;
            let (found, _masked) = scanned_text(&text, rust);
            for (line, literal) in found {
                check(&path, line, &literal, &mut problems, &mut used);
            }
            for caller in deployment_callers(&text) {
                callers.push((path.clone(), caller.to_owned()));
            }
            for (line, default) in service_defaults(&text) {
                let allowed = SERVICE_DEFAULT_ALLOWLIST
                    .iter()
                    .any(|(where_, needle)| path == *where_ && default.contains(needle));
                // The Slack backend's own rate-limit key isn't a default.
                if allowed {
                    defaults_allowed += 1;
                } else if !path.starts_with("src/slack/") {
                    problems.push(format!("{path}:{line} defaults a service: {default}"));
                }
            }
        }
    }
    // The page's HTML, comments out, in the chunks a reader reads: a name
    // wrapped across lines is still one sentence, and an allowlisted needle
    // can't cover a neighbouring line's name.
    let html = std::fs::read_to_string(root.join("web/voice.html")).unwrap_or_default();
    let mut text = String::with_capacity(html.len());
    let mut rest = html.as_str();
    while let Some(at) = rest.find("<!--") {
        text.push_str(&rest[..at]);
        let end = rest[at..].find("-->").map_or(rest.len(), |n| at + n + 3);
        text.extend(rest[at..end].chars().filter(|c| *c == '\n'));
        rest = &rest[end..];
    }
    text.push_str(rest);
    let mut line = 1;
    for chunk in text.split(['<', '>', '"']) {
        let joined = chunk.split_whitespace().collect::<Vec<_>>().join(" ");
        if !joined.is_empty() {
            check("web/voice.html", line, &joined, &mut problems, &mut used);
        }
        line += chunk.matches('\n').count();
    }
    // The Rust build files, whose refusals an operator reads, and the contract
    // generator beside the contract it writes. The generated validators stay
    // out: they restate contract.rs, which is scanned.
    for (path, rust) in [
        ("build.rs", true),
        ("build_page.rs", true),
        ("web/contract.js", false),
        ("contract/generate.mjs", false),
    ] {
        if let Ok(text) = std::fs::read_to_string(root.join(path)) {
            scanned += 1;
            let text = if rust {
                production(&text)
            } else if path.ends_with(".css") {
                // CSS has no line comments, so an unquoted url(http://…) must not
                // blank the rest of its line.
                text.replace("://", ":XX")
            } else {
                text
            };
            for (line, literal) in literals(&text, rust) {
                check(path, line, &literal, &mut problems, &mut used);
            }
            for (line, default) in service_defaults(&text) {
                problems.push(format!("{path}:{line} defaults a service: {default}"));
            }
        }
    }
    // The page build and the operator scripts. `screenshots.py` is a fixture
    // harness, allowed to name the services its fakes serve, as a test is.
    for file in files_under(root, "web", &["mjs", "css"])
        .into_iter()
        .filter(|file| file.parent() == Some(&root.join("web")))
        .chain(
            files_under(root, "scripts", &["sh", "py"])
                .into_iter()
                .filter(|file| !file.ends_with("screenshots.py")),
        )
    {
        let path = file
            .strip_prefix(root)
            .expect("under the crate")
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(&file).expect("script");
        scanned += 1;
        if path.ends_with(".mjs") || path.ends_with(".css") {
            for (line, literal) in literals(&text, false) {
                check(&path, line, &literal, &mut problems, &mut used);
            }
        } else {
            for (line, default) in service_defaults(&text) {
                // A clone's own generated configuration names its provider on purpose.
                if path != "scripts/local_clone.py" {
                    problems.push(format!("{path}:{line} defaults a service: {default}"));
                }
            }
            for (n, line) in text.lines().enumerate() {
                let line = line.trim();
                if !line.starts_with('#') {
                    check(&path, n + 1, line, &mut problems, &mut used);
                }
            }
        }
    }
    for line in std::fs::read_to_string(root.join("web/manifest.webmanifest"))
        .unwrap_or_default()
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
    if defaults_allowed > SERVICE_DEFAULT_ALLOWLIST.len() {
        problems.push(format!(
            "{defaults_allowed} service defaults took the one allowlisted shape; the short-ref numbers are the only ones that may"
        ));
    }
    {
        let mut counted: Vec<((String, String), usize)> = Vec::new();
        for caller in &callers {
            match counted.iter_mut().find(|(key, _)| key == caller) {
                Some((_, n)) => *n += 1,
                None => counted.push((caller.clone(), 1)),
            }
        }
        for ((path, marker), n) in &counted {
            match DEPLOYMENT_NAME_CALLERS
                .iter()
                .find(|(where_, m, _, _)| path == where_ && marker == m)
            {
                Some((_, _, wanted, why)) if wanted != n => problems.push(format!(
                    "{path} takes {marker} {n} times, not {wanted} ({why}); inventory the change with its reason"
                )),
                Some(_) => {}
                None => problems.push(format!(
                    "{path} takes the deployment-wide name somewhere new: {marker} x{n} — ask the channel's backend instead, or inventory it with its reason"
                )),
            }
        }
        for (where_, marker, _, why) in DEPLOYMENT_NAME_CALLERS {
            if !counted
                .iter()
                .any(|((path, m), _)| path == where_ && m == marker)
            {
                problems.push(format!(
                    "the inventoried caller at {where_} ({why}) is gone: {marker} — take it out"
                ));
            }
        }
    }
    (problems, used, scanned)
}

#[test]
fn no_hardcoded_service_name_reaches_a_reader() {
    let (mut problems, used, scanned) = scan(Path::new(env!("CARGO_MANIFEST_DIR")));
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
    assert_eq!(names_in("SLACK refused"), ["Slack"]);
    assert_eq!(names_in(r"\u0053lack and \x44iscord"), ["Discord", "Slack"]);
    // A nested template, and a regex after a closing paren.
    let page = "const a = `x ${y ? `Slack` : \"\"} z`; if (ok) /Discord; \"x\"/.test(s); else /Google Chat/.test(s);";
    assert_eq!(
        literals(page, false)
            .iter()
            .flat_map(|(_, l)| names_in(l))
            .collect::<Vec<_>>(),
        ["Slack", "Discord", "Google Chat"]
    );
    assert_eq!(
        service_defaults("service:\"discord\" provider: Some(\"slack\") let service: &str = \"discord\"; x || \"slack\" p.unwrap_or(\n\"discord\") service:\n\n// note\n\"slack\" \"discord\" service: \"discord\"")
            .len(),
        8
    );
    // Production after a test module stays, braces in strings and all.
    let kept = production(
        "fn a() {}\n#[cfg(test)]\nmod tests { fn t() { \"Slack }\"; } }\npub fn b() { \"Discord\"; }\n#[cfg(test)]\nfn helper() { \"Slack\"; }\nfn c() {}",
    );
    assert!(kept.contains("Discord"), "{kept}");
    assert!(!kept.contains("Slack"), "{kept}");

    // The walker itself, on a planted tree: a name after a test module, a
    // runtime deployment-name caller, a CSS content string and a name wrapped
    // across HTML lines beside an allowlisted needle.
    let root = std::env::temp_dir().join(format!("provider-names-planted-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for dir in ["src", "web/src", "web/styles", "scripts", "prompts"] {
        std::fs::create_dir_all(root.join(dir)).expect("planted dirs");
    }
    std::fs::write(
        root.join("src/http.rs"),
        "#[cfg(test)]\nconst N: usize = 1 << 4;\n#[cfg(test)]\nmod tests { fn t() { \"Slack\"; } }\npub fn b(state: &S) { let _ = \"Discord is slow\"; let _ = state\n.chat\n.provider_name(); let _ = state.chat.provider_name(); let p: Option<&str> = None; let _ = p.unwrap_or(\n\"discord\"); let provider = Some(\"slack\"); }\n",
    )
    .expect("planted rust");
    std::fs::write(
        root.join("build.rs"),
        "fn main() { panic!(\"Slack build refused\"); }",
    )
    .expect("planted build");
    std::fs::write(
        root.join("web/src/x.ts"),
        "else /discord is slow/.test(s); const a = \"slack is slow to confirm\"; const { chat_provider_name } = config; const b = providerName();",
    )
    .expect("planted page");
    std::fs::write(
        root.join("scripts/x.py"),
        "print(\"Discord is slow\")\nservice = \"discord\"\n",
    )
    .expect("planted script");
    std::fs::write(
        root.join("web/styles/x.css"),
        ".a::after { content: \"Slack\"; }",
    )
    .expect("planted css");
    std::fs::write(
        root.join("web/voice.html"),
        "<p>In a Slack channel the bot reads it. Slack\nis slow to confirm here.</p>",
    )
    .expect("planted html");
    let (problems, _, _) = scan(&root);
    let _ = std::fs::remove_dir_all(&root);
    let joined = problems.join("\n");
    for wanted in [
        "src/http.rs:5 names Discord",
        "chat.provider_name() x2",
        "defaults a service",
        "build.rs",
        "web/src/x.ts",
        "chat_provider_name x1",
        "providerName() x1",
        "scripts/x.py",
        "web/styles/x.css",
        "web/voice.html:1 names Slack",
    ] {
        assert!(joined.contains(wanted), "{wanted} not in:\n{joined}");
    }
}
