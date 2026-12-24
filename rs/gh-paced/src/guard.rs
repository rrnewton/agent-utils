//! Content guard for WRITE requests: refuse oversized bodies and base64-looking payloads.
//!
//! GitHub issue, comment and pull-request text is for short human-readable notes. This guard
//! refuses a write whose body sources (inline flags, body files, `gh api` fields, `--input`
//! request files, and stdin) total more than `max_body_bytes`, or contain a base64-looking run
//! longer than `max_base64_run` characters, the decoded strings of a JSON-shaped source
//! included; one that starts like JSON and doesn't parse refuses as uninspectable. It also
//! refuses write forms whose body gh composes itself after the guard has run (an editor, a
//! template, `--fill`, an interactive prompt), because their content cannot be inspected.
//! `GH_PACED_ALLOW_LARGE_BODY=1` skips it.

use crate::classify::{normalize_endpoint, Classification};
use crate::config::Config;
use crate::identity::{shown_field_name, strip_credentials};
use std::io::Read;

/// How a body source supplies its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceKind {
    /// The flag value itself is the text.
    Inline(String),
    /// The text is in this file.
    File(String),
    /// The text arrives on stdin.
    Stdin,
}

/// Where a file path sits in the argument list: `rest[index] == prefix + path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgLocation {
    /// Index into the argument list after the command words.
    pub index: usize,
    /// Text before the path in that argument (`--body-file=`, `-F`, `body=@`, or empty).
    pub prefix: String,
}

/// One place a write request takes body text from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodySource {
    /// The flag (or `<file>` / `<arg>` for a positional) that names this source.
    pub flag: String,
    /// Where the content comes from.
    pub kind: SourceKind,
    /// The content is a JSON request body (`gh api --input`, `workflow run --json`, `--recover`).
    pub json: bool,
    /// For a file source, where its path is in the argument list (used to substitute a snapshot).
    pub location: Option<ArgLocation>,
    /// Sources with the same key override each other; `None` for repeatable
    /// sources such as positional files.
    key: Option<String>,
    /// Every copy under this key is an alternate the guard inspects,
    /// rather than one of several bodies that all travel. The size
    /// limit counts the largest copy under a key, since which copy
    /// gh sends is its habit and the worst one it could send is the
    /// honest measure. An alias's arguments aren't alternates,
    /// because an alias may hand every one of them to a body.
    alternates: bool,
}

impl BodySource {
    /// True when this source reads stdin.
    pub fn is_stdin(&self) -> bool {
        self.kind == SourceKind::Stdin
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Inline text.
    Text,
    /// A path, `-` = stdin.
    File,
    /// `key=value`, value inline.
    RawField,
    /// `key=value`, value `@path`, `@-` (stdin) or inline.
    TypedField,
    /// A JSON request body file, `-` = stdin.
    Input,
    /// A boolean flag meaning "the JSON body is on stdin".
    JsonStdin,
}

/// What one command's flags mean to the body scan. It says nothing
/// about arity, on purpose: whether any of these names takes a value
/// on the command actually standing there is [`long_takes_value`]'s
/// and [`short_takes_value`]'s answer, the same one the target parser
/// reads, with `gh api` going to its exact parser instead. These
/// tables used to carry that fact a second time, and the copies
/// disagreed exactly where a flag is a boolean on one command and a
/// value on another, so `secret set S -u -b <secret>` let `-u`
/// swallow the `-b` and put the secret in the audit in full.
struct Table {
    /// Body-carrying long flags, when they take a value here.
    long: &'static [(&'static str, Kind)],
    /// Body-carrying short flags, each mapped to its long name in `long`.
    short: &'static [(char, &'static str)],
    /// Other long flags this command is known for, whose value the scan
    /// skips when the shared arity says they take one here. A name
    /// nobody listed never takes the next word in this scan, however
    /// it reads elsewhere, because leaving that word to be read as a
    /// flag is the safe direction for a body.
    value_long: &'static [&'static str],
    /// Other short flags of the same kind.
    value_short: &'static str,
    /// Positional arguments are files to upload (`gist create`).
    positional_files: bool,
    /// Positional arguments are text of unknown meaning (aliases, extensions, other writes).
    positional_text: bool,
    /// stdin carries the value when no flag does and stdin is not a terminal (`secret set`).
    stdin_when_no_body: bool,
}

const API: Table = Table {
    long: &[
        ("raw-field", Kind::RawField),
        ("field", Kind::TypedField),
        ("input", Kind::Input),
    ],
    short: &[('f', "raw-field"), ('F', "field")],
    value_long: &[
        "method", "header", "jq", "template", "preview", "cache", "hostname",
    ],
    value_short: "XHqtp",
    positional_files: false,
    positional_text: false,
    stdin_when_no_body: false,
};

const WORKFLOW_RUN: Table = Table {
    long: &[
        ("raw-field", Kind::RawField),
        ("field", Kind::TypedField),
        ("json", Kind::JsonStdin),
    ],
    short: &[('f', "raw-field"), ('F', "field")],
    value_long: &["ref", "repo"],
    value_short: "rR",
    positional_files: false,
    positional_text: false,
    stdin_when_no_body: false,
};

const CREATE: Table = Table {
    long: &[
        ("title", Kind::Text),
        ("body", Kind::Text),
        ("body-file", Kind::File),
        ("recover", Kind::Input),
    ],
    short: &[('t', "title"), ('b', "body"), ('F', "body-file")],
    value_long: &[
        "base",
        "head",
        "assignee",
        "label",
        "milestone",
        "project",
        "reviewer",
        "repo",
        "template",
    ],
    value_short: "BHalmprRT",
    positional_files: false,
    positional_text: false,
    stdin_when_no_body: false,
};

const COMMENT: Table = Table {
    long: &[("body", Kind::Text), ("body-file", Kind::File)],
    short: &[('b', "body"), ('F', "body-file")],
    value_long: &["repo"],
    value_short: "R",
    positional_files: false,
    positional_text: false,
    stdin_when_no_body: false,
};

const EDIT: Table = Table {
    long: &[
        ("title", Kind::Text),
        ("body", Kind::Text),
        ("body-file", Kind::File),
    ],
    short: &[('t', "title"), ('b', "body"), ('F', "body-file")],
    value_long: &[
        "base",
        "milestone",
        "add-assignee",
        "remove-assignee",
        "add-label",
        "remove-label",
        "add-project",
        "remove-project",
        "add-reviewer",
        "remove-reviewer",
        "repo",
    ],
    value_short: "BmR",
    positional_files: false,
    positional_text: false,
    stdin_when_no_body: false,
};

const MERGE: Table = Table {
    long: &[
        ("body", Kind::Text),
        ("body-file", Kind::File),
        ("subject", Kind::Text),
    ],
    short: &[('b', "body"), ('F', "body-file"), ('t', "subject")],
    value_long: &["author-email", "match-head-commit", "repo"],
    value_short: "AR",
    positional_files: false,
    positional_text: false,
    stdin_when_no_body: false,
};

const CLOSE: Table = Table {
    long: &[("comment", Kind::Text)],
    short: &[('c', "comment")],
    value_long: &["reason", "repo"],
    value_short: "rR",
    positional_files: false,
    positional_text: false,
    stdin_when_no_body: false,
};

const RELEASE: Table = Table {
    long: &[
        ("notes", Kind::Text),
        ("notes-file", Kind::File),
        ("title", Kind::Text),
    ],
    short: &[('n', "notes"), ('F', "notes-file"), ('t', "title")],
    value_long: &[
        "target",
        "discussion-category",
        "notes-start-tag",
        "tag",
        "repo",
    ],
    value_short: "R",
    positional_files: false,
    positional_text: false,
    stdin_when_no_body: false,
};

const GIST_CREATE: Table = Table {
    long: &[("desc", Kind::Text)],
    short: &[('d', "desc")],
    value_long: &["filename"],
    value_short: "f",
    positional_files: true,
    positional_text: false,
    stdin_when_no_body: false,
};

const GIST_EDIT: Table = Table {
    long: &[("desc", Kind::Text), ("add", Kind::File)],
    short: &[('d', "desc"), ('a', "add")],
    value_long: &["filename", "remove"],
    value_short: "fr",
    positional_files: false,
    positional_text: false,
    stdin_when_no_body: false,
};

const LABEL: Table = Table {
    long: &[("description", Kind::Text), ("name", Kind::Text)],
    short: &[('d', "description"), ('n', "name")],
    value_long: &["color", "repo"],
    value_short: "cR",
    positional_files: false,
    positional_text: false,
    stdin_when_no_body: false,
};

const REPO: Table = Table {
    long: &[("description", Kind::Text)],
    short: &[('d', "description")],
    value_long: &[
        "homepage",
        "team",
        "template",
        "gitignore",
        "license",
        "source",
        "remote",
    ],
    value_short: "hgltpsr",
    positional_files: false,
    positional_text: false,
    stdin_when_no_body: false,
};

const SECRET: Table = Table {
    long: &[("body", Kind::Text), ("env-file", Kind::File)],
    short: &[('b', "body"), ('f', "env-file")],
    value_long: &["app", "env", "org", "visibility", "repos", "repo"],
    value_short: "aeovrRu",
    positional_files: false,
    positional_text: false,
    stdin_when_no_body: true,
};

/// Any other write, including aliases and extensions: the common body flags, and every
/// positional argument counted as inline text (an alias may turn one into a comment body).
const GENERIC: Table = Table {
    long: &[
        ("body", Kind::Text),
        ("body-file", Kind::File),
        ("input", Kind::Input),
    ],
    short: &[('b', "body")],
    value_long: &["repo"],
    value_short: "R",
    positional_files: false,
    positional_text: true,
    stdin_when_no_body: false,
};

fn table_for(c: &Classification) -> &'static Table {
    if c.opaque {
        // An alias beneath a group (`issue publish`) or a passthrough command: the family's own
        // flag table says nothing about these arguments.
        return &GENERIC;
    }
    match (c.family.as_str(), c.sub.as_deref()) {
        ("api", _) => &API,
        ("workflow", Some("run")) => &WORKFLOW_RUN,
        ("pr" | "issue", Some("create")) => &CREATE,
        ("pr" | "issue", Some("comment")) | ("pr", Some("review")) => &COMMENT,
        ("pr" | "issue", Some("edit")) => &EDIT,
        ("pr", Some("merge")) => &MERGE,
        ("pr" | "issue", Some("close" | "reopen")) => &CLOSE,
        ("release", Some("create" | "edit")) => &RELEASE,
        ("gist", Some("create")) => &GIST_CREATE,
        ("gist", Some("edit")) => &GIST_EDIT,
        ("label", Some("create" | "edit")) => &LABEL,
        ("repo", Some("create" | "edit")) => &REPO,
        ("secret" | "variable", Some("set")) => &SECRET,
        _ => &GENERIC,
    }
}

/// Location of `path` at the end of `rest[index]`.
fn location(rest: &[String], index: usize, path: &str) -> Option<ArgLocation> {
    let token = rest.get(index)?;
    let cut = token.len().checked_sub(path.len())?;
    if !token.ends_with(path) {
        return None;
    }
    Some(ArgLocation {
        index,
        prefix: token[..cut].to_string(),
    })
}

/// Record one body source. `name` is the canonical long name, `index` the argument holding
/// `value` (so file paths can be located for snapshot substitution).
fn push_source(
    out: &mut Vec<BodySource>,
    rest: &[String],
    name: &str,
    kind: Kind,
    value: &str,
    index: usize,
) {
    let flag = format!("--{name}");
    let scalar_key = Some(name.to_string());
    let field_key = |v: &str| -> Option<String> {
        let key = v.split_once('=').map(|(k, _)| k).unwrap_or(v);
        // `key[]=v` appends to an array; every other key overwrites an earlier value.
        if key.contains("[]") {
            None
        } else {
            Some(format!("field:{key}"))
        }
    };
    let (source, json, loc, key) = match kind {
        Kind::Text => (
            SourceKind::Inline(value.to_string()),
            false,
            None,
            scalar_key,
        ),
        Kind::File | Kind::Input => {
            let json = kind == Kind::Input;
            if value == "-" {
                (SourceKind::Stdin, json, None, scalar_key)
            } else {
                (
                    SourceKind::File(value.to_string()),
                    json,
                    location(rest, index, value),
                    scalar_key,
                )
            }
        }
        Kind::RawField => {
            let v = value.split_once('=').map(|(_, v)| v).unwrap_or(value);
            (
                SourceKind::Inline(v.to_string()),
                false,
                None,
                field_key(value),
            )
        }
        Kind::TypedField => {
            let v = value.split_once('=').map(|(_, v)| v).unwrap_or(value);
            match v.strip_prefix('@') {
                Some("-") => (SourceKind::Stdin, false, None, field_key(value)),
                Some(path) => (
                    SourceKind::File(path.to_string()),
                    false,
                    location(rest, index, path),
                    field_key(value),
                ),
                None => (
                    SourceKind::Inline(v.to_string()),
                    false,
                    None,
                    field_key(value),
                ),
            }
        }
        Kind::JsonStdin => (SourceKind::Stdin, true, None, scalar_key),
    };
    out.push(BodySource {
        flag,
        kind: source,
        json,
        location: loc,
        key,
        alternates: false,
    });
}

/// Keep only the sources gh will actually send: for a scalar flag (`--body`, `-b`,
/// `--body-file`) the last occurrence wins, as in pflag. A `gh api`
/// call doesn't go through here, for the reason [`body_sources`]
/// gives.
fn effective(all: Vec<BodySource>) -> Vec<BodySource> {
    // The last index of each key, found in one pass. Retaining the
    // list so far for every source cost the square of the field
    // count, and twenty thousand small fields fit in an ordinary
    // argument list.
    let mut last: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (at, s) in all.iter().enumerate() {
        if let Some(k) = &s.key {
            last.insert(k, at);
        }
    }
    let kept: Vec<bool> = all
        .iter()
        .enumerate()
        .map(|(at, s)| s.alternates || s.key.as_deref().is_none_or(|k| last[k] == at))
        .collect();
    all.into_iter()
        .zip(kept)
        .filter(|(_, kept)| *kept)
        .map(|(s, _)| s)
        .collect()
}

/// Every body source gh will send on a WRITE command line, plus the
/// alternates a `gh api` call may send instead. `rest` is the argument list after
/// the command words. `stdin_is_tty` matters only for `secret set`/`variable set`, which read the
/// value from stdin when no flag supplies it and stdin is not a terminal.
///
/// For an alias, an extension or an unknown command, every source is kept: gh's last-wins rule
/// does not apply to an alias's own arguments (`my-alias --body=A --body=B` may hand `A` to a
/// body field through `$1`), so none of them is dropped.
///
/// A `gh api` call keeps every copy too, marked as alternates. The
/// credential check has always read every `--input` and typed field
/// because which copy gh sends is its habit, while this guard kept
/// only the last source per key, so an escaped payload in the first
/// of two inputs (or of two fields under one key) ran beside the
/// token in the same place that refused. The copies are alternates
/// rather than extra bodies, so the size limit measures the largest
/// copy under each key instead of adding up bodies gh can't all
/// send at once. Other commands keep pflag's rule outright: a scalar
/// flag's last occurrence is the one gh reads, and an overridden
/// issue body file stays overridden.
pub fn body_sources(c: &Classification, rest: &[String], stdin_is_tty: bool) -> Vec<BodySource> {
    let all = scan(c, rest, stdin_is_tty, false).sources;
    if crate::classify::is_unknown_command(c) {
        all
    } else {
        // Fields answer the same way wherever they stand, so a
        // workflow run's repeated field key keeps its copies too.
        let api = c.family == "api";
        effective(
            all.into_iter()
                .map(|mut s| {
                    s.alternates = (api && s.key.is_some())
                        || s.key.as_deref().is_some_and(|k| k.starts_with("field:"));
                    s
                })
                .collect(),
        )
    }
}

/// Every file gh may read while running this command, including overridden occurrences (gh
/// reads some of those too). These are the files the wrapper snapshots.
pub fn file_sources(c: &Classification, rest: &[String]) -> Vec<BodySource> {
    scan(c, rest, true, false)
        .sources
        .into_iter()
        .filter(|s| matches!(s.kind, SourceKind::File(_)))
        .collect()
}

/// Replace inline body text in `rest` with `<N bytes>` markers, a `gh api` header with
/// `<redacted>`, and a `gh api` endpoint with its normalised form (no host, userinfo, query or
/// fragment), for audit records and messages. Every token that remains then goes through
/// [`strip_credentials`], because a token the body scan had no reason to touch — a search query,
/// a template, the second URL in a comma-separated list — can still carry userinfo or a named
/// credential, and the redactor this replaced knew only `://` and the scp-like form. File paths
/// are kept, scrubbed the same way. For an alias, extension or
/// unknown command, and for a `gh api` call with a flag the parser does not know, every argument
/// that is not a flag name becomes `<arg>`: the unknown flag may take a value, and that value
/// may be a credential. On other commands, the value of an unknown `--flag=value` (other than a
/// boolean literal), the argument after an unknown bare flag, and a long run of unknown
/// shorthand letters (`-tTOKEN`) are dropped too.
pub fn redact(c: &Classification, rest: &[String]) -> Vec<String> {
    if crate::classify::is_unknown_command(c)
        || c.family == "config"
        || c.command.starts_with("auth git-credential")
        || (c.family == "api" && crate::classify::parse_api(rest).unknown.is_some())
    {
        // A refused `config set` is audited, and its value may be the very
        // token the refusal exists to protect.
        return redact_unknown(rest);
    }
    let mut out: Vec<String> = rest.to_vec();
    for (idx, replacement) in scan(c, rest, true, true).redactions {
        if let Some(slot) = out.get_mut(idx) {
            *slot = replacement;
        }
    }
    // What stands after a clone's `--` is git's, and the body scan
    // leaves it as positionals, so `-c credential.helper=SECRET` and a
    // template path were audited in full beside a body dropped to its
    // byte count. Git's own parser says which of those words are flag
    // values, and no value there is worth recording.
    if takes_gitflags(&c.command) {
        let parsed = target_args(c, rest);
        if let Some(start) = parsed.gitflags_start {
            for (n, shown) in redact_gitflags(&rest[start..]).into_iter().enumerate() {
                out[start + n] = shown;
            }
        }
    }
    // A marker can hide the context that claims an item in a
    // neighbouring argument. The broad body scan reads
    // `-b.com` on a clone as a body and records `-b<4 bytes>`,
    // so the whole-line scrubber behind this pass no longer
    // sees the host, and `repo clone -b.com user:FAKE-…` kept
    // the separate bare item in the very refusal that had just
    // refused the line. The call doesn't join arguments — a
    // context in one and an item in the next keep their price
    // there — but the record asks the original words around a
    // redacted dash-headed argument, in a bounded window, and
    // drops what an item claims in the arguments beside it.
    for i in 0..rest.len() {
        if out[i] == rest[i] || !rest[i].starts_with('-') || rest[i].len() > 256 {
            continue;
        }
        let window: Vec<usize> = (i.saturating_sub(6)..(i + 7).min(rest.len()))
            .filter(|j| rest[*j].len() <= 1024)
            .collect();
        let mut joined = String::new();
        let mut spans = Vec::new();
        for j in &window {
            if !joined.is_empty() {
                joined.push(' ');
            }
            spans.push((joined.len(), joined.len() + rest[*j].len()));
            joined.push_str(&rest[*j]);
        }
        if joined.len() > 8192 {
            continue;
        }
        for (from, to) in crate::identity::bare_item_ranges(&joined) {
            for (j, (start, end)) in window.iter().zip(&spans) {
                if *j == i || out[*j] != rest[*j] || to <= *start || from >= *end {
                    continue;
                }
                out[*j] = rest[*j][..from.saturating_sub(*start).min(rest[*j].len())]
                    .trim_end()
                    .to_string();
            }
        }
    }
    out.iter()
        .map(|t| match t.strip_prefix("--") {
            Some(long) if !long.is_empty() => {
                let (name, _) = long.split_once('=').map_or((long, ""), |(n, v)| (n, v));
                if shown_flag(name) == name {
                    strip_credentials(t)
                } else if long.contains('=') {
                    "--<flag>=<arg>".to_string()
                } else {
                    "--<flag>".to_string()
                }
            }
            _ => strip_credentials(t),
        })
        .collect()
}

/// A flag name as a message or an audit record may show it. Gh's flag
/// names are short and lower case, so anything else standing where one
/// belongs may itself be a secret a caller spelled there, and it stays
/// out: saying which flag wasn't known is worth less than not recording
/// what it was.
pub(crate) fn shown_flag(name: &str) -> &str {
    let plausible = !name.is_empty()
        && name.len() <= 48
        && name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if plausible {
        name
    } else {
        "<flag>"
    }
}

/// One shorthand letter as a message may show it. A shorthand is a
/// single ASCII letter or digit in every table gh documents, so a
/// control character or anything longer standing there isn't one.
pub(crate) fn shown_short(ch: char) -> String {
    if ch.is_ascii_alphanumeric() {
        ch.to_string()
    } else {
        "<flag>".to_string()
    }
}

/// A bundle of shorthand letters as a record may show it. Gh bundles a
/// few booleans at most, so a longer run standing in front of a value
/// letter is more likely a secret glued to the flag (`-SECRETb<bytes>`)
/// than a bundle, and the byte count beside it doesn't excuse it.
fn shown_shorts(chars: &[char]) -> String {
    if !chars.is_empty() && chars.len() <= 4 && chars.iter().all(|c| c.is_ascii_alphanumeric()) {
        chars.iter().collect()
    } else {
        "<flag>".to_string()
    }
}

/// The part of a line before its rest, walked with the lead's own
/// grammar rather than copied. Copying it verbatim put a leading
/// `--repo=https://user:SECRET@...` (either spelling, between the
/// command words too), a `--help=SECRET` and an alias expansion that
/// began the same way straight into the audit record and the alias
/// banner. Repository values go through [`strip_credentials`], a help or
/// version flag keeps only a boolean literal, and any other flag keeps
/// only its name. Bare words are the command words themselves, so they
/// get the scrubber rather than a shape check — an extension called
/// `user:pass@example` loses its userinfo while `my-alias` reads as it
/// did — except an unmodelled word where a git-credential operation
/// belongs, which isn't a command word at all.
fn redact_prefix(prefix: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut bare: Vec<String> = Vec::new();
    let mut i = 0;
    while i < prefix.len() {
        let t = prefix[i].as_str();
        i += 1;
        if t == "-R" || t == "--repo" {
            out.push(t.to_string());
            if let Some(v) = prefix.get(i) {
                out.push(strip_credentials(v));
                i += 1;
            }
            continue;
        }
        if let Some(v) = t.strip_prefix("--repo=") {
            out.push(format!("--repo={}", strip_credentials(v)));
            continue;
        }
        if t.starts_with("-R") && t.len() > 2 {
            let v = &t[2..];
            out.push(match v.strip_prefix('=') {
                Some(v) => format!("-R={}", strip_credentials(v)),
                None => format!("-R{}", strip_credentials(v)),
            });
            continue;
        }
        if let Some((_, value)) = crate::classify::lead_bool(t) {
            out.push(match (t.split_once('='), value) {
                (Some((flag, _)), None) => format!("{flag}=<arg>"),
                _ => t.to_string(),
            });
            continue;
        }
        if t.len() > 1 && t.starts_with('-') {
            out.push(crate::classify::flag_name(t));
            continue;
        }
        let credential = bare.ends_with(&["auth".to_string(), "git-credential".to_string()]);
        if credential && !matches!(t, "get" | "store" | "erase") {
            out.push("<arg>".to_string());
        } else {
            out.push(strip_credentials(t));
        }
        bare.push(t.to_string());
    }
    out
}

/// A whole command line as a message may show it: the command words as
/// they stand, everything after them through [`redact`]. The words are
/// found outright, because a local call reports the end of the line as
/// its rest. An alias expansion needs this as much as an audit record
/// does: `myconfig SECRET` expanding to `config set oauth_token SECRET`
/// was refused and then printed in full on the refusal banner, beside a
/// URL whose userinfo the audit record had carefully dropped.
pub(crate) fn redacted_line(c: &Classification, args: &[String]) -> Vec<String> {
    let split = crate::classify::command_rest(args);
    let mut shown = redact_prefix(&args[..split]);
    shown.extend(redact(c, &args[split..]));
    shown
}

/// Flag names only: `--name=value` and `-xvalue` lose their values, everything else is `<arg>`.
pub fn redact_unknown(rest: &[String]) -> Vec<String> {
    rest.iter()
        .map(|t| {
            if t == "--" {
                t.clone()
            } else if let Some(long) = t.strip_prefix("--") {
                format!("--{}", shown_flag(long.split('=').next().unwrap_or("")))
            } else if t.len() > 1 && t.starts_with('-') {
                format!("-{}", shown_short(t[1..].chars().next().unwrap_or('-')))
            } else {
                "<arg>".to_string()
            }
        })
        .collect()
}

fn inline_marker(kind: Kind, value: &str) -> Option<String> {
    match kind {
        Kind::Text => Some(format!("<{} bytes>", value.len())),
        Kind::RawField | Kind::TypedField => {
            // The key is caller text beside a value dropped to its byte
            // count, so only a plausible field name stands in the
            // record. An implausible key loses even a `@file` value's
            // path, because leaving the token alone there would keep
            // the key itself.
            let (key, v) = value.split_once('=').unwrap_or(("", value));
            let shown = shown_field_name(key);
            if kind == Kind::TypedField && v.starts_with('@') && shown != "<field>" {
                return None;
            }
            Some(format!("{shown}=<{} bytes>", v.len()))
        }
        Kind::File | Kind::Input | Kind::JsonStdin => None,
    }
}

type Redactions = Vec<(usize, String)>;

/// What one pass over the argument list found.
struct Scan {
    /// Every body source, in order, before last-wins resolution.
    sources: Vec<BodySource>,
    /// Audit replacements by argument index.
    redactions: Redactions,
    /// Every flag occurrence, in order: the canonical long name (or `-x` for a short flag that is
    /// not a body flag) and its value as a boolean. A flag that takes a value records
    /// `Some(true)` (present). A boolean records what gh would parse: `--web` and `-w` are
    /// `Some(true)`, `--web=false` and `-w=0` are `Some(false)`, and a value gh cannot parse as a
    /// boolean is `None` (gh exits with an error).
    flags: Vec<(String, Option<bool>)>,
    /// Positional arguments.
    positionals: usize,
}

/// Go's `strconv.ParseBool`, which pflag uses for `--flag=value` on a boolean flag.
pub(crate) fn parse_go_bool(v: &str) -> Option<bool> {
    match v {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// An argument of an alias, an extension or another write without a dedicated table, counted
/// as inline text: gh may hand any of them, flag-shaped or not, to a body flag.
fn generic_text(t: &str) -> BodySource {
    BodySource {
        flag: "<arg>".into(),
        kind: SourceKind::Inline(t.to_string()),
        json: false,
        location: None,
        key: None,
        alternates: false,
    }
}

/// Whether a long flag takes a value on this command, from the one
/// arity source each kind of command has: `gh api`'s exact parser, or
/// [`long_takes_value`], which the target parser reads too.
///
/// The tables above only say what a name would mean, so every boolean
/// exception the shared tables know — `secret set --user`, `repo edit
/// --template`, `pr review --comment`, a view's `--comments`,
/// `browse --commit`, and the rest of that list — reaches the body
/// scan by construction rather than by somebody remembering to edit
/// a second copy. The scan still won't let a name its table doesn't
/// list take the next word, which is where it stays stricter than the
/// target parser: those tables answer by name across every modelled
/// command, so consuming `--search` on a `pr create` would swallow a
/// `-b` behind it and leave the body standing in the audit, while
/// reading `--search` as a boolean can only inspect and redact more.
fn scan_long_takes_value(c: &Classification, is_api: bool, name: &str) -> bool {
    if is_api {
        crate::classify::api_long_takes_value(name)
    } else {
        long_takes_value(&c.command, name)
    }
}

/// [`scan_long_takes_value`] for a shorthand, where the disagreements
/// were worse: `-u` on a secret, `-p`/`-s`/`-r` on a repo edit, `-r`
/// on an issue create or a reopen, and `-n` on a label create, which
/// is a body flag there and so could swallow the `-d` behind it.
fn scan_short_takes_value(c: &Classification, is_api: bool, ch: char) -> bool {
    if is_api {
        crate::classify::api_short_takes_value(ch)
    } else {
        short_takes_value(c, ch)
    }
}

/// `redactions` says whether the caller will show the line. The
/// source and prompt readers discard the redactions, and building
/// them anyway normalised a long api endpoint — two credential
/// scrubs and all — for a list nobody read.
fn scan(c: &Classification, rest: &[String], stdin_is_tty: bool, redactions: bool) -> Scan {
    let table = table_for(c);
    let is_api = std::ptr::eq(table, &API);
    let generic = std::ptr::eq(table, &GENERIC);
    let mut out = Vec::new();
    let mut red: Redactions = Vec::new();
    let mut flags: Vec<(String, Option<bool>)> = Vec::new();
    let mut positionals = 0usize;
    // Set after a boolean or unrecognised flag written without `=value`: if gh does not know
    // that flag, the next argument may be its value, so the audit record drops it.
    let mut after_unknown = false;
    // Sources a later `--json=false` dropped, by index, filtered
    // once at the end rather than retained out of the whole list for
    // every occurrence of the flag.
    let mut dropped: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut json_sources: Vec<usize> = Vec::new();
    let mut positional =
        |out: &mut Vec<BodySource>, red: &mut Redactions, idx: usize, after_unknown: bool| {
            let t = rest[idx].as_str();
            if after_unknown && !is_api {
                red.push((idx, "<arg>".to_string()));
            }
            if is_api {
                // The first positional is the endpoint; gh api takes no other.
                if positionals == 0 {
                    if redactions {
                        red.push((idx, normalize_endpoint(t)));
                    }
                } else {
                    red.push((idx, "<arg>".to_string()));
                }
            } else if table.positional_files {
                if t == "-" {
                    out.push(BodySource {
                        flag: "<stdin>".into(),
                        kind: SourceKind::Stdin,
                        json: false,
                        location: None,
                        key: None,
                        alternates: false,
                    });
                } else {
                    out.push(BodySource {
                        flag: "<file>".into(),
                        kind: SourceKind::File(t.to_string()),
                        json: false,
                        location: location(rest, idx, t),
                        key: None,
                        alternates: false,
                    });
                }
            } else if table.positional_text {
                out.push(BodySource {
                    flag: "<arg>".into(),
                    kind: SourceKind::Inline(t.to_string()),
                    json: false,
                    location: None,
                    key: None,
                    alternates: false,
                });
            }
            positionals += 1;
        };
    let mut i = 0;
    while i < rest.len() {
        let at = i;
        let t = rest[i].as_str();
        i += 1;
        let unknown_before = std::mem::take(&mut after_unknown);
        if t == "--" {
            for idx in i..rest.len() {
                positional(&mut out, &mut red, idx, false);
            }
            break;
        }
        if let Some(long) = t.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            // `--json` on a workflow run is the one body flag that's
            // a boolean by design, since it only says the body is on
            // stdin. Everything else has to take a value here before
            // it may take the next word.
            if let Some((_, kind)) =
                table
                    .long
                    .iter()
                    .find(|(n, _)| *n == name)
                    .filter(|(_, kind)| {
                        *kind == Kind::JsonStdin || scan_long_takes_value(c, is_api, name)
                    })
            {
                if *kind == Kind::JsonStdin {
                    let value = inline.map_or(Some(true), parse_go_bool);
                    flags.push((name.to_string(), value));
                    // A boolean's inline value gets the same redaction
                    // here that the generic arm below gives every other
                    // boolean. Skipping it was the leak: `--json=SECRET`
                    // kept the secret in the audit because this arm
                    // claimed the flag before that check could run.
                    if inline.is_some() && value.is_none() {
                        red.push((at, format!("--{}=<arg>", shown_flag(name))));
                    }
                    if value == Some(false) {
                        // The last occurrence wins, as in pflag: a later `--json=false` means
                        // gh never reads stdin, so an earlier `--json`'s source is dropped.
                        dropped.extend(json_sources.drain(..));
                    } else {
                        json_sources.push(out.len());
                        push_source(&mut out, rest, name, *kind, "", at);
                    }
                    continue;
                }
                flags.push((name.to_string(), Some(true)));
                let (value, index) = match inline {
                    Some(v) => {
                        if let Some(m) = inline_marker(*kind, v) {
                            red.push((at, format!("--{name}={m}")));
                        }
                        (v.to_string(), at)
                    }
                    None => {
                        let v = rest.get(i).cloned().unwrap_or_default();
                        if let Some(m) = inline_marker(*kind, &v) {
                            red.push((i, m));
                        }
                        i += 1;
                        (v, i - 1)
                    }
                };
                push_source(&mut out, rest, name, *kind, &value, index);
            } else if table.value_long.contains(&name) && scan_long_takes_value(c, is_api, name) {
                flags.push((name.to_string(), Some(true)));
                if generic {
                    out.push(generic_text(t));
                    if inline.is_none() {
                        if let Some(v) = rest.get(i) {
                            out.push(generic_text(v));
                        }
                    }
                }
                if is_api && matches!(name, "header" | "method" | "preview") {
                    // A header goes whole, and a method keeps only a
                    // name gh could send: cleaning the classification
                    // alone left `-X PLANTED` standing in the summary
                    // beside `api <method>`. A preview value goes with
                    // the header, since gh turns it into one and a
                    // refused spelling may be the credential itself.
                    let clean = |v: &str| {
                        if name != "method" {
                            redact_header(v)
                        } else {
                            crate::classify::shown_method(v)
                        }
                    };
                    match inline {
                        Some(v) => red.push((at, format!("--{name}={}", clean(v)))),
                        None => {
                            if let Some(v) = rest.get(i) {
                                red.push((i, clean(v)));
                            }
                        }
                    }
                }
                if inline.is_none() {
                    i += 1;
                }
            } else {
                // A boolean, or a flag this table does not know.
                let value = inline.map_or(Some(true), parse_go_bool);
                flags.push((name.to_string(), value));
                match inline {
                    // Not a boolean literal: possibly a credential handed to an unknown flag.
                    Some(_) if value.is_none() => {
                        red.push((at, format!("--{}=<arg>", shown_flag(name))))
                    }
                    Some(_) => {}
                    None => after_unknown = true,
                }
                if generic {
                    out.push(generic_text(t));
                }
            }
            continue;
        }
        if t.len() > 1 && t.starts_with('-') {
            let chars: Vec<char> = t[1..].chars().collect();
            // Letters read as booleans (or unknown letters) before a value letter or the end.
            let mut bool_letters = 0usize;
            let mut consumed_body = false;
            let redactions_before = red.len();
            for (j, ch) in chars.iter().enumerate() {
                if let Some((_, name)) = table
                    .short
                    .iter()
                    .find(|(s, _)| s == ch)
                    .filter(|_| scan_short_takes_value(c, is_api, *ch))
                {
                    consumed_body = true;
                    flags.push(((*name).to_string(), Some(true)));
                    let kind = table
                        .long
                        .iter()
                        .find(|(n, _)| n == name)
                        .map(|(_, k)| *k)
                        .unwrap_or(Kind::Text);
                    let attached: String = chars[j + 1..].iter().collect();
                    let (value, index) = if attached.is_empty() {
                        let v = rest.get(i).cloned().unwrap_or_default();
                        if let Some(m) = inline_marker(kind, &v) {
                            red.push((i, m));
                        }
                        i += 1;
                        (v, i - 1)
                    } else {
                        let v = attached.strip_prefix('=').unwrap_or(&attached).to_string();
                        if let Some(m) = inline_marker(kind, &v) {
                            let prefix = shown_shorts(&chars[..=j]);
                            red.push((at, format!("-{prefix}{m}")));
                        }
                        (v, at)
                    };
                    push_source(&mut out, rest, name, kind, &value, index);
                    break;
                }
                if table.value_short.contains(*ch) && scan_short_takes_value(c, is_api, *ch) {
                    flags.push((format!("-{ch}"), Some(true)));
                    let attached: String = chars[j + 1..].iter().collect();
                    if generic && attached.is_empty() {
                        if let Some(v) = rest.get(i) {
                            out.push(generic_text(v));
                        }
                    }
                    if is_api && matches!(*ch, 'H' | 'X' | 'p') {
                        let clean = |v: &str| {
                            if *ch != 'X' {
                                redact_header(v)
                            } else {
                                crate::classify::shown_method(v.strip_prefix('=').unwrap_or(v))
                            }
                        };
                        if attached.is_empty() {
                            if let Some(v) = rest.get(i) {
                                red.push((i, clean(v)));
                            }
                        } else {
                            let prefix = shown_shorts(&chars[..=j]);
                            red.push((at, format!("-{prefix}{}", clean(&attached))));
                        }
                    }
                    if attached.is_empty() {
                        i += 1;
                    }
                    break;
                }
                // A boolean letter, or one this table does not know. pflag gives everything
                // after `=` to the letter before it (`-w=false`).
                bool_letters += 1;
                if chars.get(j + 1) == Some(&'=') {
                    let v: String = chars[j + 2..].iter().collect();
                    let value = parse_go_bool(&v);
                    flags.push((format!("-{ch}"), value));
                    if value.is_none() {
                        let prefix = shown_shorts(&chars[..=j]);
                        red.push((at, format!("-{prefix}=<arg>")));
                    }
                    break;
                }
                flags.push((format!("-{ch}"), Some(true)));
                if j + 1 == chars.len() {
                    after_unknown = true;
                }
            }
            // Only this token's redactions, since scanning every
            // earlier one made many long bundles quadratic.
            if bool_letters > 3 && !red[redactions_before..].iter().any(|(idx, _)| *idx == at) {
                // A long run of letters no table knows is more likely a value glued to an
                // unknown shorthand (`-tTOKEN`) than a group of booleans.
                red.push((at, format!("-{}<arg>", shown_short(chars[0]))));
            }
            if generic && !consumed_body {
                out.push(generic_text(t));
            }
            continue;
        }
        positional(&mut out, &mut red, at, unknown_before);
    }
    if !dropped.is_empty() {
        out = out
            .into_iter()
            .enumerate()
            .filter(|(at, _)| !dropped.contains(at))
            .map(|(_, s)| s)
            .collect();
    }
    if std::ptr::eq(table, &GIST_CREATE) && !out.iter().any(|s| s.flag != "--desc") {
        // `gh gist create` with no files reads the gist content from stdin.
        out.push(BodySource {
            flag: "<stdin>".into(),
            kind: SourceKind::Stdin,
            json: false,
            location: None,
            key: None,
            alternates: false,
        });
    }
    if table.stdin_when_no_body && out.is_empty() && !stdin_is_tty {
        out.push(BodySource {
            flag: "<stdin>".to_string(),
            kind: SourceKind::Stdin,
            json: false,
            location: None,
            key: None,
            alternates: false,
        });
    }
    Scan {
        sources: out,
        redactions: red,
        flags,
        positionals,
    }
}

/// What the identity check may judge on one modelled command: its
/// positionals, the values of its URL-reference flags, and the values of
/// its repository flags that aren't `--repo`. Flag names stand beside the
/// values so a refusal can name the flag the caller spelled.
pub(crate) struct TargetArgs {
    pub(crate) positionals: Vec<String>,
    pub(crate) urls: Vec<(&'static str, String)>,
    pub(crate) repos: Vec<(&'static str, String)>,
    /// What stands after `--` on a command whose usage spells it
    /// `[-- <gitflags>...]` (`repo clone`, `gist clone`, `repo fork`).
    /// Those words are git clone's arguments, not gh positionals, so a
    /// `--depth=1` never reads as a directory and a config flag can be
    /// judged as what it is.
    pub(crate) gitflags: Vec<String>,
    /// Whether `skill install --from-local` is on, read the way pflag
    /// reads it, so the local directory it names isn't judged as a
    /// repository and `--from-local=false` doesn't excuse one.
    pub(crate) from_local: bool,
    /// Every `-R`/`--repo` value in these arguments, read where pflag
    /// would read one. A superset scan of the whole line used to find
    /// them, and it also found a body or a title that merely looked
    /// like the flag, and a search query standing after `--`.
    pub(crate) repo_flags: Vec<String>,
    /// Named values the identity check judges beside the targets
    /// above, an attestation's hostname and signer among them.
    pub(crate) named: Vec<(&'static str, String)>,
    /// The first flag here that no command documents, long or shorthand,
    /// as a refusal may show it: `--name` through [`shown_flag`], or `-z`
    /// for a shorthand letter. The name is all a caller learns, because
    /// the value may be anything and nothing after the flag has a settled
    /// alignment to judge in the first place.
    pub(crate) unknown_flag: Option<String>,
    /// Where each present `--hostname` stands in the parsed slice, as
    /// `(start, end, value)`, for the wrapper's rewrite.
    pub(crate) hostname_spans: Vec<(usize, usize, String)>,
    /// Where a clone's git flags begin in the parsed slice.
    pub(crate) gitflags_start: Option<usize>,
    /// The other values this parser consumed, flag beside value,
    /// where the flag's meaning isn't text. A shorthand standing
    /// on a command that doesn't give it that meaning still
    /// takes its token here, for the priced scan's reasons, and
    /// nothing judged what it took: `-b.com user:FAKE-…` ran in
    /// a clone and a gist, because the broad arity table reads
    /// `-b` as a body somewhere and the target parser let it
    /// swallow the dash-headed target whole. An attached
    /// shorthand therefore stands here twice, as its value and
    /// as the token itself, since `-localhost` is a host with
    /// furniture on it exactly as readily as an `-l` value.
    pub(crate) values: Vec<(String, String)>,
}

/// Whether gh hands what stands after `--` on this command to
/// `git clone`. The usages spell it out, and only these three do.
fn takes_gitflags(command: &str) -> bool {
    matches!(command, "repo clone" | "gist clone" | "repo fork")
}

/// One `git clone` long flag, as git 2.53's own help lists it.
struct GitFlag {
    name: &'static str,
    /// How its value stands: a separate word or inline, inline only,
    /// or no value at all.
    value: GitValue,
    /// Whether the flag itself can retarget the clone or name a program.
    refused: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GitValue {
    None,
    Taken,
    InlineOnly,
}

const fn git_bool(name: &'static str) -> GitFlag {
    GitFlag {
        name,
        value: GitValue::None,
        refused: false,
    }
}
const fn git_value(name: &'static str) -> GitFlag {
    GitFlag {
        name,
        value: GitValue::Taken,
        refused: false,
    }
}
const fn git_refused(name: &'static str) -> GitFlag {
    GitFlag {
        name,
        value: GitValue::Taken,
        refused: true,
    }
}

/// Every long flag `git clone` takes, negations included, because
/// parse-options resolves an abbreviation against the whole set and a
/// value flag takes the next word whatever it looks like. The four
/// refused ones are the flags that decide where the clone goes or what
/// program runs for it.
const GIT_CLONE_FLAGS: &[GitFlag] = &[
    git_bool("verbose"),
    git_bool("quiet"),
    git_bool("progress"),
    git_bool("reject-shallow"),
    git_bool("no-checkout"),
    git_bool("checkout"),
    git_bool("bare"),
    git_bool("mirror"),
    git_bool("local"),
    git_bool("no-hardlinks"),
    git_bool("hardlinks"),
    git_bool("shared"),
    GitFlag {
        name: "recurse-submodules",
        value: GitValue::InlineOnly,
        refused: false,
    },
    GitFlag {
        name: "recursive",
        value: GitValue::InlineOnly,
        refused: false,
    },
    git_value("jobs"),
    git_refused("template"),
    git_value("reference"),
    git_value("reference-if-able"),
    git_bool("dissociate"),
    git_value("origin"),
    git_value("branch"),
    git_value("revision"),
    git_refused("upload-pack"),
    git_value("depth"),
    git_value("shallow-since"),
    git_value("shallow-exclude"),
    git_bool("single-branch"),
    git_bool("tags"),
    git_bool("shallow-submodules"),
    git_value("separate-git-dir"),
    git_value("ref-format"),
    git_refused("config"),
    git_value("server-option"),
    git_bool("ipv4"),
    git_bool("ipv6"),
    git_value("filter"),
    git_bool("also-filter-submodules"),
    git_bool("remote-submodules"),
    git_bool("sparse"),
    git_refused("bundle-uri"),
];

/// Resolve a long git flag the way parse-options does: an exact name,
/// a `no-` negation of one, or an abbreviation that fits exactly one
/// of those. Returns the flag and whether the caller negated it, and
/// `None` when the name is unknown or ambiguous, as `--c` and `--b`
/// are to git itself.
fn git_long(name: &str) -> Option<(&'static GitFlag, bool)> {
    let spellings = || {
        GIT_CLONE_FLAGS.iter().flat_map(|f| {
            // Git spells these negations as flags of their own, so
            // `--no-no-checkout` isn't a form it takes.
            let plain = (f.name.to_string(), f, false);
            if f.name.starts_with("no-")
                || matches!(f.name, "checkout" | "hardlinks" | "ipv4" | "ipv6")
            {
                vec![plain]
            } else {
                vec![plain, (format!("no-{}", f.name), f, true)]
            }
        })
    };
    if let Some((_, f, negated)) = spellings().find(|(spelled, _, _)| spelled == name) {
        return Some((f, negated));
    }
    let mut fits = spellings().filter(|(spelled, _, _)| spelled.starts_with(name));
    let (_, flag, negated) = fits.next()?;
    fits.next().is_none().then_some((flag, negated))
}

/// What one walk over a clone's git flags found: why they can't run,
/// when they can't, and each word as an audit record may show it.
struct GitFlags {
    refusal: Option<String>,
    shown: Vec<String>,
    /// Every value a documented flag took, beside the flag as a
    /// refusal may name it. The wrapper judges these, because a flag
    /// the table allows can still carry a URL or a credential:
    /// `--reference=https://u:secret@evil.example/o/r` and
    /// `--server-option=token=…` ran while only the flag's name was
    /// read.
    values: Vec<(String, String)>,
}

/// Read what stands after a clone's `--` the way `git clone` reads it.
///
/// Naming two dangerous flags wasn't enough, because git clone has
/// four ways to decide where a fetch goes. `--config`/`-c` writes
/// config into the new repository, where a `url.<other>.insteadOf=`
/// sends the fetch itself to another host and `credential.helper=`
/// replaces the helper. A `--template` does both of those from a
/// directory, since the template's own config file is copied in before
/// the fetch — checked against local git, a template clone of one
/// repository fetched another and ran the template's `post-checkout`
/// hook — and `--upload-pack`/`-u` names the program git runs for the
/// transport. `--bundle-uri` fetches bundles from a URI the caller
/// names before origin is consulted. None of that is a target gh-paced
/// can judge by name, so those flags refuse rather than their values
/// being guessed at.
///
/// A word that isn't a flag value refuses too. Gh hands these words to
/// git beside the repository it chose, and git takes its first
/// positional as the repository, so `-- https://tenant/o/evil` is a
/// second repository rather than a depth, however gh happens to order
/// them today. An unrecognised or ambiguous flag is in the same place:
/// a flag nobody named may take the next word, so what follows it can't
/// be read. Everything git documents beside those runs as it stands,
/// `--depth=1`, `--branch -cfoo` and `--reference` included, because a
/// value flag takes the next word here exactly as git takes it, and an
/// earlier scan refused that branch for holding a `c`.
fn read_gitflags(gitflags: &[String]) -> GitFlags {
    let mut shown = Vec::new();
    let mut values: Vec<(String, String)> = Vec::new();
    let mut refusal: Option<String> = None;
    let note = |refusal: &mut Option<String>, why: String| {
        if refusal.is_none() {
            *refusal = Some(why);
        }
    };
    let refused_flag = |flag: &str| {
        format!(
            "the git clone flag `{flag}` after `--` can retarget the clone or replace what \
             runs for it — a `url...insteadOf` or `credential.helper` in a config value or \
             a template's config, a template's hooks, an upload-pack program of the caller's \
             choosing, or a bundle fetched from a URI they name — and gh-paced can't judge \
             arbitrary git config by name"
        )
    };
    let mut i = 0;
    let mut positional = false;
    while i < gitflags.len() {
        let t = gitflags[i].as_str();
        i += 1;
        if positional {
            shown.push("<arg>".to_string());
            note(&mut refusal, "a word after a clone's `--` isn't a git flag, and git takes its first positional as the repository, so a second repository can stand where gh-paced read flags".to_string());
            continue;
        }
        if t == "--" {
            shown.push(t.to_string());
            positional = true;
            continue;
        }
        if let Some(long) = t.strip_prefix("--") {
            let (name, inline_value) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            let inline = inline_value.is_some();
            let Some((flag, negated)) = git_long(name) else {
                shown.push(if inline {
                    "--<flag>=<arg>".into()
                } else {
                    "--<flag>".into()
                });
                note(&mut refusal, format!("the git clone flag `--{}` after `--` isn't one `git clone` documents unambiguously, so gh-paced can't tell whether it takes the next word as its value", shown_flag(name)));
                continue;
            };
            // A negation sets nothing and takes no value, whatever the
            // flag it negates does. The flag itself refuses even beside
            // a later negation, because which one git honours for the
            // fetch isn't worth depending on.
            if flag.refused && !negated {
                note(&mut refusal, refused_flag(&format!("--{}", flag.name)));
            }
            let takes = !negated && flag.value == GitValue::Taken;
            // `name` resolved against git's own table above, so it's a
            // prefix of a documented flag rather than caller text; an
            // unresolved name already went through `shown_flag`.
            shown.push(if inline {
                format!("--{name}=<arg>")
            } else {
                format!("--{name}")
            });
            if inline && (negated || flag.value == GitValue::None) {
                // Git rejects a value here, so nothing later can be read
                // as the line git would run; the refusal only matters
                // when an earlier word didn't already make one.
                note(&mut refusal, format!("the git clone flag `--{name}` after `--` takes no value, so gh-paced can't read the rest of the line the way git would"));
            }
            if let Some(value) = inline_value {
                values.push((format!("--{}", flag.name), value.to_string()));
            }
            if takes && !inline {
                if i < gitflags.len() {
                    values.push((format!("--{}", flag.name), gitflags[i].clone()));
                    shown.push("<arg>".to_string());
                    i += 1;
                } else {
                    note(
                        &mut refusal,
                        format!("the git clone flag `--{name}` after `--` needs a value"),
                    );
                }
            }
            continue;
        }
        if t.len() > 1 && t.starts_with('-') {
            let chars: Vec<char> = t[1..].chars().collect();
            let mut display = String::from("-");
            let mut consumed_next = false;
            let mut bad = false;
            let mut short_value: Option<(String, Option<String>)> = None;
            for (j, ch) in chars.iter().enumerate() {
                match ch {
                    // Boolean shorthands bundle freely.
                    'v' | 'q' | 'n' | 'l' | 's' | '4' | '6' | 'h' => display.push(*ch),
                    'j' | 'o' | 'b' | 'c' | 'u' => {
                        if matches!(ch, 'c' | 'u') {
                            note(&mut refusal, refused_flag(&format!("-{ch}")));
                        }
                        display.push(*ch);
                        // The rest of the token is this flag's value, or
                        // the next word is, whatever it looks like.
                        if j + 1 < chars.len() {
                            display.push_str("<arg>");
                            let attached: String = chars[j + 1..].iter().collect();
                            short_value = Some((
                                format!("-{ch}"),
                                Some(attached.strip_prefix('=').unwrap_or(&attached).to_string()),
                            ));
                        } else if i < gitflags.len() {
                            consumed_next = true;
                            short_value = Some((format!("-{ch}"), None));
                        } else {
                            note(
                                &mut refusal,
                                format!("the git clone flag `-{ch}` after `--` needs a value"),
                            );
                        }
                        break;
                    }
                    _ => {
                        bad = true;
                        note(&mut refusal, "a git clone shorthand after `--` isn't one `git clone` documents, so gh-paced can't tell whether it takes the next word as its value".to_string());
                        break;
                    }
                }
            }
            shown.push(if bad { "-<flag>".to_string() } else { display });
            if consumed_next {
                if let Some((flag, _)) = short_value.take() {
                    values.push((flag, gitflags[i].clone()));
                }
                shown.push("<arg>".to_string());
                i += 1;
            }
            if let Some((flag, Some(value))) = short_value {
                // Both readings of an attached shorthand, the way
                // the target parser already takes one: a boolean
                // letter in front of the value letter makes
                // `-localhost user:FAKE-…` an upstream named
                // `calhost user:FAKE-…` in git's reading and a
                // dash-headed host in the caller's, and judging
                // only the value is how a clone's `--` ran it.
                values.push((flag.clone(), t.to_string()));
                values.push((flag, value));
            }
            continue;
        }
        shown.push("<arg>".to_string());
        note(&mut refusal, "a word after a clone's `--` isn't a git flag, and git takes its first positional as the repository, so a second repository can stand where gh-paced read flags".to_string());
    }
    GitFlags {
        refusal,
        shown,
        values,
    }
}

/// Why a clone's git flags can't run, when they can't.
pub(crate) fn gitflag_refusal(gitflags: &[String]) -> Option<String> {
    read_gitflags(gitflags).refusal
}

/// Every value a clone's documented git flags took, beside the flag's
/// name, for the wrapper to judge as a credential or a target.
pub(crate) fn gitflag_values(gitflags: &[String]) -> Vec<(String, String)> {
    read_gitflags(gitflags).values
}

/// A clone's git flags with every value dropped, for an audit record.
fn redact_gitflags(gitflags: &[String]) -> Vec<String> {
    let shown = read_gitflags(gitflags).shown;
    // The walk always accounts for each word; a short answer would
    // leave a raw word standing, so it can't be trusted quietly.
    if shown.len() == gitflags.len() {
        shown
    } else {
        gitflags.iter().map(|_| "<arg>".to_string()).collect()
    }
}

/// Long flags whose value is an issue or pull-request URL (or a
/// comma-separated list holding one), wherever one stands on a modelled
/// command. Gh resolves these references through the configured API
/// today — checked behind a local proxy, each one connected to the
/// configured host only — but a URL naming another host is still a
/// target the caller named outright, and judging it by meaning is what
/// keeps `--url <url>` and `--url=<url>` from answering differently.
///
/// By name rather than by command is the point. The tables answered by
/// command before, while the unknown-flag refusal answers by name, so a
/// known target flag standing on another command was known enough to
/// run and not known enough to judge: `pr view --url
/// https://tenant.ghe.com/o/r/pull/1` and `pr view --parent …` both ran.
/// Real gh presumably rejects those lines today, but that's the same
/// future-gh bargain the unknown-flag refusal exists for, and
/// `--hostname` on a read command is a plausible addition. None of
/// these names means text anywhere gh uses it — a `--url` is never a
/// template and a `--parent` is never a label — so judging the name
/// wherever it stands costs no legitimate line.
const TARGET_URL_FLAGS: &[&str] = &[
    "url",
    "duplicate-of",
    "parent",
    "blocked-by",
    "blocking",
    "add-blocked-by",
    "add-blocking",
    "add-sub-issue",
    "remove-blocked-by",
    "remove-blocking",
    "remove-sub-issue",
];

/// Repository flags that aren't `--repo` and mean a repository wherever
/// they stand, for [`TARGET_URL_FLAGS`]' reason. An organization's
/// secret or variable names the repositories it reaches in `--repos`,
/// which used to be consumed silently as ordinary text, and
/// `--branch-repo` names where a branch is made. Their shorthands stay
/// scoped in [`target_args`], because `-r` is a reviewer or a reason on
/// other commands and only the long name is unambiguous.
const TARGET_REPO_FLAGS: &[&str] = &["repos", "branch-repo"];

/// The repository flags that stay command-scoped, because their names
/// really do mean something else elsewhere. A template on another host
/// aims the whole create there, while `--template` elsewhere is a Go
/// template or a template name and a Go template holding a tenant URL
/// is text; `--source` is a repository only on `repo sync`, a local path
/// on `repo create` and a filter on `repo list`. Judging those names
/// wherever they stand would refuse lines gh runs, so they don't get
/// [`TARGET_URL_FLAGS`]' treatment, and the guide names the limit
/// plainly: gh giving either name a repository meaning on a third
/// command wouldn't be judged until this table says so.
fn scoped_repo_flags(command: &str) -> &'static [&'static str] {
    match command {
        "repo create" => &["template"],
        "repo sync" => &["source"],
        _ => &[],
    }
}

/// The named targets the wrapper judges each in its own way, wherever
/// one stands: `--hostname` and config's `--host` name a host outright,
/// and an attestation's signer names a repository or a workflow path.
/// The hostname was captured on every command already and then judged
/// only on an attestation, which is how
/// `search issues --hostname tenant.ghe.com` ran; `--host` wasn't named
/// here at all, so a local `config set git_protocol ssh --host
/// tenant.example` wrote another host's configuration while the
/// config reader skipped the flag for arity. Both names now stand
/// here. Config's `-h` and a repo create's or edit's `-h` join them
/// in the shorthand reading below, each scoped to its own commands
/// because the letter is help almost everywhere else.
const NAMED_TARGET_FLAGS: &[&str] = &[
    "hostname",
    "host",
    "signer-repo",
    "signer-workflow",
    // External addresses by design, judged for a credential only and
    // never for their host: a homepage, a TUF root and an OIDC issuer
    // aren't GitHub targets, but a password standing in one is still a
    // second credential on the call.
    "homepage",
    "tuf-url",
    "cert-oidc-issuer",
    // A certificate identity and the regex beside it get their own
    // reading in the wrapper, since an email is an identity there
    // and a pattern for one isn't a fetched URL. The regex has to
    // stand here all the same, or nothing captures it to judge.
    "cert-identity",
    "cert-identity-regex",
];

/// What credential a certificate identity carries, when it carries
/// one. The regex beside it gets the shaped reading alone.
///
/// Giving `--cert-identity` the full target reading refused
/// `user@example.com`, because a bare `something@host` is userinfo
/// in a homepage and an email subject alternative name here; that
/// gh accepts an email SAN is inference from what the flag names,
/// since nobody here ran a real gh. Dropping the whole reading to
/// the shaped one would have let a token-only authority run beside
/// it, so only a bare email shape is exempt from the userinfo
/// question, and it still answers for a named credential
/// parameter. That exemption has a hard edge worth naming:
/// `FAKE-SYNTH-123456@intranet` has exactly an email's shape and
/// runs, because nothing in the value can tell a local part from a
/// token. A path, a port, a second `@`, a colon, a query or an
/// escape takes the value out of the shape, and the target reading
/// then refuses a token-only authority, a password and a
/// credential parameter alike, while the workflow URI
/// `https://github.com/o/r/.github/workflows/ci.yml@refs/heads/main`,
/// a DNS name, an address and a SPIFFE or URN identity keep
/// running.
///
/// `--cert-identity-regex` is a pattern for an identity rather than
/// anything gh fetches, so its `@` and its wildcards aren't
/// userinfo. A password or a named credential parameter standing
/// in the pattern still refuses, escaped spellings included, which
/// is the protection the flag beside it suggested and this one
/// didn't have. The price is a pattern with a colon before an `@`
/// in one segment (`.*:.*@.*`); ordinary anchored email and
/// workflow patterns don't have one.
pub(crate) fn cert_identity_credential(
    value: &str,
    account: &str,
    regex: bool,
) -> Option<&'static str> {
    if regex {
        // A pattern escapes its punctuation, and `\@` or `\:` is
        // still the password it spells; the shaped reading splits
        // on a backslash, so the escapes come off first.
        return crate::identity::password_or_parameter_credential(&value.replace('\\', ""));
    }
    if bare_email_identity(value) {
        // The shape holds no colon or query, so this is the named
        // parameter question a `token=…@host` local part could
        // still raise if the shape ever widened.
        return crate::identity::password_or_parameter_credential(value);
    }
    crate::identity::target_credential(value, account)
}

/// Whether a value is a bare email address and nothing else: one
/// `@`, an ordinary local part, and a domain of labels, a single
/// label or a trailing dot included. Quoted local parts, address
/// literals and percent escapes aren't in the shape, so they meet
/// the target reading instead of this exemption.
fn bare_email_identity(value: &str) -> bool {
    let value = value.trim();
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    let domain = domain.strip_suffix('.').unwrap_or(domain);
    !domain.contains('@')
        && !local.is_empty()
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
        && !domain.is_empty()
        && domain.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_alphanumeric() || c == '-')
        })
}

/// The value-taking long flags gh 2.104 gives the modelled commands:
/// searches, labels, bodies, titles, Go templates, field text, owners,
/// branches, file paths and the targets judged by name. The list
/// covers every modelled command rather than only the ones taking a
/// positional target, because `--repo` stands on all of them and a
/// value flag nobody named would leave its value where a `--repo` scan
/// could read it. It's by name rather than by command, because a flag
/// a command doesn't have is gh's to reject before it runs, so
/// consuming its value here can't hide a target gh would ever use. The
/// names that are a value on one command and a boolean on another
/// stand in [`long_takes_value`], `browse --commit` included, whose
/// value is optional and only ever inline.
const TEXT_VALUE_LONGS: &[&str] = &[
    "add",
    "add-assignee",
    "add-blocked-by",
    "add-blocking",
    "add-label",
    "add-project",
    "add-reviewer",
    "add-sub-issue",
    "add-topic",
    "after",
    "agent",
    "app",
    "archive",
    "assignee",
    "attach",
    "attempt",
    "author",
    "author-date",
    "author-email",
    "author-name",
    "base",
    "blocked-by",
    "blocking",
    "body",
    "body-file",
    "branch",
    "branch-repo",
    "bundle",
    "category",
    "cert-identity",
    "cert-identity-regex",
    "cert-oidc-issuer",
    "checks",
    "closed",
    "codespace",
    "color",
    "comment",
    "commenter",
    "comments",
    "commit",
    "committer",
    "committer-date",
    "committer-email",
    "committer-name",
    "created",
    "custom-agent",
    "custom-trusted-root",
    "data-type",
    "date",
    "days",
    "debug-file",
    "default-branch",
    "desc",
    "description",
    "devcontainer-path",
    "digest-alg",
    "dir",
    "discussion-category",
    "display-name",
    "duplicate-of",
    "env",
    "env-file",
    "event",
    "exclude",
    "extension",
    "field",
    "field-id",
    "filename",
    "filter",
    "followers",
    "fork-name",
    "forks",
    "format",
    "from-file",
    "gitignore",
    "good-first-issues",
    "hash",
    "head",
    "help-wanted-issues",
    "homepage",
    "host",
    "hostname",
    "id",
    "idle-timeout",
    "include-forks",
    "interactions",
    "interval",
    "involves",
    "iteration-id",
    "job",
    "jq",
    "json",
    "key",
    "label",
    "language",
    "license",
    "limit",
    "location",
    "machine",
    "match",
    "match-head-commit",
    "mention",
    "mentions",
    "merged-at",
    "milestone",
    "name",
    "notes",
    "notes-file",
    "notes-start-tag",
    "number",
    "number-topics",
    "order",
    "org",
    "output",
    "owner",
    "page",
    "parent",
    "pattern",
    "pin",
    "precompiled",
    "predicate-type",
    "profile",
    "project",
    "project-id",
    "query",
    "raw-field",
    "reactions",
    "readme",
    "reason",
    "recover",
    "ref",
    "remote",
    "remote-name",
    "remove",
    "remove-assignee",
    "remove-blocked-by",
    "remove-blocking",
    "remove-label",
    "remove-project",
    "remove-reviewer",
    "remove-sub-issue",
    "remove-topic",
    "repo",
    "repo-owner",
    "repos",
    "restore-version",
    "retention-period",
    "review",
    "review-requested",
    "reviewed-by",
    "reviewer",
    "scope",
    "search",
    "search-type",
    "server-port",
    "shell",
    "signer-digest",
    "signer-repo",
    "signer-workflow",
    "single-select-option-id",
    "single-select-options",
    "size",
    "sort",
    "source",
    "source-digest",
    "source-owner",
    "source-ref",
    "squash-merge-commit-message",
    "stars",
    "state",
    "status",
    "subject",
    "tag",
    "target",
    "target-owner",
    "team",
    "team-mentions",
    "template",
    "text",
    "title",
    "topic",
    "tree",
    "tuf-root",
    "tuf-url",
    "type",
    "updated",
    "upstream-remote-name",
    "url",
    "user",
    "value",
    "version",
    "visibility",
    "workflow",
    "worktree",
];

/// The boolean long flags of the same commands, the local ones included.
/// They're named so that a flag nobody named can be told from one that
/// simply takes no value, because that distinction now decides whether
/// a line runs at all: a flag gh adds later may take the next word, which
/// moves every positional after it one place, so the classifier refuses
/// an unknown name outright rather than trusting places it can no longer
/// count. A documented name missing here therefore refuses a legitimate
/// line, which is how `completion --shell bash` and its
/// `--no-descriptions` came to matter.
const BOOL_LONGS: &[&str] = &[
    "accept-cascading-deletion-of-private-forks",
    "accept-visibility-change-consequences",
    "actions",
    "add-readme",
    "admin",
    "all",
    "all-interfaces",
    "allow-escape-sequences",
    "allow-forking",
    "allow-hidden-dirs",
    "allow-update-branch",
    "allow-write",
    "answered",
    "approve",
    "archived",
    "auto",
    "blame",
    "bundle-from-oci",
    "checkout",
    "cleanup-tag",
    "clear",
    "clobber",
    "clone",
    "compact",
    "config",
    "conflict-status",
    "create-if-none",
    "debug",
    "default",
    "default-branch-only",
    "default-permissions",
    "delete",
    "delete-branch",
    "delete-branch-on-merge",
    "delete-last",
    "deny-self-hosted-runners",
    "detach",
    "disable-auto",
    "disable-issues",
    "disable-wiki",
    "draft",
    "drafts",
    "dry-run",
    "edit",
    "edit-last",
    "editor",
    "enable-advanced-security",
    "enable-auto-merge",
    "enable-discussions",
    "enable-issues",
    "enable-merge-commit",
    "enable-projects",
    "enable-rebase-merge",
    "enable-secret-scanning",
    "enable-secret-scanning-push-protection",
    "enable-squash-merge",
    "enable-wiki",
    "exclude-drafts",
    "exclude-pre-releases",
    "exit-status",
    "expand",
    "fail-fast",
    "fail-on-no-commits",
    "failed",
    "files",
    "fill",
    "fill-first",
    "fill-verbose",
    "fix",
    "follow",
    "force",
    "fork",
    "from-local",
    "full",
    "generate-notes",
    "help",
    "include-all-branches",
    "include-content",
    "include-prs",
    "insiders",
    "internal",
    // `repo autolink create --is-alphanumeric`, beside `--numeric`
    // below: a review probe found it refusing as unknown, and nobody
    // here ran real gh to confirm which spelling gh takes, so the
    // table names both rather than refusing a documented line for its
    // own omission. A boolean can't swallow the word after it either
    // way, which is the only thing the table has to get right.
    "is-alphanumeric",
    "latest",
    "list",
    "locked",
    "log",
    "log-failed",
    "merge",
    "merged",
    "name-only",
    "no-archived",
    "no-assignee",
    "no-browser",
    "no-descriptions",
    "no-label",
    "no-maintainer-edit",
    "no-milestone",
    "no-project",
    "no-public-good",
    "no-repos-selected",
    "no-store",
    "no-upstream",
    "notes-from-tag",
    "numeric",
    "parents",
    "patch",
    "prerelease",
    "private",
    "projects",
    "public",
    "push",
    "raw",
    "rebase",
    "recurse-submodules",
    "recursive",
    "releases",
    "remove-milestone",
    "remove-parent",
    "remove-type",
    "request-changes",
    "required",
    "secret",
    "settings",
    "single-column",
    "skip-existing",
    "squash",
    "succeed-on-no-caches",
    "undo",
    "unpin",
    "unset",
    "upstream",
    "verbose",
    "verify-only",
    "verify-tag",
    "view",
    "watch",
    "web",
    "wiki",
    "yaml",
    "yes",
];

/// The one arity answer for a long flag outside `gh api`, read by the
/// target parser and the body scan alike.
fn long_takes_value(command: &str, name: &str) -> bool {
    // A value on most commands and a boolean on one: the boolean reading
    // must not swallow the positional that follows it, and it mustn't
    // swallow a body flag either.
    !matches!(
        (command, name),
        ("repo edit", "template")
            | ("pr review", "comment")
            | ("repo fork", "remote")
            | ("repo list", "source")
            | ("project list", "closed")
            | ("discussion view" | "issue view" | "pr view", "comments")
            | ("workflow run", "json")
            | ("codespace create", "status")
            | ("secret delete" | "secret list" | "secret set", "user")
            | ("browse", "commit")
            // `completion --shell bash` names a shell; `alias set
            // --shell` only says the expansion is one, and the alias
            // name after it mustn't be swallowed.
            | ("alias set", "shell")
    ) && (TEXT_VALUE_LONGS.contains(&name) || name == "input")
    // `--input` is a body flag rather than a modelled command's text
    // flag, so it stands here and not in the table above: the body
    // scan needs its arity for an alias or an unmodelled write, while
    // `known_long` must keep refusing it on a command gh doesn't give
    // it to.
}

/// Whether a long flag is one gh 2.104 documents at all, in either
/// reading. A name a command doesn't have still counts as known here,
/// since gh rejects it before it runs; what matters is a name no
/// command has, which is what a flag gh adds later looks like.
fn known_long(name: &str) -> bool {
    name == "help" || TEXT_VALUE_LONGS.contains(&name) || BOOL_LONGS.contains(&name)
}

/// The shorthands that take a value on one priced command — every
/// read and search the limit reader prices, a watch included — or
/// `None` for a command the general table below still answers for.
///
/// The limit scan needs this inventory and the general table can't
/// stand in for it. That table answers by letter across every
/// modelled command, so a letter some other command knows stopped
/// the scan here: `pr list -bL100000` cost one token, because `-b`
/// is a body or a branch elsewhere although `pr list` has no `-b`
/// at all. Only a letter listed for this command may stop the priced
/// scan now, and an unlisted one leaves it running, so the limit or
/// the interval behind it still prices. The inventory names only
/// letters known to carry a value on the command beside them,
/// browse's `-c` included, whose value is optional and only ever
/// attached. Omitting a letter gh does give a command can overprice
/// an attached value that happens to hold an `L`, while listing one
/// it doesn't have would underprice a limit, so the list errs toward
/// the refusal a caller can see.
///
/// This inventory doesn't replace [`short_takes_value`], though,
/// because the two readers fail closed in opposite directions. A
/// priced scan must not let an unlisted letter hide a limit, while
/// the body scan must still read `-b` on a read as a body and the
/// target parser must still let it take its token, or the secret
/// behind a boolean exception stands in the audit and the digits of
/// `-bL1000` read as an unknown `-1` flag. One table of facts, two
/// questions asked of it, is what keeps those from trading places.
/// The priced inventory itself, as a table a test can walk. It used
/// to be a `match` beside [`short_takes_value`] with nothing checking
/// the pair, although the guide called them one table of facts: a
/// read added to `read_subs` without a line here would quietly get
/// the broad table back, and a letter listed here that the broad
/// table doesn't give the command would stop the priced scan at a
/// letter the target parser reads as a boolean. The test in
/// `classify.rs` derives the priced commands from the classifier
/// itself and holds both directions against this list.
pub(crate) const PRICED_SHORT_VALUES: &[(&str, &str)] = &[
    ("browse", "bcLR"),
    ("credits", "L"),
    ("status", "eLo"),
    ("extension search", "L"),
    ("skill search", "L"),
    ("codespace ports", "cL"),
    ("issue artifact list", "LqRt"),
    ("issue artifact view", "LqRt"),
    ("issue artifact download", "LR"),
    ("repo autolink list", "LqRt"),
    ("repo autolink view", "LqRt"),
    ("repo deploy-key list", "LR"),
    ("pr view", "qRt"),
    ("pr status", "qRt"),
    ("issue view", "qRt"),
    ("issue status", "qRt"),
    ("pr list", "AaBHLlmqRSst"),
    ("pr checks", "iLqRt"),
    ("pr diff", "eR"),
    ("pr checkout", "bR"),
    ("issue list", "AaLlmqRSst"),
    ("run view", "ajqRt"),
    ("run list", "bceLqRstuw"),
    ("run download", "DnpR"),
    ("run watch", "iR"),
    ("workflow view", "qrRt"),
    ("workflow list", "LqRt"),
    ("repo view", "qt"),
    ("repo list", "lLqt"),
    ("repo clone", "u"),
    ("repo set-default", ""),
    ("repo gitignore", "Lqt"),
    ("repo license", "Lqt"),
    ("repo read-dir", "R"),
    ("repo read-file", "R"),
    ("discussion view", "qRt"),
    ("discussion list", "cLqRst"),
    ("skill list", "L"),
    ("skill preview", ""),
    ("release view", "qRt"),
    ("release list", "LqRt"),
    ("release download", "ADpR"),
    ("release verify", "R"),
    ("release verify-asset", "R"),
    ("label list", "LqRt"),
    ("gist view", "f"),
    ("gist list", "Lqt"),
    ("gist clone", ""),
    ("secret list", "aeLoR"),
    ("variable list", "eLoR"),
    ("variable get", "eoR"),
    ("cache list", "kLqRt"),
    ("ssh-key list", "L"),
    ("gpg-key list", "L"),
    ("org list", "L"),
    ("project view", "Lqt"),
    ("project list", "Lqt"),
    ("project field-list", "Lqt"),
    ("project item-list", "Lqt"),
    ("ruleset view", "LqRt"),
    ("ruleset list", "LqRt"),
    ("ruleset check", "R"),
    ("attestation verify", "dLR"),
    ("attestation download", "dLR"),
    ("attestation trusted-root", ""),
    ("codespace view", "cqt"),
    ("codespace list", "Lqtu"),
    ("codespace logs", "c"),
    ("extension list", "L"),
    ("extension browse", "L"),
    ("agent-task view", "Lqt"),
    ("agent-task list", "Lqt"),
];

pub(crate) fn priced_short_values(c: &Classification) -> Option<&'static str> {
    if c.family == "search" {
        return Some("Lqt");
    }
    PRICED_SHORT_VALUES
        .iter()
        .find(|(command, _)| *command == c.command)
        .map(|(_, letters)| *letters)
}
/// Whether this priced command is known to give a shorthand a value,
/// which is the only thing that may stop a limit or interval scan
/// inside its token. `-L` always answers yes here, because the limit
/// reader prices one standing on every read and search, a view
/// included, so its digits are its value rather than flags of their
/// own. A command the reader doesn't price falls back to
/// [`short_takes_value`], since no scan asks this question there.
#[cfg(test)]
pub(crate) fn short_value_known_here(c: &Classification, ch: char) -> bool {
    short_value_known_in(priced_short_values(c), c, ch)
}

/// [`short_value_known_here`] with the command's letters already
/// found, which is how the priced scan asks it: looking the command
/// up in the inventory for every letter of every token made a long
/// bundle pay for the table as well as for itself.
pub(crate) fn short_value_known_in(
    priced: Option<&'static str>,
    c: &Classification,
    ch: char,
) -> bool {
    match priced {
        Some(letters) => ch == 'L' || letters.contains(ch),
        None => short_takes_value(c, ch),
    }
}

/// Whether a shorthand takes a value if it stands on this command,
/// from gh 2.104's reference for the commands the identity check
/// reads. This is the target parser's and the body scan's question,
/// and it's broader than [`short_value_known_here`] on purpose:
/// letters gh uses for one thing everywhere answer outright, a body
/// `-b` on a read included, because inspecting and redacting what
/// stands behind one is the safe direction there. The rest name the
/// commands where the letter carries a value, browse's optional `-c`
/// among them, because `-c` is a category on a discussion and
/// `--comments` on a view, and only one of those may swallow the next
/// word. A letter a command doesn't have is gh's to reject before it
/// runs, as with the long flags.
pub(crate) fn short_takes_value(c: &Classification, ch: char) -> bool {
    let cmd = c.command.as_str();
    match ch {
        'A' | 'B' | 'D' | 'F' | 'H' | 'L' | 'O' | 'R' | 'S' | 'T' | 'b' | 'g' | 'i' | 'j' | 'k'
        | 'o' | 'q' | 't' => true,
        'a' => !matches!(
            cmd,
            "browse" | "cache delete" | "pr review" | "run list" | "workflow list"
        ),
        'c' => {
            c.family == "codespace"
                || matches!(
                    cmd,
                    "browse"
                        | "discussion create"
                        | "discussion edit"
                        | "discussion list"
                        | "issue close"
                        | "issue reopen"
                        | "label create"
                        | "label edit"
                        | "pr close"
                        | "pr reopen"
                        | "run list"
                )
        }
        'd' => {
            c.family == "gist"
                || matches!(
                    cmd,
                    "attestation download"
                        | "attestation verify"
                        | "codespace create"
                        | "codespace edit"
                        | "label create"
                        | "label edit"
                        | "project edit"
                        | "repo create"
                        | "repo edit"
                )
        }
        'e' => matches!(
            cmd,
            "pr diff"
                | "run list"
                | "secret delete"
                | "secret list"
                | "secret set"
                | "status"
                | "variable delete"
                | "variable get"
                | "variable list"
                | "variable set"
        ),
        'f' => c.family == "gist" || matches!(cmd, "secret set" | "variable set" | "workflow run"),
        'h' => matches!(cmd, "repo create" | "repo edit"),
        'l' => cmd != "issue develop",
        'm' => cmd != "pr merge",
        'n' => matches!(
            cmd,
            "issue develop" | "label edit" | "release create" | "release edit" | "run download"
        ),
        'p' => matches!(
            cmd,
            "codespace cp"
                | "issue create"
                | "pr create"
                | "release download"
                | "repo create"
                | "run download"
        ),
        'r' => matches!(
            cmd,
            "cache delete"
                | "cache list"
                | "gist edit"
                | "issue close"
                | "issue lock"
                | "pr create"
                | "pr lock"
                | "repo create"
                | "secret set"
                | "variable set"
                | "workflow run"
                | "workflow view"
        ),
        's' => matches!(
            cmd,
            "completion"
                | "discussion list"
                | "issue list"
                | "pr list"
                | "repo create"
                | "repo sync"
                | "run list"
        ),
        'u' => matches!(
            cmd,
            "codespace delete" | "codespace list" | "codespace stop" | "repo clone" | "run list"
        ),
        'v' => matches!(cmd, "secret set" | "variable set"),
        'w' => cmd == "run list",
        _ => false,
    }
}

/// Whether any modelled command documents this shorthand at all, as a
/// value on one command or a boolean on another (`-w` is a workflow on
/// `run list` and the web on a view, `-c` a category and `--comments`).
/// The letters are exactly the ones [`short_takes_value`] can answer
/// for, help's `-h` included, so an ordinary `-w` never looks
/// suspicious while a shorthand gh adds later (`-z`) does.
fn known_short(ch: char) -> bool {
    matches!(
        ch,
        'A' | 'B'
            | 'D'
            | 'F'
            | 'H'
            | 'L'
            | 'O'
            | 'R'
            | 'S'
            | 'T'
            | 'a'
            | 'b'
            | 'c'
            | 'd'
            | 'e'
            | 'f'
            | 'g'
            | 'h'
            | 'i'
            | 'j'
            | 'k'
            | 'l'
            | 'm'
            | 'n'
            | 'o'
            | 'p'
            | 'q'
            | 'r'
            | 's'
            | 't'
            | 'u'
            | 'v'
            | 'w'
    )
}

/// One pflag string-slice value, parsed as the CSV record pflag reads
/// it as (Go's `encoding/csv`): a field may stand in double quotes, a
/// doubled quote inside one is a quote, and a quote anywhere else is
/// malformed. Splitting on a bare comma left the quotes attached, so a
/// tenant URL refused only because `"https` isn't a scheme, and a
/// legitimate quoted URL on the configured host refused with it. An
/// empty value is no fields, as pflag leaves it; a line break outside
/// quotes ends a record nobody spelled, so it fails closed too.
pub(crate) fn parse_string_slice(value: &str) -> Result<Vec<String>, ()> {
    if value.is_empty() {
        return Ok(Vec::new());
    }
    let chars: Vec<char> = value.chars().collect();
    let mut fields = Vec::new();
    let mut i = 0;
    loop {
        let mut field = String::new();
        if chars.get(i) == Some(&'"') {
            i += 1;
            loop {
                match chars.get(i) {
                    None => return Err(()),
                    Some('"') if chars.get(i + 1) == Some(&'"') => {
                        field.push('"');
                        i += 2;
                    }
                    Some('"') => {
                        i += 1;
                        break;
                    }
                    Some('\r') if chars.get(i + 1) == Some(&'\n') => {
                        field.push('\n');
                        i += 2;
                    }
                    Some(&c) => {
                        field.push(c);
                        i += 1;
                    }
                }
            }
            // Only a comma or the end may follow a closing quote.
            if !matches!(chars.get(i), None | Some(',')) {
                return Err(());
            }
        } else {
            while let Some(&c) = chars.get(i) {
                if c == ',' {
                    break;
                }
                if matches!(c, '"' | '\n' | '\r') {
                    return Err(());
                }
                field.push(c);
                i += 1;
            }
        }
        fields.push(field);
        match chars.get(i) {
            None => return Ok(fields),
            Some(',') => {
                i += 1;
                if i == chars.len() {
                    // A trailing comma is one more empty field.
                    fields.push(String::new());
                    return Ok(fields);
                }
            }
            _ => return Err(()),
        }
    }
}

/// Whether a target flag takes a pflag string slice: the relationship
/// flags, whose value is a comma-separated list of references, and
/// `--repos`, whose list holds repositories. A `--url` or a `--parent`
/// is one reference, so its commas are its own.
pub(crate) fn is_slice_flag(flag: &str) -> bool {
    matches!(
        flag,
        "repos"
            | "blocked-by"
            | "blocking"
            | "add-blocked-by"
            | "add-blocking"
            | "add-sub-issue"
            | "remove-blocked-by"
            | "remove-blocking"
            | "remove-sub-issue"
    )
}

/// Whether a long flag's name means text wherever it stands:
/// a body, a title or a description, a search query, a label,
/// project, milestone or topic name, and a Go template or a
/// jq query. The name is unambiguous in the way a target
/// flag's name is, so its value stays text on a command gh
/// doesn't give it to today exactly as `--url` is judged
/// there; everything else this parser consumes is a name, a
/// path, a ref or a number, where a spaced item has no
/// ordinary reading.
fn text_long(name: &str) -> bool {
    matches!(
        name,
        "body"
            | "title"
            | "notes"
            | "description"
            | "desc"
            | "comment"
            | "subject"
            | "text"
            | "template"
            | "jq"
            | "search"
            | "query"
            | "label"
            | "add-label"
            | "remove-label"
            | "project"
            | "add-project"
            | "remove-project"
            | "milestone"
            | "topic"
            | "add-topic"
            | "remove-topic"
            | "display-name"
            | "squash-merge-commit-message"
    )
}

/// [`text_long`] for a shorthand, which stays scoped because a
/// letter means several things: `-b` is a body on an edit, a
/// branch on a checkout and nothing at all on a clone. The
/// command's own table says which letters carry its text, the
/// priced inventory adds a view's template and its jq query.
/// The generic table says nothing here, since it gives every other write a body
/// on purpose and a clone isn't one.
fn text_short(c: &Classification, ch: char) -> bool {
    let table = table_for(c);
    if !std::ptr::eq(table, &GENERIC) {
        if let Some((_, long)) = table.short.iter().find(|(letter, _)| *letter == ch) {
            if table
                .long
                .iter()
                .any(|(name, kind)| name == long && *kind == Kind::Text)
            {
                return true;
            }
        }
    }
    (matches!(ch, 'q' | 't') && priced_short_values(c).is_some_and(|letters| letters.contains(ch)))
        || (ch == 'm' && matches!(c.command.as_str(), "issue edit" | "pr edit"))
}

/// A modelled command's arguments read the way pflag reads the flags
/// named above, for the identity check.
///
/// This replaces a scan built for bodies, whose tables didn't know most
/// value flags on read commands. That made a refusal depend on the
/// spelling: `--url <url>` left the URL where a positional would stand
/// and refused, `--url=<url>` ran, and a search query, a label, project
/// text or a Go template holding a URL all refused although the guides
/// said they wouldn't. Here a named target flag is judged in every
/// spelling, a named text flag takes its value whatever it looks like,
/// and `--` ends the flags only when no flag took it. A flag nobody
/// named still doesn't take the next word here, and the caller is told
/// its name, because a flag gh adds later may take a value and
/// everything after it then stands one place further on than this
/// reading counted. Judging the positionals one reading produced can't
/// cover the others — `pr view --newflag --json <url>` lets the known
/// flag eat the URL — so the classifier refuses the name instead of the
/// wrapper guessing at alignments. Body guarding and audit redaction
/// keep their own scan, because a body's meaning isn't a target's,
/// though the two share the arity tables above: they used to carry a
/// copy each, and the copies disagreed about every flag that's a
/// boolean on one command and a value on another.
pub(crate) fn target_args(c: &Classification, rest: &[String]) -> TargetArgs {
    let cmd = c.command.as_str();
    let mut out = TargetArgs {
        positionals: Vec::new(),
        urls: Vec::new(),
        repos: Vec::new(),
        gitflags: Vec::new(),
        from_local: false,
        repo_flags: Vec::new(),
        named: Vec::new(),
        unknown_flag: None,
        hostname_spans: Vec::new(),
        gitflags_start: None,
        values: Vec::new(),
    };
    let mut i = 0;
    while i < rest.len() {
        let t = rest[i].as_str();
        i += 1;
        if t == "--" {
            if takes_gitflags(cmd) {
                out.gitflags_start = Some(i);
                out.gitflags.extend(rest[i..].iter().cloned());
            } else {
                out.positionals.extend(rest[i..].iter().cloned());
            }
            break;
        }
        if let Some(long) = t.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (long, None),
            };
            if cmd == "skill install" && name == "from-local" {
                // Last occurrence wins, and a value gh can't parse as a
                // boolean is gh's to reject, so it excuses nothing here.
                out.from_local = inline
                    .as_deref()
                    .is_none_or(|v| parse_go_bool(v) == Some(true));
            }
            if !known_long(name) && out.unknown_flag.is_none() {
                out.unknown_flag = Some(format!("--{}", shown_flag(name)));
            }
            let at = i - 1;
            let url_flag = TARGET_URL_FLAGS.iter().find(|n| **n == name);
            let repo_flag = TARGET_REPO_FLAGS
                .iter()
                .chain(scoped_repo_flags(cmd))
                .find(|n| **n == name);
            if url_flag.is_some() || repo_flag.is_some() || long_takes_value(cmd, name) {
                let value = match inline {
                    Some(v) => Some(v),
                    None => {
                        let v = rest.get(i).cloned();
                        i += usize::from(v.is_some());
                        v
                    }
                };
                if let Some(value) = value {
                    if name == "hostname" {
                        out.hostname_spans.push((at, i, value.clone()));
                    }
                    if name == "repo" {
                        out.repo_flags.push(value);
                    } else if let Some(flag) = url_flag {
                        out.urls.push((flag, value));
                    } else if let Some(flag) = repo_flag {
                        out.repos.push((flag, value));
                    } else if let Some(flag) = NAMED_TARGET_FLAGS.iter().find(|n| **n == name) {
                        out.named.push((flag, value));
                    } else if !text_long(name) {
                        out.values.push((format!("--{name}"), value));
                    }
                }
            }
            continue;
        }
        if t.len() > 1 && t.starts_with('-') {
            let chars: Vec<char> = t[1..].chars().collect();
            for (j, ch) in chars.iter().enumerate() {
                if cmd == "browse" && *ch == 'c' {
                    // The shared arity function says `-c` takes a
                    // value here, as the limit scan reads it; only the
                    // optional part is this parser's own, since
                    // `--commit` takes that value inline or attached
                    // alone and the next word is still a positional.
                    break;
                }
                // Shorthands stay scoped where the long names don't,
                // because a letter means several things: `-r` is the
                // repositories on a secret or variable and a reviewer, a
                // reason or a ref elsewhere, `-p` a project or a
                // protocol, and `-s` a search or a state. `-h` is the
                // sharpest of them, since it's help almost everywhere,
                // config's host, an auth leaf's hostname in its exact
                // parser, and the homepage on the two repo commands
                // that take one. Mapping only config left the
                // documented shorthand for `--homepage` unjudged in
                // every spelling, a password in it included, although
                // the arity table already knew the letter took the
                // homepage's value there. The neighbours were audited
                // beside it: `--tuf-url`, `--cert-oidc-issuer`, the
                // signer pair, the URL-reference flags and
                // `--branch-repo` have no shorthand in these tables,
                // while `-R`, a secret's `-r`, a template's `-p`, a
                // sync's `-s` and config's `-h` already answer to
                // their long names, and the credential-bearing
                // shorthands belong to the api parser, the body scan
                // or a clone's git flags.
                let named_flag = match (cmd, *ch) {
                    _ if c.family == "config" && *ch == 'h' => Some("host"),
                    ("repo create" | "repo edit", 'h') => Some("homepage"),
                    _ => None,
                };
                let repo_flag = match (cmd, *ch) {
                    ("repo create", 'p') => Some("template"),
                    ("repo sync", 's') => Some("source"),
                    // `-r` is a value on both commands already, but the
                    // target name is what makes this path consume it as
                    // repositories rather than as ordinary text.
                    ("secret set" | "variable set", 'r') => Some("repos"),
                    _ => None,
                };
                if named_flag.is_some() || repo_flag.is_some() || short_takes_value(c, *ch) {
                    let attached: String = chars[j + 1..].iter().collect();
                    let value = if attached.is_empty() {
                        let v = rest.get(i).cloned();
                        i += usize::from(v.is_some());
                        v
                    } else {
                        Some(attached.strip_prefix('=').unwrap_or(&attached).to_string())
                    };
                    if *ch == 'R' {
                        if let Some(value) = value {
                            out.repo_flags.push(value);
                        }
                    } else if let (Some(flag), Some(value)) = (named_flag, value.clone()) {
                        out.named.push((flag, value));
                    } else if let (Some(flag), Some(value)) = (repo_flag, value.clone()) {
                        out.repos.push((flag, value));
                    } else if let Some(value) = value.filter(|_| !text_short(c, *ch)) {
                        // Both readings of an attached shorthand,
                        // as `values` explains.
                        if !attached.is_empty() {
                            out.values.push((format!("-{ch}"), t.to_string()));
                        }
                        out.values.push((format!("-{ch}"), value));
                    }
                    break;
                }
                if !known_short(*ch) {
                    // A shorthand no command documents may take the next
                    // word, exactly as an unknown long flag may:
                    // `pr view -z x <url>` left the URL in second place,
                    // where nothing judged it. Only the letter stands in
                    // the refusal, never what followed it in its token.
                    if out.unknown_flag.is_none() {
                        out.unknown_flag = Some(format!("-{}", shown_short(*ch)));
                    }
                    break;
                }
                if chars.get(j + 1) == Some(&'=') {
                    // A boolean with an inline value, as pflag reads it.
                    break;
                }
            }
            continue;
        }
        out.positionals.push(t.to_string());
    }
    out
}

/// A write whose body gh composes itself after this guard has run cannot be inspected: an
/// editor, an issue template, `--fill` from commit messages, release notes from a tag, or an
/// interactive prompt. Returns why, or `None` when every body the command sends is on the
/// command line, in a file, or on stdin. `stdin_is_tty` is whether gh could prompt.
///
/// Boolean flags are read for their effective value, as gh reads them: the last occurrence of
/// any spelling wins, and `--web=false` is off. A flag that would make the body uninspectable
/// counts when it is on or has a value gh cannot parse; a flag that exempts a form from the
/// prompt rule counts only when it is definitely on.
pub fn uninspectable(c: &Classification, rest: &[String], stdin_is_tty: bool) -> Option<String> {
    let s = scan(c, rest, stdin_is_tty, false);
    // None: absent. Some(v): the last occurrence of any of these spellings.
    let value_of = |spellings: &[&str]| -> Option<Option<bool>> {
        s.flags
            .iter()
            .rev()
            .find(|(n, _)| spellings.contains(&n.as_str()))
            .map(|(_, v)| *v)
    };
    let on = |spellings: &[&str]| matches!(value_of(spellings), Some(Some(true) | None));
    let set = |spellings: &[&str]| value_of(spellings) == Some(Some(true));
    let body_flag = set(&["body"]) || set(&["body-file"]);
    let web = set(&["web", "-w"]);
    let cmd = c.command.as_str();
    if c.family == "release" && on(&["notes-from-tag"]) {
        return Some(format!(
            "{cmd} --notes-from-tag takes the notes from a tag annotation or commit message that gh reads later"
        ));
    }
    match (c.family.as_str(), c.sub.as_deref()) {
        ("pr" | "issue", Some("create")) => {
            if on(&["template", "-T"]) {
                return Some(format!(
                    "{cmd} --template fills the body from a template file gh reads later"
                ));
            }
            if on(&["fill", "-f"]) || on(&["fill-first"]) || on(&["fill-verbose"]) {
                return Some(format!(
                    "{cmd} --fill composes the body from commit messages"
                ));
            }
            if on(&["editor", "-e"]) {
                return Some(format!("{cmd} --editor composes the body in an editor"));
            }
            // An interactive `issue create` takes its body only from the editor, which the
            // editor guard checks (see `crate::editor`). An interactive `pr create` offers a
            // body composed from the branch's commit messages and submits it without opening
            // the editor when the author just presses Enter, so that body is never seen.
            if c.family == "pr" && stdin_is_tty && !body_flag && !web && !set(&["recover"]) {
                return Some(format!(
                    "{cmd} without --body or --body-file prompts for the body and offers one composed from commit messages, which gh can submit without opening the editor"
                ));
            }
        }
        ("pr" | "issue", Some("comment")) => {
            if on(&["editor", "-e"]) {
                return Some(format!("{cmd} --editor composes the body in an editor"));
            }
            if stdin_is_tty && !body_flag && !web && !set(&["delete-last"]) {
                return Some(format!(
                    "{cmd} without --body or --body-file prompts for the body interactively"
                ));
            }
        }
        ("pr", Some("review")) => {
            let typed = set(&["approve", "-a"])
                || set(&["request-changes", "-r"])
                || set(&["comment", "-c"]);
            if stdin_is_tty && !body_flag && !typed {
                return Some(format!(
                    "{cmd} without --approve, --request-changes, --comment or a body prompts interactively"
                ));
            }
        }
        ("pr" | "issue", Some("edit")) => {
            let any_flag = s
                .flags
                .iter()
                .any(|(f, v)| !matches!(f.as_str(), "repo" | "-R") && *v == Some(true));
            if stdin_is_tty && !any_flag {
                return Some(format!(
                    "{cmd} with no flags prompts for the fields and the body interactively"
                ));
            }
        }
        // An interactive `pr merge` asks for the method and may open the editor for the merge
        // commit message; the editor guard checks that text (see `crate::editor`).
        ("release", Some("create")) => {
            let notes = set(&["notes"]) || set(&["notes-file"]) || set(&["generate-notes"]);
            if stdin_is_tty && !notes {
                return Some(format!(
                    "{cmd} without --notes, --notes-file or --generate-notes prompts for the notes interactively"
                ));
            }
        }
        ("gist", Some("edit"))
            if !(set(&["add"]) || set(&["remove", "-r"])) || s.positionals > 1 =>
        {
            return Some(format!(
                "{cmd} without --add or --remove opens an editor or replaces a file gh reads later"
            ));
        }
        _ => {}
    }
    None
}

/// A header with neither its name nor its value left. The name was the
/// half that looked harmless, but an arbitrary one is caller text like
/// any other — `-H "SECRET: x"` recorded it in full — and knowing which
/// header stood there isn't worth an allowlist to maintain.
fn redact_header(_h: &str) -> String {
    "<redacted>".to_string()
}

/// Characters of the standard and URL-safe base64 alphabets, plus padding.
fn is_b64(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-')
}

/// Length of the longest base64-looking content in `text`.
///
/// Four shapes count, whatever characters of the alphabet they use (a hex dump, a lower-case-only
/// encoding and a ruler all count, so nothing long slips through as a "word"):
///
/// - one unbroken run of base64-alphabet characters;
/// - a block of consecutive lines, each at least 20 characters and made only of base64-alphabet
///   characters, taken together. A list of bare commit SHAs, one per line, is such a block: 26
///   or more of them exceed the default 1,000-character limit. Write them with some prose on
///   each line, or set `GH_PACED_ALLOW_LARGE_BODY=1`;
/// - a block of consecutive base64-alphabet lines of any width that all have the same width,
///   except that the last may be shorter. This is the shape of an encoding wrapped at a fixed
///   column, however narrow, so wrapping at 16 or 8 columns does not hide one;
/// - a block of consecutive base64-alphabet lines of at least 4 characters, of any widths, each
///   holding an upper-case letter or made of one repeated character. Standard base64 has an
///   upper-case letter on nearly every line (it mixes the cases for most data, and the
///   encoding of zero bytes is all `A`), so an encoding wrapped at varying narrow widths (16,
///   then 12, then 16) forms this block, and so does a run of `/` (bytes 0xFF). A list of
///   lower-case identifiers or hex hashes, one per line, does not; a list of mixed-case or
///   upper-case names one per line does, once it passes the limit.
///
/// These are heuristics against an accidental upload, not a proof: an encoding broken up by
/// spaces or punctuation, or one wrapped at varying widths under 4 columns, or below 20
/// columns with no upper-case letter on some line (base32 and hex in lower case, URL-safe
/// base64 of unusual data), is not seen.
pub fn longest_base64_run(text: &[u8]) -> usize {
    let mut best = 0;
    let mut run = 0;
    for &b in text.iter().chain(std::iter::once(&b' ')) {
        if is_b64(b) {
            run += 1;
        } else {
            best = best.max(run);
            run = 0;
        }
    }
    let mut block = 0;
    // Block of any widths whose lines each hold an upper-case letter or repeat one character:
    // its total length.
    let mut cased = 0;
    // Equal-width block: its line width (0 when no block is open) and its total length.
    let mut width = 0;
    let mut even = 0;
    for line in text.split(|&b| b == b'\n').chain(std::iter::once(&b""[..])) {
        let trimmed = trim_ascii(line);
        let encoded = !trimmed.is_empty() && trimmed.iter().all(|&b| is_b64(b));
        if encoded && trimmed.len() >= 20 {
            block += trimmed.len();
        } else {
            best = best.max(block);
            block = 0;
        }
        if encoded
            && trimmed.len() >= 4
            && (trimmed.iter().any(u8::is_ascii_uppercase)
                || trimmed.iter().all(|&b| b == trimmed[0]))
        {
            cased += trimmed.len();
        } else {
            best = best.max(cased);
            cased = 0;
        }
        let len = trimmed.len();
        if !encoded {
            best = best.max(even);
            width = 0;
            even = 0;
        } else if width == len {
            even += len;
        } else if width > len {
            // A shorter line is the last line of a wrapped encoding: it ends the block. It may
            // also be the first line of the next one.
            best = best.max(even + len);
            width = len;
            even = len;
        } else {
            best = best.max(even);
            width = len;
            even = len;
        }
    }
    best.max(even)
}

fn trim_ascii(line: &[u8]) -> &[u8] {
    let start = line
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(line.len());
    let end = line
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|p| p + 1)
        .unwrap_or(start);
    &line[start..end.max(start)]
}

/// Outcome of the content guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The write may proceed; `bytes` is the total body size inspected.
    Allow {
        /// Total bytes across all body sources.
        bytes: usize,
    },
    /// The write must be refused for the stated reason.
    Refuse(String),
}

/// Read at most `limit + 1` bytes of a file, returning the bytes and the file's full size.
fn read_capped(path: &str, limit: usize) -> Result<(Vec<u8>, u64), String> {
    let shown = strip_credentials(path);
    let file =
        std::fs::File::open(path).map_err(|e| format!("cannot read body file {shown}: {e}"))?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut buf = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read body file {shown}: {e}"))?;
    let full = size.max(buf.len() as u64);
    Ok((buf, full))
}

/// Check the files gh composed in one editor session (see [`crate::editor`]) against the
/// write-body limits. `prior` is the body size the same gh call already gave on its command line
/// (the wrapper's [`Verdict::Allow`] total), so the editor text and the arguments share one
/// `max_body_bytes` allowance instead of getting one each.
pub fn check_composed_files(paths: &[String], cfg: &Config, prior: u64) -> Verdict {
    let sources: Vec<BodySource> = paths
        .iter()
        .map(|path| BodySource {
            flag: "the text saved in the editor".to_string(),
            kind: SourceKind::File(path.clone()),
            json: false,
            location: None,
            key: None,
            alternates: false,
        })
        .collect();
    evaluate_after(&sources, cfg, None, prior)
}

/// How many times a JSON string may itself hold JSON before the
/// content guard stops following and calls the source uninspectable.
///
/// Double-encoded JSON is ordinary and a third level turns up in
/// logs pasted into a body, while each level escapes the quotes of
/// the one inside it, so the text grows fast enough that a body
/// inside the size limit can't reach this bound at all: the
/// smallest chain there is (`[]` in arrays) runs at eleven levels
/// and 4,118 bytes and is too big at twelve, and a clean
/// `{"body":"plain words"}` nest runs at nine and refuses for its
/// size at ten. The bound stays as defence in depth for a size
/// limit that might one day move, and it fails closed rather than
/// stopping clean, because a guard that simply didn't look deeper
/// would hand back the same clean answer for the level that hid
/// the encoded run. Nobody should document sixteen levels running
/// and the seventeenth refusing, though, since the size limit
/// answers long before either.
const MAX_JSON_STRING_DEPTH: usize = 16;

/// The ASCII half of UTF-16 or UTF-32 bytes in either endianness,
/// with or without a mark, when the zeroes say that's what they
/// are. Whether a front end would decode such a body is inference;
/// the bytes travel either way, and a guard that read them as
/// prose handed back a clean answer for an escaped run it never
/// saw.
///
/// A byte-order mark names the width and the endianness outright,
/// so marked bytes decode whole however many units don't fit the
/// ASCII pattern. Stripping the mark and asking the unmarked
/// question again was the bug here: two CJK characters, two
/// zero-width spaces, or a CJK prefix beside a CJK character
/// inside the body hid an escaped payload in all four encodings,
/// because the unmarked reading allows only the first unit to
/// miss. A mark isn't a guess, and the units behind one don't
/// have to spell anything for the encoding to be the one it
/// names. Non-ASCII units become `?` and Unicode spacing stays
/// spacing, the way the shape reader's wide spelling already
/// reads them.
///
/// Unmarked bytes keep their pattern, and its limit stays stated.
/// At least half the units have to fit it — a nonzero byte where
/// the character belongs and zeroes elsewhere, or spacing in the
/// endianness that position names, a surrogate pair counting for
/// both its units — so ordinary binary with a stray zero near the
/// front doesn't become text. Spacing fits because spacing is text
/// however much of it stands in front of a payload: counting only
/// the ASCII pattern left eight zero-width spaces in UTF-16 past
/// the half-units line as an issue body, while the api routes
/// trimmed their bytes as controls and saw the same container, and
/// the route shouldn't decide whether anyone saw it. No unit gets
/// a vote of its own beyond that count, the first included, so a
/// CJK word or an emoji in front of a wide payload shouldn't hide
/// the units behind it either. What the count leaves is the honest
/// limit. Bytes whose units mostly don't fit — a mostly CJK
/// document, sparse binary, zero units included — aren't read as
/// wide text, and a non-ASCII prefix is still a prefix, so two CJK
/// characters in front of `[1e999]` are words in front of a
/// container where two zero-width spaces are spacing. Spacing
/// decodes as spacing in either spelling, by the identity readers'
/// own list, astral spacing through its surrogate pair included.
fn wide_text(bytes: &[u8]) -> Option<Vec<u8>> {
    // One decoding for marked and unmarked bytes, with how many
    // units fitted beside it. A surrogate pair is judged as the
    // scalar it spells and leaves a byte per unit; spacing fits
    // where an endianness names it, and a zero unit doesn't,
    // however spacing a control is between words.
    fn decoded(
        chunks: &[&[u8]],
        width: usize,
        little: Option<bool>,
        ascii: impl Fn(&[u8]) -> Option<u8>,
    ) -> (Vec<u8>, usize) {
        let mut out = Vec::with_capacity(chunks.len());
        let mut fitted = 0;
        let mut at = 0;
        while at < chunks.len() {
            let chunk = chunks[at];
            if width == 2 && chunk.len() == 2 {
                if let Some(scalar) = little.and_then(|little| {
                    chunks
                        .get(at + 1)
                        .filter(|next| next.len() == 2)
                        .and_then(|next| {
                            crate::identity::surrogate_pair(
                                crate::identity::wide_unit(chunk, 2, little),
                                crate::identity::wide_unit(next, 2, little),
                            )
                        })
                }) {
                    let spacing = crate::identity::spacing_scalar(scalar);
                    if spacing {
                        fitted += 2;
                    }
                    let byte = if spacing { b' ' } else { b'?' };
                    out.extend([byte, byte]);
                    at += 2;
                    continue;
                }
            }
            if let Some(byte) = ascii(chunk) {
                fitted += 1;
                out.push(byte);
            } else if let Some(scalar) = little
                .filter(|_| chunk.len() == width)
                .map(|little| crate::identity::wide_unit(chunk, width, little))
                .filter(|scalar| crate::identity::spacing_scalar(*scalar))
            {
                if scalar != 0 {
                    fitted += 1;
                }
                out.push(b' ');
            } else {
                out.push(b'?');
            }
            at += 1;
        }
        (out, fitted)
    }
    for (mark, width, little) in [
        (&[0xff, 0xfe, 0, 0][..], 4usize, true),
        (&[0, 0, 0xfe, 0xff], 4, false),
        (&[0xff, 0xfe], 2, true),
        (&[0xfe, 0xff], 2, false),
    ] {
        let Some(rest) = bytes.strip_prefix(mark) else {
            continue;
        };
        let chunks: Vec<&[u8]> = rest.chunks(width).collect();
        return Some(
            decoded(&chunks, width, Some(little), |chunk| {
                (chunk.len() == width)
                    .then(|| crate::identity::wide_unit(chunk, width, little))
                    .filter(|scalar| (1..=0x7f).contains(scalar))
                    .map(|scalar| scalar as u8)
            })
            .0,
        );
    }
    // Four first: UTF-32 also fits a two-byte reading with a
    // filler between every character, and that reading would
    // hide the shape it spells.
    for width in [4usize, 2] {
        for at in 0..width {
            if bytes.len() < width * 2 {
                continue;
            }
            let unit = |chunk: &[u8]| -> Option<u8> {
                // `then` rather than `then_some`: the last chunk
                // may be short, and this now runs on every source
                // rather than only on one whose first unit fitted.
                (chunk.len() == width
                    && chunk[at] != 0
                    && chunk.iter().enumerate().all(|(i, b)| i == at || *b == 0))
                .then(|| chunk[at])
            };
            let chunks: Vec<&[u8]> = bytes.chunks(width).collect();
            // A unit off the ASCII pattern still says what it is
            // where the width and the zero position name an
            // endianness, so spacing in front of a payload doesn't
            // become a word that shelters it. The middle positions
            // of a four-byte reading name none, and keep the ASCII
            // pattern alone.
            let little = if at == 0 {
                Some(true)
            } else if at == width - 1 {
                Some(false)
            } else {
                None
            };
            let (text, fitted) = decoded(&chunks, width, little, unit);
            if fitted * 2 < chunks.len() {
                continue;
            }
            return Some(text);
        }
    }
    None
}

/// Whether a body source is JSON-shaped data nobody here can
/// inspect, or an opening container holding a number the finite
/// range can't hold. The shared reader answers both questions,
/// because its loose grammar covers the comments, unquoted and
/// hyphenated keys and single quotes this guard used to keep a
/// second, narrower JSON5 shape for — and that second shape would
/// now re-claim the prose the shared reader just freed, since an
/// unquoted key was all it ever asked for. The decoded wide text
/// goes back through the same questions rather than getting its
/// own, so a UTF-16 footnote stays whatever the shared reader
/// calls the same prose in UTF-8, while UTF-16 JSON with or
/// without a mark refuses in either endianness.
fn uninspectable_content(bytes: &[u8]) -> bool {
    crate::identity::uninspectable_json(bytes)
        || container_number_out_of_range(bytes)
        || wide_text(bytes).is_some_and(|text| crate::identity::looks_like_json(&text))
}

/// An out-of-range number in an opening container, in either
/// spelling of the bytes.
fn container_number_out_of_range(bytes: &[u8]) -> bool {
    crate::identity::opening_container_number_out_of_range(bytes)
        || wide_text(bytes)
            .is_some_and(|text| crate::identity::opening_container_number_out_of_range(&text))
}

/// A whole source that's one out-of-range number, likewise.
fn lone_number_out_of_range(bytes: &[u8]) -> bool {
    crate::identity::lone_number_out_of_range(bytes)
        || wide_text(bytes).is_some_and(|text| crate::identity::lone_number_out_of_range(&text))
}

/// One pass of escape decoding, or `None` when nothing in the
/// bytes was an escape this reader knows.
///
/// The escapes are the ones strings are actually written with:
/// `\uXXXX` with its surrogate pairs, `\u{…}`, `\UXXXXXXXX`,
/// `\xXX`, octal, the named control escapes, an escaped quote,
/// slash or backslash, and a line continuation, beside a percent
/// escape and a numeric HTML entity. An unknown escape stays
/// exactly as written, backslash included, so `\d` in a regex and
/// a Windows path don't join the runs around them. Every escape
/// that decodes gets shorter, which is what bounds the passes in
/// [`escaped_base64_run`].
fn escape_decoded(bytes: &[u8]) -> Option<Vec<u8>> {
    fn hex(bytes: &[u8], at: usize, count: usize) -> Option<(u32, usize)> {
        let text = bytes.get(at..at + count)?;
        if !text.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        u32::from_str_radix(std::str::from_utf8(text).ok()?, 16)
            .ok()
            .map(|v| (v, at + count))
    }
    fn push_scalar(out: &mut Vec<u8>, scalar: u32) {
        match char::from_u32(scalar) {
            Some(c) => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
            // A lone surrogate or an out-of-range scalar isn't a
            // character; it breaks a run rather than vanishing
            // from the middle of one somebody meant to split.
            None => out.push(b'?'),
        }
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut changed = false;
    while let Some(&b) = bytes.get(i) {
        // A percent escape copies its byte raw, so `%C3%A9` stays
        // the UTF-8 it spells.
        if b == b'%' {
            if let Some((value, end)) = hex(bytes, i + 1, 2) {
                out.push(value as u8);
                i = end;
                changed = true;
                continue;
            }
        }
        if b == b'&' && bytes[i..].starts_with(b"&#") {
            let mut at = i + 2;
            let radix = if matches!(bytes.get(at), Some(b'x' | b'X')) {
                at += 1;
                16
            } else {
                10
            };
            let start = at;
            while bytes.get(at).is_some_and(|b| (*b as char).is_digit(radix)) {
                at += 1;
            }
            if at > start && bytes.get(at) == Some(&b';') {
                if let Some(value) = std::str::from_utf8(&bytes[start..at])
                    .ok()
                    .and_then(|t| u32::from_str_radix(t, radix).ok())
                {
                    push_scalar(&mut out, value);
                    i = at + 1;
                    changed = true;
                    continue;
                }
            }
        }
        if b != b'\\' {
            out.push(b);
            i += 1;
            continue;
        }
        let Some(&next) = bytes.get(i + 1) else {
            out.push(b);
            break;
        };
        let mut scalar = None;
        let mut end = i + 2;
        match next {
            b'u' if bytes.get(i + 2) == Some(&b'{') => {
                let start = i + 3;
                let mut at = start;
                while bytes.get(at).is_some_and(u8::is_ascii_hexdigit) {
                    at += 1;
                }
                if at > start && bytes.get(at) == Some(&b'}') {
                    scalar = std::str::from_utf8(&bytes[start..at])
                        .ok()
                        .and_then(|t| u32::from_str_radix(t, 16).ok());
                    end = at + 1;
                }
            }
            b'u' => {
                if let Some((value, after)) = hex(bytes, i + 2, 4) {
                    end = after;
                    if (0xd800..0xdc00).contains(&value) && bytes[after..].starts_with(b"\\u") {
                        if let Some((low, after_low)) = hex(bytes, after + 2, 4) {
                            if (0xdc00..0xe000).contains(&low) {
                                scalar = Some(0x10000 + ((value - 0xd800) << 10) + (low - 0xdc00));
                                end = after_low;
                            }
                        }
                    }
                    if scalar.is_none() {
                        scalar = Some(value);
                    }
                }
            }
            b'U' => {
                if let Some((value, after)) = hex(bytes, i + 2, 8) {
                    scalar = Some(value);
                    end = after;
                }
            }
            b'x' => {
                if let Some((value, after)) = hex(bytes, i + 2, 2) {
                    scalar = Some(value);
                    end = after;
                }
            }
            b'0'..=b'7' => {
                // Octal, at most three digits and only two when
                // the first would carry it past a byte.
                let limit = if next <= b'3' { 3 } else { 2 };
                let mut at = i + 1;
                let mut value = 0u32;
                while at < i + 1 + limit && bytes.get(at).is_some_and(|b| matches!(b, b'0'..=b'7'))
                {
                    value = value * 8 + u32::from(bytes[at] - b'0');
                    at += 1;
                }
                scalar = Some(value);
                end = at;
            }
            b'n' => scalar = Some(10),
            b'r' => scalar = Some(13),
            b't' => scalar = Some(9),
            b'b' => scalar = Some(8),
            b'f' => scalar = Some(12),
            b'v' => scalar = Some(11),
            b'a' => scalar = Some(7),
            b'e' => scalar = Some(27),
            b'\\' | b'/' | b'"' | b'\'' | b'`' | b'?' => scalar = Some(u32::from(next)),
            b'\n' => {
                // A line continuation joins the lines it stands
                // between, which is how a string would read it.
                i += 2;
                changed = true;
                continue;
            }
            b'\r' => {
                i += if bytes.get(i + 2) == Some(&b'\n') {
                    3
                } else {
                    2
                };
                changed = true;
                continue;
            }
            _ => {}
        }
        match scalar {
            Some(value) => {
                push_scalar(&mut out, value);
                i = end;
                changed = true;
            }
            None => {
                out.push(b);
                i += 1;
            }
        }
    }
    changed.then_some(out)
}

/// The longest base64-looking run the escapes in `bytes` spell,
/// however many times they were escaped.
///
/// This is what lets the shape reader say prose without sheltering
/// anything. The guard used to decode strings only inside a source
/// the shape reader claimed, so one trailing word was the whole
/// bypass — `["<escaped>"] and then prose`, `[x, "<escaped>"]`,
/// `{"a": x, "body":"<escaped>"}` and `{data-x: "<escaped>"}` all
/// ran beside the same run in a plain document that refused, and
/// the hole recursed through stringified levels. A quoted string
/// the guard can plainly see shouldn't need a document around it
/// to get inspected, so the escapes decode wherever they stand:
/// in a prose container, a config mapping in either order, a
/// table, a fence, behind a comment or a heading, or standing
/// alone. Clean prose doesn't pay for that, because nothing here
/// refuses a shape — only a decoded run past the limit counts, and
/// ordinary text doesn't spell one however it's quoted.
///
/// Each pass decodes one level, which is also what follows a
/// stringified level without needing the level to parse. Twenty
/// four passes is far past anything a body can hold, since every
/// level at least doubles the backslashes in front of a character
/// and a thousand-character run escaped that many times wouldn't
/// fit in an argument list, let alone a body.
fn escaped_base64_run(bytes: &[u8]) -> usize {
    let mut best = 0;
    let mut current = match escape_decoded(bytes) {
        Some(decoded) => decoded,
        None => return 0,
    };
    for _ in 0..24 {
        best = best.max(longest_base64_run(&current));
        match escape_decoded(&current) {
            Some(decoded) if decoded.len() < current.len() => current = decoded,
            _ => break,
        }
    }
    best
}

/// Every base64-looking run a source holds, raw, escaped, or in
/// the wide spelling of either.
fn source_base64_run(bytes: &[u8]) -> usize {
    let mut run = longest_base64_run(bytes).max(escaped_base64_run(bytes));
    if let Some(text) = wide_text(bytes) {
        run = run
            .max(longest_base64_run(&text))
            .max(escaped_base64_run(&text));
    }
    run
}

/// The longest base64-looking run in a JSON value's strings, a
/// string holding JSON of its own included at any depth the bound
/// above allows, or `None` when a string starts like JSON and
/// doesn't parse as it, or the nesting runs past that bound.
///
/// The credential check already recursed this way while this guard
/// decoded one level, so `{"data":"{\"body\":\"<escaped>\"}"}` ran
/// through an input, a field file and an issue body alike although
/// the same escaped string one level up refused. Arrays and mixed
/// nesting answer the same way, since the walk follows the parsed
/// value rather than a shape somebody happened to try. A string
/// that isn't JSON-shaped stays the prose it is:
/// [`uninspectable_content`] decides that on the string's own
/// bytes, which is also what lets a comment, an unquoted key or a
/// wide encoding inside a string answer the way it answers at the
/// top of a source. A plain container with comments or prose around
/// it takes the walk too, since freeing `[] # no labels` shouldn't
/// shelter the stringified level in `[\"[1e999]\"] # a note` or
/// the same container closing into a sentence. Each level's
/// strings are disjoint pieces of
/// the level above and the depth is bounded, so the walk stays
/// linear in the source however the nesting branches.
fn json_string_run(value: &crate::identity::Json, depth: usize) -> Option<usize> {
    use crate::identity::Json;
    let mut strings = Vec::new();
    value.strings(&mut strings);
    let mut run = 0;
    for text in strings {
        run = run.max(longest_base64_run(text.as_bytes()));
        if uninspectable_content(text.as_bytes()) {
            return None;
        }
        if let Some(inner) = Json::parse(text.as_bytes())
            .or_else(|| crate::identity::plain_container(text.as_bytes()))
        {
            if matches!(inner, Json::Object(_) | Json::Array(_)) {
                if depth >= MAX_JSON_STRING_DEPTH {
                    return None;
                }
                run = run.max(json_string_run(&inner, depth + 1)?);
            }
        }
    }
    Some(run)
}

/// Inspect every body source. `stdin` holds the buffered stdin when a source reads it (the
/// wrapper buffers at most `max_body_bytes + 1` bytes; a longer stdin is refused before this).
pub fn evaluate(sources: &[BodySource], cfg: &Config, stdin: Option<&[u8]>) -> Verdict {
    evaluate_after(sources, cfg, stdin, 0)
}

/// [`evaluate`], with `prior` bytes of the size limit already used by an earlier check of the
/// same gh call.
fn evaluate_after(
    sources: &[BodySource],
    cfg: &Config,
    stdin: Option<&[u8]>,
    prior: u64,
) -> Verdict {
    let limit = cfg.max_body_bytes;
    struct Text {
        flag: String,
        bytes: Vec<u8>,
        json: bool,
        /// The source was longer than what was read.
        truncated: bool,
        /// The key this copy's alternates share, when it has any.
        shared: Option<String>,
        size: u64,
    }
    let mut texts: Vec<Text> = Vec::new();
    for s in sources {
        let (bytes, size) = match &s.kind {
            SourceKind::Inline(v) => (v.as_bytes().to_vec(), v.len() as u64),
            SourceKind::File(path) => match read_capped(path, limit) {
                Ok(x) => x,
                Err(e) => return Verdict::Refuse(e),
            },
            SourceKind::Stdin => match stdin {
                Some(buf) => (buf.to_vec(), buf.len() as u64),
                None => {
                    return Verdict::Refuse(format!(
                        "{} reads stdin, which was not buffered for inspection",
                        s.flag
                    ))
                }
            },
        };
        let truncated = size > bytes.len() as u64;
        let shared = s.alternates.then(|| s.key.clone()).flatten();
        texts.push(Text {
            flag: s.flag.clone(),
            bytes,
            json: s.json,
            truncated,
            shared,
            size,
        });
    }
    // Alternates under one key measure by their largest copy, for
    // the reason `BodySource::alternates` gives; everything else
    // the call sends adds up.
    let mut total: u64 = prior;
    let mut largest: std::collections::HashMap<&str, u64> = std::collections::HashMap::new();
    for Text { shared, size, .. } in &texts {
        match shared {
            Some(key) => {
                let held = largest.entry(key).or_insert(0);
                *held = (*held).max(*size);
            }
            None => total = total.saturating_add(*size),
        }
    }
    for size in largest.values() {
        total = total.saturating_add(*size);
    }
    // Report every reason, not just the first, so the author sees all that must change.
    let mut reasons = Vec::new();
    if total > limit as u64 {
        let earlier = if prior > 0 {
            format!(" (including {prior} bytes given on the command line)")
        } else {
            String::new()
        };
        reasons.push(format!(
            "write body is {total} bytes across {} source(s){earlier}, over the {limit}-byte limit",
            sources.len()
        ));
    }
    for Text {
        flag,
        bytes,
        json,
        truncated,
        ..
    } in &texts
    {
        // The escapes answer first and wherever they stand, so a
        // prose shape never stops this guard inspecting a string
        // it can plainly see.
        let mut run = source_base64_run(bytes);
        // The bytes go to the shape questions exactly as the source
        // held them. Nothing here drops a byte-order mark or reads
        // the text lossily first, because a guard that cleaned the
        // bytes up front would settle what UTF-16, a comment behind
        // a brace or an unquoted key means by accident. A truncated source already refuses
        // for its size, and the cut is this guard's own, so it
        // doesn't also claim the whole file wouldn't parse.
        if !*truncated && lone_number_out_of_range(bytes) {
            reasons.push(format!(
                "{flag} is a number outside the finite range a JSON parser can hold; \
                 send the value as text if the digits themselves are the point"
            ));
        } else if !*truncated && container_number_out_of_range(bytes) {
            reasons.push(format!(
                "{flag} holds a number outside the finite range a JSON parser can hold, \
                 in the container it opens with; send the value as a string if the \
                 digits themselves are the point"
            ));
        } else if !*truncated && uninspectable_content(bytes) {
            reasons.push(format!(
                "{flag} starts like JSON but doesn't parse as it, so gh-paced can't \
                 inspect the text inside it; send valid JSON, or plain text that \
                 doesn't open as a JSON object or array"
            ));
        } else {
            // A top-level string takes this walk too, so the JSON
            // inside it answers the way it would one level up, and
            // a plain container with comments or prose around
            // it takes it as well, because freeing the shape
            // shouldn't free the strings with it. The duplicate-aware reader,
            // since an escaped first `body` beside a small second
            // one is still data gh sends, and its strings answer at
            // any depth of JSON inside a string, as
            // `json_string_run` explains.
            let parsed = if *json
                || crate::identity::looks_like_json(bytes)
                || bytes.iter().find(|b| !matches!(b, b' ' | 0x09..=0x0d)) == Some(&b'"')
            {
                crate::identity::Json::parse(bytes)
                    .or_else(|| crate::identity::plain_container(bytes))
            } else {
                crate::identity::plain_container(bytes)
            };
            if let Some(value) = parsed {
                match json_string_run(&value, 0) {
                    Some(inner) => run = run.max(inner),
                    None if !*truncated => reasons.push(format!(
                        "{flag} holds JSON inside a string that gh-paced can't inspect \
                         to the bottom, because a level doesn't parse as JSON or the \
                         nesting runs past {MAX_JSON_STRING_DEPTH} levels; send the \
                         text itself rather than another encoding of it"
                    )),
                    None => {}
                }
            }
        }
        if run > cfg.max_base64_run {
            let at_least = if *truncated { "at least " } else { "" };
            reasons.push(format!(
                "{flag} contains a base64-looking run of {at_least}{run} characters (limit {}); \
                 never store encoded data in GitHub text",
                cfg.max_base64_run
            ));
        }
    }
    if !reasons.is_empty() {
        return Verdict::Refuse(reasons.join("; "));
    }
    Verdict::Allow {
        bytes: usize::try_from(total).unwrap_or(usize::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::classify;

    fn argv(line: &[&str]) -> Vec<String> {
        line.iter().map(|s| s.to_string()).collect()
    }

    fn sources(line: &[&str]) -> Vec<BodySource> {
        let args = argv(line);
        let c = classify(&args, &Config::default());
        body_sources(&c, &args[c.rest_start..], true)
    }

    fn kinds(line: &[&str]) -> Vec<SourceKind> {
        sources(line).into_iter().map(|s| s.kind).collect()
    }

    fn src(flag: &str, kind: SourceKind, json: bool) -> BodySource {
        BodySource {
            flag: flag.into(),
            kind,
            json,
            location: None,
            key: None,
            alternates: false,
        }
    }

    fn inline(t: &str) -> SourceKind {
        SourceKind::Inline(t.into())
    }

    fn b64ish(n: usize) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut x: u32 = 12345;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                A[((x >> 16) % 64) as usize] as char
            })
            .collect()
    }

    /// `workflow run --json` reads its inputs from stdin; the last `--json` occurrence
    /// decides, so a later `--json=false` leaves no stdin source (gh never reads stdin).
    #[test]
    fn a_later_false_json_flag_drops_the_stdin_source() {
        let wf = |extra: &[&str]| {
            let mut line = vec!["workflow", "run", "build.yml"];
            line.extend_from_slice(extra);
            kinds(&line)
        };
        assert_eq!(wf(&["--json"]), vec![SourceKind::Stdin]);
        assert_eq!(wf(&["--json=false"]), Vec::<SourceKind>::new());
        assert_eq!(
            wf(&["--json", "--json=false", "-f", "foo=bar"]),
            vec![inline("bar")]
        );
        assert_eq!(wf(&["--json=false", "--json"]), vec![SourceKind::Stdin]);
        assert_eq!(
            wf(&["--json", "--json=0", "--json=true"]),
            vec![SourceKind::Stdin]
        );
    }

    #[test]
    fn finds_body_flags_per_command() {
        let s = sources(&["pr", "comment", "1", "-b", "hello"]);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].kind, inline("hello"));
        assert_eq!(s[0].flag, "--body");
        let s = sources(&["pr", "create", "-d", "-b", "body", "-t", "title"]);
        assert_eq!(s.len(), 2, "-d is --draft (bool) in pr create: {s:?}");
        let s = sources(&["issue", "create", "--body-file", "-"]);
        assert!(s[0].is_stdin());
        let s = sources(&["pr", "comment", "1", "-RFoo/Bar", "-bx"]);
        assert_eq!(
            s,
            vec![BodySource {
                flag: "--body".into(),
                kind: inline("x"),
                json: false,
                location: None,
                key: Some("body".into()),
                alternates: false,
            }]
        );
        assert_eq!(
            kinds(&["pr", "comment", "1", "--body=inline"]),
            vec![inline("inline")]
        );
        let s = sources(&["pr", "merge", "1", "--squash", "-t", "subj", "-b", "body"]);
        assert_eq!(s.len(), 2);
        let s = sources(&[
            "issue",
            "close",
            "1",
            "-c",
            "closing note",
            "-r",
            "completed",
        ]);
        assert_eq!(s.len(), 1);
        let s = sources(&["pr", "review", "1", "-c", "-b", "note"]);
        assert_eq!(s.len(), 1, "-c is --comment (bool) in pr review: {s:?}");
        let s = sources(&[
            "release",
            "create",
            "v1",
            "-n",
            "notes",
            "-F",
            "notes.md",
            "asset.bin",
        ]);
        assert_eq!(s.len(), 2);
        let s = sources(&["gist", "create", "-d", "desc", "a.txt", "-"]);
        assert_eq!(s.len(), 3);
        assert!(s[2].is_stdin());
        // `--recover` replays a saved JSON draft: it is a body source like `--input`.
        let s = sources(&["pr", "create", "--recover", "draft.json"]);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].kind, SourceKind::File("draft.json".into()));
        assert!(s[0].json);
        // `--template` names a template; its value is not a body source.
        assert!(sources(&["issue", "create", "-T", "bug.md"]).is_empty());
    }

    /// #3381 gh-identity: the body tables carried their own arity and
    /// disagreed with the target parser wherever a flag is a boolean
    /// on one command and a value on another, so `-u` swallowed the
    /// `-b` behind it and the secret reached the audit in full. One
    /// arity source answers both readers now, which is why this walks
    /// the whole exception list rather than the two lines a review
    /// happened to prove.
    #[test]
    fn a_boolean_exception_cant_swallow_the_body_behind_it() {
        let secret = "SYNTHETIC-SECRET-VALUE";
        // `command_rest` rather than `rest_start`, because a local
        // call reports the end of its line and `alias set` still has
        // an alignment worth reading.
        let scan_of = |line: &[&str]| {
            let args = argv(line);
            let c = classify(&args, &Config::default());
            body_sources(&c, &args[crate::classify::command_rest(&args)..], true)
        };
        let has_body = |line: &[&str], value: &str| {
            scan_of(line)
                .iter()
                .any(|s| s.kind == inline(value) && s.flag != "<arg>")
        };
        for line in [
            &["secret", "set", "S", "-u", "-b", secret][..],
            &["secret", "set", "S", "-ub", secret],
            &["secret", "set", "S", "-u", "--body", secret],
            &["secret", "set", "S", "--user", "-b", secret],
            &["secret", "set", "S", "--user=true", "-b", secret],
            &["secret", "set", "S", "-u=false", "-b", secret],
            &["variable", "set", "V", "-u", "-b", secret],
        ] {
            assert!(has_body(line, secret), "{line:?}: {:?}", scan_of(line));
            let shown = redacted(line);
            assert!(
                !shown.iter().any(|a| a.contains(secret)),
                "{line:?} -> {shown:?}"
            );
            assert!(
                shown.iter().any(|a| a == "<22 bytes>"),
                "{line:?} -> {shown:?}"
            );
        }
        // The file behind `-u` is a file source again, so the wrapper
        // snapshots it instead of letting gh read it uninspected.
        let files = file_sources_of(&["secret", "set", "S", "-u", "-f", "envfile"]);
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!(files[0].kind, SourceKind::File("envfile".into()));
        assert!(files[0].location.is_some(), "{files:?}");
        // Size and base64 both refuse through the exception, as they
        // always did without it.
        let big = "word ".repeat(2400);
        let b64 = b64ish(2000);
        for value in [big.as_str(), b64.as_str()] {
            for line in [
                vec!["secret", "set", "S", "-u", "-b", value],
                vec!["repo", "edit", "--template", "-d", value],
            ] {
                assert!(
                    matches!(
                        evaluate(&scan_of(&line), &Config::default(), None),
                        Verdict::Refuse(_)
                    ),
                    "{line:?} must refuse"
                );
            }
        }
        // Every long boolean exception in the shared tables, with a
        // body flag standing where its value would have gone.
        for line in [
            &["repo", "edit", "--template", "-d", secret][..],
            &["repo", "edit", "--template=false", "-d", secret],
            &["pr", "review", "1", "--comment", "-b", secret],
            &["repo", "fork", "o/r", "--remote", "-b", secret],
            &["repo", "list", "--source", "-b", secret],
            &["project", "list", "--closed", "-b", secret],
            &["discussion", "view", "1", "--comments", "-b", secret],
            &["issue", "view", "1", "--comments", "-b", secret],
            &["pr", "view", "1", "--comments", "-b", secret],
            &["codespace", "create", "--status", "-b", secret],
            &["secret", "delete", "S", "--user", "-b", secret],
            &["secret", "list", "--user", "-b", secret],
            &["browse", "--commit", "-b", secret],
            &["alias", "set", "--shell", "-b", secret],
        ] {
            assert!(has_body(line, secret), "{line:?}: {:?}", scan_of(line));
            assert!(
                !redacted(line).iter().any(|a| a.contains(secret)),
                "{line:?} -> {:?}",
                redacted(line)
            );
        }
        // `--json` is the boolean that carries a body of its own, and
        // the field behind it still counts.
        let s = scan_of(&["workflow", "run", "build.yml", "--json", "-f", "k=v"]);
        assert!(s.iter().any(|s| s.is_stdin()), "{s:?}");
        assert!(s.iter().any(|s| s.kind == inline("v")), "{s:?}");
        // The shorthand disagreements the tables also held, a body
        // flag among them: `-n` names a label only on an edit.
        for line in [
            &["issue", "create", "-r", "-b", secret][..],
            &["pr", "reopen", "1", "-r", "-c", secret],
            &["issue", "reopen", "1", "-r", "-c", secret],
            &["repo", "edit", "-p", "-d", secret],
            &["repo", "edit", "-s", "-d", secret],
            &["repo", "edit", "-r", "-d", secret],
            &["label", "create", "bug", "-n", "-d", secret],
            &["pr", "review", "1", "-c", "-b", secret],
            &["pr", "create", "-d", "-b", secret],
        ] {
            assert!(has_body(line, secret), "{line:?}: {:?}", scan_of(line));
            assert!(
                !redacted(line).iter().any(|a| a.contains(secret)),
                "{line:?} -> {:?}",
                redacted(line)
            );
        }
        // The same names on the commands where they really do take a
        // value still take it, so an ordinary line reads as it did.
        for line in [
            &["secret", "set", "S", "-o", "org", "-b", secret][..],
            &["secret", "set", "S", "--app", "app", "-b", secret],
            &["repo", "create", "--template", "o/r", "-d", secret],
            &["repo", "create", "-p", "o/r", "-d", secret],
            &["pr", "create", "-r", "someone", "-b", secret],
            &["issue", "create", "--label", "bug", "-b", secret],
            &["issue", "close", "1", "-r", "completed", "-c", secret],
            &["label", "edit", "bug", "-n", "new", "-d", secret],
            &["workflow", "run", "build.yml", "--ref", "main", "-f", "k=v"],
            &["api", "-X", "POST", "x", "-H", "A: b", "-f", "body=v"],
            &[
                "api",
                "--template",
                "t",
                "--cache",
                "1h",
                "x",
                "-f",
                "body=v",
            ],
            &["api", "-i", "x", "-f", "body=v"],
        ] {
            let value = if line.contains(&"k=v") || line.contains(&"body=v") {
                "v"
            } else {
                secret
            };
            assert!(has_body(line, value), "{line:?}: {:?}", scan_of(line));
        }
        // A name the table doesn't list never takes the next word in
        // this scan, however the target tables read it elsewhere.
        assert!(has_body(
            &["pr", "create", "--search", "-b", secret],
            secret
        ));
        // An alias's `--input` keeps its arity, although no modelled
        // command documents it.
        let s = scan_of(&["my-alias", "--input", "req.json"]);
        assert!(
            s.iter()
                .any(|s| s.kind == SourceKind::File("req.json".into()) && s.json),
            "{s:?}"
        );
    }

    /// gh composes the gist from stdin when no files are named.
    #[test]
    fn gist_create_without_files_reads_stdin() {
        let s = sources(&["gist", "create", "-d", "desc"]);
        assert_eq!(s.len(), 2, "{s:?}");
        assert!(s[1].is_stdin());
        let s = sources(&["gist", "create"]);
        assert_eq!(s.len(), 1);
        assert!(s[0].is_stdin());
        let s = sources(&["gist", "create", "a.txt"]);
        assert_eq!(s, file_sources_of(&["gist", "create", "a.txt"]));
    }

    fn file_sources_of(line: &[&str]) -> Vec<BodySource> {
        let args = argv(line);
        let c = classify(&args, &Config::default());
        file_sources(&c, &args[c.rest_start..])
    }

    /// gh keeps the last value of a repeated scalar flag, so only that value is inspected
    /// there. A repeated `gh api` field key keeps every copy as alternates, for the reason
    /// `body_sources` gives; array fields (`key[]=`) all go either way.
    #[test]
    fn repeated_flags_last_value_wins() {
        let big = "word ".repeat(2000);
        assert_eq!(
            kinds(&["pr", "comment", "1", "--body", &big, "--body", "small"]),
            vec![inline("small")]
        );
        assert_eq!(
            kinds(&["pr", "comment", "1", "-b", &big, "--body=small"]),
            vec![inline("small")]
        );
        assert_eq!(
            kinds(&["pr", "comment", "1", "--body", "small", "-b", &big]),
            vec![inline(&big)]
        );
        // Different flags are different sources.
        assert_eq!(
            sources(&["pr", "comment", "1", "-b", "x", "--body-file", "f.md"]).len(),
            2
        );
        assert_eq!(
            kinds(&["api", "x", "-f", "body=A", "-f", "body=B"]),
            vec![inline("A"), inline("B")]
        );
        assert_eq!(
            kinds(&["api", "x", "-f", "body=A", "-F", "body=@f.md"]),
            vec![inline("A"), SourceKind::File("f.md".into())]
        );
        assert_eq!(
            kinds(&["api", "x", "-f", "a[]=1", "-f", "a[]=2"]),
            vec![inline("1"), inline("2")]
        );
        // Every file gh may read is still listed for the snapshot.
        assert_eq!(
            file_sources_of(&[
                "pr",
                "comment",
                "1",
                "--body-file",
                "a.md",
                "--body-file",
                "b.md"
            ])
            .len(),
            2
        );
    }

    /// File sources carry where their path is, so the wrapper can substitute a snapshot.
    #[test]
    fn file_sources_record_their_argument_position() {
        let loc = |line: &[&str]| -> Vec<(usize, String)> {
            file_sources_of(line)
                .into_iter()
                .map(|s| {
                    let l = s.location.expect("located");
                    (l.index, l.prefix)
                })
                .collect()
        };
        assert_eq!(
            loc(&["pr", "comment", "1", "--body-file", "a.md"]),
            vec![(2, String::new())]
        );
        assert_eq!(
            loc(&["pr", "comment", "1", "--body-file=a.md"]),
            vec![(1, "--body-file=".to_string())]
        );
        assert_eq!(
            loc(&["pr", "comment", "1", "-Fa.md"]),
            vec![(1, "-F".to_string())]
        );
        assert_eq!(
            loc(&["api", "x", "-F", "body=@a.md"]),
            vec![(2, "body=@".to_string())]
        );
        assert_eq!(
            loc(&["api", "x", "-Fbody=@a.md", "--input", "r.json"]),
            vec![(1, "-Fbody=@".to_string()), (3, String::new())]
        );
        assert_eq!(
            loc(&["gist", "create", "a.txt", "b.txt"]),
            vec![(0, String::new()), (1, String::new())]
        );
    }

    #[test]
    fn finds_api_body_sources() {
        let s = sources(&[
            "api",
            "repos/o/r/issues/1/comments",
            "-f",
            "body=hi",
            "-F",
            "n=@x.md",
            "-F",
            "m=@-",
            "-F",
            "k=3",
        ]);
        assert_eq!(s.len(), 4);
        assert_eq!(s[0].kind, inline("hi"));
        assert_eq!(s[1].kind, SourceKind::File("x.md".into()));
        assert!(s[2].is_stdin());
        assert_eq!(s[3].kind, inline("3"));
        let s = sources(&["api", "--method", "POST", "x", "--input", "req.json"]);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].flag, "--input");
        assert_eq!(s[0].kind, SourceKind::File("req.json".into()));
        assert!(s[0].json);
        let s = sources(&["api", "-H", "-f", "x", "-fbody=y"]);
        assert_eq!(s.len(), 1, "-f after -H is the header value: {s:?}");
    }

    /// An alias or extension may turn any argument into body text, so each one counts.
    #[test]
    fn alias_arguments_count_as_body_text() {
        let big = b64ish(1200);
        let s = sources(&["my-alias", "first", &big]);
        assert_eq!(s.len(), 2, "{s:?}");
        assert_eq!(s[1].kind, inline(&big));
        assert!(matches!(
            evaluate(&s, &Config::default(), None),
            Verdict::Refuse(m) if m.contains("base64")
        ));
    }

    #[test]
    fn secret_set_reads_stdin_only_when_not_a_terminal() {
        let args = argv(&["secret", "set", "NAME"]);
        let c = classify(&args, &Config::default());
        assert!(body_sources(&c, &args[2..], true).is_empty());
        assert!(body_sources(&c, &args[2..], false)[0].is_stdin());
    }

    fn refused(line: &[&str], tty: bool) -> Option<String> {
        let args = argv(line);
        let c = classify(&args, &Config::default());
        uninspectable(&c, &args[c.rest_start..], tty)
    }

    /// Bodies gh composes after the guard has run (editor, template, --fill, interactive
    /// prompt) cannot be inspected, so those forms are refused.
    #[test]
    fn uninspectable_forms_are_refused() {
        let always: &[&[&str]] = &[
            &["pr", "create", "-t", "x", "-b", "y", "--template", "t.md"],
            &["issue", "create", "-T", "bug.md"],
            &["pr", "create", "--fill"],
            &["pr", "create", "-f"],
            &["pr", "create", "--fill-first"],
            &["pr", "create", "--fill-verbose"],
            &["issue", "create", "-t", "x", "-e"],
            &["pr", "create", "--editor"],
            &["pr", "comment", "1", "-e"],
            &["issue", "comment", "1", "--editor"],
            &["gist", "edit", "abc"],
            &["gist", "edit", "abc", "file.txt"],
            &["gist", "edit", "abc", "src.txt", "--add", "name.txt"],
        ];
        for line in always {
            assert!(refused(line, false).is_some(), "not refused: {line:?}");
            assert!(refused(line, true).is_some(), "not refused (tty): {line:?}");
        }
        let prompts: &[&[&str]] = &[
            &["pr", "create", "-t", "title"],
            &["pr", "create"],
            &["pr", "comment", "1"],
            &["issue", "comment", "1", "--edit-last"],
            &["pr", "review", "1"],
            &["pr", "edit", "1"],
            &["issue", "edit", "1", "-R", "o/r"],
            &["release", "create", "v1"],
            &["release", "create", "v1", "-t", "title"],
        ];
        for line in prompts {
            assert!(refused(line, true).is_some(), "not refused (tty): {line:?}");
            assert!(
                refused(line, false).is_none(),
                "refused without a tty: {line:?}"
            );
        }
        // These prompt on a terminal too, but the only text they compose comes from the
        // editor, which gh opens through the editor guard (`crate::editor`; tested end to end in
        // tests/cli.rs), so they run.
        let editor_guarded: &[&[&str]] = &[
            &["issue", "create"],
            &["issue", "create", "-t", "title"],
            &["pr", "merge", "1"],
            &["pr", "merge", "1", "--auto", "-d"],
        ];
        for line in editor_guarded {
            assert!(refused(line, true).is_none(), "refused (tty): {line:?}");
            assert!(refused(line, false).is_none(), "refused: {line:?}");
        }
        let fine: &[&[&str]] = &[
            &["pr", "create", "-t", "x", "-b", "y"],
            &["pr", "create", "-t", "x", "--body-file", "b.md"],
            &["pr", "create", "--web"],
            &["pr", "create", "--recover", "d.json"],
            &["issue", "create", "-t", "x", "-F", "b.md"],
            &["pr", "comment", "1", "-b", "x"],
            &["pr", "comment", "1", "--edit-last", "-b", "x"],
            &["pr", "comment", "1", "--delete-last"],
            &["pr", "review", "1", "-a"],
            &["pr", "review", "1", "-c", "-b", "x"],
            &["pr", "edit", "1", "--add-label", "x"],
            &["pr", "merge", "1", "--squash"],
            &["pr", "merge", "1", "-r"],
            &["pr", "merge", "1", "--disable-auto"],
            &["release", "create", "v1", "--generate-notes"],
            &["release", "create", "v1", "-n", "notes"],
            &["release", "create", "v1", "-F", "n.md"],
            &["gist", "edit", "abc", "--add", "new.txt"],
            &["gist", "edit", "abc", "-a", "new.txt"],
            &["gist", "edit", "abc", "--remove", "old.txt"],
            &["gist", "edit", "abc", "-r", "old.txt"],
            &["issue", "close", "1"],
            &["label", "create", "bug"],
        ];
        for line in fine {
            assert!(refused(line, true).is_none(), "refused: {line:?}");
            assert!(refused(line, false).is_none(), "refused: {line:?}");
        }
    }

    /// Boolean flags count for their effective value: the last occurrence wins and `=false`
    /// turns a flag off, so `--web=false` earns no exemption and `--editor=false` no refusal.
    #[test]
    fn uninspectable_reads_boolean_values() {
        // Off: no exemption from the prompt rule on a terminal.
        for line in [
            &["issue", "comment", "1", "--web=false"][..],
            &["pr", "comment", "1", "-w=0"],
            &["pr", "comment", "1", "--web", "--web=false"],
            &["pr", "create", "-t", "x", "--web=False"],
            &["pr", "comment", "1", "--delete-last=f"],
            &["pr", "review", "1", "--approve=false"],
            &["pr", "review", "1", "-a=0"],
            // (`pr merge` has no prompt rule any more: the editor guard checks its commit
            // message. These keep the `--flag=false` and `-x=F` spellings covered.)
            &["pr", "review", "1", "--comment=false"],
            &["pr", "review", "1", "-c=F"],
            &["pr", "edit", "1", "--web=false"],
            &["release", "create", "v1", "--generate-notes=false"],
            // A value gh cannot parse never earns an exemption.
            &["pr", "comment", "1", "--web=yes"],
        ] {
            assert!(refused(line, true).is_some(), "not refused (tty): {line:?}");
        }
        // Off: no refusal for a form that would otherwise compose the body later.
        for line in [
            &["pr", "create", "-t", "x", "-b", "y", "--editor=false"][..],
            &["pr", "create", "-t", "x", "-b", "y", "-e=0"],
            &["pr", "create", "-t", "x", "-b", "y", "--fill=false"],
            &["pr", "create", "-t", "x", "-b", "y", "-f=false"],
            &[
                "pr",
                "create",
                "-t",
                "x",
                "-b",
                "y",
                "--fill",
                "--fill=false",
            ],
            &["pr", "create", "-t", "x", "-b", "y", "--fill-first=0"],
            &["pr", "comment", "1", "-b", "x", "--editor=false"],
            &[
                "release",
                "create",
                "v1",
                "-n",
                "x",
                "--notes-from-tag=false",
            ],
            &["pr", "comment", "1", "--web=false", "--web"],
        ] {
            assert!(refused(line, true).is_none(), "refused (tty): {line:?}");
            assert!(refused(line, false).is_none(), "refused: {line:?}");
        }
        // On, or unparseable: refused.
        for line in [
            &[
                "pr",
                "create",
                "-t",
                "x",
                "-b",
                "y",
                "--fill=false",
                "--fill",
            ][..],
            &["pr", "create", "-t", "x", "-b", "y", "--fill=maybe"],
            &["pr", "create", "-t", "x", "-b", "y", "--editor=1"],
            &["pr", "create", "-t", "x", "-b", "y", "-e=T"],
        ] {
            assert!(refused(line, false).is_some(), "not refused: {line:?}");
        }
    }

    /// gh fills `--notes-from-tag` notes from a tag annotation or commit message after the guard
    /// has run, so the form is refused (`GH_PACED_ALLOW_LARGE_BODY=1` skips the whole guard).
    #[test]
    fn notes_from_tag_is_refused() {
        for line in [
            &["release", "create", "v1", "--notes-from-tag"][..],
            &["release", "create", "v1", "-n", "x", "--notes-from-tag"],
            &[
                "release",
                "create",
                "v1",
                "--notes-from-tag=true",
                "--generate-notes",
            ],
            &["release", "edit", "v1", "--notes-from-tag"],
        ] {
            let why = refused(line, false).unwrap_or_default();
            assert!(why.contains("--notes-from-tag"), "{line:?}: {why:?}");
            assert!(refused(line, true).is_some(), "{line:?}");
        }
    }

    /// An alias can hand any argument, flag-shaped or not, to a body flag in its expansion, so
    /// every argument of an alias or extension is inspected as text.
    #[test]
    fn alias_flag_shaped_arguments_are_inspected() {
        let big = "word ".repeat(2000);
        let payload = format!("--payload={big}");
        for line in [
            &["my-alias", payload.as_str()][..],
            &["my-alias", "--repo", big.as_str()],
            &["my-alias", "-R", big.as_str()],
            &["my-alias", "--", big.as_str()],
        ] {
            let s = sources(line);
            assert!(
                matches!(
                    evaluate(&s, &Config::default(), None),
                    Verdict::Refuse(ref m) if m.contains("over the 8192-byte limit")
                ),
                "{line:?}: {s:?}"
            );
        }
        let enc = format!("--x={}", b64ish(1200));
        let s = sources(&["my-alias", &enc]);
        assert!(matches!(
            evaluate(&s, &Config::default(), None),
            Verdict::Refuse(m) if m.contains("base64")
        ));
        // gh's last-wins rule does not apply to an alias's arguments: every occurrence counts.
        let body = format!("--body={big}");
        for line in [
            &["my-alias", body.as_str(), "--body=small"][..],
            &["my-alias", "-b", big.as_str(), "-b", "small"],
        ] {
            let s = sources(line);
            assert!(
                matches!(
                    evaluate(&s, &Config::default(), None),
                    Verdict::Refuse(ref m) if m.contains("over the 8192-byte limit")
                ),
                "{line:?}: {s:?}"
            );
        }
        // A known command keeps gh's last-wins rule.
        let s = sources(&["issue", "comment", "1", body.as_str(), "--body=small"]);
        assert!(matches!(
            evaluate(&s, &Config::default(), None),
            Verdict::Allow { .. }
        ));
        // A small alias call is still allowed.
        let s = sources(&["my-alias", "--flag=small", "-x", "words"]);
        assert!(matches!(
            evaluate(&s, &Config::default(), None),
            Verdict::Allow { .. }
        ));
    }

    #[test]
    fn opaque_commands_beneath_known_families_are_inspected_and_redacted() {
        let big = "word ".repeat(2000);
        let body = format!("--body={big}");
        // `extension exec` and an alias beneath a group (`issue publish`) hand every argument to
        // code gh-paced cannot see, so gh's last-wins rule does not apply to them either.
        for line in [
            &["extension", "exec", "my-ext", body.as_str(), "--body=small"][..],
            &["issue", "publish", body.as_str(), "--body=small"],
            &["issue", "publish", "-b", big.as_str(), "-b", "small"],
            &["issue", "publish", big.as_str()],
            &["config", "publish", big.as_str()],
        ] {
            let s = sources(line);
            assert!(
                matches!(
                    evaluate(&s, &Config::default(), None),
                    Verdict::Refuse(ref m) if m.contains("over the 8192-byte limit")
                ),
                "{line:?}: {s:?}"
            );
        }
        // Positional text is redacted in the audit, not copied into it.
        assert_eq!(
            redacted(&["extension", "exec", "my-ext", "BODY_CANARY", "--token=T"]),
            argv(&["extension", "exec", "<arg>", "<arg>", "--token"])
        );
        assert_eq!(
            redacted(&["issue", "publish", "BODY_CANARY", "-b", "SECRET"]),
            argv(&["issue", "publish", "<arg>", "-b", "<arg>"])
        );
    }

    fn redacted(line: &[&str]) -> Vec<String> {
        // The whole-line redactor itself: a helper that copies the
        // prefix can't catch a secret standing in it.
        let args = argv(line);
        let c = classify(&args, &Config::default());
        redacted_line(&c, &args)
    }

    #[test]
    fn redaction_drops_bodies_headers_and_endpoint_queries() {
        assert_eq!(
            redacted(&["pr", "comment", "1", "-b", "secret words", "-R", "o/r"]),
            argv(&["pr", "comment", "1", "-b", "<12 bytes>", "-R", "o/r"])
        );
        assert_eq!(
            redacted(&["api", "x", "-H", "Authorization: token SECRET"]),
            argv(&["api", "x", "-H", "<redacted>"])
        );
        let r = redacted(&[
            "api",
            "https://user:pw@api.github.com/repos/o/r/issues?access_token=github_pat_CANARY#frag",
        ]);
        assert_eq!(r, argv(&["api", "repos/o/r/issues"]));
        let r = redacted(&["api", "repos/o/r/issues?access_token=github_pat_CANARY"]);
        assert_eq!(r, argv(&["api", "repos/o/r/issues"]));
        // A header loses its name too, and a field key stands only when
        // it looks like one: both were caller text beside a value the
        // record had carefully dropped.
        for line in [
            &["api", "x", "-H", "CANARY-X: x"][..],
            &["api", "x", "-H", "Accept: application/json"],
            &["api", "repos/o/r", "-f", "CANARY-X=value"],
            &["api", "repos/o/r", "-f", "=CANARY-X"],
            &["api", "repos/o/r", "-F", "CANARY-X=@file.md"],
            &[
                "api",
                "repos/o/r",
                "--template",
                "Authorization: Bearer CANARY-X",
            ],
            &["api", "repos/o/r", "--jq", "token=CANARY-X"],
            &["pr", "view", "https:user:CANARY-X@tenant/o/r/pull/1"],
            &["pr", "view", "1", "--repo=user:CANARY-X@tenant.ghe.com/o/r"],
            &[
                "pr",
                "view",
                "https://github.com/o/r/pull/1,https://user:CANARY-X@tenant/o/r/pull/2",
            ],
            &["search", "issues", "https:user:CANARY-X@tenant/o/r"],
            &["pr", "comment", "1", "-PLANTEDbsecret"],
            &["pr", "view", "-PLANTED=x"],
            &["user:PLANTED@tenant", "x"],
        ] {
            let r = redacted(line);
            assert!(
                !r.iter()
                    .any(|a| a.contains("CANARY-X") || a.contains("PLANTED")),
                "{line:?} -> {r:?}"
            );
        }
        assert_eq!(
            redacted(&["api", "x", "-H", "Accept: application/json"]),
            argv(&["api", "x", "-H", "<redacted>"])
        );
        let r = redacted(&["api", "repos/o/r", "-f", "default_branch=main"]);
        assert!(r.iter().any(|a| a == "default_branch=<4 bytes>"), "{r:?}");
    }

    /// A flag the parser does not know may take a value, and the value may be a credential.
    #[test]
    fn unknown_flag_values_are_redacted() {
        assert_eq!(
            redacted(&["api", "repos/o/r", "--token=CANARY"]),
            argv(&["api", "<arg>", "--token"])
        );
        assert_eq!(
            redacted(&["api", "--token", "CANARY", "repos/o/r"]),
            argv(&["api", "--token", "<arg>", "<arg>"])
        );
        assert_eq!(
            redacted(&["api", "-ZCANARY", "repos/o/r"]),
            argv(&["api", "-Z", "<arg>"])
        );
        for line in [
            &["pr", "comment", "1", "-b", "x", "--tokn=CANARY"][..],
            &["pr", "comment", "1", "--tokn", "CANARY"],
            &["pr", "comment", "1", "-tCANARY"],
            &["pr", "comment", "1", "-t=CANARY"],
            &["pr", "view", "1", "--tokn=CANARY"],
        ] {
            let r = redacted(line);
            assert!(!r.iter().any(|a| a.contains("CANARY")), "{line:?} -> {r:?}");
        }
        // Boolean literals and known value flags are kept.
        assert_eq!(
            redacted(&["pr", "comment", "1", "--web=false", "-R", "o/r", "-b", "x"]),
            argv(&[
                "pr",
                "comment",
                "1",
                "--web=false",
                "-R",
                "o/r",
                "-b",
                "<1 bytes>"
            ])
        );
    }

    /// An alias or extension keeps only its name and its flag names.
    #[test]
    fn unknown_commands_keep_only_flag_names() {
        let args = argv(&[
            "my-alias",
            "SECRET_WORDS",
            "-b",
            "BODY_CANARY",
            "--token=TOKEN_CANARY",
            "-xVALUE_CANARY",
            "--",
            "tail",
        ]);
        let c = classify(&args, &Config::default());
        assert_eq!(c.command, "my-alias");
        assert_eq!(c.rest_start, 1);
        let r = redacted(&args.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(
            r,
            argv(&["my-alias", "<arg>", "-b", "<arg>", "--token", "-x", "--", "<arg>"])
        );
        // An unrecognised flag before any command word.
        let r = redacted(&["--weird", "SECRET"]);
        assert_eq!(r, argv(&["--weird", "<arg>"]));
    }

    /// The prefix before the rest goes through the same redactor as the
    /// rest, so a leading repository or a help value can't reach a
    /// record the body scan carefully cleaned.
    #[test]
    fn the_lead_prefix_is_redacted_like_the_rest() {
        for line in [
            &[
                "--repo=https://user:CANARY-X@tenant.ghe.com/o/r",
                "pr",
                "view",
                "1",
            ][..],
            &[
                "--repo",
                "https://user:CANARY-X@tenant.ghe.com/o/r",
                "pr",
                "view",
                "1",
            ],
            &[
                "-Rhttps://user:CANARY-X@tenant.ghe.com/o/r",
                "pr",
                "view",
                "1",
            ],
            &[
                "-R",
                "https://user:CANARY-X@tenant.ghe.com/o/r",
                "pr",
                "view",
                "1",
            ],
            &[
                "pr",
                "--repo=https://user:CANARY-X@tenant.ghe.com/o/r",
                "view",
                "1",
            ],
            &["--help=CANARY-X", "auth", "switch"],
            &["--version=CANARY-X"],
            &[
                "pr",
                "view",
                "1",
                "-Rhttps://user:CANARY-X@tenant.ghe.com/o/r",
            ],
            &["auth", "git-credential", "CANARY-X"],
            &["auth", "git-credential", "--", "get", "CANARY-X"],
        ] {
            let r = redacted(line);
            assert!(
                !r.iter().any(|a| a.contains("CANARY-X")),
                "{line:?} -> {r:?}"
            );
        }
        // The target itself survives, and a boolean literal with it.
        assert_eq!(
            redacted(&[
                "--help=false",
                "--repo=https://user:pw@tenant.ghe.com/o/r",
                "pr",
                "view",
                "1"
            ]),
            argv(&[
                "--help=false",
                "--repo=https://tenant.ghe.com/o/r",
                "pr",
                "view",
                "1"
            ])
        );
    }

    #[test]
    fn a_string_slice_reads_as_csv() {
        let fields = |v: &str| parse_string_slice(v).unwrap();
        assert_eq!(fields(""), Vec::<String>::new());
        assert_eq!(fields("1,2"), ["1", "2"]);
        assert_eq!(
            fields("\"https://github.com/o/r/issues/1\""),
            ["https://github.com/o/r/issues/1"]
        );
        assert_eq!(
            fields("200,\"https://tenant.ghe.com/o/r/issues/1\"").len(),
            2
        );
        assert_eq!(fields("\"a,b\",c"), ["a,b", "c"]);
        assert_eq!(fields("\"a\"\"b\""), ["a\"b"]);
        assert_eq!(fields("1,"), ["1", ""]);
        assert_eq!(fields(" a ,b"), [" a ", "b"]);
        for bad in ["\"unterminated", "a\"b", "\"a\"b", "\"a\" b", "a\nb", "\"a"] {
            assert!(parse_string_slice(bad).is_err(), "{bad:?}");
        }
    }

    /// A flag nobody documents is reported by name alone, because
    /// nothing after it has a settled alignment to judge. The letters
    /// gh uses somewhere stay ordinary.
    #[test]
    fn an_unknown_flag_records_only_its_name() {
        let args = argv(&["pr", "view"]);
        let c = classify(&args, &Config::default());
        for (rest, shown) in [
            (&["-z", "x"][..], "-z"),
            (&["-z=https://tenant.ghe.com/o/r"][..], "-z"),
            (&["-zhttps://tenant.ghe.com/o/r"][..], "-z"),
            (&["-zCANARY-X", "1"][..], "-z"),
            (&["-wz", "1"][..], "-z"),
            (&["--newflag=https://tenant.ghe.com/o/r"][..], "--newflag"),
            // The alignment the old fallback couldn't cover: a future
            // value flag would eat `--json` and leave the URL standing.
            (
                &["--newflag", "--json", "https://tenant.ghe.com/o/r/pull/1"][..],
                "--newflag",
            ),
            (&["--newflag=CANARY-X", "1"][..], "--newflag"),
            // Only the first one, and only in a shape a flag has.
            (&["--newflag", "--otherflag", "-z"][..], "--newflag"),
            (&["-z", "--newflag"][..], "-z"),
            (&["--PLANTED=x"][..], "--<flag>"),
            (&["-\u{e9}", "x"][..], "-<flag>"),
            (&["-=x"][..], "-<flag>"),
        ] {
            let parsed = target_args(&c, &argv(rest));
            assert_eq!(parsed.unknown_flag.as_deref(), Some(shown), "{rest:?}");
            assert!(!shown.contains("CANARY"), "{rest:?}");
        }
        for rest in [
            &["-w", "1"][..],
            &["-c", "1"],
            &["--web", "1"],
            &["-h=false", "1"],
            &["--json", "title", "1"],
            // After a real `--` these are arguments, not flags.
            &["--", "--bogus", "-z"],
        ] {
            assert_eq!(target_args(&c, &argv(rest)).unknown_flag, None, "{rest:?}");
        }
    }

    /// An organization's secret or variable names the repositories it
    /// reaches, so `--repos` is a target in every spelling rather than
    /// text the tables happened to know.
    #[test]
    fn repos_is_a_repository_target() {
        for command in [&["secret", "set"][..], &["variable", "set"]] {
            let args = argv(command);
            let c = classify(&args, &Config::default());
            for rest in [
                &["NAME", "--repos", "o/ok,tenant.ghe.com/o/r"][..],
                &["NAME", "--repos=\"o/ok\",\"https://tenant.ghe.com/o/r\""],
                &["NAME", "-r", "tenant.ghe.com/o/r"],
                &["NAME", "-rtenant.ghe.com/o/r"],
                &["NAME", "-r=tenant.ghe.com/o/r"],
            ] {
                let parsed = target_args(&c, &argv(rest));
                assert_eq!(parsed.repos.len(), 1, "{command:?} {rest:?}");
                assert_eq!(parsed.repos[0].0, "repos", "{command:?} {rest:?}");
                assert!(parsed.repos[0].1.contains("tenant.ghe.com"), "{rest:?}");
                assert_eq!(parsed.unknown_flag, None, "{rest:?}");
            }
            let parsed = target_args(
                &c,
                &argv(&["NAME", "--repos", "a/b", "--repos", "tenant.ghe.com/o/r"]),
            );
            assert_eq!(parsed.repos.len(), 2, "{command:?}");
            // A body that merely mentions a tenant stays text.
            let parsed = target_args(&c, &argv(&["NAME", "--body", "tenant.ghe.com/o/r"]));
            assert!(parsed.repos.is_empty(), "{command:?}");
        }
        assert!(is_slice_flag("repos"));
        assert!(!is_slice_flag("repo"));
        // `-r` is a reviewer elsewhere, not a repository.
        let args = argv(&["pr", "create"]);
        let c = classify(&args, &Config::default());
        assert!(target_args(&c, &argv(&["-r", "someone"])).repos.is_empty());
    }

    /// A known target flag standing on another command was known enough
    /// to run and not known enough to judge, because the unknown-flag
    /// refusal answers by name while these tables answered by command.
    /// Every unambiguous name is captured on every modelled command now,
    /// a search included, while `--template` and `--source` keep their
    /// scope and the shorthands keep theirs.
    #[test]
    fn an_unambiguous_target_flag_is_captured_wherever_it_stands() {
        for command in [
            &["pr", "view"][..],
            &["search", "issues"],
            &["release", "view"],
            &["codespace", "list"],
        ] {
            let c = classify(&argv(command), &Config::default());
            for flag in TARGET_URL_FLAGS {
                for rest in [
                    vec![format!("--{flag}"), "https://tenant.ghe.com/o/r".into()],
                    vec![format!("--{flag}=https://tenant.ghe.com/o/r")],
                ] {
                    let parsed = target_args(&c, &rest);
                    assert_eq!(
                        parsed.urls.len(),
                        1,
                        "{command:?} {rest:?} captured {:?}",
                        parsed.urls
                    );
                    assert_eq!(parsed.urls[0].0, *flag, "{command:?}");
                    assert_eq!(parsed.unknown_flag, None, "{command:?} {rest:?}");
                    assert!(parsed.positionals.is_empty(), "{command:?} {rest:?}");
                }
            }
            for flag in TARGET_REPO_FLAGS {
                let parsed = target_args(&c, &argv(&[&format!("--{flag}"), "tenant.ghe.com/o/r"]));
                assert_eq!(parsed.repos.len(), 1, "{command:?} --{flag}");
                assert_eq!(parsed.repos[0].0, *flag, "{command:?}");
            }
            for flag in NAMED_TARGET_FLAGS {
                let parsed = target_args(&c, &argv(&[&format!("--{flag}=tenant.ghe.com")]));
                assert_eq!(parsed.named.len(), 1, "{command:?} --{flag}");
                assert_eq!(parsed.named[0].0, *flag, "{command:?}");
            }
            // A Go template and a local path share these names, so they
            // aren't targets here, and neither is a text flag holding a
            // URL. The value is still consumed, which is what keeps it
            // out of the positionals.
            for rest in [
                &["--template", "https://tenant.ghe.com/o/r"][..],
                &["--source", "tenant.ghe.com/o/r"],
                &["--body", "--url=https://tenant.ghe.com/o/r"],
            ] {
                let parsed = target_args(&c, &argv(rest));
                assert!(
                    parsed.urls.is_empty() && parsed.repos.is_empty() && parsed.named.is_empty(),
                    "{command:?} {rest:?}"
                );
                assert!(parsed.positionals.is_empty(), "{command:?} {rest:?}");
            }
            // After a real `--` a target flag is an argument, as a search
            // query spelling one has to stay.
            let parsed = target_args(&c, &argv(&["--", "--hostname=tenant.ghe.com"]));
            assert!(parsed.named.is_empty(), "{command:?}");
        }
        // The scoped pair still answers where gh means a repository,
        // shorthands included, and nowhere else.
        let c = classify(&argv(&["repo", "create"]), &Config::default());
        assert_eq!(
            target_args(&c, &argv(&["--template", "tenant.ghe.com/o/r"]))
                .repos
                .len(),
            1
        );
        assert_eq!(
            target_args(&c, &argv(&["-p", "tenant.ghe.com/o/r"]))
                .repos
                .len(),
            1
        );
        assert!(target_args(&c, &argv(&["--source", "/tmp/local"]))
            .repos
            .is_empty());
        let c = classify(&argv(&["repo", "sync"]), &Config::default());
        assert_eq!(
            target_args(&c, &argv(&["--source", "tenant.ghe.com/o/r"]))
                .repos
                .len(),
            1
        );
        // `-r` stays a reviewer, a reason and a ref outside a secret or
        // a variable, however repository-shaped its value looks.
        for command in [
            &["pr", "create"][..],
            &["issue", "close"],
            &["workflow", "run"],
        ] {
            let c = classify(&argv(command), &Config::default());
            assert!(
                target_args(&c, &argv(&["-r", "tenant.ghe.com/o/r"]))
                    .repos
                    .is_empty(),
                "{command:?}"
            );
        }
    }

    /// A documented boolean missing from the table refuses a legitimate
    /// line, and it mustn't swallow the word after it either.
    #[test]
    fn an_autolink_boolean_is_known() {
        let c = classify(&argv(&["repo", "autolink", "create"]), &Config::default());
        for rest in [
            &[
                "TICKET-",
                "https://tracker.example.invalid/<num>",
                "--is-alphanumeric",
            ][..],
            &[
                "--is-alphanumeric",
                "TICKET-",
                "https://tracker.example.invalid/<num>",
            ],
            &["--is-alphanumeric=false", "TICKET-"],
            &["--numeric", "TICKET-"],
        ] {
            let parsed = target_args(&c, &argv(rest));
            assert_eq!(parsed.unknown_flag, None, "{rest:?}");
            assert!(
                parsed.positionals.iter().any(|p| p == "TICKET-"),
                "{rest:?}: {:?}",
                parsed.positionals
            );
        }
    }

    /// The local commands' documented flags are named, because an
    /// unknown name now refuses the line: `completion --shell bash`
    /// mustn't become a refusal for a table's omission, and the same
    /// name is a boolean on `alias set`.
    #[test]
    fn local_flags_are_known_in_their_own_arity() {
        let args = argv(&["completion"]);
        let c = classify(&args, &Config::default());
        for rest in [
            &["--shell", "bash"][..],
            &["--shell=bash"],
            &["-s", "bash"],
            &["-sbash"],
            &["--no-descriptions"],
            &["bash", "--no-descriptions"],
        ] {
            let parsed = target_args(&c, &argv(rest));
            assert_eq!(parsed.unknown_flag, None, "{rest:?}");
        }
        assert!(target_args(&c, &argv(&["--shell", "bash"]))
            .positionals
            .is_empty());
        assert!(target_args(&c, &argv(&["-s", "bash"]))
            .positionals
            .is_empty());
        let args = argv(&["alias", "set"]);
        let c = classify(&args, &Config::default());
        let parsed = target_args(&c, &argv(&["--shell", "co", "pr checkout"]));
        assert_eq!(parsed.unknown_flag, None);
        assert_eq!(parsed.positionals, argv(&["co", "pr checkout"]));
        for (command, rest) in [
            (&["alias", "import"][..], &["--clobber", "aliases.yml"][..]),
            (&["alias", "delete"], &["--all"]),
            (&["alias", "list"], &[]),
        ] {
            let args = argv(command);
            let c = classify(&args, &Config::default());
            assert_eq!(
                target_args(&c, &argv(rest)).unknown_flag,
                None,
                "{command:?}"
            );
        }
    }

    #[test]
    fn base64_detection() {
        // Ordinary words are short runs ("prose", "words").
        assert_eq!(longest_base64_run(b"plain prose with words."), 5);
        let blob = b64ish(1500);
        assert_eq!(longest_base64_run(blob.as_bytes()), 1500);
        // Wrapped at 76 columns, inside a fenced block, the lines still count together.
        let wrapped: String = blob
            .as_bytes()
            .chunks(76)
            .map(|c| format!("  {}\n", String::from_utf8_lossy(c)))
            .collect();
        let text = format!("Here is data:\n```\n{wrapped}```\n");
        assert_eq!(longest_base64_run(text.as_bytes()), 1500);
        // Canonical base64 with no digits ("abc" repeated, zero bytes, and `i\xa6\x9a` repeated,
        // which encodes to lower-case letters only) still counts, both as one run and wrapped.
        for unit in ["YWJj", "AAAA", "aaaa"] {
            let enc = unit.repeat(300);
            assert_eq!(longest_base64_run(enc.as_bytes()), 1200, "{unit}");
            let wrapped: String = enc
                .as_bytes()
                .chunks(76)
                .map(|c| format!("{}\n", String::from_utf8_lossy(c)))
                .collect();
            assert_eq!(
                longest_base64_run(wrapped.as_bytes()),
                1200,
                "{unit} wrapped"
            );
        }
        // One unbroken run counts whatever its alphabet: a long hex dump and a long ruler too.
        let hex = "0123456789abcdef".repeat(100);
        assert_eq!(longest_base64_run(hex.as_bytes()), 1600);
        assert_eq!(longest_base64_run("-".repeat(2000).as_bytes()), 2000);
        // A list of bare lower-case commit SHAs, one per line, is a block too: hex is an
        // encoding, and the detector cannot tell digests from data. 40 lines of 40 = 1600.
        let shas: String = (0..40)
            .map(|i| format!("{:040x}\n", 0x1234_5678_9abc_u64 * (i + 1)))
            .collect();
        assert_eq!(longest_base64_run(shas.as_bytes()), 1600);
        // The same SHAs with a subject on each line are prose, not a block.
        let log: String = (0..40)
            .map(|i| format!("{:040x} fix the thing\n", 0x1234_5678_9abc_u64 * (i + 1)))
            .collect();
        assert_eq!(longest_base64_run(log.as_bytes()), 40);
        // Short lines of one width are an encoding wrapped at a narrow column: they form a block
        // (this was 10 before the equal-width rule; the guard now refuses it).
        let short: String = (0..200).map(|_| "abcdefghij\n").collect();
        assert_eq!(longest_base64_run(short.as_bytes()), 2000);
        // Canonical base64 wrapped at 16 and at 8 columns, with a shorter last line, counts in full.
        for cols in [16, 8] {
            let enc = format!("{}YWI=", "YWJj".repeat(300));
            let wrapped: String = enc
                .as_bytes()
                .chunks(cols)
                .map(|c| format!("{}\r\n", String::from_utf8_lossy(c)))
                .collect();
            assert_eq!(
                longest_base64_run(wrapped.as_bytes()),
                1204,
                "{cols} columns"
            );
        }
        // A list of identifiers of differing widths, one per line, is not an encoding.
        let names: String = (0..200)
            .map(|i| format!("test_case_{}\n", "x".repeat(i % 7)))
            .collect();
        assert!(longest_base64_run(names.as_bytes()) < 100, "{names}");
        // The list sizes the user guide quotes: 7-character short SHAs and 4-digit numbers, one
        // per line, cross the default 1,000 at 143 and at 251 lines.
        let shas = |n: u64| -> String {
            (0..n)
                .map(|i| format!("{:07x}\n", 0xa1_b2c3 + i * 977))
                .collect()
        };
        assert_eq!(longest_base64_run(shas(142).as_bytes()), 994);
        assert_eq!(longest_base64_run(shas(143).as_bytes()), 1001);
        let numbers =
            |n: u64| -> String { (0..n).map(|i| format!("{}\n", 1000 + i * 7)).collect() };
        assert_eq!(longest_base64_run(numbers(250).as_bytes()), 1000);
        assert_eq!(longest_base64_run(numbers(251).as_bytes()), 1004);
    }

    /// Canonical base64 wrapped at alternating narrow widths (16, 12, 16, ...) is one encoded
    /// block, not a list of short identifiers, and the guard refuses it.
    #[test]
    fn varying_narrow_wrapping_is_detected() {
        let enc = "YWJj".repeat(300);
        for eol in ["\n", "\r\n"] {
            let mut wrapped = String::new();
            let mut rest = enc.as_str();
            let mut wide = true;
            while !rest.is_empty() {
                let (line, tail) = rest.split_at(rest.len().min(if wide { 16 } else { 12 }));
                wrapped.push_str(line);
                wrapped.push_str(eol);
                rest = tail;
                wide = !wide;
            }
            assert_eq!(longest_base64_run(wrapped.as_bytes()), 1200, "{eol:?}");
            let body = vec![src("-b", inline(&wrapped), false)];
            assert!(
                matches!(evaluate(&body, &Config::default(), None), Verdict::Refuse(m) if m.contains("base64")),
                "{eol:?}"
            );
        }
        // Single-case standard base64 wrapped the same way: 900 zero bytes are 1,200 `A`s, 900
        // 0xFF bytes 1,200 `/`s, and mostly-zero data is upper case with a few digits.
        let zeros = "A".repeat(1200);
        let ones = "/".repeat(1200);
        let sparse = "AAAAAAAAAAAAAAE0".repeat(75);
        for enc in [&zeros, &ones, &sparse] {
            let mut wrapped = String::new();
            let mut rest = enc.as_str();
            let mut wide = true;
            while !rest.is_empty() {
                let (line, tail) = rest.split_at(rest.len().min(if wide { 16 } else { 12 }));
                wrapped.push_str(line);
                wrapped.push('\n');
                rest = tail;
                wide = !wide;
            }
            assert_eq!(longest_base64_run(wrapped.as_bytes()), 1200, "{enc}");
        }
        // Lower-case words and identifiers of varying widths, one per line, are not a block.
        let words: String = (0..300)
            .map(|i| format!("{}\n", ["alpha", "beta_2", "gamma-ray", "delta"][i % 4]))
            .collect();
        assert!(longest_base64_run(words.as_bytes()) < 20, "{words}");
        // Mixed-case prose keeps its spaces, so it is not a block either.
        let prose: String = (0..300).map(|_| "Fix The Thing\n").collect();
        assert!(longest_base64_run(prose.as_bytes()) < 20);
    }

    #[test]
    fn editor_text_shares_the_allowance_with_the_arguments() {
        let dir = std::env::temp_dir().join(format!("gh-paced-composed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("body.md");
        std::fs::write(&file, "word ".repeat(1638)).unwrap();
        let paths = vec![file.display().to_string()];
        let cfg = Config::default();
        // 8,190 bytes pass on their own, but not after a 200-byte title.
        assert_eq!(
            check_composed_files(&paths, &cfg, 0),
            Verdict::Allow { bytes: 8190 }
        );
        match check_composed_files(&paths, &cfg, 200) {
            Verdict::Refuse(r) => assert!(
                r.contains("write body is 8390 bytes across 1 source(s) (including 200 bytes given on the command line)"),
                "{r}"
            ),
            v => panic!("{v:?}"),
        }
        // Two files from one session are counted together.
        let two = vec![paths[0].clone(), paths[0].clone()];
        assert!(matches!(
            check_composed_files(&two, &cfg, 0),
            Verdict::Refuse(_)
        ));
        // A nonsense prior saturates rather than overflowing, and refuses.
        assert!(matches!(
            check_composed_files(&paths, &cfg, u64::MAX),
            Verdict::Refuse(_)
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn evaluate_size_and_base64() {
        let cfg = Config::default();
        let ok = vec![src("-b", inline(&"x".repeat(4000)), false)];
        // 4000 identical letters are one 4000-character run.
        assert!(matches!(evaluate(&ok, &cfg, None), Verdict::Refuse(m) if m.contains("base64")));
        let ok = vec![src("-b", inline(&"word ".repeat(800)), false)];
        assert_eq!(evaluate(&ok, &cfg, None), Verdict::Allow { bytes: 4000 });
        let big = vec![src("-b", inline(&"word ".repeat(2000)), false)];
        assert!(matches!(evaluate(&big, &cfg, None),
            Verdict::Refuse(m) if m.contains("10000 bytes across 1 source(s), over the 8192-byte limit")
                && !m.contains("base64")));
        let enc = vec![src("-b", inline(&b64ish(1200)), false)];
        assert!(matches!(evaluate(&enc, &cfg, None), Verdict::Refuse(m) if m.contains("base64")));
        // Two sources that are each small but together too large.
        let two = vec![
            src("-t", inline(&"a ".repeat(2100)), false),
            src("-b", inline(&"b ".repeat(2100)), false),
        ];
        assert!(matches!(evaluate(&two, &cfg, None),
            Verdict::Refuse(m) if m.contains("8400 bytes across 2 source(s)")));
        // JSON request body: base64 split by escaped newlines is found after decoding.
        let lines: Vec<String> = b64ish(1200)
            .as_bytes()
            .chunks(60)
            .map(|c| String::from_utf8_lossy(c).to_string())
            .collect();
        let json = serde_json::json!({"body": lines.join("\n")}).to_string();
        let stdin_src = vec![src("--input", SourceKind::Stdin, true)];
        assert!(matches!(
            evaluate(&stdin_src, &cfg, Some(json.as_bytes())),
            Verdict::Refuse(_)
        ));
        // Unreadable file is refused, not waved through.
        let missing = vec![src("-F", SourceKind::File("/nonexistent/x".into()), false)];
        assert!(matches!(evaluate(&missing, &cfg, None), Verdict::Refuse(_)));
        // Stdin source without a buffer is refused.
        assert!(matches!(
            evaluate(&stdin_src, &cfg, None),
            Verdict::Refuse(_)
        ));
    }

    /// An `--input` request file shaped like a chunked-archive upload: far over the size limit and
    /// one long base64 line inside the JSON `body`. Both reasons are reported, and the run length
    /// is marked as a lower bound because only the first `limit + 1` bytes are read.
    #[test]
    fn oversized_encoded_input_file_reports_both_reasons() {
        let dir = std::env::temp_dir().join(format!("gh-paced-guard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("part.request.json");
        let body = format!("part 01/21\n\n```\n{}\n```", b64ish(60_000));
        std::fs::write(&path, serde_json::json!({ "body": body }).to_string()).unwrap();
        let file_src = vec![src(
            "--input",
            SourceKind::File(path.display().to_string()),
            true,
        )];
        let verdict = evaluate(&file_src, &Config::default(), None);
        let Verdict::Refuse(m) = verdict else {
            panic!("allowed: {verdict:?}")
        };
        assert!(m.contains("over the 8192-byte limit"), "{m}");
        assert!(
            m.contains("--input contains a base64-looking run of at least"),
            "{m}"
        );
        // A small prose request file passes.
        std::fs::write(
            &path,
            serde_json::json!({ "body": "word ".repeat(800) }).to_string(),
        )
        .unwrap();
        assert!(matches!(
            evaluate(&file_src, &Config::default(), None),
            Verdict::Allow { .. }
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The documented shorthand for `--homepage` answers to its long
    /// name in every spelling. Mapping only config's `-h` left a
    /// password in a repo homepage unjudged, although the arity table
    /// already knew the letter took the value there.
    #[test]
    fn a_repo_homepage_shorthand_is_a_named_target() {
        let value = "https://user:FAKE-SYNTH-123456@example.invalid/x";
        for command in [&["repo", "create"][..], &["repo", "edit"]] {
            let c = classify(&argv(command), &Config::default());
            for rest in [
                vec!["-h".to_string(), value.to_string()],
                vec![format!("-h{value}")],
                vec![format!("-h={value}")],
                vec!["--homepage".to_string(), value.to_string()],
                vec![format!("--homepage={value}")],
            ] {
                let parsed = target_args(&c, &rest);
                assert_eq!(
                    parsed.named,
                    [("homepage", value.to_string())],
                    "{command:?} {rest:?}"
                );
                assert!(parsed.positionals.is_empty(), "{command:?} {rest:?}");
            }
        }
        // Behind a bundled boolean, and beside a clean homepage.
        let c = classify(&argv(&["repo", "create"]), &Config::default());
        assert_eq!(
            target_args(&c, &argv(&[&format!("-ch{value}")]))
                .named
                .len(),
            1
        );
        assert_eq!(
            target_args(&c, &argv(&["-h", "https://example.invalid"])).named,
            [("homepage", "https://example.invalid".to_string())]
        );
        // The letter keeps its other meanings, and the external
        // addresses with no shorthand still answer to their long names.
        let c = classify(&argv(&["config", "set"]), &Config::default());
        assert_eq!(
            target_args(&c, &argv(&["-h", "tenant.example"])).named,
            [("host", "tenant.example".to_string())]
        );
        let c = classify(&argv(&["pr", "view"]), &Config::default());
        assert!(target_args(&c, &argv(&["-h=false", "1"])).named.is_empty());
        let c = classify(&argv(&["attestation", "verify"]), &Config::default());
        for flag in [
            "tuf-url",
            "cert-oidc-issuer",
            "signer-repo",
            "signer-workflow",
        ] {
            let parsed = target_args(&c, &argv(&[&format!("--{flag}={value}")]));
            assert_eq!(parsed.named.len(), 1, "--{flag}");
            assert_eq!(parsed.named[0].0, flag);
        }
        // Browse's `-c` is the shared arity function's answer, with
        // only the optional part kept here: a bare `-c` leaves the
        // next word a positional for the identity check.
        let c = classify(&argv(&["browse"]), &Config::default());
        assert!(short_takes_value(&c, 'c'));
        assert!(short_value_known_here(&c, 'c'));
        assert_eq!(
            target_args(&c, &argv(&["-c", "https://tenant.ghe.com/o/r"])).positionals,
            argv(&["https://tenant.ghe.com/o/r"])
        );
        assert_eq!(
            target_args(&c, &argv(&["-cdeadbeef", "docs/readme.md"])).positionals,
            argv(&["docs/readme.md"])
        );
        // The two questions the tables answer, kept apart: `-b` isn't
        // known here, so it can't hide a limit, although a `-b`
        // standing on the line still takes its token for the body and
        // target scans. `-L` is known on every priced command, a view
        // included, so its digits never read as flags.
        let c = classify(&argv(&["pr", "list"]), &Config::default());
        assert!(!short_value_known_here(&c, 'b'));
        assert!(short_value_known_here(&c, 'l'));
        assert!(short_takes_value(&c, 'b'));
        let c = classify(&argv(&["pr", "view"]), &Config::default());
        assert!(short_value_known_here(&c, 'L'));
        assert_eq!(target_args(&c, &argv(&["-bL1000"])).unknown_flag, None);
    }

    /// Text that starts like JSON and doesn't parse is uninspectable,
    /// not clean: a large escaped string one level past the parser's
    /// recursion limit used to run where the same string at a shallow
    /// depth refused.
    #[test]
    fn json_that_doesnt_parse_is_uninspectable() {
        let cfg = Config::default();
        let nested = |depth: usize, inner: &str| {
            format!("{}{inner}{}", "{\"a\":".repeat(depth), "}".repeat(depth))
        };
        let escaped = format!("\"{}\"", "\\u0041".repeat(1100));
        for json in [true, false] {
            // Shallow, the decoded string is the encoded run it is.
            let sources = vec![src("--input", inline(&nested(10, &escaped)), json)];
            assert!(
                matches!(evaluate(&sources, &cfg, None), Verdict::Refuse(m) if m.contains("base64")),
                "json={json}"
            );
            let sources = vec![src("--input", inline(&nested(200, &escaped)), json)];
            let Verdict::Refuse(m) = evaluate(&sources, &cfg, None) else {
                panic!("depth 200 ran as clean text, json={json}");
            };
            assert!(m.contains("starts like JSON but doesn't parse"), "{m}");
            for text in [
                "{\"body\":}",
                "[{\"a\":1},]",
                "{\"a\":1} trailing",
                "{\"a\":1}\n{\"b\":2}",
                "\u{feff}{\"a\":1}",
                "{'a':1}",
                "[1,2,]",
                "{\"a\":1e999}",
            ] {
                let sources = vec![src("-b", inline(text), json)];
                assert!(
                    matches!(evaluate(&sources, &cfg, None), Verdict::Refuse(_)),
                    "{text:?} json={json}"
                );
            }
        }
        // Invalid UTF-8 beside the brace is the same case, asked on
        // bytes rather than on text somebody already cleaned.
        let sources = vec![src("--input", SourceKind::Stdin, true)];
        assert!(matches!(
            evaluate(&sources, &cfg, Some(b"{\"a\":\"\xff\"}")),
            Verdict::Refuse(_)
        ));
        // Ordinary prose and valid JSON keep running.
        for text in [
            "{owner}/{repo} is a placeholder",
            "[text](https://example.invalid)",
            "{ viewer { login } }",
            "plain words about a change",
            "{\"body\":\"plain words\"}",
            "[1,2,3]",
        ] {
            let sources = vec![src("-b", inline(text), false)];
            assert!(
                matches!(evaluate(&sources, &cfg, None), Verdict::Allow { .. }),
                "{text:?}"
            );
        }
    }

    /// A string holding JSON answers however many times it's
    /// encoded. The credential check always recursed while this
    /// guard decoded one level, so the same escaped run refused at
    /// the top and ran one string in.
    #[test]
    fn json_inside_a_string_answers_at_any_depth() {
        // The production limits, on purpose: a raised body limit
        // here is what let the depth bound look reachable when no
        // route anyone runs can get near it.
        let cfg = Config::default();
        assert_eq!(cfg.max_body_bytes, 8192);
        let escaped = format!(
            r#"{{"body":"{}"}}"#,
            format!("{}{}", "A".repeat(9), r"\u0041").repeat(120)
        );
        let nest = |mut text: String, levels: usize| {
            for _ in 0..levels {
                text = serde_json::json!({ "data": text }).to_string();
            }
            text
        };
        for json in [true, false] {
            for levels in [0, 1, 2, 3, 5] {
                let sources = vec![src("--input", inline(&nest(escaped.clone(), levels)), json)];
                assert!(
                    matches!(evaluate(&sources, &cfg, None), Verdict::Refuse(m) if m.contains("base64")),
                    "levels={levels} json={json}"
                );
            }
            // Arrays, mixed nesting, duplicates and a stringified
            // array take the same walk, because it follows the
            // parsed value rather than a shape somebody tried.
            let mixed = serde_json::json!({
                "a": [1, {"b": nest(escaped.clone(), 1)}],
                "small": "plain",
            })
            .to_string();
            let array = serde_json::json!([nest(escaped.clone(), 2)]).to_string();
            let duplicate = format!(
                r#"{{"data":{},"data":"plain"}}"#,
                serde_json::json!(escaped)
            );
            for text in [mixed, array, duplicate] {
                let sources = vec![src("-b", inline(&text), json)];
                assert!(
                    matches!(evaluate(&sources, &cfg, None), Verdict::Refuse(_)),
                    "{text:.80}"
                );
            }
            // A level that doesn't parse is uninspectable rather
            // than clean, a comment or an unquoted key included.
            for inner in [
                r#"{"body":}"#,
                r#"{/*c*/"body":"x"}"#,
                r#"{body:"x"}"#,
                r#"{"a":1} trailing"#,
                "[1,2,]",
            ] {
                let text = nest(inner.to_string(), 2);
                let sources = vec![src("-b", inline(&text), json)];
                let Verdict::Refuse(m) = evaluate(&sources, &cfg, None) else {
                    panic!("{inner:?} ran inside a string, json={json}");
                };
                assert!(m.contains("can't inspect"), "{m}");
            }
        }
        // The size limit answers long before the depth bound can.
        // A clean nest runs at nine levels and refuses for its size
        // at ten, and the smallest chain there is runs at eleven
        // and is too big at twelve, so sixteen clean levels running
        // is not a thing the binary anyone runs does. The bound
        // itself still fails closed where the constant says, which
        // the walk answers directly rather than through a body
        // limit nobody can configure.
        let clean = r#"{"body":"plain words"}"#.to_string();
        assert_eq!(nest(clean.clone(), 9).len(), 4173);
        assert_eq!(nest(clean.clone(), 10).len(), 8276);
        for levels in [0, 1, 2, 9] {
            let sources = vec![src("-b", inline(&nest(clean.clone(), levels)), false)];
            assert!(
                matches!(evaluate(&sources, &cfg, None), Verdict::Allow { .. }),
                "levels={levels}"
            );
        }
        let sources = vec![src("-b", inline(&nest(clean.clone(), 10)), false)];
        let Verdict::Refuse(m) = evaluate(&sources, &cfg, None) else {
            panic!("ten clean levels ran");
        };
        assert!(m.contains("over the 8192-byte limit"), "{m}");
        let mut minimal = "[]".to_string();
        for levels in 1..=12 {
            minimal = serde_json::json!([minimal]).to_string();
            let sources = vec![src("-b", inline(&minimal), false)];
            if levels <= 11 {
                assert!(
                    matches!(evaluate(&sources, &cfg, None), Verdict::Allow { .. }),
                    "minimal levels={levels} bytes={}",
                    minimal.len()
                );
            } else {
                assert_eq!(minimal.len(), 8216);
                let Verdict::Refuse(m) = evaluate(&sources, &cfg, None) else {
                    panic!("twelve minimal levels ran");
                };
                assert!(m.contains("over the 8192-byte limit"), "{m}");
            }
        }
        let at_bound = crate::identity::Json::parse(nest(clean.clone(), 16).as_bytes()).unwrap();
        assert!(json_string_run(&at_bound, 0).is_some());
        let past = crate::identity::Json::parse(nest(clean, 17).as_bytes()).unwrap();
        assert!(json_string_run(&past, 0).is_none());
        // Prose in a string stays prose, brackets and all.
        for text in [
            r#"{"body":"{owner}/{repo} is a placeholder"}"#,
            r#"{"body":"[text](https://example.invalid)"}"#,
            r#"{"body":"{ viewer { login } }"}"#,
            r#"{"body":"{a: viewer { login } }"}"#,
            r#"{"body":"[2024-01-01] ERROR cache"}"#,
            r#"{"body":"[1] First, cache."}"#,
            r#"{"body":"1e999"}"#,
            r#"{"body":"{'a': 1} is the dict"}"#,
        ] {
            let sources = vec![src("-b", inline(text), false)];
            assert!(
                matches!(evaluate(&sources, &cfg, None), Verdict::Allow { .. }),
                "{text}"
            );
        }
    }

    /// Comments, unquoted keys and wide encodings are data this
    /// guard can't inspect, not prose it waves through. Each one
    /// carried the same escaped run the plain spelling refused.
    #[test]
    fn json5_and_wide_encodings_are_uninspectable_content() {
        let cfg = Config::default();
        let run = format!("{}{}", "A".repeat(9), r"\u0041").repeat(120);
        let stdin = vec![src("--input", SourceKind::Stdin, true)];
        let body = vec![src("-b", SourceKind::Stdin, false)];
        for text in [
            format!(r#"{{/*c*/"body":"{run}"}}"#),
            format!("{{//c\n\"body\":\"{run}\"}}"),
            format!(r#"/* lead */{{"body":"{run}"}}"#),
            format!("// lead\n{{\"body\":\"{run}\"}}"),
            format!(r#"{{body:"{run}"}}"#),
            format!(r#"{{$body:"{run}"}}"#),
            format!(r#"{{body: /*c*/ "{run}"}}"#),
            format!(r#"{{body:'{run}'}}"#),
            format!(r#"[/*c*/"{run}"]"#),
            "{a:1}".into(),
            "{a:.5}".into(),
            "{a:undefined}".into(),
            "{é:1}".into(),
            "[/*c*/1]".into(),
            format!("# a comment\n{{\"body\":\"{run}\"}}"),
            format!("; a comment\n{{\"body\":\"{run}\"}}"),
            format!("-- a comment\n{{\"body\":\"{run}\"}}"),
            "{data-x: 1}".into(),
            "# a comment\n{\"a\":1}".into(),
        ] {
            for sources in [&stdin, &body] {
                assert!(
                    matches!(
                        evaluate(sources, &cfg, Some(text.as_bytes())),
                        Verdict::Refuse(_)
                    ),
                    "{text:.60}"
                );
            }
        }
        // UTF-16 and UTF-32, either endianness, with a mark or
        // without one. Clean JSON refuses too, since nobody here
        // read the strings inside it.
        let wide = |text: &str, width: usize, at: usize, mark: &[u8]| {
            let mut out = mark.to_vec();
            for byte in text.bytes() {
                let mut unit = vec![0u8; width];
                unit[at] = byte;
                out.extend(unit);
            }
            out
        };
        let json = format!(r#"{{"body":"{run}"}}"#);
        for (width, at, mark) in [
            (2, 0, &[][..]),
            (2, 1, &[]),
            (2, 0, &[0xff, 0xfe]),
            (2, 1, &[0xfe, 0xff]),
            (4, 0, &[]),
            (4, 3, &[]),
            (4, 0, &[0xff, 0xfe, 0, 0]),
            (4, 3, &[0, 0, 0xfe, 0xff]),
        ] {
            for text in [
                json.as_str(),
                r#"{"body":"plain"}"#,
                "[1,2,3]",
                r#"{/*c*/"a":1}"#,
            ] {
                let bytes = wide(text, width, at, mark);
                assert!(
                    matches!(evaluate(&body, &cfg, Some(&bytes)), Verdict::Refuse(_)),
                    "width={width} at={at} {text:.40}"
                );
            }
            // The same encoding carrying prose stays prose, exactly
            // as the UTF-8 spelling does, while a payload in a prose
            // container still refuses for what it decodes to.
            for text in [
                "{owner}/{repo} and plain words",
                "[2024-01-01] ERROR cache",
                "[1] First, cache.",
            ] {
                let bytes = wide(text, width, at, mark);
                assert!(
                    matches!(evaluate(&body, &cfg, Some(&bytes)), Verdict::Allow { .. }),
                    "width={width} at={at} {text:?}"
                );
            }
            let bytes = wide(&format!("[x, \"{run}\"] tail"), width, at, mark);
            assert!(bytes.len() <= cfg.max_body_bytes, "{}", bytes.len());
            assert!(matches!(
                evaluate(&body, &cfg, Some(&bytes)),
                Verdict::Refuse(_)
            ));
        }
        // Prose the narrow shape must not eat, and valid JSON.
        for text in [
            "{owner}/{repo} is a placeholder",
            "{ viewer { login } }",
            "{a: viewer { login } }",
            "{a(b:1)}",
            "/* a comment */ plain words",
            "// a comment\nplain words",
            "[text](https://example.invalid)",
            r#"{"body":"plain words"}"#,
            "[1,2,3]",
        ] {
            assert!(
                matches!(
                    evaluate(&body, &cfg, Some(text.as_bytes())),
                    Verdict::Allow { .. }
                ),
                "{text:?}"
            );
        }
    }

    /// A prose shape doesn't stop the guard inspecting a string it
    /// can plainly see. Deciding that a plain array closing into
    /// prose isn't JSON used to decide not to decode the strings
    /// inside it either, so one trailing word sheltered exactly
    /// the escaped run this guard exists to catch, and the first
    /// value in a mapping decided whether the rest of it counted.
    /// The payload stands beside every prose shape here, in both
    /// orders, because that's the list the last round didn't have.
    #[test]
    fn a_trailing_word_doesnt_shelter_an_escaped_run() {
        let cfg = Config::default();
        // Decodes to 1,200 A's while no raw run comes near the limit.
        let e = format!("{}{}", "A".repeat(9), r"\u0041").repeat(120);
        let q = format!("\"{e}\"");
        let esc = format!("{{\"body\":{q}}}");
        let payloads = [
            format!("[{q}] and then prose"),
            format!("[1,{q}] were the values"),
            format!("[{q} story]"),
            format!("[x, {q}]"),
            format!("[true story, {q}]"),
            format!("[2024-01-01, {q}] the log"),
            format!("[10:30, {q}]"),
            format!("[?, {q}]"),
            format!("[[[x,{q}]]] tail"),
            format!("['{e}'] tail"),
            format!("[`{e}`] tail"),
            format!("[\"{e}\nmore\"]"),
            format!("[\"{e}"),
            format!("{{\"a\": x, \"body\":{q}}}"),
            format!("{{\"body\":{q}, \"a\": x}}"),
            format!("{{name: x, body: {q}}}"),
            format!("{{body: {q}, name: x}}"),
            format!("{{data-x: {q}}}"),
            format!("{{my.field: {q}}}"),
            format!("{{a/b: {q}}}"),
            format!("{{@type: {q}}}"),
            format!("{{2024-01-01: {q}}}"),
            format!("{{3: {q}}}"),
            format!("{{\"key\": ..., \"body\":{q}}}"),
            format!("# a comment\n{esc}"),
            format!("; a comment\n{esc}"),
            format!("-- a comment\n{esc}"),
            format!("<!-- a comment -->{esc}"),
            format!("# Title\n\n{esc}"),
            format!("```json\n{esc}\n```\n"),
            format!("| a | {esc} |\n|---|---|\n"),
            format!("Log: {esc}"),
            format!("it returned {q} twice"),
            q.clone(),
            format!("{q} tail"),
            e.clone(),
            format!("{{\"body\":{q},\"body\":\"small\"}}"),
            format!("{{\"body\":\"small\",\"body\":{q}}}"),
            format!("[1]\n[{q}]\n"),
            format!("[\"\\ud83d{e}\"] tail"),
            // The other escapes strings are written with.
            format!(
                "[\"{}\"] tail",
                format!("{}{}", "A".repeat(9), r"\x41").repeat(120)
            ),
            format!(
                "[\"{}\"] tail",
                format!("{}{}", "A".repeat(9), r"\u{41}").repeat(120)
            ),
            format!(
                "[\"{}\"] tail",
                format!("{}{}", "A".repeat(9), r"\101").repeat(120)
            ),
            format!("[\"{}\"] tail", format!("{}%41", "A".repeat(9)).repeat(120)),
            format!(
                "[\"{}\"] tail",
                format!("{}&#65;", "A".repeat(9)).repeat(120)
            ),
            format!(
                "[\"{}\"] tail",
                format!("{}\\\n", "A".repeat(100)).repeat(12)
            ),
        ];
        for json in [true, false] {
            for text in &payloads {
                assert!(text.len() <= cfg.max_body_bytes, "{}", text.len());
                let sources = vec![src("-b", inline(text), json)];
                let Verdict::Refuse(m) = evaluate(&sources, &cfg, None) else {
                    panic!("{text:.70} ran, json={json}");
                };
                assert!(m.contains("base64"), "{text:.70}: {m}");
            }
        }
        // Invalid UTF-8 beside it, asked on bytes.
        let stdin = vec![src("-b", SourceKind::Stdin, false)];
        let mut bytes = b"[\"\xff".to_vec();
        bytes.extend_from_slice(e.as_bytes());
        bytes.extend_from_slice(b"\"] tail");
        assert!(matches!(
            evaluate(&stdin, &cfg, Some(&bytes)),
            Verdict::Refuse(_)
        ));
        // The hole recursed through stringified levels, so the
        // payload answers at every level a legal body can hold,
        // in arrays and objects alike.
        for inner in [
            format!("[{q}] tail"),
            format!("{{\"a\":x,\"body\":{q}}}"),
            format!("# c\n{esc}"),
            format!("[2024-01-01,{q}]"),
        ] {
            let mut text = inner;
            for _ in 0..3 {
                text = serde_json::json!({ "data": text }).to_string();
                assert!(text.len() <= cfg.max_body_bytes);
                let sources = vec![src("--input", inline(&text), true)];
                assert!(
                    matches!(evaluate(&sources, &cfg, None), Verdict::Refuse(_)),
                    "{text:.70}"
                );
            }
            let array = serde_json::json!([text]).to_string();
            if array.len() <= cfg.max_body_bytes {
                let sources = vec![src("-b", inline(&array), false)];
                assert!(matches!(evaluate(&sources, &cfg, None), Verdict::Refuse(_)));
            }
        }
        // Clean prose with escapes in it doesn't pay for any of
        // this, and an unknown escape keeps its backslash.
        for text in [
            "[2024-01-01] ERROR cache missed",
            r"the pattern is \d+\.\d+ and the path is C:\work\cache",
            r#"["café", "naïve"] the labels"#,
            "a URL with %20 in it and an &amp; beside it",
            "```json\n{\"a\":1,}\n```\nTrailing comma, as sent.\n",
            "| k | v |\n|---|---|\n| a | {\"a\":1} |\n",
            "- [ ] unchecked\n- [x] done\n",
            "[1] First, we tried the cache.",
        ] {
            let sources = vec![src("-b", inline(text), false)];
            assert!(
                matches!(evaluate(&sources, &cfg, None), Verdict::Allow { .. }),
                "{text:?}"
            );
        }
    }

    /// A number outside the finite range refuses where a document
    /// would hold it — standing alone, or in an opening container
    /// whatever else the container holds and whatever follows it —
    /// while a number mentioned in a sentence stays prose.
    #[test]
    fn a_lone_out_of_range_number_isnt_prose() {
        let cfg = Config::default();
        let long = "9".repeat(400);
        for text in [
            "1e999".to_string(),
            "-1e999".to_string(),
            "+1e999".to_string(),
            "1E999".to_string(),
            long.clone(),
            format!("-{long}.0"),
            "# a comment\n1e999".to_string(),
            "1e999 // a note".to_string(),
            "\u{b}1e999\n".to_string(),
            "[1e999] is what it returned".to_string(),
            "[x, 1e999]".to_string(),
            "{\"a\": x, \"b\": 1e999}".to_string(),
            "{data-x: 1e999}".to_string(),
            "[-1e999] prose".to_string(),
            "[.1e999] prose".to_string(),
            format!("[{long}] is the id"),
            format!("[0x{}] prose", "f".repeat(300)),
            "[[x,[1e999]]] tail".to_string(),
            "# a comment\n[1e999] tail".to_string(),
            "{\"a\":1,\"a\":1e999}".to_string(),
            "{1e999: 1}".to_string(),
            "[2024-01-01, 1e999] the log".to_string(),
            serde_json::json!({ "data": "[1e999] tail" }).to_string(),
            serde_json::json!({ "data": "# c\n[1e999]" }).to_string(),
        ] {
            for json in [true, false] {
                let sources = vec![src("-b", inline(&text), json)];
                assert!(
                    matches!(evaluate(&sources, &cfg, None), Verdict::Refuse(_)),
                    "{text:.70} json={json}"
                );
            }
        }
        for text in [
            "the value 1e999 overflowed",
            "```json\n[1e999]\n```\nthe example\n",
            "[\"1e999\"] tail",
            "{\"a\":\"1e999\"}",
            "[1e999ms] duration",
            "[1e308] is big",
            "[1e-999] is small",
            "[0e999] is zero",
            "[1.2.3] release notes",
            "123",
            "1e308",
        ] {
            let sources = vec![src("-b", inline(text), false)];
            assert!(
                matches!(evaluate(&sources, &cfg, None), Verdict::Allow { .. }),
                "{text:?}"
            );
        }
    }

    /// The bracket stack says where a clean container ends, and a
    /// mismatch doesn't stop the number walk. Escapes in these
    /// spellings already refused, so the stack was the one place
    /// still deciding whether a guard looked at all. Sentences,
    /// fences, strings, comments and word-shaped numbers keep the
    /// answers they had beside the mismatched family.
    #[test]
    fn a_mismatched_bracket_doesnt_end_the_number_walk() {
        let cfg = Config::default();
        let e = format!("{}{}", "A".repeat(9), r"\u0041").repeat(120);
        for text in [
            "[{] 1e999]".to_string(),
            "[} 1e999]".into(),
            "[1} 1e999]".into(),
            "[{]} 1e999]".into(),
            "[)] 1e999]".into(),
            "[(] 1e999]".into(),
            "{] 1e999}".into(),
            "[[}] 1e999]".into(),
            "[x} 1e999]".into(),
            "[\"x\"} 1e999]".into(),
            "[}] -1e999]".into(),
            "[}] 1.8e308]".into(),
            "# a comment\n[{] 1e999]".into(),
            "[}] /*c*/ 1e999]".into(),
            "[}] // c\n1e999]".into(),
            // Nobody can name where this container ends, so the
            // sentence behind it pays the same price an unclosed
            // container already charged.
            "[}] done, 1e999 overflowed".into(),
            "[0, 1) is half open, so 1e999 is out".into(),
            serde_json::json!({ "body": "[{] 1e999]" }).to_string(),
            serde_json::json!({ "body": "[(] 1e999]" }).to_string(),
            serde_json::json!({ "body": "[1e999] is what it returned" }).to_string(),
            serde_json::json!({ "a": "[1e999]" }).to_string(),
            // The comment that freed a plain container doesn't
            // shelter its escapes, its numbers or a stringified
            // level its strings hold.
            "[1e999] # a note".into(),
            "# a note\n[1e999]".into(),
            format!("[\"{e}\"] # a note"),
            format!("# a note\n[\"{e}\"]"),
            format!("[\"{e}\"] /* unterminated"),
            "[\"[1e999]\"] # a note".into(),
            "[\"[1e999]\"] tail".into(),
            "[\"[1e999]\"] # a note\nProse follows.\n".into(),
            "[\"{\\\"a\\\":1,}\"] # a note".into(),
            serde_json::json!({ "body": "[\"[1e999]\"] # a note" }).to_string(),
            // An indented code block isn't a fence here: four spaces
            // and a tab are JSON spacing on every route, so this
            // guard can't tell Markdown from an api body somebody
            // indented.
            "    {\"a\":1,} indented code block\n    [1 2] too\n".into(),
            "\t{\"a\":1,}\n".into(),
            format!("{{token: \"${{{{ secrets.X }}}}\", body: \"{e}\"}}"),
            "{token: \"${{ secrets.X }}\", n: 1e999}".into(),
        ] {
            for json in [true, false] {
                let sources = vec![src("-b", inline(&text), json)];
                assert!(
                    matches!(evaluate(&sources, &cfg, None), Verdict::Refuse(_)),
                    "{text:.80} json={json}"
                );
            }
        }
        for text in [
            "the value 1e999 overflowed",
            "```json\n[{] 1e999]\n```\nthe example\n",
            "```json\n{\"a\":1,}\n```\nTrailing comma, as sent.\n",
            "[1] the value 1e999 overflowed",
            "[(cache)] the value 1e999 overflowed",
            "[[1]] the value 1e999 overflowed",
            "[1e999ms] duration",
            "[}] 1e999ms]",
            "[}] \"1e999\"]",
            "[}] // 1e999\n]",
            "[}] /* 1e999 */]",
            "[\"1e999\"] tail",
            "{\"a\":\"1e999\"}",
            "{\"body\":\"1e999\"}",
            "[] # no labels came back",
            "{} # empty result from the API",
            "# Title\n[1]",
            "[\"bug\",\"ui\"] # the labels",
            "[1] /* unterminated",
            "with: {token: \"${{ secrets.GITHUB_TOKEN }}\", fetch-depth: 0}",
            "env: {NODE_AUTH_TOKEN: \"${{ secrets.NPM_TOKEN }}\", CI: \"true\"}",
        ] {
            for json in [true, false] {
                let sources = vec![src("-b", inline(text), json)];
                assert!(
                    matches!(evaluate(&sources, &cfg, None), Verdict::Allow { .. }),
                    "{text:?} json={json}"
                );
            }
        }
    }

    /// Two apostrophes, or one address, don't hide the number. The
    /// walk decided what a string and a comment were by
    /// punctuation alone, so any `'` paired with the next one on
    /// the line and `//` skipped to the newline whatever the
    /// slashes belonged to, while the credential index beside it
    /// already knew a URL's slashes stay an address. Quoted words
    /// and brackets, escapes, unclosed strings, backticks across
    /// lines and a number genuinely inside a string or a real
    /// comment keep the answers they had.
    #[test]
    fn an_apostrophe_or_an_address_doesnt_hide_the_number() {
        let cfg = Config::default();
        for text in [
            "[don't, 1e999, can't]".to_string(),
            "[it's 1e999 isn't]".into(),
            "{a: don't, b: 1e999, c: can't}".into(),
            "[https://example.com, 1e999]".into(),
            "{a: https://e.com, b: 1e999}".into(),
            "[a//b, 1e999]".into(),
            // Apostrophes wherever English puts them: possessives,
            // elisions, names, another language, curly spellings
            // and the inch mark beside them.
            "[users', 1e999, owners']".into(),
            "['tis, 1e999, 'twas]".into(),
            "['90s, 1e999, '80s]".into(),
            "[O'Brien, 1e999, D'Angelo]".into(),
            "[l'amour, 1e999, d'accord]".into(),
            "[it’s, 1e999, can’t]".into(),
            "[users’, 1e999, owners’]".into(),
            "[won't, 1e999]".into(),
            "[1e999, don't, can't]".into(),
            "[6'2\", 1e999, 5'11\"]".into(),
            // Quoted single words are strings, so the number
            // beside one stands on its own.
            "['bug', 1e999]".into(),
            "['bug','ui', 1e999]".into(),
            "['don't', 1e999]".into(),
            "['n't', 1e999]".into(),
            "[‘bug’, 1e999]".into(),
            "[“bug”, 1e999]".into(),
            "['a 'b' 1e999 'c']".into(),
            // Addresses in their schemes, a protocol-relative one
            // included, since its slashes stand where a comment's
            // would.
            "[ftp://h.example/x, 1e999]".into(),
            "[file:///etc/hosts, 1e999]".into(),
            "[a:b//c, 1e999]".into(),
            "[//cdn.example.com, 1e999]".into(),
            "[//cdn.example.com/path, 1e999]".into(),
            "[//localhost:8080/x, 1e999]".into(),
            "[//127.0.0.1/x, 1e999]".into(),
            "[see https://e.com/x?y=1#z today, 1e999]".into(),
            // The walk reads an address rather than skipping it,
            // so a number in its own path refuses too.
            "[https://e.com/1e999]".into(),
            // The controls: quoted brackets in every quote,
            // escapes, strings nobody closed, a backtick across
            // lines, and markers and quotes inside each other.
            "[\" ] \", 1e999]".into(),
            "[' ] ', 1e999]".into(),
            "[` ] `, 1e999]".into(),
            "[\"\\\"\", 1e999]".into(),
            "['a\\'b', 1e999]".into(),
            "[\"abc, 1e999]".into(),
            "['abc, 1e999]".into(),
            "[`a\nb`, 1e999]".into(),
            "[/* \" */ 1e999]".into(),
            "[// \"\n1e999]".into(),
            "[\"/*\", 1e999]".into(),
            "[\"//\", 1e999]".into(),
            "[\"/*\", /*c*/ 1e999]".into(),
            "[1, # note\n1e999]".into(),
            // A `#` inside a bracket isn't a comment, and neither
            // are the other config markers, exactly as the shape
            // reader has it.
            "[1 # 1e999\n]".into(),
            "[1 ; 1e999]".into(),
            "[1 % 1e999]".into(),
            "[1 -- 1e999]".into(),
            "[<!-- 1e999 --> 1]".into(),
            "[(* 1e999 *) 1]".into(),
            serde_json::json!({ "body": "[don't, 1e999, can't]" }).to_string(),
            serde_json::json!({ "body": "[https://example.com, 1e999]" }).to_string(),
            serde_json::json!({ "body": "[a//b, 1e999]" }).to_string(),
        ] {
            for json in [true, false] {
                let sources = vec![src("-b", inline(&text), json)];
                assert!(
                    matches!(evaluate(&sources, &cfg, None), Verdict::Refuse(_)),
                    "{text:.80} json={json}"
                );
            }
        }
        // A prose container, since a whole loose one and a comment
        // inside a container keep their shape price either way:
        // what's judged here is the walk itself.
        for text in [
            "[x, '1e999']",
            "[x, \"1e999\"]",
            "[x, `1e999`]",
            "[x, /* 1e999 */ 1]",
            "[x, // 1e999\n1]",
            "[x, ‘1e999’]",
            "[x, “1e999”]",
            "[x, ‘a ‘1e999’ b’]",
            "[x, '1e999 don't']",
            "[x, 'a, 1e999, b']",
            "[x, `a\n1e999\nb`, 1]",
            // A marker inside a string doesn't swallow the real
            // comment behind it.
            "[x, \"/*\", /* 1e999 */ 1]",
            "[x, '//', /* 1e999 */ 1]",
            "[x, /* unterminated 1e999",
            "[1] the cache returned 1e999 today",
            "don't can't it's — a sentence about 1e999 and [brackets].",
        ] {
            for json in [true, false] {
                let sources = vec![src("-b", inline(text), json)];
                assert!(
                    matches!(evaluate(&sources, &cfg, None), Verdict::Allow { .. }),
                    "{text:?} json={json}"
                );
            }
        }
    }

    /// The edge doesn't depend on the route into the number, the
    /// spelling it arrived in, or the build. Plain serde folds a
    /// truncated significand into an `f64`, so it rejected the
    /// integer just under `f64::MAX` and the maximum written out
    /// while running the same values with an exponent, and the
    /// workspace's arbitrary-precision build rejected neither and
    /// handed the reader a map where a float belonged, which
    /// refused an ordinary `{"x":1.5}` as stringified JSON nobody
    /// could inspect to the bottom. The digits decide now, so the
    /// maximum runs and anything past it refuses, alone, in a
    /// document, behind a tail and inside a stringified level
    /// alike. A shipped test can't turn another crate's features
    /// on from inside this package, so the combined workspace run
    /// stays the check that proves the other build gives these
    /// same answers.
    #[test]
    fn the_integer_sliver_answers_the_same_everywhere() {
        let cfg = Config::default();
        let sliver = format!("17976931348623157{}", "0".repeat(292));
        let below = format!("17976931348623156{}", "0".repeat(292));
        let over = format!("17976931348623158{}", "0".repeat(292));
        let max = "179769313486231570814527423731704356798070567525844996598917476803157260780028538760589558632766878171540458953514382464234321326889464182768467546703537516986049910576551282076245490090389328944075868508455133942304583236903222948165808559332123348274797826204144723168738177180919299881250404026184124858368";
        // One past the maximum, and the maximum with a sticky
        // digit behind its last place.
        let past = format!("{}9", &max[..max.len() - 1]);
        for text in [
            over.clone(),
            format!("-{over}"),
            format!("+{over}"),
            format!("# a comment\n{over}"),
            format!("{over} // a note"),
            format!("{{\"a\":{over}}}"),
            format!("[{over}]"),
            format!("[x,{over}]"),
            format!("[{over}] tail"),
            format!("[{over}] # a note"),
            format!("[x,+{over}]"),
            format!("[x,000{over}]"),
            format!("[x,{over}.0]"),
            format!("[x,{over}.]"),
            format!("[{{] {over}]"),
            format!("[x,1..{over}]"),
            past.clone(),
            format!("{{\"a\":{past}}}"),
            format!("[x,{past}]"),
            format!("{max}.1"),
            format!("[x,{max}.0001]"),
            "1.7976931348623158e308".into(),
            "-1.7976931348623158e308".into(),
            "[x,1.7976931348623158e308]".into(),
            "[1.7976931348623158e308] tail".into(),
            "{\"a\":1.7976931348623158e308}".into(),
            "[x,.17976931348623158e309]".into(),
            "[x,1_7976931348623158e308]".into(),
            "[x,17976931348623158e292]".into(),
            format!("[x,1e{}]", "9".repeat(80)),
            serde_json::json!({ "body": format!("[x,{over}]") }).to_string(),
            serde_json::json!({ "body": format!("{{\"a\":{over}}}") }).to_string(),
        ] {
            for json in [true, false] {
                let sources = vec![src("-b", inline(&text), json)];
                assert!(
                    matches!(evaluate(&sources, &cfg, None), Verdict::Refuse(_)),
                    "{text:.80} json={json}"
                );
            }
        }
        for text in [
            below.clone(),
            sliver.clone(),
            format!("-{sliver}"),
            format!("+{sliver}"),
            max.to_string(),
            format!("{max}.0"),
            format!("[x,{max}.]"),
            format!("{{\"a\":{below}}}"),
            format!("{{\"a\":{sliver}}}"),
            format!("{{\"a\":{max}}}"),
            format!("[x,{below}]"),
            format!("[x,{sliver}]"),
            format!("[{sliver}] tail"),
            format!("[{sliver}] # a note"),
            format!("[x,000{sliver}]"),
            format!("[{{] {sliver}]"),
            format!("[x,1..{sliver}]"),
            "1.7976931348623157e308".into(),
            "[x,1.7976931348623157e308]".into(),
            "[1.7976931348623157e308] tail".into(),
            "{\"a\":1.7976931348623157e308}".into(),
            "17976931348623157e292".into(),
            "[x,17976931348623157e292]".into(),
            "[x,.17976931348623157e309]".into(),
            "1e308".into(),
            "[1e308] is big".into(),
            format!("[{}] is big", "9".repeat(308)),
            format!("[x,1e-{}]", "9".repeat(80)),
            format!("[x,0e{}]", "9".repeat(80)),
            // Ordinary numbers in a classified body, which an
            // arbitrary-precision build used to hand over as maps
            // and this guard then read as stringified JSON without
            // a bottom.
            "{\"x\":1.5}".into(),
            "[1.5,2.5,-0.0,1e308]".into(),
            "{\"x\":123456789012345678901234567890}".into(),
            "{\"x\":1.5,\"x\":2.5}".into(),
            serde_json::json!({ "data": "{\"x\":1.5}" }).to_string(),
            serde_json::json!({ "body": format!("[x,{sliver}]") }).to_string(),
        ] {
            for json in [true, false] {
                let sources = vec![src("-b", inline(&text), json)];
                assert!(
                    matches!(evaluate(&sources, &cfg, None), Verdict::Allow { .. }),
                    "{text:.80} json={json}"
                );
            }
        }
    }

    /// A byte-order mark names the encoding, so marked wide text
    /// decodes however many units don't fit the ASCII pattern. Two
    /// CJK characters in front of an escaped payload hid it in all
    /// four encodings while the mark stood right there; the unmarked
    /// pattern keeps its stated limit beside the marked cases.
    #[test]
    fn a_mark_decodes_wide_text_whole() {
        let cfg = Config::default();
        let body = vec![src("-b", SourceKind::Stdin, false)];
        let input = vec![src("--input", SourceKind::Stdin, true)];
        let e = format!("{}{}", "A".repeat(9), r"\u0041").repeat(120);
        let esc = format!("{{\"body\":\"{e}\"}}");
        let encode = |text: &str, width: usize, little: bool, mark: bool| {
            let mut units: Vec<u32> = Vec::new();
            if mark {
                units.push(0xfeff);
            }
            if width == 2 {
                units.extend(text.encode_utf16().map(u32::from));
            } else {
                units.extend(text.chars().map(|c| c as u32));
            }
            let mut out = Vec::new();
            for unit in units {
                let bytes = if little {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                };
                out.extend_from_slice(if little {
                    &bytes[..width]
                } else {
                    &bytes[4 - width..]
                });
            }
            out
        };
        let payloads = [
            format!("缓存{esc}"),
            format!("\u{200b}\u{200b}{esc}"),
            format!("缓{{\"a\":\"存\",\"b\":\"{e}\"}}"),
            format!("缓存失效{esc}"),
            format!("éé{esc}"),
            format!("🔑🔑{esc}"),
            format!("缓存失效了 \"{e}\""),
            format!("\u{200b}{esc}"),
            format!("缓{esc}"),
            esc.clone(),
        ];
        for width in [2, 4] {
            for little in [true, false] {
                for text in &payloads {
                    let bytes = encode(text, width, little, true);
                    assert!(bytes.len() <= cfg.max_body_bytes, "{}", bytes.len());
                    for sources in [&body, &input] {
                        assert!(
                            matches!(evaluate(sources, &cfg, Some(&bytes)), Verdict::Refuse(_)),
                            "marked {width} little={little} {text:.50}"
                        );
                    }
                }
                // Ordinary marked prose and a commented plain
                // container stay what UTF-8 calls them.
                for text in [
                    "缓存失效了, sadly.",
                    "🔑🔑 the keys rotated",
                    "[1] # a note",
                    "[] # no labels came back",
                    "缓存 [1] First, we tried the cache.",
                ] {
                    let bytes = encode(text, width, little, true);
                    assert!(
                        matches!(evaluate(&body, &cfg, Some(&bytes)), Verdict::Allow { .. }),
                        "marked {width} little={little} {text:?}"
                    );
                }
                // The unmarked pattern counts units and gives the
                // first no vote of its own, so a CJK word in front
                // of an escaped payload doesn't hide it on any
                // route.
                let one = encode(&format!("缓{esc}"), width, little, false);
                assert!(matches!(
                    evaluate(&body, &cfg, Some(&one)),
                    Verdict::Refuse(_)
                ));
                let two = encode(&format!("缓存{esc}"), width, little, false);
                assert!(
                    matches!(evaluate(&body, &cfg, Some(&two)), Verdict::Refuse(_)),
                    "unmarked {width} little={little}"
                );
                // Spacing is spacing and a word is a word, in any
                // encoding and with or without a mark: two
                // zero-width spaces or a line separator in front of
                // a container don't shelter it, while two CJK
                // characters there are prose the UTF-8 spelling
                // already ran.
                for mark in [false, true] {
                    for text in [
                        "\u{200b}\u{200b}[1e999]".to_string(),
                        "\u{200b}\u{200b}{\"a\":1,}".into(),
                        "\u{2028}[1e999]".into(),
                        "\u{200c}[1e999]".into(),
                        format!("🔑🔑{esc}"),
                        // Astral spacing through its surrogate
                        // pair, and spacing in any quantity: eight
                        // zero-width spaces used to push an unmarked
                        // body past the half-units line while the
                        // api routes saw the same container.
                        "\u{13430}[1e999]".into(),
                        "\u{e0020}[1e999]".into(),
                        "\u{e0100}[1e999]".into(),
                        "\u{1d173}[1e999]".into(),
                        "\u{1bca0}[1e999]".into(),
                        "\u{110bd}[1e999]".into(),
                        "\u{13441}[1e999]".into(),
                        format!("{}[1e999]", "\u{200b}".repeat(8)),
                        format!("{}[1e999]", "\u{200b}".repeat(100)),
                        format!("{}[1e999]", "\u{13430}".repeat(20)),
                        "(* (* c *) *) [1e999]".into(),
                        "[x, 0x1.8p9999]".into(),
                    ] {
                        let bytes = encode(&text, width, little, mark);
                        for sources in [&body, &input] {
                            assert!(
                                matches!(evaluate(sources, &cfg, Some(&bytes)), Verdict::Refuse(_)),
                                "{width} little={little} mark={mark} {text:.40}"
                            );
                        }
                    }
                    for text in ["缓存[1e999]", "缓存失效了, sadly.", "🔑🔑 the keys rotated"]
                    {
                        let bytes = encode(text, width, little, mark);
                        assert!(
                            matches!(evaluate(&body, &cfg, Some(&bytes)), Verdict::Allow { .. }),
                            "{width} little={little} mark={mark} {text:?}"
                        );
                    }
                }
            }
        }
        // Sparse binary whose units mostly don't fit isn't wide
        // text, however many zeroes it carries.
        let binary: Vec<u8> = (0..512u32)
            .flat_map(|n| [(n % 251) as u8, (n % 241) as u8, 0, 0])
            .collect();
        assert!(
            wide_text(&binary).is_none() || {
                let text = wide_text(&binary).unwrap();
                !crate::identity::looks_like_json(&text)
            }
        );
        // Mostly CJK units and zero units still don't fit, however
        // much spacing fits beside them.
        for width in [2, 4] {
            let cjk = encode(&format!("{}[1e999]", "缓存".repeat(20)), width, true, false);
            assert!(wide_text(&cjk).is_none(), "{width}");
            let zeroes = vec![0u8; width * 20];
            assert!(wide_text(&zeroes).is_none(), "{width}");
        }
    }

    /// Every copy of an api input or field answers, not only the
    /// last one per key. The credential check always read every
    /// copy because which one gh sends is its habit, while this
    /// guard kept the last, so a payload in the first of two inputs
    /// ran beside the token in the same place that refused. The
    /// copies are alternates, so their sizes don't add up, and a
    /// scalar flag on another command keeps pflag's rule outright.
    #[test]
    fn the_first_of_two_inputs_still_answers() {
        let cfg = Config::default();
        let payload = format!(
            "{{\"body\":\"{}\"}}",
            format!("{}{}", "A".repeat(9), r"\u0041").repeat(120)
        );
        let dir = std::env::temp_dir().join(format!("gh-paced-alternates-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            path.to_string_lossy().into_owned()
        };
        let bad = write("bad.json", &payload);
        let clean = write("clean.json", "{\"a\":1}");
        let big = write("big.md", &"word ".repeat(1000));
        let huge = write("huge.md", &"word ".repeat(2000));
        let judged = |line: Vec<String>| {
            let c = classify(&line, &Config::default());
            let s = body_sources(&c, &line[c.rest_start..], true);
            evaluate(&s, &cfg, None)
        };
        let api = |extra: &[&str]| {
            let mut line = argv(&["api", "-X", "POST", "repos/o/r/issues"]);
            line.extend(extra.iter().map(|s| s.to_string()));
            line
        };
        for line in [
            api(&["--input", &bad, "--input", &clean]),
            api(&["--input", &clean, "--input", &bad]),
            api(&["--input", &clean, "--input", &bad, "--input", &clean]),
            api(&[
                "-F",
                &format!("data=@{bad}"),
                "-F",
                &format!("data=@{clean}"),
            ]),
            api(&["-f", &format!("data={payload}"), "-f", "data=clean"]),
            api(&[
                "-f",
                &format!("data={payload}"),
                "-F",
                &format!("data=@{clean}"),
            ]),
            vec![
                "workflow".into(),
                "run".into(),
                "x.yml".into(),
                "-f".into(),
                format!("data={payload}"),
                "-f".into(),
                "data=clean".into(),
            ],
            api(&["--input", &huge, "--input", &clean]),
            api(&["-F", &format!("a=@{big}"), "-F", &format!("b=@{big}")]),
            api(&["-F", &format!("a[]=@{big}"), "-F", &format!("a[]=@{big}")]),
        ] {
            assert!(
                matches!(judged(line.clone()), Verdict::Refuse(_)),
                "{line:?}"
            );
        }
        for line in [
            // Alternates measure by their largest copy, since gh
            // can't send both bodies at once.
            api(&["--input", &big, "--input", &big]),
            api(&["-F", &format!("a=@{big}"), "-F", &format!("a=@{big}")]),
            // A scalar flag's last occurrence is the one gh reads.
            vec![
                "issue".into(),
                "create".into(),
                "-t".into(),
                "t".into(),
                "--body-file".into(),
                bad.clone(),
                "--body-file".into(),
                clean.clone(),
            ],
            vec![
                "issue".into(),
                "create".into(),
                "-t".into(),
                "t".into(),
                "--body-file".into(),
                huge,
                "--body-file".into(),
                clean,
            ],
        ] {
            assert!(
                matches!(judged(line.clone()), Verdict::Allow { .. }),
                "{line:?}: {:?}",
                judged(line.clone())
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An email is a certificate identity, and a pattern for one
    /// isn't a fetched URL. The target reading refused the first
    /// while nothing captured the second to judge at all.
    #[test]
    fn a_cert_identity_keeps_its_email_and_its_regex_is_judged() {
        for value in [
            "user@example.com",
            "first.last+tag@sub.example.co.uk",
            "user@intranet",
            "user@example.com.",
            "FAKE-SYNTH-123456@intranet",
            "https://github.com/o/r/.github/workflows/ci.yml@refs/heads/main",
            "https://tenant.example/o/r/.github/workflows/ci.yml@refs/tags/v1",
            "spiffe://example.org/workload",
            "urn:isbn:0451450523",
            "example.com",
            "127.0.0.1",
        ] {
            assert_eq!(
                cert_identity_credential(value, "octocat", false),
                None,
                "{value:?}"
            );
        }
        for value in [
            "https://user:FAKE-SYNTH-123456@example.com/x",
            "https://FAKE-SYNTH-123456@example.com/x",
            "https://example.com/x?access_token=FAKE-SYNTH-123456",
            "user:FAKE-SYNTH-123456@example.com",
            "user@example.com/path",
            "user@example.com:8443",
            "a@b@example.com",
            "user%40example.com",
            "user@example.com?token=FAKE-SYNTH-123456",
            "//FAKE-SYNTH-123456@example.com/x",
        ] {
            assert!(
                cert_identity_credential(value, "octocat", false).is_some(),
                "{value:?}"
            );
        }
        for value in [
            r"^user@example\.com$",
            r"^https://github\.com/o/r/\.github/workflows/.*@refs/heads/main$",
            ".*@example.com",
            "https://FAKE-SYNTH-123456@example.com/x",
        ] {
            assert_eq!(
                cert_identity_credential(value, "octocat", true),
                None,
                "{value:?}"
            );
        }
        for value in [
            "https://user:FAKE-SYNTH-123456@example.com/x",
            r"https://user:FAKE-SYNTH-123456\@example.com/x",
            "https://example.com/x?access_token=FAKE-SYNTH-123456",
            "user:FAKE%40example.com",
        ] {
            assert!(
                cert_identity_credential(value, "octocat", true).is_some(),
                "{value:?}"
            );
        }
        // Both flags are captured wherever they stand, in either
        // spelling, so the wrapper has something to judge.
        let c = classify(&argv(&["attestation", "verify"]), &Config::default());
        for rest in [
            argv(&[
                "artifact.bin",
                "--owner",
                "o",
                "--cert-identity",
                "user@example.com",
            ]),
            argv(&["artifact.bin", "--cert-identity=user@example.com"]),
            argv(&[
                "artifact.bin",
                "--cert-identity-regex",
                "^user@example\\.com$",
            ]),
            argv(&["artifact.bin", "--cert-identity-regex=^x$"]),
        ] {
            let parsed = target_args(&c, &rest);
            assert_eq!(parsed.named.len(), 1, "{rest:?}: {:?}", parsed.named);
            assert!(parsed.named[0].0.starts_with("cert-identity"));
        }
        let c = classify(&argv(&["pr", "view"]), &Config::default());
        assert_eq!(
            target_args(&c, &argv(&["--cert-identity-regex=^x$", "1"])).named,
            [("cert-identity-regex", "^x$".to_string())]
        );
    }
}
