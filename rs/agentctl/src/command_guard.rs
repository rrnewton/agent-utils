//! Opt-in Claude command guard (#2994 fleet-command-guard-hook).
//!
//! A launch profile with `command_guard: true` renders a PreToolUse hook
//! that refuses a small set of command forms agents reach for by accident:
//! process substitution, `/dev/` device paths (including discarding stderr
//! to a device), a filler `| head -0`, and Read/Write/Edit under `/dev/`.
//! The object form may also name `protected_roots` (and `allowed_roots`)
//! (#2999): an ordinary recursive walk (`grep -r`, `rg`, `ugrep -r`,
//! `find`/`bfs`, `du`) rooted at, above or unallowed under a protected
//! root is refused too. Roots are explicit absolute paths only -- no
//! filesystem-root or home default, so a fleet that wants those spells
//! them -- and the lane's own folder, embedded at render time from the
//! registered working directory (never the ambient hook cwd), is exempt
//! only under the same per-protected-root precedence as an allowed root.
//! That case is the same final bound, not a tool grammar: literal roots
//! in the ordinary forms, judged lexically against the hook cwd after a
//! metadata check that the root is a directory; a `cd` earlier in the
//! command, dynamic, glob, `~`, variables, `du --files0-from`, GNU
//! long-option abbreviations, unknown options taking a value, aliases,
//! scripts, symlinks' targets and other spellings of one tree are named
//! residuals, no traversal-depth or prune form is a pass, and a
//! redirected-stdin `rg` with no path in an unallowed cwd can refuse
//! (an explicit `-` says stdin plainly).
//! Merging stderr with `2>&1` is the mandated form and is never refused.
//!
//! This is an accident guard, not a security boundary. The Bash scan is
//! shell-aware for quotes, comments, escapes, heredocs, command
//! substitution, double-quoted `$(...)`, arithmetic, and a nested
//! `bash`/`sh -c` behind the common wrappers (`env` including `-S`,
//! `command`, `exec`, `time`, `timeout`, `xargs`, `find -exec`, `sudo`,
//! `nohup`, `setsid`, `stdbuf`, `nice`), but a determined or indirect
//! command can pass: variables and parameter or brace expansion, `eval`,
//! scripts and other interpreters, aliases and functions defined
//! elsewhere, a device path in a fully quoted word passed as an
//! ordinary argument (any unquoted part makes the word scannable),
//! a relative device path (`dev/null` after a `cd`, `./dev/null`,
//! `../dev/null` -- the scan knows no cwd), symlinks, dynamically built
//! words, another wrapper (`ssh`, `su`/`runuser`/`doas`, `flock -c`,
//! `watch`, `parallel`, a container or namespace tool, a wrapper option
//! this scan does not know), a filler inside a command substitution on
//! a pipe (`cmd | echo $(head -0)`), a line continuation splitting
//! a multi-character opener the scan reads as a unit (an ANSI-C
//! heredoc delimiter split after its `$`, and like split
//! quote/expansion openers; operators and `{fd}` are handled),
//! dynamic values deciding a coprocess or other command's shape
//! beyond one parser word, extglob/glob expansion results, and
//! tools other than Bash/Read/Write/Edit are residuals; in the other direction, a
//! compound's own stdin redirection after its close is not tracked, so
//! `cmd | (head -0) <file` still refuses, as can a glob used as a
//! command name where Bash takes a negation (`!(...)` is read as the
//! negated subshell it is with extglob off, no option state reaching
//! the hook), a coprocess body under a name the runtime rejects, or a
//! device path in a `case` extglob pattern, multiline included
//! (`case x in a) :;;` then `!(b|/dev/null)) cat;; esac` with extglob
//! on only matches text, but the word scan refuses its unquoted
//! alternative before any `case` context could excuse it).
//! A `file://` URL at a word or separator boundary (empty,
//! `localhost` or `127.0.0.1` authority, one percent decoding) is a
//! device path on the same terms; past that subset -- single-slash
//! encoded `file:/%64ev/null` or `file:/dev%2fnull`, a separator
//! before a dot segment (`file:///a:b/../dev/null`), other loopback or port
//! spellings, another host or scheme, a scheme attached to other
//! text, an encoded form past one decoding -- it is a residual, not
//! a URL parser (plain `file:/dev/null` is caught by the path scan).
//! A heredoc delimiter the hook cannot take exactly (ANSI-C bytes
//! that are no UTF-8 in one fragment, a character split across
//! fragments included; a `\u`/`\U` past ASCII short of the range
//! Bash drops whole; a control character other than tab or carriage
//! return, Bash's quoting bytes included; ANSI-C/locale quoting
//! inside a double-quoted expansion) fails closed, since guessing
//! it could hide what follows the body; the same text anywhere else
//! is ordinary data. This is the final bound: an opt-in accident
//! guard, not a Bash parser or a security boundary. Nesting, bracket lookahead
//! and wrapper chains are bounded and fail closed past the bound.
//! Refusals name a rule and a remedy only; they never echo the command or a path from it.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Value};

use crate::lean::{shell_quote, Decision};

/// Seconds Claude Code waits for the hook before it counts as failed.
const HOOK_TIMEOUT_SECONDS: u64 = 10;
/// Directory under the registry holding guard-only rendered settings.
const SETTINGS_DIRECTORY: &str = "command-guard-settings";
/// How deeply substitutions, nested shells and wrapper chains are
/// scanned. Past it the guard refuses rather than passing what it did
/// not inspect, or recursing until the hook's stack overflows.
const MAX_DEPTH: usize = 16;
/// Bracket/quote lookahead recursion bound, likewise fail-closed:
/// alternating `${$(...` recurses once per opener in `matching`.
const MAX_BRACKETS: usize = 64;
/// Most roots one profile may name per list (#2999): the hook command
/// carries them, so an unbounded list is an unbounded settings file.
const MAX_ROOTS: usize = 64;

/// One profile's `command_guard` setting (#2994/#2999). Both lists empty
/// is the plain `true` guard; `protected_roots` adds the recursive-walk
/// case, with `allowed_roots` its configured exemptions.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub(crate) struct GuardPolicy {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) protected_roots: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) allowed_roots: Vec<String>,
    /// Never from a profile: `agentctl solo` sets it for the one agent.
    #[serde(skip)]
    pub(crate) solo: Solo,
}

/// Whether the hook also keeps a solo login's agent from starting another
/// agent or a further terminal tab with a program other than agentctl.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, clap::ValueEnum)]
pub(crate) enum Solo {
    #[default]
    Off,
    /// Beside the rules of the profile's guard.
    Also,
    /// Nothing but that: the profile asks for no guard.
    Only,
}

/// Parse a profile's `command_guard` value: absent, `null` or `false`
/// is off, `true` is the guard alone, and an object may set
/// `protected_roots` and `allowed_roots`, absolute paths the fleet
/// spells itself (#2999; no root or home default is derived).
pub(crate) fn policy_from_value(
    value: Option<&Value>,
    label: &str,
) -> Result<Option<GuardPolicy>, String> {
    let object = match value {
        None | Some(Value::Null | Value::Bool(false)) => return Ok(None),
        Some(Value::Bool(true)) => return Ok(Some(GuardPolicy::default())),
        Some(Value::Object(object)) => object,
        Some(_) => {
            return Err(format!(
                "{label} command_guard must be true, false, or an object"
            ))
        }
    };
    let mut policy = GuardPolicy::default();
    for (key, item) in object {
        let list = match key.as_str() {
            "protected_roots" => &mut policy.protected_roots,
            "allowed_roots" => &mut policy.allowed_roots,
            _ => {
                return Err(format!(
                    "{label} command_guard has unknown key {key:?}; use protected_roots \
                     and/or allowed_roots"
                ))
            }
        };
        let items = item.as_array().ok_or_else(|| {
            format!("{label} command_guard.{key} must be an array of absolute paths")
        })?;
        if items.len() > MAX_ROOTS {
            return Err(format!(
                "{label} command_guard.{key} lists more than {MAX_ROOTS} roots"
            ));
        }
        for item in items {
            let path = item
                .as_str()
                .filter(|path| path.starts_with('/') && !path.chars().any(char::is_control))
                .ok_or_else(|| {
                    format!("{label} command_guard.{key} entries must be absolute paths")
                })?;
            if list.iter().any(|existing| existing == path) {
                return Err(format!("{label} command_guard.{key} names {path:?} twice"));
            }
            list.push(path.to_owned());
        }
    }
    if policy.protected_roots.is_empty() && !policy.allowed_roots.is_empty() {
        return Err(format!(
            "{label} command_guard.allowed_roots needs protected_roots: an allowed \
             root exempts a walk only from a protected one"
        ));
    }
    Ok(Some(policy))
}

/// The roots one hook call judges walks against (#2999), normalised to
/// lexical path parts: the configured lists, the lane's own folder as
/// one more exemption, and the hook input's cwd once `decide` reads it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Roots {
    protected: Vec<Vec<String>>,
    exempt: Vec<Vec<String>>,
    cwd: Option<Vec<String>>,
    solo: Solo,
}

impl Roots {
    pub(crate) fn with_solo(self, solo: Solo) -> Self {
        Self { solo, ..self }
    }

    pub(crate) fn new(protected: &[String], allowed: &[String], own: Option<&str>) -> Self {
        Self {
            protected: protected.iter().map(|path| path_parts(path)).collect(),
            exempt: allowed
                .iter()
                .map(String::as_str)
                .chain(own)
                .filter(|path| path.starts_with('/'))
                .map(path_parts)
                .collect(),
            cwd: None,
            solo: Solo::Off,
        }
    }
}

/// An absolute path's lexical parts, `.`, `..` and repeated separators
/// resolved. Symlinks are not followed, so another spelling of one
/// tree is a named residual (#2999).
fn path_parts(path: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part.to_owned()),
        }
    }
    parts
}

/// Where guard-only rendered settings live. A launch that is also
/// coordinator-lean keeps the lean file and puts both hooks in it.
pub(crate) fn settings_path(registry: &Path, agent: &str) -> PathBuf {
    registry
        .join(SETTINGS_DIRECTORY)
        .join(format!("{agent}.json"))
}

/// The PreToolUse settings the guard adds. The command ends in
/// `|| exit 2`, so a hook that cannot run blocks the call. Configured
/// roots and the lane's own folder -- the registered working directory
/// at render time, never an ambient cwd a walk could move (#2999) --
/// ride in the command, as the lean policy's lanes do; the plain guard
/// renders exactly the command it always did.
pub(crate) fn guard_settings(
    agentctl: &Path,
    registry: &Path,
    agent: &str,
    policy: &GuardPolicy,
    own_folder: &Path,
) -> Value {
    let mut words = vec![
        agentctl.display().to_string(),
        "--registry".to_owned(),
        registry.display().to_string(),
        "command-guard-hook".to_owned(),
        "--agent".to_owned(),
        agent.to_owned(),
    ];
    if !policy.protected_roots.is_empty() {
        for (flag, roots) in [
            ("--protected-root", &policy.protected_roots),
            ("--allowed-root", &policy.allowed_roots),
        ] {
            for root in roots {
                words.push(flag.to_owned());
                words.push(root.clone());
            }
        }
        words.push("--own-folder".to_owned());
        words.push(own_folder.display().to_string());
    }
    match policy.solo {
        Solo::Off => {}
        Solo::Also => words.push("--solo=also".to_owned()),
        Solo::Only => words.push("--solo=only".to_owned()),
    }
    let quoted: Vec<String> = words.iter().map(String::as_str).map(shell_quote).collect();
    let mut settings = json!({
        "hooks": {"PreToolUse": [{
            "matcher": "Bash|Read|Write|Edit",
            "hooks": [{
                "type": "command",
                "command": format!("{} || exit 2", quoted.join(" ")),
                "timeout": HOOK_TIMEOUT_SECONDS,
            }],
        }]},
    });
    if policy.solo != Solo::Off {
        // Its helpers are subagents of its own session: Claude Code's
        // standing orchestration, where the model has it.
        settings["ultracode"] = json!(true);
    }
    settings
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Rule {
    ProcessSubstitution,
    DevicePath,
    FillerHead,
    DeviceFile,
    TooDeep,
    UndecodableDelimiter,
    RecursiveRoot,
    SecondAgent,
}

impl Rule {
    fn message(self, coordinator: Option<&str>) -> String {
        let (rule, remedy) = match self {
            Self::ProcessSubstitution => (
                "process substitution (<(...) or >(...)) is refused",
                "Write the intermediate output to an absolute file in your lane's own folder and \
                 read that file, or use a plain pipe",
            ),
            Self::DevicePath => (
                "/dev/ device paths are refused, including discarding output or reading empty \
                 input from a device",
                "Redirect stderr to an absolute file in your lane's own folder (for example \
                 2><lane-folder>/stderr.log) so the failure stays readable, merge it with 2>&1 \
                 when one stream is wanted, or use a named ordinary file",
            ),
            Self::FillerHead => (
                "a filler pipe that keeps zero lines (| head -0 and its -n 0 / --lines=0 forms) \
                 is refused",
                "Drop the filler and read the output, bound the producer itself, or redirect \
                 stderr to an absolute file in your lane's own folder",
            ),
            Self::DeviceFile => (
                "Read, Write and Edit under /dev/ are refused",
                "Use an ordinary absolute file in your lane's own folder; redirect stderr to \
                 such a file rather than discarding it",
            ),
            Self::TooDeep => (
                "a command nested too deeply for the guard to inspect is refused",
                "Split it into plainer steps, with intermediate output in an absolute file \
                 in your lane's own folder",
            ),
            Self::UndecodableDelimiter => (
                "a heredoc delimiter the guard cannot take exactly (undecodable ANSI-C bytes, a \
                 control character other than tab or carriage return, or ANSI-C/locale quoting \
                 inside a double-quoted expansion) is refused, since guessing it could hide \
                 what follows the body",
                "Use a plain delimiter, or write its non-ASCII text literally or as one \
                 valid UTF-8 ANSI-C fragment",
            ),
            Self::RecursiveRoot => (
                "a recursive walk (grep -r, rg, ugrep -r, find/bfs or du) rooted at, above, \
                 or unallowed under a configured protected root is refused (a depth limit \
                 or prune is no pass, and a relative or default root with no usable cwd \
                 refuses rather than passing unjudged)",
                "Root the walk at your lane's own folder or a configured allowed root, \
                 name the one subtree or file you need, or read stdin with an explicit -",
            ),
            Self::SecondAgent => (
                "this login is solo: starting another agent, or a terminal tab for one, is refused",
                "Use subagents or a workflow inside this session, and a background command for \
                 long work",
            ),
        };
        let report = match coordinator {
            Some(name) => format!(
                "If this is a false positive, report it to your lane coordinator {name} \
                 (agentctl send {name} '<the rule and why the call is legitimate>')"
            ),
            None => "If this is a false positive, report it to your lane coordinator (no \
                     manager is recorded for this lane, so name the coordinator who started it)"
                .to_owned(),
        };
        format!("command-guard: {rule}. {remedy}. {report}; never bypass the guard.")
    }
}

/// Decide one PreToolUse call. `coordinator` is the lane coordinator's name
/// when the registry records one, for a false-positive report.
pub(crate) fn decide(
    input: &Value,
    coordinator: Option<&str>,
    roots: &Roots,
) -> Result<Decision, String> {
    let tool = input["tool_name"]
        .as_str()
        .ok_or("the hook input has no tool_name")?;
    let rule = match tool {
        "Bash" => {
            let command = input["tool_input"]["command"]
                .as_str()
                .ok_or("the Bash call has no command")?;
            let mut roots = roots.clone();
            roots.cwd = input["cwd"]
                .as_str()
                .filter(|cwd| cwd.starts_with('/'))
                .map(path_parts);
            // Two readings, because one ends at the first thing it refuses.
            let solo = std::mem::take(&mut roots.solo);
            let second = (solo != Solo::Off)
                .then(|| scan(command, 0, &roots.clone().with_solo(Solo::Only)))
                .flatten()
                .filter(|rule| *rule == Rule::SecondAgent);
            match solo {
                Solo::Only => second,
                Solo::Off | Solo::Also => second.or_else(|| scan(command, 0, &roots)),
            }
        }
        "Read" | "Write" | "Edit" => {
            let path = input["tool_input"]["file_path"]
                .as_str()
                .ok_or("the file call has no file_path")?;
            let absolute = if path.starts_with('/') {
                path.to_owned()
            } else if let Some(cwd) = input["cwd"].as_str().filter(|cwd| cwd.starts_with('/')) {
                format!("{cwd}/{path}")
            } else {
                // No cwd to resolve against: block (the settings' exit 2)
                // rather than pass a path that may be a device.
                return Err("the relative file call has no cwd".to_owned());
            };
            (roots.solo != Solo::Only && under_dev(&absolute)).then_some(Rule::DeviceFile)
        }
        _ => None,
    };
    Ok(match rule {
        Some(rule) => Decision::Deny(rule.message(coordinator)),
        None => Decision::Pass,
    })
}

/// Whether an absolute path is lexically under `/dev/` after resolving
/// `.`, `..` and repeated separators. Symlinks are not followed.
fn under_dev(path: &str) -> bool {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    parts.len() >= 2 && parts[0] == "dev"
}

/// Whether a word carries an absolute `/dev/` path, at its start, after
/// a separator such as `=` (for example `--output=/dev/null`), or attached
/// to an option cluster (`curl -so/dev/null`, `wget -qO/dev/null`,
/// `gcc -o/dev/null`). A relative `a/dev/null` is not one.
///
/// Linear in the word (#2994): a candidate's suffix stops at every
/// separator another candidate could follow, so suffixes never overlap
/// and a long `+/a+/a...` word cannot make the hook quadratic against
/// its timeout. A device path spelled with such a separator before a
/// `..` that resolves back under `/dev/` is a residual of that bound.
fn word_has_device(word: &Word) -> bool {
    let chars: Vec<char> = word.text.chars().collect();
    // Whose separator it is decides whether quoting matters (#2994,
    // checked against the real Bash, which hands the tool the same
    // argv either way). A tool's own separators survive quote removal,
    // so `dd of\=/dev/null`, `curl --output'='/dev/null`, a `,`/`:`/`;`
    // list, a `+`, a curl `@` file or a `{`/`(`/`[` in an option are
    // separators quoted, escaped or plain. Only `|` is shell grammar
    // here -- an extglob alternative when plain, while `a\|/dev/null`
    // and `'a|'/dev/null` are one literal argument. A device path that
    // is itself quoted discussion stays the caller's call: a fully
    // quoted word never reaches here as an ordinary argument.
    let plain = |index: usize| word.plain.get(index).copied().unwrap_or(false);
    let tool = |c: char| matches!(c, '=' | ',' | ':' | ';' | '{' | '(' | '[' | '+' | '@');
    // A local `file:` URL (#2994, checked against curl): an empty or
    // `localhost`/`127.0.0.1` authority (either case, `file:////`) names
    // a local path and percent escapes are decoded once (`%2f`,
    // `%64ev`), while another host is rejected by the tool, not read
    // here. `file:/dev/null` needs none of this -- the slash scan
    // below already takes it. The scheme must sit at the word's start
    // or a separator (`--url=file:///...`, never `xfile:///...` or
    // `https://host/file:///...`), and the URL stops at every
    // separator another candidate could follow, as a path suffix
    // does, so the scan stays linear.
    let file_url = (0..chars.len()).any(|index| {
        let boundary =
            index == 0 || tool(chars[index - 1]) || (chars[index - 1] == '|' && plain(index - 1));
        if !boundary
            || !chars[index..]
                .iter()
                .take(5)
                .collect::<String>()
                .eq_ignore_ascii_case("file:")
            || chars.get(index + 5) != Some(&'/')
            || chars.get(index + 6) != Some(&'/')
        {
            return false;
        }
        let end = (index + 7..chars.len())
            .find(|at| {
                chars[*at] == '\u{1}'
                    || tool(chars[*at])
                    || (plain(*at) && matches!(chars[*at], '}' | ']' | ')' | '|'))
            })
            .unwrap_or(chars.len());
        let rest = &chars[index + 7..end];
        let Some(slash) = rest.iter().position(|c| *c == '/') else {
            return false;
        };
        let authority: String = rest[..slash].iter().collect();
        if !(authority.is_empty()
            || authority.eq_ignore_ascii_case("localhost")
            || authority == "127.0.0.1")
        {
            return false;
        }
        let mut path = String::new();
        let mut at = slash;
        while at < rest.len() {
            let decoded = (rest[at] == '%')
                .then(|| {
                    let high = rest.get(at + 1)?.to_digit(16)?;
                    let low = rest.get(at + 2)?.to_digit(16)?;
                    Some(char::from((high * 16 + low) as u8))
                })
                .flatten();
            match decoded {
                Some(character) => {
                    path.push(character);
                    at += 3;
                }
                None => {
                    path.push(rest[at]);
                    at += 1;
                }
            }
        }
        under_dev(&path)
    });
    if file_url {
        return true;
    }
    // Where a leading option cluster ends, computed once.
    let cluster = if chars.first() == Some(&'-') {
        1 + chars[1..]
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric() || **c == '-')
            .count()
    } else {
        0
    };
    chars.iter().enumerate().any(|(index, character)| {
        if *character != '/' {
            return false;
        }
        let before_ok = index == 0
            || tool(chars[index - 1])
            || (chars[index - 1] == '|' && plain(index - 1))
            // An option cluster and nothing else before the slash; its
            // letters reach the tool quoted or not (`curl '-so'/...`).
            || (cluster > 0 && index == cluster);
        if !before_ok {
            return false;
        }
        // A URL authority (scheme://dev/...) is not a local path.
        if index > 0 && chars[index - 1] == ':' && chars.get(index + 1) == Some(&'/') {
            return false;
        }
        let suffix: String = chars[index..]
            .iter()
            .enumerate()
            .take_while(|(offset, c)| {
                // Stop at every separator a candidate could follow,
                // on the same terms as above, so suffixes never overlap
                // however the separators were quoted.
                **c != '\u{1}'
                    && !tool(**c)
                    && !(plain(index + offset) && matches!(c, '}' | ']' | ')' | '|'))
            })
            .map(|(_, c)| c)
            .collect();
        under_dev(&suffix)
    })
}

#[derive(Clone, Debug, Default)]
struct Word {
    text: String,
    /// Some part was unquoted (a device path there is a path, not a pattern).
    unquoted: bool,
    /// Some part was quoted or escaped (a heredoc delimiter then has no expansion).
    quoted: bool,
    /// Per character of `text`, whether it was unquoted literal text
    /// (#2994). One bool per word lost the positions Bash judges: the
    /// name and `=` of an assignment (`a='1'` is one, `'a=1'` and
    /// `a\=1` are command names) and a device separator (`a\|/...`).
    /// An expansion placeholder is never plain.
    plain: Vec<bool>,
    redirect_target: bool,
    /// Unquoted `[`/`]`, in order, and whether the word opens with one:
    /// only there does an array element take a bracketed subscript or
    /// glob (`a=([(])`), a quoted `'['` being plain text.
    brackets: Vec<char>,
    starts_bracket: bool,
    /// A `(` follows at once, with no space (`a=(`, never `a= (`).
    attached_paren: bool,
    /// A redirection operator follows at once: only then are digits a
    /// descriptor (`2>out`), never a command named `2`.
    attached_redirect: bool,
    /// The `time` keyword, where Bash takes one (a pipeline's start
    /// or a compound, never a pipeline component, an assignment or
    /// redirection prefix, or a wrapper's argument, where it is the
    /// external tool). Only the tokenizer knows, so it records it.
    time_keyword: bool,
    /// An ANSI-C fragment whose bytes `text` does not hold exactly
    /// (#2994). Only a heredoc delimiter cares: elsewhere the
    /// inexact part can neither create nor remove an ASCII form
    /// the guard judges (a separator, a device name, a count).
    undecodable: bool,
}

impl Word {
    fn push(&mut self, character: char, plain: bool) {
        self.text.push(character);
        self.plain.push(plain);
    }

    fn push_str(&mut self, text: &str, plain: bool) {
        for character in text.chars() {
            self.push(character, plain);
        }
    }
}

#[derive(Clone, Debug)]
enum Token {
    Word(Word),
    Pipe,
    Separator,
    /// `;;`, `;&` or `;;&`: ends a `case` arm, so a pattern follows.
    CaseTerminator,
    /// A redirection operator, even one with no word (`>&2`, a heredoc):
    /// a redirect-only pipeline component is still a component.
    Redirect,
    Open,
    Close,
}

struct Heredoc {
    delimiter: String,
    quoted: bool,
    strip_tabs: bool,
}

/// Whether Bash matches an unquoted `[...]` as a whole while
/// tokenizing, so a comment, heredoc or other operator inside it is
/// text (#2994): an element of an array assignment opening with one
/// (`a=([1<<2]=x [a #b])`). Deciding this in the segment scan is too
/// late -- the tokenizer has already eaten the closing bracket as a
/// heredoc delimiter or a comment, leaving the data frame open over
/// the rest. An extglob needs no such context: the tokenizer consumes
/// the whole pattern as part of its word (see `Scanner::extglob`), as
/// Bash does, so no operator inside one is ever a token.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Bracket {
    None,
    Element,
}

struct Scanner {
    chars: Vec<char>,
    position: usize,
    depth: usize,
    rule: Option<Rule>,
    /// Work left for lookahead (`matching`, arithmetic and quote skips).
    /// A failed lookahead consumes nothing, so unterminated text repeated
    /// through a command (`a[x; a[x; ...`, `((x; ((x; ...` -- invalid
    /// Bash, but the hook still has to answer) would otherwise rescan the
    /// tail per repetition and run out its timeout quadratically. The
    /// budget is a multiple of the input: ordinary nesting rescans a
    /// bracket only a few times, and once it is spent a bracket reads as
    /// unterminated, which consumes the tail once rather than per token.
    lookahead: usize,
    brackets: usize,
    /// Reading a heredoc delimiter: Bash expands nothing there, so an
    /// expansion or backtick is literal delimiter text, not a run.
    literal: bool,
    roots: Roots,
}

impl Scanner {
    fn new(text: &str, depth: usize, roots: &Roots) -> Self {
        let chars: Vec<char> = text.chars().collect();
        let lookahead = chars.len().saturating_mul(16).saturating_add(1024);
        Self {
            chars,
            position: 0,
            depth,
            rule: None,
            lookahead,
            brackets: 0,
            literal: false,
            roots: roots.clone(),
        }
    }

    /// Charge one lookahead step; false once the budget is spent.
    fn charge(&mut self) -> bool {
        if self.lookahead == 0 {
            return false;
        }
        self.lookahead -= 1;
        true
    }
}

fn scan(command: &str, depth: usize, roots: &Roots) -> Option<Rule> {
    scan_piped(command, depth, false, roots)
}

/// Scan a command whose stdin is a pipe when `piped`: a nested shell or
/// an `env -S` string after a pipe inherits it, so its `head -0` is the
/// same filler as a direct one (#2994).
fn scan_piped(command: &str, depth: usize, piped: bool, roots: &Roots) -> Option<Rule> {
    if depth > MAX_DEPTH {
        return Some(Rule::TooDeep);
    }
    let mut scanner = Scanner::new(command, depth, roots);
    let tokens = scanner.tokenize();
    if roots.solo == Solo::Only {
        // What stopped the reading must not hide a second agent before it.
        let commands = segments_rule(&tokens, depth, piped, roots);
        return commands
            .filter(|rule| *rule == Rule::SecondAgent)
            .or(scanner.rule);
    }
    scanner
        .rule
        .or_else(|| segments_rule(&tokens, depth, piped, roots))
}

/// Scan only the substitutions in `text`: an unquoted heredoc body, a
/// here-string's expansion, arithmetic, or a parameter expansion, where
/// the surrounding text is data or arithmetic rather than commands.
fn scan_substitutions(text: &str, depth: usize, roots: &Roots) -> Option<Rule> {
    if depth > MAX_DEPTH {
        return Some(Rule::TooDeep);
    }
    let mut scanner = Scanner::new(text, depth, roots);
    while scanner.position < scanner.chars.len() && scanner.rule.is_none() {
        match scanner.chars[scanner.position] {
            '\\' => scanner.position += 2,
            '$' if matches!(scanner.peek(1), Some('(' | '{' | '[')) => {
                scanner.expansion();
            }
            '`' => scanner.backtick(),
            _ => scanner.position += 1,
        }
    }
    scanner.rule
}

/// One ANSI-C `$'...'` body, from just past the opening quote: its
/// text, the index past the closing quote, and whether the text is
/// inexact (#2994, checked against the real Bash). Reading `\t` as a
/// bare `t` made `<<$'D\tE'` wait for a delimiter Bash never writes,
/// hiding what ran after the real one. Bash finds the closing quote
/// by backslash pairs before it decodes anything, so `$'\c\\'`
/// (control-backslash) closes where a decode-first scan ate the
/// rest of the command, and this does the same. The escapes are
/// Bash's: the control letters, `\xHH`, up to three octal digits,
/// `\uHHHH`/`\UHHHHHHHH` (ASCII exact, `\U` at or past `0x80000000`
/// dropped whole), `\cX` (`\c?` is DEL, `\c\X` takes the backslash
/// as the control and `X` literally unless `X` is itself a
/// backslash, a `\c` at the closing quote stays literal, as does
/// any escape Bash does not know, `\q` and `\x` with no digits
/// included), and a NUL ends the text (`$'A\0B'` is `A`). Bytes, not
/// characters, so `$'\xC3\xA9'` is the `é` a heredoc line can hold.
///
/// What one `String` cannot hold exactly is flagged rather than
/// modelled: bytes that are no UTF-8 in this fragment (`\xff`, a
/// character split across fragments, byte-oriented `\cé`) and a
/// `\u`/`\U` past ASCII short of the dropped range, which a C locale
/// leaves literal, a UTF-8 one decodes, and Bash extends past the
/// scalars (`\uD800`, `\U7FFFFFFF`). The text keeps a best effort
/// (a scalar, else the replacement character) and only a heredoc
/// delimiter, the one place the exact bytes decide what runs,
/// refuses the flag. `budget`, when given, is the lookahead charge:
/// a step past it stops where it stands, as the other quote skips do.
fn ansi_c(
    chars: &[char],
    mut index: usize,
    mut budget: Option<&mut usize>,
) -> (String, usize, bool) {
    // The span first, by backslash pairs; decoding is bounded by it.
    let mut scan = index;
    let (span_end, end) = loop {
        let Some(c) = chars.get(scan) else {
            break (chars.len(), chars.len());
        };
        if let Some(budget) = budget.as_deref_mut() {
            if *budget == 0 {
                return (String::new(), scan, false);
            }
            *budget -= 1;
        }
        match c {
            '\'' => break (scan, scan + 1),
            '\\' => scan += 2,
            _ => scan += 1,
        }
    };
    let chars = &chars[..span_end];
    let mut bytes: Vec<u8> = Vec::new();
    let mut truncated = false;
    let mut inexact = false;
    fn push(bytes: &mut Vec<u8>, truncated: &mut bool, new: &[u8]) {
        for byte in new {
            if *truncated {
                return;
            }
            if *byte == 0 {
                *truncated = true;
                return;
            }
            bytes.push(*byte);
        }
    }
    // Up to `most` digits of `radix` at `index`, advancing it.
    let digits = |chars: &[char], index: &mut usize, most: usize, radix: u32| {
        let mut value = None;
        for _ in 0..most {
            let Some(digit) = chars.get(*index).and_then(|c| c.to_digit(radix)) else {
                break;
            };
            value = Some(value.unwrap_or(0) * radix + digit);
            *index += 1;
        }
        value
    };
    while let Some(c) = chars.get(index).copied() {
        index += 1;
        match c {
            '\\' => {
                let Some(next) = chars.get(index).copied() else {
                    push(&mut bytes, &mut truncated, b"\\");
                    break;
                };
                index += 1;
                let simple = match next {
                    'a' => Some(7),
                    'b' => Some(8),
                    'e' | 'E' => Some(27),
                    'f' => Some(12),
                    'n' => Some(10),
                    'r' => Some(13),
                    't' => Some(9),
                    'v' => Some(11),
                    '\\' | '\'' | '"' | '?' => Some(next as u8),
                    _ => None,
                };
                if let Some(byte) = simple {
                    push(&mut bytes, &mut truncated, &[byte]);
                } else if next == 'x' {
                    match digits(chars, &mut index, 2, 16) {
                        Some(value) => push(&mut bytes, &mut truncated, &[value as u8]),
                        None => push(&mut bytes, &mut truncated, b"\\x"),
                    }
                } else if matches!(next, 'u' | 'U') {
                    let most = if next == 'u' { 4 } else { 8 };
                    match digits(chars, &mut index, most, 16) {
                        // Dropped whole in either locale, so it can
                        // join `/de` to `v/null` and must not read
                        // as a replacement character standing there.
                        Some(value) if value >= 0x8000_0000 => {}
                        Some(value) => {
                            inexact |= value >= 0x80 && !truncated;
                            let character = char::from_u32(value).unwrap_or('\u{fffd}');
                            let mut buffer = [0; 4];
                            push(
                                &mut bytes,
                                &mut truncated,
                                character.encode_utf8(&mut buffer).as_bytes(),
                            );
                        }
                        None => push(&mut bytes, &mut truncated, format!("\\{next}").as_bytes()),
                    }
                } else if next == 'c' {
                    match chars.get(index).copied() {
                        Some('\\') => {
                            index += 1;
                            push(&mut bytes, &mut truncated, &[0x1c]);
                            // A second backslash is the pair's own and
                            // goes with it; anything else stays literal
                            // (`\c\n` is control-backslash then `n`,
                            // `\c\'X` keeps the quote and the `X`).
                            if let Some(literal) = chars.get(index).copied() {
                                index += 1;
                                if literal != '\\' {
                                    let mut buffer = [0; 4];
                                    push(
                                        &mut bytes,
                                        &mut truncated,
                                        literal.encode_utf8(&mut buffer).as_bytes(),
                                    );
                                }
                            }
                        }
                        Some(control) => {
                            index += 1;
                            if control == '?' {
                                push(&mut bytes, &mut truncated, &[127]);
                            } else {
                                // Byte-oriented: `\cé` masks the first
                                // UTF-8 byte and leaves the rest, which
                                // the UTF-8 check below then flags.
                                let mut buffer = [0; 4];
                                let encoded = control.encode_utf8(&mut buffer).as_bytes();
                                let mut masked = encoded.to_vec();
                                masked[0] &= 0x1f;
                                push(&mut bytes, &mut truncated, &masked);
                            }
                        }
                        None => push(&mut bytes, &mut truncated, b"\\c"),
                    }
                } else if next.is_digit(8) {
                    index -= 1;
                    let value = digits(chars, &mut index, 3, 8).unwrap_or(0);
                    push(&mut bytes, &mut truncated, &[(value & 0xff) as u8]);
                } else {
                    push(&mut bytes, &mut truncated, b"\\");
                    let mut buffer = [0; 4];
                    push(
                        &mut bytes,
                        &mut truncated,
                        next.encode_utf8(&mut buffer).as_bytes(),
                    );
                }
            }
            _ => {
                let mut buffer = [0; 4];
                push(
                    &mut bytes,
                    &mut truncated,
                    c.encode_utf8(&mut buffer).as_bytes(),
                );
            }
        }
    }
    inexact |= std::str::from_utf8(&bytes).is_err();
    (String::from_utf8_lossy(&bytes).into_owned(), end, inexact)
}

/// Bash quote removal over one unquoted span: quotes and escapes come
/// off, their contents stay (`$(echo 'a\b')` keeps the backslash a
/// single quote protected; an ANSI-C `$'D\tE'` is decoded, so a
/// literal `<<$(echo $'D\tE')` ends at the line Bash ends it at).
fn quote_removed(chars: &[char]) -> (String, bool) {
    let mut text = String::new();
    let mut inexact = false;
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '\\' => match chars.get(index + 1) {
                Some('\n') | None => index += 2,
                Some(next) => {
                    text.push(*next);
                    index += 2;
                }
            },
            '$' if chars.get(index + 1) == Some(&'\'') => {
                let (decoded, end, flag) = ansi_c(chars, index + 2, None);
                inexact |= flag;
                text.push_str(&decoded);
                index = end;
            }
            '$' if chars.get(index + 1) == Some(&'"') => index += 1,
            '\'' => {
                index += 1;
                while index < chars.len() && chars[index] != '\'' {
                    text.push(chars[index]);
                    index += 1;
                }
                index += 1;
            }
            '"' => {
                index += 1;
                while index < chars.len() && chars[index] != '"' {
                    if chars[index] == '\\'
                        && matches!(chars.get(index + 1), Some('$' | '`' | '"' | '\\'))
                    {
                        index += 1;
                    } else if chars[index] == '\\' && chars.get(index + 1) == Some(&'\n') {
                        index += 2;
                        continue;
                    }
                    if index < chars.len() && chars[index] != '"' {
                        text.push(chars[index]);
                        index += 1;
                    }
                }
                index += 1;
            }
            c => {
                text.push(c);
                index += 1;
            }
        }
    }
    (text, inexact)
}

impl Scanner {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.position + ahead).copied()
    }

    fn note(&mut self, rule: Option<Rule>) {
        if self.rule.is_none() {
            self.rule = rule;
        }
    }

    /// Index just past the bracket matching the one at `start`, shell-aware
    /// for quotes, escapes, backticks and nested expansions. An
    /// unterminated bracket runs to the end.
    fn matching(&mut self, start: usize, open: char, close: char) -> usize {
        self.bounded(|scanner| scanner.matching_inner(start, open, close))
    }

    /// Run one recursive lookahead step under [`MAX_BRACKETS`].
    fn bounded(&mut self, step: impl FnOnce(&mut Self) -> usize) -> usize {
        if self.brackets >= MAX_BRACKETS {
            self.note(Some(Rule::TooDeep));
            return self.chars.len();
        }
        self.brackets += 1;
        let end = step(self);
        self.brackets -= 1;
        end
    }

    fn matching_inner(&mut self, start: usize, open: char, close: char) -> usize {
        let mut depth = 0usize;
        let mut index = start;
        while index < self.chars.len() && self.charge() {
            match self.chars[index] {
                '\\' => index += 2,
                '\'' => index = self.skip_single(index, false),
                '"' => index = self.skip_double(index),
                '`' => index = self.skip_backtick(index),
                '$' if self.chars.get(index + 1) == Some(&'\'') => {
                    index = self.skip_single(index + 1, true);
                }
                '$' if self.chars.get(index + 1) == Some(&'(') && open != '(' => {
                    index = self.matching(index + 1, '(', ')');
                }
                '$' if self.chars.get(index + 1) == Some(&'{') && open != '{' => {
                    index = self.matching(index + 1, '{', '}');
                }
                c if c == open => {
                    depth += 1;
                    index += 1;
                }
                c if c == close => {
                    depth -= 1;
                    index += 1;
                    if depth == 0 {
                        return index;
                    }
                }
                _ => index += 1,
            }
        }
        self.chars.len()
    }

    /// Past a single-quoted span; an ANSI-C one is escape-aware, so
    /// `$'D\'E'` does not close at its escaped quote.
    fn skip_single(&mut self, start: usize, ansi: bool) -> usize {
        if ansi {
            return ansi_c(&self.chars, start + 1, Some(&mut self.lookahead)).1;
        }
        let mut index = start + 1;
        while index < self.chars.len() && self.chars[index] != '\'' && self.charge() {
            index += 1;
        }
        (index + 1).min(self.chars.len())
    }

    fn skip_backtick(&mut self, start: usize) -> usize {
        let mut index = start + 1;
        while index < self.chars.len() && self.charge() {
            match self.chars[index] {
                '\\' => index += 2,
                '`' => return index + 1,
                _ => index += 1,
            }
        }
        self.chars.len()
    }

    fn skip_double(&mut self, start: usize) -> usize {
        self.bounded(|scanner| scanner.skip_double_inner(start))
    }

    fn skip_double_inner(&mut self, start: usize) -> usize {
        let mut index = start + 1;
        while index < self.chars.len() && self.charge() {
            match self.chars[index] {
                '\\' => index += 2,
                '"' => return index + 1,
                '`' => index = self.skip_backtick(index),
                '$' if self.chars.get(index + 1) == Some(&'(') => {
                    index = self.matching(index + 1, '(', ')');
                }
                '$' if self.chars.get(index + 1) == Some(&'{') => {
                    index = self.matching(index + 1, '{', '}');
                }
                _ => index += 1,
            }
        }
        self.chars.len()
    }

    fn text(&self, start: usize, end: usize) -> String {
        self.chars[start.min(end)..end.min(self.chars.len())]
            .iter()
            .collect()
    }

    /// Consume a `$(...)`, `$((...))`, `${...}` or `$[...]` at the `$`,
    /// scanning what would run.
    ///
    /// `$((` is ambiguous, and Bash resolves it by the closing parens,
    /// not the opener (#2994, checked against the real Bash): the paren
    /// that brings the depth back to one must be followed at once by the
    /// closing paren. So `$((a<(b)))`, `$((1+(2)+(3)))` and even
    /// `$((echo hi))` (an arithmetic syntax error; nothing runs) are
    /// arithmetic, while `$((cat /dev/null); echo x)`,
    /// `$((echo hi); (echo bye))`, `$((echo hi) )` and `$((1+(2)) )` are
    /// command substitutions whose subshells really run, and are scanned
    /// as commands.
    /// The span of the expansion at the cursor: its end, brackets and
    /// whether `$((` resolved as arithmetic.
    fn expansion_span(&mut self) -> (usize, char, char, bool) {
        let start = self.position;
        let (open, close) = match self.peek(1) {
            Some('{') => ('{', '}'),
            Some('[') => ('[', ']'),
            _ => ('(', ')'),
        };
        let arithmetic = if open == '(' && self.peek(2) == Some('(') {
            self.arithmetic_end(start + 1)
        } else {
            None
        };
        let end = arithmetic.unwrap_or_else(|| self.matching(start + 1, open, close));
        (end, open, close, arithmetic.is_some())
    }

    /// Consume an expansion or backtick as heredoc delimiter text
    /// (#2994, checked against the real Bash): Bash expands nothing in
    /// a delimiter, so `<<$(echo D)`, `<<${x:-D}` and `` <<`echo D` ``
    /// end only at that literal line and the substitution never runs.
    /// Reading it as a placeholder hid everything after the real
    /// delimiter in the body. Quote removal still applies unquoted
    /// (`$(echo 'D E')` is `$(echo D E)`); inside double quotes the
    /// span is verbatim (`"$(echo 'D')"` keeps its single quotes), and
    /// quotes inside the span do not make the body quoted.
    fn literal_expansion(&mut self, word: &mut Word, raw: bool) {
        let start = self.position;
        let end = if self.peek(0) == Some('`') {
            self.skip_backtick(start)
        } else {
            self.expansion_span().0
        };
        self.position = end;
        let span = &self.chars[start..end.min(self.chars.len())];
        let (text, inexact) = if raw {
            (span.iter().collect(), false)
        } else {
            quote_removed(span)
        };
        // Bash does not keep `$'...'`/`$"..."` verbatim inside a
        // double-quoted expansion (`<<"$(echo $'D')"` ends at
        // `$(echo 'D')`); refuse that exotic form rather than model
        // its quote removal (#2994 final bound).
        word.undecodable |= inexact
            || (raw
                && span
                    .windows(2)
                    .any(|pair| pair[0] == '$' && matches!(pair[1], '\'' | '"')));
        word.push_str(&text, !raw);
    }

    fn expansion(&mut self) {
        let start = self.position;
        let (end, open, close, arithmetic) = self.expansion_span();
        let inner_end = if end > start + 2 && self.chars.get(end - 1) == Some(&close) {
            end - 1
        } else {
            end
        };
        let inner = self.text(start + 2, inner_end);
        self.position = end;
        let rule = if open == '(' && !arithmetic {
            scan(&inner, self.depth + 1, &self.roots)
        } else {
            scan_substitutions(&inner, self.depth + 1, &self.roots)
        };
        self.note(rule);
    }

    fn backtick(&mut self) {
        let start = self.position;
        let end = self.skip_backtick(start);
        let inner_end = if end > start + 1 && self.chars.get(end - 1) == Some(&'`') {
            end - 1
        } else {
            end
        };
        let inner = self
            .text(start + 1, inner_end)
            .replace("\\`", "`")
            .replace("\\$", "$");
        self.position = end;
        self.note(scan(&inner, self.depth + 1, &self.roots));
    }

    fn single_quoted(&mut self, word: &mut Word, ansi: bool) {
        word.quoted = true;
        if ansi {
            let (text, end, inexact) = ansi_c(&self.chars, self.position + 1, None);
            self.position = end;
            word.undecodable |= inexact;
            word.push_str(&text, false);
            return;
        }
        self.position += 1;
        while let Some(c) = self.peek(0) {
            self.position += 1;
            match c {
                '\'' => return,
                _ => word.push(c, false),
            }
        }
    }

    fn double_quoted(&mut self, word: &mut Word) {
        word.quoted = true;
        self.position += 1;
        while let Some(c) = self.peek(0) {
            match c {
                '"' => {
                    self.position += 1;
                    return;
                }
                '\\' => match self.peek(1) {
                    Some('\n') => self.position += 2,
                    Some(next @ ('$' | '`' | '"' | '\\')) => {
                        word.push(next, false);
                        self.position += 2;
                    }
                    _ => {
                        word.push('\\', false);
                        self.position += 1;
                    }
                },
                '$' if matches!(self.peek(1), Some('(' | '{' | '[')) => {
                    if self.literal {
                        self.literal_expansion(word, true);
                    } else {
                        self.expansion();
                        word.push('\u{1}', false);
                    }
                }
                '`' => {
                    if self.literal {
                        self.literal_expansion(word, true);
                    } else {
                        self.backtick();
                        word.push('\u{1}', false);
                    }
                }
                _ => {
                    word.push(c, false);
                    self.position += 1;
                }
            }
        }
    }

    /// Consume `name[arithmetic]=` at the cursor, scanning only the
    /// subscript's substitutions (#2994): `a[i<(j)]=1` is an arithmetic
    /// comparison, where the same text as an ordinary argument
    /// (`echo a[i<(j)]=1`) really is a process substitution, so the
    /// caller offers this only in command position.
    fn assignment_subscript(&mut self, word: &mut Word) -> bool {
        let start = self.position;
        let mut index = start;
        while self
            .chars
            .get(index)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
        {
            index += 1;
        }
        let name = &self.chars[start..index];
        if name.is_empty()
            || !(name[0].is_ascii_alphabetic() || name[0] == '_')
            || self.chars.get(index) != Some(&'[')
        {
            return false;
        }
        let end = self.matching(index, '[', ']');
        if end == 0 || self.chars.get(end - 1) != Some(&']') {
            return false;
        }
        let suffix = match (self.chars.get(end), self.chars.get(end + 1)) {
            (Some('='), _) => 1,
            (Some('+'), Some('=')) => 2,
            _ => return false,
        };
        let inner = self.text(index + 1, end - 1);
        word.unquoted = true;
        let name = self.text(start, index);
        let operator = self.text(end, end + suffix);
        word.push_str(&name, true);
        word.push('[', true);
        word.push('\u{1}', false);
        word.push(']', true);
        word.push_str(&operator, true);
        self.position = end + suffix;
        self.note(scan_substitutions(&inner, self.depth + 1, &self.roots));
        true
    }

    /// The end of a `((...))` arithmetic form at `start`, when it is one
    /// (#2994). Bash decides the same way: the paren that brings
    /// the depth back to one must be followed at once by the closing
    /// paren, so `((a<(b)))` and `for ((i=0;i<(n);i++))` are arithmetic
    /// while `((echo hi); (echo bye))` and `((a) )` are subshells whose
    /// commands the ordinary scan must still see.
    fn arithmetic_end(&mut self, start: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut index = start;
        while index < self.chars.len() && self.charge() {
            match self.chars[index] {
                '\\' => index += 2,
                '\'' => index = self.skip_single(index, false),
                '"' => index = self.skip_double(index),
                '`' => index = self.skip_backtick(index),
                '$' if self.chars.get(index + 1) == Some(&'\'') => {
                    index = self.skip_single(index + 1, true);
                }
                '$' if self.chars.get(index + 1) == Some(&'(') => {
                    index = self.matching(index + 1, '(', ')');
                }
                '$' if self.chars.get(index + 1) == Some(&'{') => {
                    index = self.matching(index + 1, '{', '}');
                }
                '(' => {
                    depth += 1;
                    index += 1;
                }
                ')' => {
                    depth -= 1;
                    index += 1;
                    if depth == 1 {
                        return (self.chars.get(index) == Some(&')')).then_some(index + 1);
                    }
                    if depth == 0 {
                        return None;
                    }
                }
                _ => index += 1,
            }
        }
        None
    }

    /// Consume one quoted, escaped or expanding fragment of a word
    /// when the cursor is at one, in every word context -- an ordinary
    /// word, an array `[...]` and an extglob alike, since Bash quotes
    /// and expands the same way in all three and what runs (a
    /// substitution) is scanned in all three (#2994).
    fn fragment(&mut self, word: &mut Word) -> bool {
        match self.peek(0) {
            Some('\\') => match self.peek(1) {
                Some('\n') => self.position += 2,
                Some(next) => {
                    word.quoted = true;
                    // An escaped metacharacter is data, but the word is
                    // still unquoted text for a device path (\/dev/...).
                    word.unquoted = true;
                    word.push(next, false);
                    self.position += 2;
                }
                None => self.position += 1,
            },
            Some('\'') => self.single_quoted(word, false),
            Some('"') => self.double_quoted(word),
            Some('`') => {
                word.unquoted = true;
                if self.literal {
                    self.literal_expansion(word, false);
                } else {
                    self.backtick();
                    word.push('\u{1}', false);
                }
            }
            Some('$') if self.peek(1) == Some('\'') => {
                self.position += 1;
                self.single_quoted(word, true);
            }
            Some('$') if self.peek(1) == Some('"') => {
                self.position += 1;
                self.double_quoted(word);
            }
            Some('$') if matches!(self.peek(1), Some('(' | '{' | '[')) => {
                word.unquoted = true;
                if self.literal {
                    self.literal_expansion(word, false);
                } else {
                    self.expansion();
                    word.push('\u{1}', false);
                }
            }
            _ => return false,
        }
        true
    }

    /// `index`, past any line continuations there:     /// Bash removes them before it tokenizes, so `@\` at a
    /// line's end still opens an extglob and `a=\` an array.
    fn after_continuations(&self, mut index: usize) -> usize {
        while self.chars.get(index) == Some(&'\\') && self.chars.get(index + 1) == Some(&'\n') {
            index += 2;
        }
        index
    }

    fn skip_continuations(&mut self) {
        self.position = self.after_continuations(self.position);
    }

    /// A command-position `!(` as a negated subshell (#2994). Bash
    /// reads it that way with extglob off -- its default, and what
    /// `shopt -u extglob` restores -- and as a glob command name with
    /// extglob on, and the hook is given no option state: `shopt` in
    /// the same command may be conditional, later on a line already
    /// parsed, or in a profile. Rather than model that
    /// state, the accident guard takes the subshell reading wherever
    /// Bash takes a negation (never after a pipe, an assignment, a
    /// redirection or `coproc`, and never as an argument, pattern or
    /// test, where `!(...)` stays a pattern). A glob used as a command
    /// name is the exotic form this can refuse -- `./!(x)` says it
    /// plainly -- while `!(a|b)` and every benign subshell pass. The
    /// pattern span bounds the subshell, so a comment or heredoc
    /// operator inside it cannot eat what follows.
    fn negated_subshell(&mut self) -> Vec<Token> {
        let open = self.after_continuations(self.position + 1);
        let mut span = Word::default();
        self.extglob(&mut span);
        if self.rule.is_some() {
            return Vec::new();
        }
        if self.depth >= MAX_DEPTH {
            self.rule = Some(Rule::TooDeep);
            return Vec::new();
        }
        let end = self.position;
        let inner_end = if end > open + 1 && self.chars.get(end - 1) == Some(&')') {
            end - 1
        } else {
            end
        };
        let inner = self.text(open + 1, inner_end);
        let mut scanner = Scanner::new(&inner, self.depth + 1, &self.roots);
        let inner_tokens = scanner.tokenize();
        self.note(scanner.rule);
        let mut negation = Word {
            unquoted: true,
            ..Word::default()
        };
        negation.push('!', true);
        let mut tokens = vec![Token::Word(negation), Token::Open];
        tokens.extend(inner_tokens);
        tokens.push(Token::Close);
        tokens
    }

    /// Whether the cursor is at an unquoted extglob operator opening
    /// a pattern (`@(`, `?(`, `+(`, `*(`, `!(`).
    fn at_extglob(&self) -> bool {
        matches!(self.peek(0), Some('@' | '?' | '+' | '*' | '!'))
            && self.chars.get(self.after_continuations(self.position + 1)) == Some(&'(')
    }

    /// Consume an extglob at the cursor into `word` (#2994, checked
    /// against the real Bash with extglob on). The whole pattern is
    /// part of the word, in command position (`@(a|head -0)`,
    /// `x?(...)`, `!(...)`), as an argument, an array element, a
    /// redirection target or a heredoc delimiter alike: spaces,
    /// newlines, `#`, `;`, `&`, `|`, a redirection or heredoc
    /// operator and a bracket expression -- `[] #]`, `[!] #]`,
    /// `[[:alpha:] #]` -- inside it are pattern text, never tokens,
    /// so none of them can eat what follows the pattern or refuse
    /// what is inside it. Only parentheses nest (a plain `(...)` or
    /// another extglob; a `)` in a bracket class closes it, as Bash
    /// has it), and what really runs still does: quotes and
    /// substitutions are fragments and `<(`/`>(` is a process
    /// substitution.
    fn extglob(&mut self, word: &mut Word) {
        let mut depth = 0usize;
        while let Some(c) = self.peek(0) {
            if !self.literal
                && matches!(c, '<' | '>')
                && self.chars.get(self.after_continuations(self.position + 1)) == Some(&'(')
            {
                self.rule = Some(Rule::ProcessSubstitution);
                return;
            }
            if self.fragment(word) {
                continue;
            }
            word.unquoted = true;
            if matches!(c, '[' | ']') {
                word.brackets.push(c);
            }
            word.push(c, true);
            self.position += 1;
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    /// Consume a matched `[...]` at the cursor into `word` (#2994).
    /// Spaces, newlines and operators inside are text, brackets nest
    /// (`[a[b]c]`; a `]` right after the opener closes it, as Bash
    /// has it), and what really runs still does: a substitution is
    /// scanned and `<(` is a process substitution.
    fn bracketed(&mut self, word: &mut Word) {
        let mut depth = 0usize;
        while let Some(c) = self.peek(0) {
            if matches!(c, '<' | '>')
                && self.chars.get(self.after_continuations(self.position + 1)) == Some(&'(')
            {
                self.rule = Some(Rule::ProcessSubstitution);
                return;
            }
            if self.fragment(word) {
                continue;
            }
            word.unquoted = true;
            word.starts_bracket |= word.text.is_empty() && c == '[';
            if matches!(c, '[' | ']') {
                word.brackets.push(c);
                if c == '[' {
                    depth += 1;
                } else {
                    depth -= 1;
                }
            }
            word.push(c, true);
            self.position += 1;
            if depth == 0 {
                return;
            }
        }
    }

    fn word(&mut self, assignment_ok: bool, bracket: Bracket) -> Word {
        let mut word = Word::default();
        // An array element opens with a matched `[...]` only where
        // the bracket is the word's first char, line continuations
        // aside (Bash removes those first, so a continuation before
        // `[a #b]` leaves it an element, where `''[a #b]` is not one).
        let mut at_start = !(assignment_ok && self.assignment_subscript(&mut word));
        while let Some(c) = self.peek(0) {
            // Only space, tab and newline bound a heredoc delimiter
            // (#2994): a CRLF script's `<<D\r` delimiter holds the
            // carriage return its closing line holds, and a vertical
            // tab or form feed is delimiter text too.
            let blank = if self.literal {
                matches!(c, ' ' | '\t' | '\n')
            } else {
                c.is_whitespace()
            };
            if blank || "|&;<>()".contains(c) {
                break;
            }
            if c == '\\' && self.peek(1) == Some('\n') {
                self.position += 2;
                continue;
            }
            if at_start && bracket == Bracket::Element && c == '[' {
                self.bracketed(&mut word);
            } else if self.at_extglob() {
                self.extglob(&mut word);
            } else if !self.fragment(&mut word) {
                word.unquoted = true;
                word.starts_bracket |= at_start && c == '[';
                if matches!(c, '[' | ']') {
                    word.brackets.push(c);
                }
                word.push(c, true);
                self.position += 1;
            }
            at_start = false;
        }
        word.attached_paren = self.peek(0) == Some('(');
        word.attached_redirect = matches!(self.peek(0), Some('<' | '>'));
        word
    }

    fn heredoc_bodies(&mut self, pending: &mut Vec<Heredoc>) {
        for heredoc in pending.drain(..) {
            let mut body = String::new();
            while self.position < self.chars.len() {
                let start = self.position;
                while self.position < self.chars.len() && self.chars[self.position] != '\n' {
                    self.position += 1;
                }
                let line = self.text(start, self.position);
                self.position = (self.position + 1).min(self.chars.len());
                // Exact, on Bash's terms (#2994, probed over the
                // tab matrix): the raw line, or under `<<-` the
                // tab-stripped line, equals the delimiter. Trimming
                // a trailing `\r` or stripping before comparing
                // destroyed a decoded delimiter -- neither
                // `<<$'D\r'` nor `<<-$'\tD'` ever ended, hiding
                // what followed the real closing line.
                if line == heredoc.delimiter
                    || (heredoc.strip_tabs && line.trim_start_matches('\t') == heredoc.delimiter)
                {
                    break;
                }
                body.push_str(&line);
                body.push('\n');
            }
            if !heredoc.quoted {
                self.note(scan_substitutions(&body, self.depth + 1, &self.roots));
            }
        }
    }

    /// Consume a descriptor duplication's tail (`1`, `1-`, `-`) when one
    /// follows; `2>&1` is always allowed. False when a file target follows.
    fn descriptor_duplication(&mut self) -> bool {
        match self.peek(0) {
            Some('-') => {
                self.position += 1;
                true
            }
            Some(c) if c.is_ascii_digit() => {
                while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                    self.position += 1;
                }
                if self.peek(0) == Some('-') {
                    self.position += 1;
                }
                true
            }
            _ => false,
        }
    }

    /// Consume a `{name}` descriptor prefix at the cursor when a
    /// redirection operator follows it at once (#2994): in
    /// `{fd}>err.log head -0` it is part of the redirection, not the
    /// command name. A `{fd}` anywhere else is an ordinary word.
    /// Bash removes a line continuation before it tokenizes, so one
    /// may sit before the prefix, inside it, or between its `}` and
    /// the operator (`{fd}\` at a line's end, then `>err.log`).
    fn descriptor_prefix(&mut self) -> bool {
        let mut index = self.after_continuations(self.position);
        if self.chars.get(index) != Some(&'{') {
            return false;
        }
        index = self.after_continuations(index + 1);
        if !self
            .chars
            .get(index)
            .is_some_and(|c| c.is_ascii_alphabetic() || *c == '_')
        {
            return false;
        }
        while self
            .chars
            .get(index)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
        {
            index = self.after_continuations(index + 1);
        }
        if self.chars.get(index) != Some(&'}') {
            return false;
        }
        index = self.after_continuations(index + 1);
        if !matches!(self.chars.get(index), Some('<' | '>')) {
            return false;
        }
        self.position = index;
        true
    }

    fn tokenize(&mut self) -> Vec<Token> {
        let devices = self.roots.solo != Solo::Only;
        let mut tokens = Vec::new();
        let mut heredocs: Vec<Heredoc> = Vec::new();
        // Some(literal): the next word is a redirection target; a
        // here-string's word is literal input, not a path.
        let mut redirect: Option<bool> = None;
        // Whether the next word starts a command (#2994): only there is
        // `((...))` arithmetic and `a[i<(j)]=1` an assignment subscript.
        // Keywords count only there too -- `echo if a[i<(j)]=1` is an
        // ordinary argument and Bash really runs its process
        // substitution, as it does for `declare a[i<(j)]=1` (a declaration
        // command's unquoted arguments are expanded before `declare`
        // sees them, so that form is no arithmetic subscript either).
        let mut command_position = true;
        // A `((...))` may follow without a command position: a `for`
        // header, a function body (`function f ((a<(b)))`) or a named
        // coprocess (`coproc foo ((a<(b)))`). A body also takes the other
        // compound keywords, but never an assignment subscript
        // (`coproc foo a[i<(j)]=1` runs `foo` with a process substitution).
        let mut arithmetic_ok = false;
        let mut body_ok = false;
        // `for ((...)) do ...` needs no separator before the `do`.
        let mut after_arithmetic = false;
        #[derive(Clone, Copy)]
        enum Pending {
            FunctionName,
            CoprocWord,
        }
        let mut pending: Option<Pending> = None;
        // The bracket context of each open paren (#2994), and the one
        // a word attached to a `(` gives it (`a=(`). A `case`
        // pattern's unmatched `)` can pop an enclosing paren, but an
        // array always pushes its own, so no bracket is ever judged
        // by a frame that is not its own.
        let mut parens: Vec<Bracket> = Vec::new();
        let mut paren = Bracket::None;
        // Where Bash takes a `!` negation, and how much of a `time`
        // keyword's `[-p] [--]` has been seen (1, then 2 after `-p`):
        // a `-p` anywhere else is a command name, as digits with no
        // attached redirection are.
        let mut negation_ok = true;
        let mut time_stage = 0u8;
        // An assignment or redirection in this command: what follows
        // is a simple command, so a keyword there is its name.
        let mut simple_prefix = false;
        // A pipe with nothing after it yet, over newlines and comments.
        let mut pipe_pending = false;
        macro_rules! at_command {
            () => {
                at_command!(true)
            };
            ($negation:expr) => {{
                command_position = true;
                arithmetic_ok = false;
                body_ok = false;
                after_arithmetic = false;
                pending = None;
                negation_ok = $negation;
                time_stage = 0;
                simple_prefix = false;
            }};
        }
        while let Some(c) = self.peek(0) {
            if self.rule.is_some() {
                break;
            }
            if !matches!(c, ' ' | '\t' | '\r' | '\n' | '#') {
                pipe_pending = false;
            }
            match c {
                ' ' | '\t' | '\r' => self.position += 1,
                '\n' => {
                    self.position += 1;
                    redirect = None;
                    at_command!(!pipe_pending);
                    tokens.push(Token::Separator);
                    self.heredoc_bodies(&mut heredocs);
                }
                '#' => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.position += 1;
                    }
                }
                '|' => {
                    redirect = None;
                    at_command!();
                    self.position += 1;
                    self.skip_continuations();
                    if self.peek(0) == Some('|') {
                        self.position += 1;
                        tokens.push(Token::Separator);
                    } else {
                        if self.peek(0) == Some('&') {
                            self.position += 1;
                        }
                        negation_ok = false; // no `!` in a pipeline component
                        pipe_pending = true;
                        tokens.push(Token::Pipe);
                    }
                }
                '&' => {
                    self.position += 1;
                    self.skip_continuations();
                    if self.peek(0) == Some('>') {
                        self.position += 1;
                        self.skip_continuations();
                        if self.peek(0) == Some('>') {
                            self.position += 1;
                        }
                        negation_ok = false;
                        time_stage = 0;
                        simple_prefix = true;
                        tokens.push(Token::Redirect);
                        redirect = Some(false);
                    } else {
                        redirect = None;
                        at_command!();
                        if self.peek(0) == Some('&') {
                            self.position += 1;
                        }
                        tokens.push(Token::Separator);
                    }
                }
                ';' => {
                    redirect = None;
                    at_command!();
                    let mut count = 0;
                    while matches!(self.peek(0), Some(';' | '&')) {
                        self.position += 1;
                        count += 1;
                        self.skip_continuations();
                    }
                    // `;;`, `;&`, `;;&` (not a lone `;`) end a case arm,
                    // so a pattern, not a negation, follows.
                    if count > 1 {
                        negation_ok = false;
                        tokens.push(Token::CaseTerminator);
                    } else {
                        tokens.push(Token::Separator);
                    }
                }
                '(' => {
                    let arithmetic = ((command_position || arithmetic_ok)
                        && redirect.is_none()
                        && self.chars.get(self.after_continuations(self.position + 1))
                            == Some(&'('))
                    .then(|| self.arithmetic_end(self.position))
                    .flatten();
                    match arithmetic {
                        Some(end) => {
                            let inner = self.text(self.position + 2, end - 2);
                            self.position = end;
                            self.note(scan_substitutions(&inner, self.depth + 1, &self.roots));
                            command_position = false;
                            arithmetic_ok = false;
                            body_ok = false;
                            after_arithmetic = true;
                            pending = None;
                            negation_ok = false;
                            time_stage = 0;
                            let mut word = Word {
                                unquoted: true,
                                ..Word::default()
                            };
                            word.push_str("((...))", true);
                            tokens.push(Token::Word(word));
                        }
                        None => {
                            redirect = None;
                            at_command!();
                            self.position += 1;
                            parens.push(paren);
                            paren = Bracket::None;
                            tokens.push(Token::Open);
                        }
                    }
                }
                ')' => {
                    redirect = None;
                    at_command!();
                    self.position += 1;
                    parens.pop();
                    paren = Bracket::None;
                    tokens.push(Token::Close);
                }
                '<' | '>' => {
                    // Bash removes a line continuation before it
                    // tokenizes, so `<\` at a line's end is `<(`.
                    if self.chars.get(self.after_continuations(self.position + 1)) == Some(&'(') {
                        self.rule = Some(Rule::ProcessSubstitution);
                        break;
                    }
                    negation_ok = false;
                    time_stage = 0;
                    simple_prefix = true;
                    tokens.push(Token::Redirect);
                    redirect = self.redirection(c, &mut heredocs);
                }
                _ => {
                    if redirect.is_none() && self.descriptor_prefix() {
                        negation_ok = false;
                        time_stage = 0;
                        simple_prefix = true;
                        continue;
                    }
                    let bracket = if redirect.is_some() {
                        Bracket::None
                    } else {
                        parens.last().copied().unwrap_or(Bracket::None)
                    };
                    if negation_ok
                        && command_position
                        && redirect.is_none()
                        && bracket == Bracket::None
                        && c == '!'
                        && self.at_extglob()
                    {
                        tokens.extend(self.negated_subshell());
                        command_position = false;
                        negation_ok = false;
                        time_stage = 0;
                        continue;
                    }
                    let mut word = self.word(
                        command_position && redirect.is_none() && bracket == Bracket::None,
                        bracket,
                    );
                    paren = if word.attached_paren
                        && word.text.ends_with('=')
                        && is_assignment(&word)
                    {
                        Bracket::Element
                    } else {
                        Bracket::None
                    };
                    if word.text.is_empty() && !word.quoted {
                        continue; // a lone line continuation
                    }
                    if redirect.is_none() {
                        let was_command = command_position;
                        let was_body = body_ok;
                        let was_arithmetic = after_arithmetic;
                        let was_pending = pending.take();
                        let was_time = time_stage;
                        let was_negation = negation_ok;
                        command_position = false;
                        arithmetic_ok = false;
                        body_ok = false;
                        after_arithmetic = false;
                        negation_ok = false;
                        time_stage = 0;
                        if matches!(was_pending, Some(Pending::FunctionName))
                            || (matches!(was_pending, Some(Pending::CoprocWord))
                                && (coproc_name(&word) || (!word.quoted && word.text == "time")))
                        {
                            // A body may follow: a function name, a
                            // coprocess name (quoted or not, never a
                            // reserved word, so `coproc if` keeps its
                            // `if` below) or a coprocess's bare `time`.
                            // Only a compound or `((...))` actually
                            // takes the offer; the segment scan decides
                            // by what follows (`coproc_grammar`).
                            arithmetic_ok = true;
                            body_ok = true;
                        } else if was_command && (is_assignment(&word) || fd_word(&word)) {
                            // A quoted value aside, an assignment or a
                            // descriptor keeps the simple command open.
                            command_position = true;
                            simple_prefix = true;
                        } else if !word.quoted && !simple_prefix && (was_command || was_body) {
                            match word.text.as_str() {
                                "if" | "elif" | "while" | "until" | "then" | "do" | "else"
                                | "!" | "{" => {
                                    command_position = true;
                                    negation_ok = true;
                                }
                                "time" if was_negation => {
                                    word.time_keyword = true;
                                    command_position = true;
                                    negation_ok = true;
                                    time_stage = 1;
                                }
                                // Only a `time` keyword's own `[-p] [--]`:
                                // `time -p -p` runs a command named `-p`.
                                "-p" if was_time == 1 => {
                                    command_position = true;
                                    negation_ok = true;
                                    time_stage = 2;
                                }
                                "--" if was_time > 0 => {
                                    command_position = true;
                                    negation_ok = true;
                                }
                                "for" => arithmetic_ok = true,
                                "function" if was_command => pending = Some(Pending::FunctionName),
                                "coproc" if was_command => {
                                    command_position = true;
                                    pending = Some(Pending::CoprocWord);
                                }
                                _ => {}
                            }
                        } else if !word.quoted
                            && was_arithmetic
                            && matches!(word.text.as_str(), "do" | "{")
                        {
                            // `for ((...)) do ...` and the brace body
                            // `for ((...)){ ((a<(b))); }` (real Bash: only
                            // a `for` takes `{` here, and a `{` after any
                            // other arithmetic command is a syntax error
                            // that runs nothing, so this cannot hide one).
                            command_position = true;
                            negation_ok = true;
                        }
                    }
                    match redirect.take() {
                        Some(literal) => {
                            word.redirect_target = true;
                            if !literal && devices && word_has_device(&word) {
                                self.rule = Some(Rule::DevicePath);
                            }
                        }
                        None if word.unquoted && devices && word_has_device(&word) => {
                            self.rule = Some(Rule::DevicePath);
                        }
                        None => {}
                    }
                    tokens.push(Token::Word(word));
                }
            }
        }
        tokens
    }

    /// Consume one `<`/`>` operator, answering the target kind it awaits.
    fn redirection(&mut self, operator: char, heredocs: &mut Vec<Heredoc>) -> Option<bool> {
        self.position += 1;
        self.skip_continuations();
        if operator == '<' && self.peek(0) == Some('<') {
            self.position += 1;
            self.skip_continuations();
            if self.peek(0) == Some('<') {
                self.position += 1;
                return Some(true); // <<< here-string
            }
            let strip_tabs = self.peek(0) == Some('-');
            if strip_tabs {
                self.position += 1;
            }
            while matches!(self.peek(0), Some(' ' | '\t')) {
                self.position += 1;
            }
            self.literal = true;
            let delimiter = self.word(false, Bracket::None);
            self.literal = false;
            // Control characters other than the exact tab/CR fail
            // closed (#2994 final bound): Bash's own quoting bytes
            // make some closing lines differ from the decoded text
            // (`<<$'\x01'` closes at two 0x01 bytes, `\x7f` at
            // 0x01 0x7f), and no ordinary delimiter holds one.
            let inexact = delimiter.undecodable
                || delimiter
                    .text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\t' | '\r'));
            if inexact && self.roots.solo != Solo::Only {
                self.rule = Some(Rule::UndecodableDelimiter);
                return None;
            }
            // An empty quoted delimiter (`<<''`, `<<$'\0'`) ends at
            // an empty line; only no word at all registers nothing.
            if !delimiter.text.is_empty() || delimiter.quoted {
                heredocs.push(Heredoc {
                    delimiter: delimiter.text,
                    quoted: delimiter.quoted,
                    strip_tabs,
                });
            }
            return None;
        }
        match self.peek(0) {
            Some('&') => {
                self.position += 1;
                self.skip_continuations();
                if self.descriptor_duplication() {
                    None
                } else {
                    Some(false) // >&file, <&file
                }
            }
            Some('>') if operator == '>' => {
                self.position += 1;
                Some(false)
            }
            Some('|') if operator == '>' => {
                self.position += 1;
                Some(false)
            }
            Some('>') => {
                self.position += 1; // <> read-write
                Some(false)
            }
            _ => Some(false),
        }
    }
}

fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn is_identifier(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// An assignment by its final text, for a wrapper that takes one as
/// an argument (`sudo 'A=1' ...`), where shell quoting is gone.
fn is_assignment_text(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let name = name.strip_suffix('+').unwrap_or(name);
    is_identifier(name.split('[').next().unwrap_or(name))
}

/// A shell assignment (#2994, checked against the real Bash): the
/// name, any subscript brackets, an optional `+` and the `=` are
/// unquoted, whatever the value or subscript holds. So `a='1'`,
/// `a+="1"` and `a["x"]=1` are assignments, while `'a=1'`, `'a'=1`,
/// `a\=1`, `a'+'=1` and `a\[x]=1` are command names.
fn is_assignment(word: &Word) -> bool {
    let chars: Vec<char> = word.text.chars().collect();
    let plain = |index: usize, character: char| {
        chars.get(index) == Some(&character) && word.plain.get(index).copied().unwrap_or(false)
    };
    let mut index = 0;
    while chars
        .get(index)
        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
        && word.plain.get(index).copied().unwrap_or(false)
    {
        index += 1;
    }
    if index == 0 || !is_identifier(&chars[..index].iter().collect::<String>()) {
        return false;
    }
    if plain(index, '[') {
        let Some(close) = (index + 1..chars.len()).find(|at| plain(*at, ']')) else {
            return false;
        };
        index = close + 1;
    }
    if plain(index, '+') {
        index += 1;
    }
    plain(index, '=')
}

/// Digits Bash takes as a descriptor: unquoted, with the redirection
/// attached (`2>out`, never `2 >out` or `'2'>out`).
fn fd_word(word: &Word) -> bool {
    word.attached_redirect
        && !word.text.is_empty()
        && word.text.chars().all(|c| c.is_ascii_digit())
        && word.plain.iter().all(|plain| *plain)
}

/// The index past a `time` keyword and its `[-p] [--]` (#2994): one
/// of each, in that order, so `time -p -p` and `time -- -p` run a
/// command named `-p`. The one parser for it, as for `coproc`.
fn time_grammar(words: &[&Word], index: usize) -> usize {
    let plain = |at: usize, text: &str| {
        words
            .get(at)
            .is_some_and(|word| !word.quoted && word.text == text)
    };
    let mut index = index + 1;
    if plain(index, "-p") {
        index += 1;
    }
    if plain(index, "--") {
        index += 1;
    }
    index
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Compound {
    Paren,
    Brace,
    If,
    Loop,
    Case,
    Test,
}

/// The compound an unquoted keyword opens, when it opens one.
fn compound_kind(word: &Word) -> Option<Compound> {
    if word.quoted {
        return None;
    }
    Some(match word.text.as_str() {
        "{" => Compound::Brace,
        "if" => Compound::If,
        "while" | "until" | "for" | "select" => Compound::Loop,
        "case" => Compound::Case,
        _ => return None,
    })
}

/// An unquoted reserved word. Quoting any part of one makes it an
/// ordinary word -- `'if'` is a function or coprocess name (#2994).
fn reserved(word: &Word) -> bool {
    !word.quoted
        && matches!(
            word.text.as_str(),
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "case"
                | "esac"
                | "for"
                | "select"
                | "while"
                | "until"
                | "do"
                | "done"
                | "in"
                | "{"
                | "}"
                | "!"
                | "[["
                | "]]"
                | "time"
                | "coproc"
                | "function"
        )
}

/// A word a compound command can open with, `case`/`select`, a test
/// and an arithmetic command included.
fn compound_start(word: &Word) -> bool {
    compound_kind(word).is_some()
        || (!word.quoted && matches!(word.text.as_str(), "[[" | "((...))"))
}

/// A word Bash's parser takes as a coprocess name (#2994, checked
/// against the real Bash): any one word but a reserved word, an
/// assignment, a descriptor or arithmetic. A dynamic name really
/// runs its body (`$x`, `${x}`, `$(echo N)`, a backtick), and a name
/// the runtime then rejects as no identifier (`f-x`, `-p`, `--`,
/// `@(N)`, `'a b'`, `''`) still owns the compound after it, so
/// reading either as the command desynchronised every frame and the
/// filler or nested shell after the body passed. Refusing a refused
/// form inside a runtime-rejected body is the exotic cost. A reserved
/// word is never a name, so `coproc if { ...; }; then ...` keeps its
/// `if` and `coproc time` its bare `time`; `coproc a=1 [[` is a
/// simple command, where `coproc 'a=1' { ...; }` is a name.
fn coproc_name(word: &Word) -> bool {
    !reserved(word) && !is_assignment(word) && !fd_word(word) && word.text != "((...))"
}

/// The index past a `coproc` at `index` and the grammar Bash takes
/// with it (#2994): one name, or one bare `time` (never `time -p`),
/// only where a compound follows it in this segment or a `(` follows
/// the segment (`before_paren`). Anywhere else that word is the
/// simple command itself (`coproc NAME time [[`, `coproc time -p
/// [[`). The one parser for it, so the segment shape, the test
/// command and the command words cannot disagree about a name.
fn coproc_grammar(words: &[&Word], index: usize, before_paren: bool) -> usize {
    let mut index = index + 1;
    if words.get(index).is_some_and(|word| {
        (coproc_name(word) || (!word.quoted && word.text == "time"))
            && match words.get(index + 1) {
                Some(next) => compound_start(next),
                None => before_paren,
            }
    }) {
        index += 1;
    }
    index
}

/// The words of a segment from its command name on: leading assignments,
/// descriptor numbers and shell grammar skipped (#2994). A condition is a
/// command (`if`, `elif`, `while`, `until`), as is what follows `then`,
/// `do`, `else`, `!`, a brace, `coproc` (with its optional name before a
/// brace or arithmetic command), and `for` with its arithmetic header.
/// An assignment or a redirection (`redirect_at`, the word count when
/// the segment's first one appeared) makes what follows a simple
/// command: a keyword there is its name, and `a=1 time` or `>out
/// time` is the external `time`, for the wrapper scan. A wrapper's
/// own arguments never come here at all -- they are argv, not grammar.
fn command_words<'a, 'b>(words: &'a [&'b Word], redirect_at: Option<usize>) -> &'a [&'b Word] {
    let mut index = 0;
    let mut simple = false;
    while index < words.len() {
        simple |= redirect_at == Some(index);
        let text = words[index].text.as_str();
        if is_assignment(words[index]) || fd_word(words[index]) {
            simple = true;
            index += 1;
            continue;
        }
        // A quoted word is no grammar (`'if' head -0` runs `if`).
        if simple || words[index].quoted {
            break;
        }
        if text == "coproc" {
            index = coproc_grammar(words, index, false);
            continue;
        }
        if text == "function" && words.get(index + 1).is_some() {
            index += 2; // function NAME { ...; }
            continue;
        }
        // Only an arithmetic header is grammar to skip: in
        // `for head in -0` the `head` is the variable, no filler.
        if text == "for" {
            if words
                .get(index + 1)
                .is_some_and(|next| next.text == "((...))")
            {
                index += 1;
                continue;
            }
            break;
        }
        // The `time` keyword, compound or simple command alike; a
        // `time` reached only through a simple prefix broke out above.
        if words[index].time_keyword {
            index = time_grammar(words, index);
            continue;
        }
        if matches!(
            text,
            "!" | "{"
                | "}"
                | "coproc"
                | "((...))"
                | "if"
                | "elif"
                | "while"
                | "until"
                | "then"
                | "do"
                | "else"
        ) {
            index += 1;
            continue;
        }
        break;
    }
    &words[index.min(words.len())..]
}

/// How a common wrapper's own arguments are skipped (#2994): short options
/// taking a value (attached or separate), short options whose value is
/// optional and so only ever attached, long options taking a value (a GNU
/// abbreviation counts), plain operands before the command (`timeout`'s
/// duration), whether assignments may precede it, and whether the command
/// inherits the pipe (`xargs` eats it itself, so its `head -0` is no
/// filler). An option this does not know is read as a flag, a residual.
struct Wrapper {
    short_value: &'static str,
    short_optional: &'static str,
    long_value: &'static [&'static str],
    operands: usize,
    assignments: bool,
    stdin: bool,
}

fn wrapper(kind: &str) -> Option<Wrapper> {
    let plain = |short_value, long_value| Wrapper {
        short_value,
        short_optional: "",
        long_value,
        operands: 0,
        assignments: false,
        stdin: true,
    };
    Some(match kind {
        // The bash keyword takes -p; an external time also -o FILE -f FMT.
        "time" => plain("of", &["output", "format"]),
        "command" | "builtin" => plain("", &[]),
        "exec" => plain("a", &[]),
        "nohup" | "setsid" => plain("", &[]),
        "stdbuf" => plain("ioe", &["input", "output", "error"]),
        "nice" => plain("n", &["adjustment"]),
        "timeout" => Wrapper {
            operands: 1,
            ..plain("ks", &["kill-after", "signal"])
        },
        "sudo" => Wrapper {
            assignments: true,
            ..plain(
                "CDghpRrtTuU",
                &[
                    "close-from",
                    "chdir",
                    "group",
                    "host",
                    "prompt",
                    "chroot",
                    "role",
                    "type",
                    "command-timeout",
                    "user",
                    "other-user",
                ],
            )
        },
        "xargs" => Wrapper {
            short_optional: "eil",
            stdin: false,
            ..plain(
                "adEILnPs",
                &[
                    "arg-file",
                    "delimiter",
                    "max-lines",
                    "max-args",
                    "max-procs",
                    "process-slot-var",
                    "max-chars",
                ],
            )
        },
        _ => return None,
    })
}

/// Where `wrapper`'s command starts in `arguments`, or `None` when it
/// names none.
fn wrapper_command(wrapper: &Wrapper, arguments: &[&Word]) -> Option<usize> {
    let mut index = skip_options(
        arguments,
        wrapper.short_value,
        wrapper.short_optional,
        wrapper.long_value,
        wrapper.assignments,
    );
    index += wrapper.operands;
    // Assignments may also follow the operands (sudo VAR=value command
    // has none, but the shape costs nothing).
    while wrapper.assignments
        && arguments
            .get(index)
            .is_some_and(|word| is_assignment_text(&word.text))
    {
        index += 1;
    }
    (index < arguments.len()).then_some(index)
}

/// The first argument that is not an option (or, with `assignments`, an
/// assignment), honouring `--`.
fn skip_options(
    arguments: &[&Word],
    short_value: &str,
    short_optional: &str,
    long_value: &[&str],
    assignments: bool,
) -> usize {
    let mut index = 0;
    while index < arguments.len() {
        let text = arguments[index].text.as_str();
        if text == "--" {
            return index + 1;
        }
        if assignments && is_assignment_text(text) {
            index += 1;
            continue;
        }
        if let Some(long) = text.strip_prefix("--") {
            let (name, attached) = match long.split_once('=') {
                Some((name, _)) => (name, true),
                None => (long, false),
            };
            index += 1;
            if !attached
                && !name.is_empty()
                && long_value.iter().any(|option| option.starts_with(name))
            {
                index += 1;
            }
            continue;
        }
        let Some(short) = text.strip_prefix('-').filter(|short| !short.is_empty()) else {
            break;
        };
        index += 1;
        // A cluster: a value option takes the rest of the cluster, or the
        // next argument; an optional value takes only the rest.
        for (at, option) in short.char_indices() {
            if short_optional.contains(option) || option.is_ascii_digit() {
                break; // -i{}, nice -5, xargs -0
            }
            if short_value.contains(option) {
                if at + option.len_utf8() == short.len() {
                    index += 1;
                }
                break;
            }
        }
    }
    index.min(arguments.len())
}

/// Split an `env -S` string by GNU env's own rules (#2994, checked
/// against the real env), never as Bash: `|`, `;`, `<(...)`, `>file`
/// and backticks are ordinary argument characters there, so scanning
/// it as a shell refused literals. Only a space, a tab and a bare
/// `\_` separate (a newline, a vertical tab or a no-break space is an
/// ordinary character, so `head\n-0` is one unknown command); single
/// quotes keep env's escapes literal but still reject an unknown one
/// (`\\` and `\'` alone collapse), double quotes and bare text take
/// `\f\n\r\t\v`, `\_` and `\\\'\"\#\$`, a bare `\c` ends the string
/// and a double-quoted one is rejected, `${VAR}` is a placeholder
/// here, and a `#` starting a word comments out the rest. `None` is a
/// string env itself rejects (an unterminated quote, an unknown
/// escape, a `$` that is not `${VAR}` such as `$(...)`): nothing
/// runs, so nothing is refused.
fn env_split(string: &str) -> Option<Vec<Word>> {
    let chars: Vec<char> = string.chars().collect();
    let mut words = Vec::new();
    let mut index = 0;
    'outer: while index < chars.len() {
        while chars.get(index).is_some_and(|c| matches!(c, ' ' | '\t')) {
            index += 1;
        }
        if index >= chars.len() || chars[index] == '#' {
            break;
        }
        let mut word = Word::default();
        'word: while index < chars.len() && !matches!(chars[index], ' ' | '\t') {
            match chars[index] {
                quote @ ('\'' | '"') => {
                    word.quoted = true;
                    index += 1;
                    loop {
                        let c = *chars.get(index)?;
                        index += 1;
                        if c == quote {
                            break;
                        }
                        if c == '\\' {
                            env_escape(&chars, &mut index, &mut word, Some(quote))?;
                        } else if quote == '"' && c == '$' {
                            env_expansion(&chars, &mut index, &mut word)?;
                        } else {
                            word.push(c, false);
                        }
                    }
                }
                '\\' => {
                    word.unquoted = true;
                    index += 1;
                    match env_escape(&chars, &mut index, &mut word, None)? {
                        EnvEscape::Text => {}
                        EnvEscape::Separator => break 'word,
                        EnvEscape::End => {
                            if !word.text.is_empty() || word.quoted {
                                words.push(word);
                            }
                            break 'outer;
                        }
                    }
                }
                '$' => {
                    word.unquoted = true;
                    index += 1;
                    env_expansion(&chars, &mut index, &mut word)?;
                }
                c => {
                    word.unquoted = true;
                    word.push(c, true);
                    index += 1;
                }
            }
        }
        if !word.text.is_empty() || word.quoted {
            words.push(word);
        }
    }
    Some(words)
}

enum EnvEscape {
    Text,
    /// A bare `\_`: a separator, not a space inside the word.
    Separator,
    /// A bare `\c`: the rest of the string is discarded.
    End,
}

/// One env `-S` escape past the backslash, in `quote` when quoted.
/// `None` for a sequence env rejects, a double-quoted `\c` included.
fn env_escape(
    chars: &[char],
    index: &mut usize,
    word: &mut Word,
    quote: Option<char>,
) -> Option<EnvEscape> {
    let c = *chars.get(*index)?;
    *index += 1;
    if !matches!(
        c,
        'c' | 'f' | 'n' | 'r' | 't' | 'v' | '_' | '\\' | '\'' | '"' | '#' | '$'
    ) {
        return None;
    }
    if quote == Some('\'') {
        if matches!(c, '\\' | '\'') {
            word.push(c, false);
        } else {
            word.push('\\', false);
            word.push(c, false);
        }
        return Some(EnvEscape::Text);
    }
    match c {
        'c' if quote.is_none() => return Some(EnvEscape::End),
        'c' => return None,
        '_' if quote.is_none() => return Some(EnvEscape::Separator),
        _ => {}
    }
    word.push(
        match c {
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'v' => '\u{b}',
            '_' => ' ',
            _ => c,
        },
        false,
    );
    Some(EnvEscape::Text)
}

/// A `${VAR}` past the `$`, as a placeholder: its value is a variable
/// residual. `None` for anything env rejects (`$x`, `$(...)`, `${}`).
fn env_expansion(chars: &[char], index: &mut usize, word: &mut Word) -> Option<()> {
    if chars.get(*index) != Some(&'{') {
        return None;
    }
    *index += 1;
    let start = *index;
    while chars
        .get(*index)
        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
    {
        *index += 1;
    }
    let name = &chars[start..*index];
    if name.is_empty()
        || !(name[0].is_ascii_alphabetic() || name[0] == '_')
        || chars.get(*index) != Some(&'}')
    {
        return None;
    }
    *index += 1;
    word.push('\u{1}', false);
    Some(())
}

/// `env` (#2994): assignments and its options, and `-S`, whose split
/// words plus the arguments after it are the `env` command they spell
/// (`env -S 'sh -c' 'cat /dev/null'`, `env -S "-i sh -c x"`). GNU's
/// order, checked against the real env: options first, then one mere
/// `-` (also after `--`), then assignments -- any word with an `=`,
/// `1=2` included -- then the command, so a `-S` or `-i` after an
/// assignment or a `-` is the command's name, never an option, and
/// `-0` with a command is an error that runs nothing. An option this
/// does not know is read as a flag, as for the other wrappers.
fn env_rule(arguments: &[&Word], after_pipe: bool, depth: usize, roots: &Roots) -> Option<Rule> {
    env_arguments(arguments, after_pipe, depth, false, false, roots)
}

fn env_arguments(
    arguments: &[&Word],
    after_pipe: bool,
    depth: usize,
    mut null: bool,
    mut split_device: bool,
    roots: &Roots,
) -> Option<Rule> {
    if depth > MAX_DEPTH {
        return Some(Rule::TooDeep);
    }
    let mut index = 0;
    let mut dash_ok = false;
    while index < arguments.len() {
        let text = arguments[index].text.as_str();
        // -S, -iS, --split-string and its abbreviations, attached or not.
        let split = text
            .strip_prefix("--")
            .and_then(|long| {
                let (name, attached) = match long.split_once('=') {
                    Some((name, value)) => (name, Some(value)),
                    None => (long, None),
                };
                (!name.is_empty() && "split-string".starts_with(name))
                    .then(|| (attached.map(str::to_owned), false))
            })
            .or_else(|| {
                let short = text.strip_prefix('-')?;
                let at = short.find('S')?;
                // Only flags before the S: -uS unsets a name.
                short[..at]
                    .chars()
                    .all(|c| matches!(c, 'i' | '0' | 'v'))
                    .then(|| {
                        (
                            (!short[at + 1..].is_empty()).then(|| short[at + 1..].to_owned()),
                            short[..at].contains('0'),
                        )
                    })
            });
        if let Some((attached, split_null)) = split {
            null |= split_null;
            // `--split-string=` is an empty string, not a missing
            // one: the next argument stays the command.
            let (string, rest) = match attached {
                None => (arguments.get(index + 1)?.text.clone(), index + 2),
                Some(attached) => (attached, index + 1),
            };
            // A string env rejects runs nothing. Its words are env's
            // own arguments: an unquoted device path among them is
            // one, as in Bash, while its operators stay literal. It is
            // carried, not returned, so env's own later error (a
            // `-0` with a command) still runs nothing.
            let mut split = env_split(&string)?;
            split_device |= split
                .iter()
                .any(|word| word.unquoted && word_has_device(word));
            split.extend(
                arguments[rest.min(arguments.len())..]
                    .iter()
                    .map(|word| (*word).clone()),
            );
            let split: Vec<&Word> = split.iter().collect();
            return env_arguments(&split, after_pipe, depth + 1, null, split_device, roots);
        }
        if text == "--" {
            index += 1;
            dash_ok = true;
            break;
        }
        if text == "-" {
            index += 1;
            break;
        }
        if !text.starts_with('-') {
            break; // an assignment or the command: no options follow
        }
        // One option at a time, so a -S after another option is seen.
        if let Some(long) = text.strip_prefix("--") {
            let (name, attached) = match long.split_once('=') {
                Some((name, _)) => (name, true),
                None => (long, false),
            };
            null |= !name.is_empty() && "null".starts_with(name);
            index += 1;
            if !attached
                && ["unset", "chdir"]
                    .iter()
                    .any(|option| !name.is_empty() && option.starts_with(name))
            {
                if index >= arguments.len() {
                    return None; // a missing value runs nothing
                }
                index += 1;
            }
        } else if let Some(short) = text.strip_prefix('-').filter(|s| !s.is_empty()) {
            index += 1;
            for (at, option) in short.char_indices() {
                null |= option == '0';
                if matches!(option, 'u' | 'C') {
                    if at + option.len_utf8() == short.len() {
                        if index >= arguments.len() {
                            return None;
                        }
                        index += 1;
                    }
                    break;
                }
            }
        } else {
            break;
        }
    }
    if dash_ok && arguments.get(index).is_some_and(|word| word.text == "-") {
        index += 1;
    }
    while arguments
        .get(index)
        .is_some_and(|word| word.text.contains('='))
    {
        index += 1;
    }
    let rest = &arguments[index.min(arguments.len())..];
    if null && !rest.is_empty() {
        return None;
    }
    if split_device && roots.solo != Solo::Only {
        return Some(Rule::DevicePath);
    }
    (!rest.is_empty()).then(|| segment_rule(rest, after_pipe, depth + 1, roots))?
}

/// A word that is one literal path (#2999): no expansion placeholder,
/// no unquoted glob, brace, variable or leading `~`, no inexact ANSI-C.
/// A quoted path is a path all the same; anything else is a residual.
fn literal_path(word: &Word) -> bool {
    !word.undecodable
        && !word.text.contains('\u{1}')
        && !word.text.is_empty()
        && word
            .text
            .chars()
            .zip(&word.plain)
            .enumerate()
            .all(|(at, (c, plain))| !plain || !("*?[{$\u{60}".contains(c) || (at == 0 && c == '~')))
}

/// Whether `path` is at or under `root`, by lexical parts.
fn at_or_under(path: &[String], root: &[String]) -> bool {
    path.len() >= root.len() && path[..root.len()] == root[..]
}

/// Judge walk roots (#2999): `None` is a tool's default cwd root. Per
/// protected root, so precedence cannot be had by accident: a walk
/// properly above one refuses however allowed or own it is, and a walk
/// at or under one passes only when an exemption is itself at or under
/// that protected root and the walk is at or under it. Only an existing
/// directory is a walk (metadata alone; a file, a missing root and
/// anything else pass), a dynamic root is a residual, and a relative
/// or default root with no usable cwd refuses unjudged.
fn judge_roots(roots: &Roots, walks: &[Option<&Word>]) -> Option<Rule> {
    for walk in walks {
        let path = match walk {
            None => match &roots.cwd {
                Some(cwd) => cwd.clone(),
                None => return Some(Rule::RecursiveRoot),
            },
            Some(word) if !literal_path(word) => continue,
            Some(word) if word.text.starts_with('/') => path_parts(&word.text),
            Some(word) => match &roots.cwd {
                Some(cwd) => path_parts(&format!("/{}/{}", cwd.join("/"), word.text)),
                None => return Some(Rule::RecursiveRoot),
            },
        };
        if !std::fs::metadata(format!("/{}", path.join("/")))
            .is_ok_and(|metadata| metadata.is_dir())
        {
            continue;
        }
        let refused = roots.protected.iter().any(|protected| {
            (at_or_under(protected, &path) && protected != &path)
                || (at_or_under(&path, protected)
                    && !roots
                        .exempt
                        .iter()
                        .any(|exempt| at_or_under(exempt, protected) && at_or_under(&path, exempt)))
        });
        if refused {
            return Some(Rule::RecursiveRoot);
        }
    }
    None
}

/// One walker's options in order, as (name, value) with a short option
/// one letter and a long one its `--name`, and its positionals (#2999).
/// Only the ordinary grammar: a known value option takes an attached,
/// `=` or following value, `--` ends options, and an unknown option is
/// a flag -- so a value an unknown option takes, and a GNU long-option
/// abbreviation, are residuals rather than another grammar layer.
/// Options may follow positionals, as these tools take them.
fn walker_options<'a>(
    arguments: &[&'a Word],
    short_values: &str,
    long_values: &[&str],
) -> (Vec<(String, Option<String>)>, Vec<&'a Word>) {
    let mut options = Vec::new();
    let mut positionals = Vec::new();
    let mut index = 0;
    let mut ended = false;
    while index < arguments.len() {
        let word = arguments[index];
        index += 1;
        let text = word.text.as_str();
        if ended || text == "-" || !text.starts_with('-') || text.is_empty() {
            positionals.push(word);
            continue;
        }
        if text == "--" {
            ended = true;
            continue;
        }
        if let Some(long) = text.strip_prefix("--") {
            let (name, attached) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (long, None),
            };
            let value = if attached.is_none() && long_values.contains(&name) {
                let value = arguments.get(index).map(|word| word.text.clone());
                index += usize::from(value.is_some());
                value
            } else {
                attached
            };
            options.push((format!("--{name}"), value));
            continue;
        }
        let short = &text[1..];
        for (at, option) in short.char_indices() {
            if short_values.contains(option) {
                let rest = &short[at + option.len_utf8()..];
                let value = if rest.is_empty() {
                    let value = arguments.get(index).map(|word| word.text.clone());
                    index += usize::from(value.is_some());
                    value
                } else {
                    Some(rest.strip_prefix('=').unwrap_or(rest).to_owned())
                };
                options.push((option.to_string(), value));
                break;
            }
            options.push((option.to_string(), None));
        }
    }
    (options, positionals)
}

/// A search walker (`grep`/`ugrep`/`rg` and the grep spellings) or `du`
/// against the configured roots (#2999), ordinary forms only. A pattern
/// and a known option's value are not roots (`-e`/`-f` move the pattern,
/// `rg --files` has none); no depth, prune, exclude or ignore form is a
/// pass; an explicit `-` is stdin for a search and a literal name for
/// `du`; a missing root is the cwd, except that `rg` searching a pipe
/// (and a piped `ugrep`) reads stdin instead. `du --files0-from` takes
/// roots this scan does not read, a named residual with no default root
/// judged in its place.
fn walker_rule(tool: &str, arguments: &[&Word], after_pipe: bool, roots: &Roots) -> Option<Rule> {
    if roots.protected.is_empty() {
        return None;
    }
    // Common value options, checked against the real grep, du and rg
    // help; ugrep shares grep's ordinary forms. An optional value
    // (`grep --color`, `du --time`) consumes no following word.
    let (short_values, long_values): (&str, &[&str]) = match tool {
        "rg" => (
            "efEmjgdtTABCMr",
            &[
                "regexp",
                "file",
                "pre",
                "pre-glob",
                "dfa-size-limit",
                "encoding",
                "engine",
                "max-count",
                "regex-size-limit",
                "threads",
                "glob",
                "iglob",
                "ignore-file",
                "max-depth",
                "maxdepth",
                "max-filesize",
                "type",
                "type-not",
                "type-add",
                "type-clear",
                "after-context",
                "before-context",
                "color",
                "colors",
                "context",
                "context-separator",
                "field-context-separator",
                "field-match-separator",
                "hostname-bin",
                "hyperlink-format",
                "max-columns",
                "path-separator",
                "replace",
                "sort",
                "sortr",
                "generate",
            ],
        ),
        "du" => (
            "BdtX",
            &[
                "block-size",
                "max-depth",
                "threshold",
                "exclude-from",
                "exclude",
                "time-style",
                "files0-from",
            ],
        ),
        _ => (
            "efmABCdD",
            &[
                "regexp",
                "file",
                "max-count",
                "label",
                "binary-files",
                "directories",
                "devices",
                "include",
                "exclude",
                "exclude-from",
                "exclude-dir",
                "before-context",
                "after-context",
                "context",
                "group-separator",
                "depth",
                "max-depth",
                "glob",
                "ignore-file",
            ],
        ),
    };
    let (options, positionals) = walker_options(arguments, short_values, long_values);
    let seen = |names: &[&str]| {
        options
            .iter()
            .any(|(name, _)| names.contains(&name.as_str()))
    };
    if seen(&["--help", "--version"])
        || (tool == "rg" && seen(&["h", "V", "--generate", "--type-list", "--pcre2-version"]))
        || (tool != "du" && seen(&["V"]))
        || options.iter().any(|(name, _)| name.starts_with("--files0"))
    {
        return None; // runs no walk, or roots the scan does not read
    }
    if tool == "du" {
        let walks: Vec<Option<&Word>> = if positionals.is_empty() {
            vec![None]
        } else {
            positionals.into_iter().map(Some).collect()
        };
        return judge_roots(roots, &walks);
    }
    let files = tool == "rg" && seen(&["--files"]);
    let mut recursive = tool == "rg" || tool == "rgrep";
    for (name, value) in &options {
        match name.as_str() {
            "r" | "R" | "--recursive" | "--dereference-recursive" if tool != "rg" => {
                recursive = true;
            }
            // GNU grep's last directories action wins; ugrep's -d is a
            // depth, so only grep's own spellings toggle here.
            "d" | "--directories" if matches!(tool, "grep" | "egrep" | "fgrep" | "rgrep") => {
                recursive = value.as_deref() == Some("recurse");
            }
            _ => {}
        }
    }
    if !recursive {
        return None;
    }
    let pattern_given = seen(&["e", "f", "--regexp", "--file"]);
    let paths: &[&Word] = if files || pattern_given {
        &positionals
    } else {
        // No pattern is the tool's own error, not a walk.
        positionals.get(1..)?
    };
    if paths.is_empty() {
        let stdin = after_pipe && !files && matches!(tool, "rg" | "ugrep");
        return (!stdin).then(|| judge_roots(roots, &[None])).flatten();
    }
    let walks: Vec<Option<&Word>> = paths
        .iter()
        .filter(|word| word.text != "-")
        .map(|word| Some(*word))
        .collect();
    judge_roots(roots, &walks)
}

/// `find`/`bfs` roots (#2999): the paths before the expression, past
/// the ordinary leading `-H`/`-L`/`-P`, `-D`/`-O` and `--`, or the cwd
/// when none is named. An expression word is never a root, and no
/// `-maxdepth` or `-prune` in it is a pass.
fn find_walker_rule(arguments: &[&Word], roots: &Roots) -> Option<Rule> {
    if roots.protected.is_empty() {
        return None;
    }
    let mut index = 0;
    while let Some(word) = arguments.get(index) {
        match word.text.as_str() {
            "-H" | "-L" | "-P" | "--" => index += 1,
            "-D" | "-O" => index += 2,
            text if text.starts_with("-O") || text.starts_with("-D") => index += 1,
            _ => break,
        }
    }
    let mut paths = Vec::new();
    for word in arguments.get(index..).unwrap_or_default() {
        let text = word.text.as_str();
        if (text.starts_with('-') && text.len() > 1) || matches!(text, "!" | "(" | ",") {
            if paths.is_empty() && matches!(text, "-help" | "--help" | "-version" | "--version") {
                return None;
            }
            break;
        }
        paths.push(Some(*word));
    }
    if paths.is_empty() {
        paths.push(None);
    }
    judge_roots(roots, &paths)
}

/// Every `find -exec`/`-execdir`/`-ok`/`-okdir` command in `arguments`,
/// each ending at its `;` or `+` (#2994). The pipe is find's, not theirs.
fn find_rule(arguments: &[&Word], depth: usize, roots: &Roots) -> Option<Rule> {
    if let Some(rule) = find_walker_rule(arguments, roots) {
        return Some(rule);
    }
    let mut index = 0;
    while index < arguments.len() {
        if matches!(
            arguments[index].text.as_str(),
            "-exec" | "-execdir" | "-ok" | "-okdir"
        ) {
            let start = index + 1;
            let end = arguments[start..]
                .iter()
                .position(|word| matches!(word.text.as_str(), ";" | "+"))
                .map_or(arguments.len(), |at| start + at);
            if let Some(rule) = segment_rule(&arguments[start..end], false, depth + 1, roots) {
                return Some(rule);
            }
            index = end;
        }
        index += 1;
    }
    None
}

/// A count that is zero: `0`, `00`, `+0`, `0K`. A negative count keeps
/// all but a tail and is not zero here.
fn zero_count(text: &str) -> bool {
    let text = text.strip_prefix('+').unwrap_or(text);
    let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    digits > 0
        && text[..digits].chars().all(|c| c == '0')
        && text[digits..].chars().all(|c| c.is_ascii_alphabetic())
}

/// `head` keeping zero lines, by GNU head's own rule (#2994, checked
/// against the real head): the last count specified wins, lines or bytes,
/// so `-n5 -n0` and `-c5 -n0` keep nothing while `-n0 -n5` and `-n0 -c5`
/// keep output. Only a last count of zero *lines* is filler (`-c 0` stays
/// the named byte-count residual). Forms: `-0`, `-n 0`, `-n +0`, `-n0`,
/// combined short forms, `--lines 0`, `--lines=0` and a GNU abbreviation
/// such as `--line=0`; options after a file still count, `--` ends them.
fn filler_head(arguments: &[&Word]) -> bool {
    // Some(zero lines) for a lines count, None-reset for a bytes count.
    let mut last: Option<bool> = None;
    let mut index = 0;
    while index < arguments.len() {
        let text = arguments[index].text.as_str();
        index += 1;
        if text == "--" {
            break;
        }
        if let Some(long) = text.strip_prefix("--") {
            let (name, attached) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            let lines = !name.is_empty() && "lines".starts_with(name);
            if lines || (!name.is_empty() && "bytes".starts_with(name)) {
                let value = match attached {
                    Some(value) => value.to_owned(),
                    None => {
                        let value = arguments
                            .get(index)
                            .map_or_else(String::new, |word| word.text.clone());
                        index += 1;
                        value
                    }
                };
                last = lines.then(|| zero_count(&value));
            }
            continue;
        }
        let Some(short) = text.strip_prefix('-').filter(|short| !short.is_empty()) else {
            continue; // a file; GNU head permutes options after it
        };
        for (at, option) in short.char_indices() {
            let rest = &short[at + option.len_utf8()..];
            match option {
                'q' | 'v' | 'z' => continue,
                'n' | 'c' => {
                    let value = if rest.is_empty() {
                        let value = arguments
                            .get(index)
                            .map_or_else(String::new, |word| word.text.clone());
                        index += 1;
                        value
                    } else {
                        rest.to_owned()
                    };
                    last = (option == 'n').then(|| zero_count(&value));
                }
                c if c.is_ascii_digit() => {
                    last = Some(zero_count(&short[at..]));
                }
                _ => {}
            }
            break;
        }
    }
    last == Some(true)
}

/// The command a `bash`/`sh -c` runs, when the segment is one. A script
/// operand or `-s` is not scanned (a named residual).
fn nested_shell_command<'a>(arguments: &[&'a Word]) -> Option<&'a str> {
    let mut index = 0;
    while index < arguments.len() {
        let text = arguments[index].text.as_str();
        index += 1;
        if text == "--" || !(text.starts_with('-') || text.starts_with('+')) || text == "-" {
            return None;
        }
        if let Some(long) = text.strip_prefix("--") {
            if matches!(long, "rcfile" | "init-file") {
                index += 1;
            }
            continue;
        }
        let short = &text[1..];
        if short.contains('c') {
            return arguments.get(index).map(|word| word.text.as_str());
        }
        if short.ends_with('o') || short.ends_with('O') {
            index += 1; // -o NAME, -O NAME
        }
    }
    None
}

/// A shell segment's command, its grammar skipped first.
fn shell_segment_rule(
    words: &[&Word],
    after_pipe: bool,
    depth: usize,
    redirect_at: Option<usize>,
    roots: &Roots,
) -> Option<Rule> {
    segment_rule(command_words(words, redirect_at), after_pipe, depth, roots)
}

/// Whether a command starts a coding agent, or a terminal tab or pane for
/// one, without agentctl, which refuses for itself. Looking at a harness's
/// version, help, login or settings is not a start.
fn starts_agent(command: &str, arguments: &[&Word], depth: usize, roots: &Roots) -> bool {
    let texts: Vec<&str> = arguments.iter().map(|word| word.text.as_str()).collect();
    let first = texts.first().copied().unwrap_or_default();
    let pair = |left: &str, right: &str| texts.windows(2).any(|two| two == [left, right]);
    match command {
        "claude" | "codex" | "muse" | "agy" | "pi" => ![
            "--version",
            "-v",
            "-V",
            "--help",
            "-h",
            "help",
            "mcp",
            "plugin",
            "doctor",
            "update",
            "auth",
            "login",
            "logout",
            "config",
        ]
        .contains(&first),
        "herdr" => {
            pair("tab", "create")
                || pair("workspace", "create")
                || pair("pane", "split")
                || pair("agent", "start")
                || (pair("pane", "run")
                    && texts
                        .iter()
                        .any(|text| scan(text, depth + 1, roots) == Some(Rule::SecondAgent)))
        }
        "tmux" => {
            let mut rest = texts.iter();
            loop {
                match rest.next() {
                    Some(&("-L" | "-S" | "-f" | "-c" | "-T")) => {
                        rest.next();
                    }
                    Some(option) if option.starts_with('-') => {}
                    verb => {
                        break verb.is_some_and(|verb| {
                            [
                                "new",
                                "new-session",
                                "neww",
                                "new-window",
                                "splitw",
                                "split-window",
                            ]
                            .contains(verb)
                        })
                    }
                }
            }
        }
        _ => false,
    }
}

/// One command and its arguments, as argv: no shell grammar is
/// skipped here, so a wrapper's `a=1`, `if` or `time` is a name.
fn segment_rule(words: &[&Word], after_pipe: bool, depth: usize, roots: &Roots) -> Option<Rule> {
    // Every wrapper, env and find -exec hop charges a level, so a
    // `command command ...` chain refuses instead of overflowing.
    if depth > MAX_DEPTH {
        return Some(Rule::TooDeep);
    }
    let (command, arguments) = words.split_first()?;
    if roots.solo == Solo::Only && starts_agent(basename(&command.text), arguments, depth, roots) {
        return Some(Rule::SecondAgent);
    }
    match basename(&command.text) {
        "head" if roots.solo != Solo::Only && after_pipe && filler_head(arguments) => {
            Some(Rule::FillerHead)
        }
        "bash" | "sh" => nested_shell_command(arguments)
            .and_then(|inner| scan_piped(inner, depth + 1, after_pipe, roots)),
        "env" => env_rule(arguments, after_pipe, depth, roots),
        "find" | "bfs" => find_rule(arguments, depth, roots),
        "grep" | "egrep" | "fgrep" | "rgrep" | "ugrep" | "rg" | "du" => {
            walker_rule(basename(&command.text), arguments, after_pipe, roots)
        }
        // `command -v NAME` only tells what NAME is.
        "command"
            if arguments
                .iter()
                .map_while(|word| word.text.strip_prefix('-'))
                .take_while(|options| *options != "-")
                .any(|options| options.contains(['v', 'V'])) =>
        {
            None
        }
        kind => {
            let wrapper = wrapper(kind)?;
            let at = wrapper_command(&wrapper, arguments)?;
            segment_rule(
                &arguments[at..],
                after_pipe && wrapper.stdin,
                depth + 1,
                roots,
            )
        }
    }
}

/// One segment's shell grammar (#2994): the compounds its leading
/// keywords open (`if { ...`, `for ((...)) do { ...`), the compound a
/// leading `fi`/`done`/`esac`/`}` closes, whether a function header
/// makes the rest a body that does not run now, and whether the segment
/// is grammar alone (so a `(` after it opens a subshell).
struct Shape {
    openers: Vec<Opener>,
    closer: Option<Compound>,
    barrier: bool,
    prefix_only: bool,
    /// Words before this are grammar; the command (if any) starts here.
    prefix: usize,
    /// Where a `case` keyword sits, so its `in` can be found.
    case_at: Option<usize>,
    /// A `do` before any opener: the loop below already has its body.
    leading_do: bool,
    /// The segment ends at a `function NAME` header, whatever
    /// compounds were opened before it (`{ function f`, `if function
    /// f`, `for ((...)) do function f`): a `(` next is its `()` or
    /// its subshell body and a newline leaves it awaiting a body.
    /// An opener or a word after the header is the body itself
    /// (`function f {`), so only the header's own position says this,
    /// never whether the segment opened anything (#2994).
    function_header: bool,
}

#[derive(Clone, Copy)]
struct Opener {
    kind: Compound,
    /// A `for`/`select` still awaiting `do` or a brace body.
    awaiting_brace: bool,
    /// At or inside this segment's function body, so no pipe reaches
    /// it -- where an opener before the `function` (`{ function f {`)
    /// is the outer compound and keeps its own stdin (#2994).
    function_body: bool,
    /// A brace body opened in this segment for the loop before it:
    /// that loop is no longer awaiting anything, so a plain `f()`
    /// inside the brace is a definition (#2994).
    closes_loop: bool,
}

impl Shape {
    fn none() -> Self {
        Self {
            openers: Vec::new(),
            closer: None,
            barrier: false,
            prefix_only: false,
            prefix: 0,
            case_at: None,
            leading_do: false,
            function_header: false,
        }
    }
}

fn segment_shape(words: &[&Word], before_paren: bool, redirect_at: Option<usize>) -> Shape {
    let mut openers: Vec<Opener> = Vec::new();
    let mut barrier = false;
    let mut case_at = None;
    let mut leading_do = false;
    let mut function_header = false;
    let mut index = 0;
    while let Some(word) = words.get(index) {
        function_header = false;
        // A redirection or assignment starts a simple command, so no
        // keyword at or after it opens a compound here.
        if word.quoted || redirect_at == Some(index) {
            break;
        }
        if openers.is_empty() {
            let closer = match word.text.as_str() {
                "fi" => Some(Compound::If),
                "done" => Some(Compound::Loop),
                "esac" => Some(Compound::Case),
                "}" => Some(Compound::Brace),
                _ => None,
            };
            if closer.is_some() {
                return Shape {
                    openers,
                    closer,
                    barrier,
                    prefix_only: index + 1 >= words.len(),
                    prefix: index,
                    case_at,
                    leading_do,
                    function_header,
                };
            }
        }
        match word.text.as_str() {
            "do" => {
                // `for ((...)) do { ...; }; done`: the brace is inside
                // the body, so it must not close the loop.
                match openers.last_mut() {
                    Some(opener) => opener.awaiting_brace = false,
                    None => leading_do = true,
                }
                index += 1;
            }
            "!" | "then" | "else" | "elif" => index += 1,
            "time" if word.time_keyword => index = time_grammar(words, index),
            "coproc" => index = coproc_grammar(words, index, before_paren),
            "function" => {
                barrier = true;
                function_header = words.get(index + 1).is_some();
                index += if function_header { 2 } else { 1 };
            }
            text => {
                let Some(kind) = compound_kind(word) else {
                    break;
                };
                if text == "case" {
                    case_at = Some(index);
                }
                // Resolved here, where both openers are, not when the
                // frames are pushed: a loop left awaiting its brace
                // denied `for ((...)) { f() { ...; }; }` its definition.
                let closes_loop = kind == Compound::Brace
                    && openers.last_mut().is_some_and(|opener| {
                        let awaiting = opener.kind == Compound::Loop && opener.awaiting_brace;
                        opener.awaiting_brace &= !awaiting;
                        awaiting
                    });
                openers.push(Opener {
                    kind,
                    awaiting_brace: matches!(text, "for" | "select"),
                    function_body: barrier,
                    closes_loop,
                });
                index += 1;
                match text {
                    // A header's remaining words are data, not grammar
                    // (`for x in {`, `case x in`, `select x in {`); only
                    // an arithmetic `for` can be followed by `do` here.
                    "case" | "select" => break,
                    "for" => {
                        if words.get(index).is_some_and(|next| next.text == "((...))") {
                            index += 1;
                        } else {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Shape {
        openers,
        closer: None,
        barrier,
        prefix_only: index >= words.len(),
        prefix: index,
        case_at,
        leading_do,
        function_header,
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CasePhase {
    /// `case x` seen, before `in`.
    Header,
    /// Patterns are data: keywords, `|` alternation and the closing
    /// `)` there open and close nothing.
    Pattern,
    Arm,
}

struct Frame {
    kind: Compound,
    stdin: bool,
    /// An array, `[[ ... ]]` or pattern parenthesis: its words are data.
    data: bool,
    function_parens: bool,
    saw_content: bool,
    pattern_paren: bool,
    awaiting_brace: bool,
    /// A loop's brace body, whose `}` closes the loop too (no `done`).
    closes_loop: bool,
    case: Option<CasePhase>,
    /// An array assignment's paren, and the bracket depth of the
    /// element being read: Bash matches `[...]` there as a whole, so
    /// a `(`, `|`, `;` or `>` inside it is text (`a=([(])`), where
    /// the same text elsewhere is grammar or a syntax error.
    array: bool,
    bracket_depth: usize,
}

impl Frame {
    fn new(kind: Compound, stdin: bool) -> Self {
        Self {
            kind,
            stdin,
            data: false,
            function_parens: false,
            saw_content: false,
            pattern_paren: false,
            awaiting_brace: false,
            closes_loop: false,
            case: None,
            array: false,
            bracket_depth: 0,
        }
    }
}

/// Whether the innermost frame holds data rather than commands, so a
/// `|` is alternation or a regex and a keyword is a plain word.
fn data_context(frames: &[Frame]) -> bool {
    frames.last().is_some_and(|frame| {
        frame.data || matches!(frame.case, Some(CasePhase::Header | CasePhase::Pattern))
    })
}

/// A `[[ ... ]]` command in this segment, and whether it closes here
/// (#2994, checked against the real Bash). Only where Bash takes a
/// compound: after its grammar, a `function` header, any mix of `!`
/// and `time` (each `time` taking an optional `-p` then an optional
/// `--`, so `time time`, `time -p time` and `time ! time -p` are
/// tests while `time -p -p [[` runs a command named `-p`), or a
/// `coproc` command, compound included: `coproc { [[`, `coproc NAME
/// if`/`until`/`for ((...)) do [[`, a `time -p` or `!` before the
/// `coproc`, and one bare `time` after an unnamed one (`coproc time
/// { [[`). That `time` is the whole of it -- `coproc time -p [[ a &&
/// head -0 ]]` and `coproc time time [[` run an external `time`, so
/// the right of the `&&` really runs, as it does for `coproc NAME
/// time [[` (a name takes a compound directly, so that runs `NAME`)
/// and `coproc a=1 [[`. A body likewise takes no `!`, `time` or
/// `coproc` of its own. An assignment or a redirection before it
/// makes `[[` a simple command's name -- `a=1 [[ a || sh -c ... ]]`
/// and `>out [[ a || sh -c ... ]]` really run the right of the `||`
/// -- so `redirect_at`, the word count when the segment's first
/// redirection appeared, must not precede it; a `>` inside the test
/// is its comparison and follows it. `echo [[` is an argument.
fn test_command(words: &[&Word], redirect_at: Option<usize>) -> Option<bool> {
    let plain = |index: usize, text: &str| {
        words
            .get(index)
            .is_some_and(|word| !word.quoted && word.text == text)
    };
    let mut index = 0;
    // The next word must open a compound: a function or coprocess body.
    let mut body = false;
    loop {
        let word = words.get(index)?;
        if word.quoted {
            return None;
        }
        match word.text.as_str() {
            "if" | "while" | "until" | "{" => {
                body = false;
                index += 1;
            }
            "elif" | "then" | "do" | "else" | "!" if !body => index += 1,
            "for" if plain(index + 1, "((...))") => {
                body = false;
                index += 2;
            }
            "function" if !body && words.get(index + 1).is_some() => {
                body = true;
                index += 2;
            }
            "time" if !body && word.time_keyword => index = time_grammar(words, index),
            "coproc" if !body => {
                index = coproc_grammar(words, index, false);
                body = true;
            }
            _ => break,
        }
    }
    (plain(index, "[[") && redirect_at.is_none_or(|at| at > index)).then(|| {
        words[index + 1..]
            .iter()
            .any(|word| !word.quoted && word.text == "]]")
    })
}

/// A word Bash takes as a function name before `()` (#2994, checked
/// against the real Bash, which is permissive -- `f-x`, `f.x`, `1f`,
/// an extglob, `-p`, `--`, `2`, a quoted `'if'` or `'a b'` -- but
/// takes no unquoted reserved word, so `if ( ... )` is a subshell
/// condition, never a definition).
fn function_name(word: &Word) -> bool {
    !word.text.contains('\u{1}')
        && (word.quoted
            || (!word.text.is_empty()
                && !is_assignment(word)
                && !reserved(word)
                && word.text != "((...))"))
}

/// One word of an array, for its bracket depth (#2994). Bash matches
/// a `[...]` only where an element opens with it -- `a=(x[(])` is a
/// syntax error, `a=([(] [|] [a b] [x|y]=1)` is elements -- and
/// brackets nest (`[a[b]c]`, `[[:alpha:]]`), so operators stay text
/// until the depth returns to zero. Any rest of the closing word is
/// ordinary text (`[a]b`).
fn array_bracket(frame: &mut Frame, word: &Word) {
    if frame.bracket_depth == 0 && !word.starts_bracket {
        return;
    }
    for bracket in &word.brackets {
        match bracket {
            '[' => frame.bracket_depth += 1,
            _ => frame.bracket_depth = frame.bracket_depth.saturating_sub(1),
        }
        if frame.bracket_depth == 0 {
            break;
        }
    }
}

/// Every segment, with the pipe its stdin carries (#2994). A pipeline
/// component that is a compound keeps the pipe for the whole compound
/// -- `cmd | if true; then head -0; fi`, `cmd | (true; head -0)`, a
/// loop, a `case` arm -- as a nested shell's script keeps it, because
/// that is the stdin those commands inherit. A function body is a
/// barrier; an array, a `[[ ... ]]` test and a `case` pattern hold
/// data, so a keyword there (`a=(if for {)`, `[[ (if == if) ]]`, a
/// multiline `a|if)` pattern) opens no compound and its `|` is no
/// pipe. A compound's own stdin redirection, after its close, is not
/// tracked (a named residual in the other direction).
fn segments_rule(tokens: &[Token], depth: usize, piped: bool, roots: &Roots) -> Option<Rule> {
    let mut frames: Vec<Frame> = Vec::new();
    let mut after_pipe = false;
    let mut pending_function = false;
    let mut words: Vec<&Word> = Vec::new();
    let mut saw_redirect = false;
    let mut redirect_at = None;
    for token in tokens.iter().chain(std::iter::once(&Token::Separator)) {
        match token {
            Token::Word(word) => {
                if let Some(frame) = frames.last_mut().filter(|frame| frame.array) {
                    array_bracket(frame, word);
                }
                if word.redirect_target {
                    saw_redirect = true;
                } else {
                    words.push(word);
                }
                continue;
            }
            Token::Redirect => {
                saw_redirect = true;
                redirect_at.get_or_insert(words.len());
                continue;
            }
            _ => {}
        }
        if frames.last().is_some_and(|frame| frame.bracket_depth > 0) {
            continue; // an operator inside an array `[...]` is text
        }
        let empty = words.is_empty() && !saw_redirect;
        // Anything at all inside a parenthesis -- a word, a separator,
        // a nested `(` -- means it is not a definition's empty `()`,
        // however empty the segment before its `)` is (`if (:;); ...`).
        if let Some(frame) = frames.last_mut() {
            if !empty || !matches!(token, Token::Close) {
                frame.saw_content = true;
            }
        }
        let was_pending = pending_function;
        let mut shape = Shape::none();
        let mut current = after_pipe || frames.last().map_or(piped, |frame| frame.stdin);
        if frames.last().is_some_and(|frame| frame.data) {
            if frames
                .last()
                .is_some_and(|frame| frame.kind == Compound::Test)
                && words.iter().any(|word| !word.quoted && word.text == "]]")
            {
                frames.pop();
            }
        } else if frames
            .last()
            .is_some_and(|frame| frame.case == Some(CasePhase::Pattern))
        {
            // `esac` alone ends it; `esac)` is no pattern Bash takes.
            if words.len() == 1
                && !words[0].quoted
                && words[0].text == "esac"
                && !matches!(token, Token::Close | Token::Open)
            {
                frames.pop();
            }
        } else if frames
            .last()
            .is_some_and(|frame| frame.case == Some(CasePhase::Header))
        {
            if words.iter().any(|word| !word.quoted && word.text == "in") {
                if let Some(frame) = frames.last_mut() {
                    frame.case = Some(CasePhase::Pattern);
                }
            }
        } else {
            shape = segment_shape(&words, matches!(token, Token::Open), redirect_at);
            let barrier = shape.barrier || (was_pending && !shape.openers.is_empty());
            // The segment's command is in the body, so no pipe reaches
            // it; an opener before the function keeps the outer stdin.
            let outer = current;
            if barrier {
                current = false;
            }
            if shape.leading_do {
                if let Some(frame) = frames
                    .last_mut()
                    .filter(|frame| frame.kind == Compound::Loop)
                {
                    frame.awaiting_brace = false;
                }
            }
            // The subject is one word, so `in` sits two past `case`.
            let phase = shape.case_at.map(|at| {
                if words
                    .get(at + 2)
                    .is_some_and(|word| !word.quoted && word.text == "in")
                {
                    CasePhase::Pattern
                } else {
                    CasePhase::Header
                }
            });
            for opener in &shape.openers {
                let mut frame =
                    Frame::new(opener.kind, outer && !was_pending && !opener.function_body);
                frame.awaiting_brace = opener.awaiting_brace;
                if opener.kind == Compound::Case {
                    frame.case = phase;
                }
                frame.closes_loop = opener.closes_loop;
                if opener.kind == Compound::Brace && !frame.closes_loop {
                    // A loop opened in an earlier segment (`for x in y; {`).
                    if let Some(loop_frame) = frames
                        .last_mut()
                        .filter(|frame| frame.kind == Compound::Loop && frame.awaiting_brace)
                    {
                        loop_frame.awaiting_brace = false;
                        frame.closes_loop = true;
                    }
                }
                frames.push(frame);
            }
            if let Some(closer) = shape.closer {
                if frames.last().is_some_and(|frame| frame.kind == closer) {
                    let frame = frames.pop().expect("checked above");
                    if frame.closes_loop
                        && frames
                            .last()
                            .is_some_and(|frame| frame.kind == Compound::Loop)
                    {
                        frames.pop();
                    }
                }
                current = false;
            }
            match shape
                .case_at
                .is_none()
                .then(|| test_command(&words, redirect_at))
                .flatten()
            {
                Some(false) => {
                    let mut frame = Frame::new(Compound::Test, false);
                    frame.data = true;
                    frames.push(frame);
                }
                Some(true) => {}
                None if shape.case_at.is_none() => {
                    if let Some(rule) =
                        shell_segment_rule(&words, current, depth, redirect_at, roots)
                    {
                        return Some(rule);
                    }
                }
                None => {}
            }
        }
        // `f (`, `{ f (`, `if f (` or `function f (`: an empty pair is
        // a definition. A grammar word alone (`if (`, `then (`, `! (`,
        // `time (`) leaves no name, so its subshell is no definition.
        let rest = &words[shape.prefix.min(words.len())..];
        let function_parens = shape.function_header
            || (rest.len() == 1
                && shape.case_at.is_none()
                && !shape.openers.iter().any(|opener| opener.awaiting_brace)
                && function_name(rest[0]));
        let had_words = !words.is_empty();
        let prefix_only = shape.prefix_only;
        let array = words.last().is_some_and(|word| {
            word.attached_paren && word.text.ends_with('=') && is_assignment(word)
        });
        words.clear();
        saw_redirect = false;
        redirect_at = None;
        // A segment ending at a header (`{ function f` before a
        // newline) awaits its body; an empty segment (a newline after
        // `f()`) keeps that expectation.
        pending_function = if empty {
            was_pending
        } else {
            shape.function_header
        };
        match token {
            Token::Pipe => {
                after_pipe = !data_context(&frames);
                pending_function = false;
            }
            Token::Separator => {
                // A newline after a pipe continues the pipeline, but a
                // redirect-only component (`cmd | >out; head -0`,
                // `cmd | >&2; ...`) ends it like any other.
                if !empty || data_context(&frames) {
                    after_pipe = false;
                }
            }
            Token::CaseTerminator => {
                if let Some(frame) = frames
                    .last_mut()
                    .filter(|frame| frame.case == Some(CasePhase::Arm))
                {
                    frame.case = Some(CasePhase::Pattern);
                }
                after_pipe = false;
                pending_function = false;
            }
            Token::Open => {
                let mut frame = Frame::new(Compound::Paren, false);
                if frames.last().is_some_and(|frame| {
                    matches!(frame.case, Some(CasePhase::Header | CasePhase::Pattern))
                }) {
                    frame.data = true;
                    // The arm's own paren: an extglob's was consumed
                    // into its word by the tokenizer, so a `(` token
                    // here is never a pattern inside the arm's.
                    frame.pattern_paren = true;
                } else if frames.last().is_some_and(|frame| frame.data) {
                    frame.data = true;
                } else if function_parens && !was_pending {
                    frame.function_parens = true;
                } else if !had_words || prefix_only {
                    // A subshell, a function body's included: the body
                    // takes no pipe (`current` is already cleared for a
                    // barrier in this segment, but not for a header in
                    // an earlier one). Words past the grammar make the
                    // paren data instead, barrier or not -- a function
                    // body holding `a=([(])` is no subshell (#2994);
                    // an extglob is one word and opens no paren here.
                    frame.stdin = current && !was_pending;
                } else {
                    frame.data = true; // an array or the like
                    frame.array = array;
                }
                frames.push(frame);
                after_pipe = false;
                pending_function = false;
            }
            Token::Close => {
                if frames
                    .last()
                    .is_some_and(|frame| frame.case == Some(CasePhase::Pattern))
                {
                    if let Some(frame) = frames.last_mut() {
                        frame.case = Some(CasePhase::Arm);
                    }
                } else if frames
                    .last()
                    .is_some_and(|frame| frame.kind == Compound::Paren)
                {
                    let frame = frames.pop().expect("checked above");
                    if frame.pattern_paren {
                        if let Some(case) = frames
                            .last_mut()
                            .filter(|frame| frame.kind == Compound::Case)
                        {
                            case.case = Some(CasePhase::Arm);
                        }
                    } else if frame.function_parens && !frame.saw_content {
                        pending_function = true;
                    }
                }
                after_pipe = false;
            }
            Token::Word(_) | Token::Redirect => unreachable!("words continue above"),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bash(command: &str) -> Option<Rule> {
        scan(command, 0, &Roots::default())
    }

    #[test]
    fn a_solo_agent_starts_no_second_one_and_is_told_nothing_else() {
        let deny = |command: &str, solo: Solo| {
            let input = json!({"tool_name": "Bash", "cwd": "/work",
                               "tool_input": {"command": command}});
            match decide(&input, Some("lead"), &Roots::default().with_solo(solo)).unwrap() {
                Decision::Deny(reason) => Some(reason),
                Decision::Pass => None,
            }
        };
        for command in [
            "claude -p 'review this'",
            "claude",
            "cd /x && nohup codex exec - < brief.md > log 2>/dev/null &",
            "cat x 2>/dev/null; echo \"$(env A=1 ~/.local/bin/claude -p x)\"",
            "true | head -0; timeout 60 agy --help-me",
            "bash -c 'muse exec x'",
            "env -S 'claude -p x' 2>/dev/null",
            "cat <<A\n$(codex exec x)\nA",
            "claude -p x <(sort a)",
            "herdr tab create --label two",
            "herdr --session s pane split p1",
            "herdr agent start --pane p1",
            "herdr pane run p1 'claude --resume x'",
            "tmux -L side new-session -d",
            "tmux splitw",
            "command -p claude -v2",
            "command -- claude -V2",
            "command -v \"$(claude -p x)\"",
        ] {
            let reason = deny(command, Solo::Only).unwrap_or_else(|| panic!("passed: {command}"));
            assert!(reason.contains("this login is solo"), "{command}: {reason}");
            assert_eq!(deny(command, Solo::Also), Some(reason), "{command}");
            let other = deny(command, Solo::Off).unwrap_or_default();
            assert!(!other.contains("solo"), "{command}: {other}");
        }
        for command in [
            "claude --version",
            "command -v claude && command -pV codex; which agy; type muse",
            "codex login status",
            "grep -rn claude src 2>/dev/null",
            "echo codex; git commit -m 'claude -p'",
            "herdr pane read p1; herdr pane run p1 'make test'",
            "herdr tab list | head -0",
            "tmux ls; tmux send-keys -t new x",
            "diff <(sort a) <(sort b)",
        ] {
            assert_eq!(deny(command, Solo::Only), None, "{command}");
        }
        // The profile's own guard keeps its rules.
        assert!(deny("diff <(sort a) b", Solo::Also).is_some());
    }

    #[test]
    fn process_substitution_and_device_paths_are_refused() {
        for command in [
            "diff <(a) <(b)",
            "tee >(cat)",
            "cat < <(a)",
            "cmd 2> >(cat)",
            "echo $(diff <(a) b)",
            "echo \"$(diff <(a) b)\"",
            "echo `diff <(a) b`",
        ] {
            assert_eq!(bash(command), Some(Rule::ProcessSubstitution), "{command}");
        }
        for command in [
            "cmd 2>/dev/null",
            "cmd 2> /dev/null",
            "cmd >/dev/null 2>&1",
            "cmd </dev/null",
            "cmd &>/dev/null",
            "cmd >>/dev/full",
            "cat /dev/stdin",
            "cat //dev//null",
            "cat /x/../dev/null",
            "cat /./dev/zero",
            "cmd --output=/dev/null",
            "dd of=/dev/null",
            "cmd 2>'/dev/null'",
            "cmd 2>\"/dev/null\"",
            "cat /dev/'null'",
            "cmd 2>\\/dev/null",
            "echo $(cat /dev/null)",
            "echo \"$(cat /dev/null)\"",
            "cat <<EOF\n$(cat /dev/null)\nEOF",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command}");
        }
    }

    #[test]
    fn filler_head_forms_are_refused_only_after_a_pipe() {
        for command in [
            "cmd | head -0",
            "cmd|head -0",
            "cmd |  head    -0",
            "cmd |& head -0",
            "cmd |\n head -0",
            "cmd | /usr/bin/head -n 0",
            "cmd | head -n0",
            "cmd | head -qn0",
            "cmd | head --lines=0",
            "cmd | head --lines 00",
            "cmd | env FOO=1 head -0",
            "cmd 2>&1 | head -0",
            "cmd | (head -0)",
            "cmd | 2>err.log head -0",
            "cmd | { head -0; }",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
        for command in [
            "head -0 file",
            "cmd | head -1",
            "cmd | head -n -0",
            "cmd | head -c 0",
            "cmd || head -0",
            "cmd | grep -0",
            "cmd | head -- -0",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
    }

    #[test]
    fn mandated_quoted_escaped_comment_and_heredoc_forms_pass() {
        for command in [
            "cmd 2>&1",
            "cmd >out.log 2>&1",
            "cmd 2>&1 | head -20",
            "cmd >&2",
            "exec 3>&1-",
            "cmd <&-",
            "echo '<('",
            "echo \"<(\"",
            "grep -n '<(\\|/dev/null' file",
            "grep '/dev/null' file",
            "echo \\<\\(x\\)",
            "echo x # cmd 2>/dev/null | head -0",
            "# diff <(a) b\necho ok",
            "cat <<'EOF'\ncmd 2>/dev/null <(x) | head -0\nEOF",
            "cat <<EOF\nplain <(x) /dev/null | head -0\nEOF",
            "cat <<-EOF\n\t$(echo hi)\n\tEOF",
            "cat <<< /dev/null",
            "echo $((1 < (2)))",
            "cat a/dev/null ./dev/null",
            "curl https://dev.example/null",
            "cmd 2>stderr.log; cat stderr.log",
            "echo ${name:-fallback}",
            "cat <<A <<B\n<(x)\nA\n/dev/null\nB",
            "echo \"$(grep ')' file)\"",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
    }

    #[test]
    fn nested_shells_are_scanned_and_scripts_are_a_residual() {
        for command in [
            "bash -c 'cmd 2>/dev/null'",
            "sh -c \"diff <(a) b\"",
            "/bin/bash -lc 'cmd | head -0'",
            "bash -o pipefail -c 'cat /dev/zero'",
            "env FOO=1 bash -c 'cat /dev/zero'",
            "bash -c 'sh -c \"cmd 2>/dev/null\"'",
            "cmd && bash -c 'cat /dev/null' name arg",
        ] {
            assert!(bash(command).is_some(), "{command}");
        }
        for command in [
            "bash script.sh",
            "bash -c 'cmd 2>&1'",
            "bash -c 'echo \"<(\"'",
            // Named residuals: variables, eval and quoted ordinary arguments.
            "x=/dev; cat $x/null",
            "eval 'cat /dev/null'",
            "cat '/dev/null'",
        ] {
            // The assignment itself carries no path under /dev/.
            assert_eq!(bash(command), None, "{command}");
        }
    }

    #[test]
    fn arithmetic_passes_and_process_substitution_still_refuses() {
        for command in [
            "for ((i=0;i<(n-1);i++)); do echo $i; done",
            "for((i=0;i<(n-1);i++)); do echo $i; done",
            "((a<(b)))",
            "a[i<(j)]=1",
            "a[i<(j)]+=1",
            "x=1 a[i<(j)]=1",
            "((a[0<(1)]=5))",
            "if ((a<(b))); then echo y; fi",
            "while ((i<(n))); do ((i++)); done",
            "time -p ((a<(b)))",
            "! ((a<(b)))",
            "((a=$(echo 1)))",
            "a[$(echo 0)]=z",
            "cmd | ((a<(b)))",
            "for ((i=0;i<2;i++)) do bash -c 'echo ok'; done",
            "((a & b | c))",
            "((a<<2))",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        for command in [
            "diff <(a) b",
            // An ordinary argument, not an assignment: bash really runs a
            // process substitution here.
            "echo a[i<(j)]=1",
            "((echo hi); diff <(a) b)",
            "((echo hi); (diff <(a) b))",
            "for ((i=0;i<2;i++)); do diff <(a) b; done",
        ] {
            assert_eq!(bash(command), Some(Rule::ProcessSubstitution), "{command}");
        }
        for command in [
            "((a=$(cat /dev/null)))",
            "a[$(cat /dev/null)]=1",
            "a[i<(j)]=$(cat /dev/null)",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command}");
        }
    }

    #[test]
    fn attached_option_device_paths_are_refused() {
        for command in [
            "curl -so/dev/null https://example.test",
            "wget -qO/dev/null https://example.test",
            "gcc -o/dev/null x.c",
            "curl -o//dev/null x",
            "cmd --output=/dev/null",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command}");
        }
        for command in [
            "cat a/dev/null",
            "gcc -I/usr/include -o out x.c",
            "ls -la /",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        // Linear, not quadratic, on a word full of candidates (#2994):
        // suffixes stop at the next separator, so this is one pass.
        let long = format!(
            "cmd x{} y{} z{}",
            "+/a".repeat(50_000),
            "=/x".repeat(50_000),
            "-".repeat(50_000)
        );
        assert_eq!(bash(&long), None);
        let long = format!("cmd x{}+/dev/null", "+/a".repeat(50_000));
        assert_eq!(bash(&long), Some(Rule::DevicePath));
    }

    #[test]
    fn filler_head_is_the_last_count_wins() {
        // Checked against GNU head: the last count, lines or bytes, wins.
        for command in [
            "cmd | head -n5 -n0",
            "cmd | head -c5 -n0",
            "cmd | head --line=0",
            "cmd | head --l 0",
            "cmd | head -n +0",
            "cmd | head -n+0",
            "cmd | head --lines=+0",
            "cmd | head file -n0",
            "cmd | head -n0K",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
        for command in [
            "cmd | head -n0 -n5",
            "cmd | head -n0 -c5",
            "cmd | head -0 -n5",
            "cmd | head -n0 --bytes=5",
            "cmd | head -n +5",
            "cmd | head -n -0",
            "cmd | head -c 0",
            "cmd | head -n5 -- -n0",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
    }

    #[test]
    fn nested_shells_behind_grammar_and_wrappers_are_scanned() {
        let bad = "sh -c 'cat /dev/null'";
        let commands = [
            format!("if {bad}; then echo y; fi"),
            format!("if x; then echo a; elif {bad}; then echo b; fi"),
            format!("while {bad}; do break; done"),
            format!("until {bad}; do break; done"),
            format!("time -p {bad}"),
            format!("time {bad}"),
            format!("! {bad}"),
            format!("timeout 5 {bad}"),
            format!("timeout -k 2 -s TERM 5s {bad}"),
            format!("timeout --kill-after=2 --foreground 5 {bad}"),
            format!("echo x | xargs -r {bad}"),
            format!("xargs -0 -n1 -I {{}} {bad} _"),
            format!("xargs -r -a list.txt {bad}"),
            format!("find . -name x -exec {bad} \\;"),
            format!("find . -exec {bad} {{}} +"),
            format!("find . -execdir {bad} \\; -print"),
            format!("sudo {bad}"),
            format!("sudo -n -u root {bad}"),
            format!("sudo -uroot FOO=1 {bad}"),
            format!("nohup {bad}"),
            format!("setsid -w {bad}"),
            format!("stdbuf -oL -e0 {bad}"),
            format!("stdbuf --output=L {bad}"),
            format!("nice -n 5 {bad}"),
            format!("command {bad}"),
            format!("exec {bad}"),
            format!("env -i FOO=1 {bad}"),
            format!("env -u HOME {bad}"),
            format!("sudo timeout 5 env FOO=1 {bad}"),
            "env -S 'sh -c \"cat /dev/null\"'".to_owned(),
            "env -S 'sh -c' 'cat /dev/null'".to_owned(),
            "env --split-string='sh -c' 'cat /dev/null'".to_owned(),
            "env -S \"-i sh -c 'cat /dev/null'\"".to_owned(),
            "cmd | timeout 5 head -n0".to_owned(),
            "cmd | sudo head -0".to_owned(),
            "cmd | if head -0; then echo y; fi".to_owned(),
        ];
        for command in &commands {
            assert!(bash(command).is_some(), "{command}");
        }
        for command in [
            "timeout 5 sh -c 'echo ok'",
            "find . -name '*.rs' -exec grep -n pattern {} +",
            "echo x | xargs -r echo",
            // xargs eats the pipe itself; its head is no filler.
            "cmd | xargs head -0",
            "sudo -u sh echo ok",
            "env -S 'sh -c' 'echo ok'",
            "if grep -q x file; then echo y; fi",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
    }

    #[test]
    fn file_tools_are_normalized_and_other_tools_pass() {
        for (tool, path) in [
            ("Read", "/dev/null"),
            ("Write", "//dev//full"),
            ("Edit", "/x/../dev/null"),
            ("Read", "../dev/null"),
        ] {
            let input = json!({"tool_name": tool, "cwd": "/work",
                "tool_input": {"file_path": path}});
            assert!(
                matches!(
                    decide(&input, Some("lead"), &Roots::default()).unwrap(),
                    Decision::Deny(_)
                ),
                "{tool} {path}"
            );
        }
        for input in [
            json!({"tool_name": "Read", "tool_input": {"file_path": "/work/dev/null"}}),
            json!({"tool_name": "WebFetch", "tool_input": {"url": "x"}}),
            json!({"tool_name": "Bash", "tool_input": {"command": "cmd 2>&1"}}),
        ] {
            assert_eq!(
                decide(&input, Some("lead"), &Roots::default()).unwrap(),
                Decision::Pass
            );
        }
        assert!(decide(
            &json!({"tool_name": "Bash", "tool_input": {}}),
            None,
            &Roots::default()
        )
        .is_err());
        // A relative path with no cwd blocks rather than passing (#2994).
        assert!(decide(
            &json!({"tool_name": "Read", "tool_input": {"file_path": "../dev/null"}}),
            None,
            &Roots::default()
        )
        .is_err());
    }

    #[test]
    fn a_refusal_names_the_rule_remedy_and_coordinator_never_the_command() {
        let input = json!({"tool_name": "Bash", "tool_input": {
            "command": "cmd --token secret-value 2>/dev/null"}});
        let Decision::Deny(reason) = decide(&input, Some("lead"), &Roots::default()).unwrap()
        else {
            panic!("expected a deny");
        };
        assert!(reason.contains("/dev/ device paths"), "{reason}");
        assert!(
            reason.contains("absolute file in your lane's own folder"),
            "{reason}"
        );
        assert!(reason.contains("lane coordinator lead"), "{reason}");
        assert!(reason.contains("never bypass"), "{reason}");
        assert!(!reason.contains("secret-value"), "{reason}");
        assert!(!reason.contains("--token"), "{reason}");
    }

    #[test]
    fn settings_run_the_hidden_hook_and_block_when_it_cannot_run() {
        let settings = guard_settings(
            Path::new("/snap/bin/agentctl"),
            Path::new("/registry"),
            "worker",
            &GuardPolicy::default(),
            Path::new("/lane"),
        );
        let entry = &settings["hooks"]["PreToolUse"][0];
        assert_eq!(entry["matcher"], "Bash|Read|Write|Edit");
        let command = entry["hooks"][0]["command"].as_str().unwrap();
        assert!(
            command.contains("'command-guard-hook' '--agent' 'worker'"),
            "{command}"
        );
        assert!(command.ends_with(" || exit 2"), "{command}");
    }
    #[test]
    fn dollar_paren_paren_is_resolved_by_the_closing_parens() {
        // #2994 round 2, checked against the real Bash: the paren that
        // brings the depth back to one decides. These run their subshells.
        for command in [
            "echo $((cat /dev/null); echo x)",
            "echo $((cat /dev/null) )",
            "echo $((echo hi); (cat /dev/null))",
            "echo $((echo hi) | (cat /dev/null))",
            "echo \"$((cat /dev/null); echo x)\"",
            "x=$((cat /dev/null); echo x)",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command}");
        }
        for command in [
            "echo $((diff <(a) b); echo x)",
            "echo $((diff <(a) b))x; echo $((diff <(a) b); echo x)",
            "echo $((a<(b)); (c))",
        ] {
            assert_eq!(bash(command), Some(Rule::ProcessSubstitution), "{command}");
        }
        assert_eq!(
            bash("echo $((cmd | head -0); echo x)"),
            Some(Rule::FillerHead)
        );
        for command in [
            "echo $((a<(b)))",
            "echo $((1+(2)+(3)))",
            "echo $(((1)+(2)))",
            "echo $(( (1+2) ))",
            "echo $((a[1<(2)]))",
            "echo $((a ? (b) : (c)))",
            "echo $(( $(echo 1) + 2 ))",
            // Arithmetic to Bash too (a syntax error; nothing runs), and
            // `cat /dev/null` there is a division of three variables.
            "echo $((echo hi))",
            "cat=10; dev=2; null=5; echo $((cat /dev/null))",
            "echo $((echo '))'); echo x)",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        // A substitution inside the arithmetic still runs.
        assert_eq!(
            bash("echo $(( $(cat /dev/null) + 1 ))"),
            Some(Rule::DevicePath)
        );
    }

    #[test]
    fn function_and_coproc_arithmetic_bodies_pass_declaration_subscripts_do_not() {
        // #2994 round 2, checked against the real Bash.
        for command in [
            "coproc foo ((a<(b)))",
            "coproc ((a<(b)))",
            "time -p coproc foo ((a<(b)))",
            "cmd | coproc foo ((a<(b)))",
            "function f ((a<(b)))",
            "function f-x ((a<(b)))",
            "function f() ((a<(b)))",
            "function f () ((a<(b)))",
            "f() ((a<(b)))",
            "function f\n((a<(b)))",
            "function f if ((a<(b))); then echo y; fi",
            "function f for ((i=0;i<(n);i++)); do echo $i; done",
            "coproc foo { ((a<(b))); }",
            "for ((i=0;i<(n);i++)) do ((a<(b))); done",
            "for ((i=0;i<1;i++)) do a[i<(j)]=1; done",
            "case x in x) ((a<(b))) ;; esac",
            "echo $[i<(j)] ${a[i<(j)]}",
            "coproc foo while ((a<(b))); do break; done",
            "if x; then ((a<(b))); elif ((c<(d))); then echo; fi",
            "select x in y; do ((a<(b))); break; done",
            "case x in x) echo;; y) ((a<(b)));; esac",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        // Not arithmetic in Bash: a declaration command's unquoted
        // arguments are expanded first, so each of these really runs a
        // process substitution (verified: the subscript becomes a
        // /dev/fd path), as do a keyword used as an ordinary argument
        // and a simple coprocess command's argument.
        for command in [
            "declare a[i<(j)]=1",
            "declare -a a[i<(j)]=1",
            "declare -- a[i<(j)]=1",
            "f() { local a[i<(j)]=1; }",
            "typeset a[i<(j)]=1",
            "export a[i<(j)]=1",
            "readonly a[i<(j)]=1",
            "let a[i<(j)]=1",
            "echo if a[i<(j)]=1",
            "echo then a[i<(j)]=1",
            "echo { a[i<(j)]=1",
            "coproc foo a[i<(j)]=1",
            "function f { diff <(a) b; }",
            "coproc foo ((a=$(diff <(a) b)))",
        ] {
            assert_eq!(bash(command), Some(Rule::ProcessSubstitution), "{command}");
        }
        // A nested shell in a body is still scanned.
        for command in [
            "function f { sh -c 'cat /dev/null'; }",
            "time { sh -c 'cat /dev/null'; }",
            "coproc foo if sh -c 'cat /dev/null'; then echo; fi",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command}");
        }
    }

    #[test]
    fn a_pipe_reaches_nested_wrappers_and_the_whole_compound() {
        // #2994 round 2: the direct filler behind env -S, a nested shell
        // and a wrapper around either, and a compound pipeline component.
        for command in [
            "cmd | env -S 'head -0'",
            "cmd | env -S 'head -n 0'",
            "cmd | env --split-string='head -0'",
            "cmd | sh -c 'head -0'",
            "cmd | bash -lc 'exec head -0'",
            "cmd | timeout 5 env -S 'head -0'",
            "cmd | timeout 5 sh -c 'head -0'",
            "cmd | sudo env -S 'sh -c \"head -0\"'",
            "cmd | env -S 'timeout 5 head -0'",
            "cmd | sh -c 'true; head -0'",
            "cmd | sh -c 'if true; then head -0; fi'",
            "cmd | {fd}>err.log head -0",
            "cmd | {fd}>&1 head -0",
            "cmd | {my_fd}>>err.log head -n0",
            "cmd | if true; then head -0; fi",
            "cmd | if true; then cat; else head -0; fi",
            "cmd | (true; head -0)",
            "cmd | (true && head -0)",
            "cmd | { true; head -0; }",
            "cmd | while true; do head -0; break; done",
            "cmd | until false; do head -0; break; done",
            "cmd | for x in y; do head -0; done",
            "cmd | for ((i=0;i<1;i++)); do head -0; done",
            "cmd | case x in x) head -0;; esac",
            "cmd | case x in (x) head -0;; esac",
            "cmd | if (true); then (true; head -0); fi",
            "cmd | env -S 'sh -c' 'head -0'",
            "cmd | sh -c 'env -S \"head -0\"'",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
        for command in [
            // No pipe, a closed compound, or a body/array/test that does
            // not run on the pipe.
            "sh -c 'head -0 file'",
            "env -S 'head -0'",
            "cmd | xargs sh -c 'head -0'",
            "cmd | xargs env -S 'head -0'",
            "find . -exec sh -c 'head -0' \\;",
            "cmd | (cat); head -0 file",
            "cmd | if true; then cat; fi; head -0 file",
            "cmd | { cat; }; head -0 file",
            "cmd | for x in y; do cat; done; head -0 file",
            "cmd | f() { true; head -0; }",
            "cmd | (f() { true; head -0; }; cat)",
            "cmd | function f { true; head -0; }",
            "cmd | function f (true; head -0)",
            "cmd | (a=(head -0); cat)",
            "cmd | (declare -a a=(head -0); cat)",
            "cmd | for head in -0; do echo $head; done",
            "echo {fd} head -0",
            "{fd}>err.log echo hi",
            "cmd | cat && head -0 file",
            "cmd | (f()\n{ true; head -0; }; cat)",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        assert_eq!(bash("{fd}>/dev/null echo hi"), Some(Rule::DevicePath));
    }

    #[test]
    fn unterminated_text_cannot_make_the_scan_quadratic() {
        // #2994 round 2: invalid Bash, repeated. Without the lookahead
        // budget each repetition rescans the tail; these are one bounded
        // pass each, well inside the hook timeout.
        for unit in ["a[x; ", "((x; "] {
            assert_eq!(bash(&unit.repeat(50_000)), None, "{unit}");
        }
        // An unterminated substitution repeated is nesting tens of
        // thousands deep, so the fail-closed bound answers it.
        for unit in ["echo ${x; ", "echo $[x; "] {
            assert_eq!(bash(&unit.repeat(50_000)), Some(Rule::TooDeep), "{unit}");
        }
        // Ordinary nesting far past the budget's per-token share still
        // scans: many small substitutions, and a bad form at the end.
        let many = format!("{}cat /dev/null", "echo $(echo x); ".repeat(5_000));
        assert_eq!(bash(&many), Some(Rule::DevicePath));
        let many = "a[i<(j)]=1; ".repeat(5_000);
        assert_eq!(bash(&many), None);
    }

    #[test]
    fn a_grammar_word_before_a_subshell_is_no_function_definition() {
        // #2994 round 3, checked against the real Bash: only an empty
        // `()` after a name is a definition. A subshell whose last
        // segment is empty (`(:;)`) after a grammar word used to set
        // that expectation, and the next subshell's filler passed.
        for command in [
            "cmd | if (:;); then (head -0); fi",
            "cmd | if :; then (:;); (head -0); fi",
            "cmd | if :; then :; else (:;); (head -0); fi",
            "cmd | if :; then :; elif (:;); then (head -0); fi",
            "cmd | while (:;); do (head -0); break; done",
            "cmd | while :; do (:;); (head -0); break; done",
            "cmd | until (:;); do (head -0); break; done",
            "cmd | { ! (:;); (head -0); }",
            "cmd | { time (:;); (head -0); }",
            "cmd | { time -p (:;); (head -0); }",
            "cmd | if (head -0;); then :; fi",
            "cmd | { (:;); (head -0); }",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
        for command in [
            "cmd | { f() { head -0; }; cat; }",
            "cmd | { f-x() { head -0; }; cat; }",
            "cmd | if f() { head -0; }; then cat; fi",
            "cmd | { ! f() { head -0; }; cat; }",
            "cmd | { time f() { head -0; }; cat; }",
            "cmd | while f() { head -0; }; do cat; break; done",
            "cmd | { f() (head -0); cat; }",
            "cmd | { function f (head -0); cat; }",
            "cmd | { f() case x in a) head -0;; esac; cat; }",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
    }

    #[test]
    fn data_keywords_open_no_compound_and_case_patterns_are_data() {
        // #2994 round 3: an array, a test and a pattern hold words,
        // not grammar, so what follows them keeps its own pipe.
        for command in [
            "cmd | (a=(if); head -0)",
            "cmd | (a=(for); head -0)",
            "cmd | (a=({); head -0)",
            "cmd | (a=(if for { fi done case); head -0)",
            "cmd | (declare -a a=(if); head -0)",
            "cmd | { [[ (if == if) ]]; head -0; }",
            "cmd | { [[(if==if)]]; head -0; }",
            "cmd | { [[ a || if ]]; head -0; }",
            "cmd | { [[ $x =~ a|if ]]; head -0; }",
            "cmd | { [[ (a) && (if) ]]; head -0; }",
            "cmd | if [[ (if == if) ]]; then head -0; fi",
            "[[ $x =~ a|if ]] | head -0",
            "cmd | case x in\n a|if) cat;;\n b) head -0;;\n esac",
            "cmd | case x in\n (a|if) cat;;\n (b) head -0;;\n esac",
            "cmd | case x\nin a) head -0;; esac",
            "cmd | case x in a) cat ;& b) head -0;; esac",
            "cmd | case x in a) cat ;;& b) head -0;; esac",
            "cmd | case x in a) head -0\nesac",
            "cmd | case x in a) case y in b|if) head -0;; esac;; esac",
            "a=([|]) | head -0",
            "cmd | { >out; head -0; }",
            "cmd | { a=1 [[ a ]]; head -0; }",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
        for command in [
            // Multiline patterns used to leak the alternation's pipe
            // into a compound that never closed.
            "case x in\n a|if) cat;;\n b|for) cat;;\n esac; head -0 file",
            "case x in\n (a|if) cat;;\n (b|{) cat;;\n esac; head -0 file",
            "case x in fi|done) cat;; esac; head -0 file",
            "cmd | cat; case x in a|if) cat;; esac; head -0 file",
            "cmd | case x in a) cat;; esac; head -0 file",
            "a=(if for { fi done); head -0 file",
            "a=(sh -c 'cat /dev/null')",
            "cmd | (a=(head -0); cat)",
            "[[ (if == if) ]]; head -0 file",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
    }

    #[test]
    fn a_brace_loop_body_takes_arithmetic_and_closes_the_loop() {
        for command in [
            "for((i=0;i<1;i++)){ ((a<(b))); }",
            "for ((i=0;i<(n);i++)) { ((a<(b))); }",
            "for x in y; { ((a<(b))); }",
            "select x in y; { ((a<(b))); }",
            "cmd | for ((i=0;i<1;i++)) { cat; }; head -0 file",
            "cmd | for x in y; { cat; }; head -0 file",
            "cmd | for ((i=0;i<1;i++)) do { cat; }; done; head -0 file",
            "cmd | for a in x; do for b in y; { cat; }; done; head -0 file",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        assert_eq!(
            bash("cmd | for ((i=0;i<1;i++)) { head -0; }"),
            Some(Rule::FillerHead)
        );
        assert_eq!(
            bash("for ((i=0;i<1;i++)) { diff <(a) b; }"),
            Some(Rule::ProcessSubstitution)
        );
    }

    #[test]
    fn a_redirect_only_component_ends_the_pipeline() {
        for command in [
            "cmd | >out; head -0 file",
            "cmd | >&2; head -0 file",
            "cmd | <in; head -0 file",
            "cmd | 2>err; head -0 file",
            "cmd | >out && head -0 file",
            "cmd |\n >out; head -0 file",
            "cmd | <<EOF\nx\nEOF\nhead -0 file",
            "cmd | &>out; head -0 file",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        for command in [
            "cmd | >out head -0",
            "cmd |\n head -0",
            "cmd | >out | head -0",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
    }

    #[test]
    fn env_split_string_is_env_syntax_not_bash() {
        // #2994 round 3, checked against GNU env: operators in `-S`
        // are argument characters, `#` comments out the rest, and a
        // string env rejects (`$(...)`) runs nothing.
        for command in [
            "env -S 'echo a|head -0'",
            "cmd | env -S 'echo a|head -0'",
            "env -S 'echo <(x) a;b >out'",
            "env -S 'echo `cat` a&&b'",
            "env -S 'echo a # | head -0 /dev/null'",
            "env -S 'echo $(cat /dev/null)'",
            "env -S 'echo ${FOO} x'",
            "env -S 'echo a\\c | head -0'",
            "env -S \"echo 'a|head' -0\"",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        for (command, rule) in [
            ("env -S 'cat /dev/null'", Rule::DevicePath),
            ("env -S '-i sh -c \"cat /dev/null\"'", Rule::DevicePath),
            ("env -S 'sh -c' 'cat /dev/null'", Rule::DevicePath),
            ("cmd | env -S '-S \"head -0\"'", Rule::FillerHead),
            ("cmd | env -S 'head -0'", Rule::FillerHead),
        ] {
            assert_eq!(bash(command), Some(rule), "{command}");
        }
    }

    #[test]
    fn a_test_takes_only_the_prefixes_bash_takes() {
        // #2994 round 4, checked against the real Bash: an assignment
        // or redirection makes `[[` a command name, so the right of
        // the `||` runs; a named coprocess and repeated `time` are
        // tests, so their regex and comparisons are data.
        for command in [
            "a=1 [[ a || sh -c 'cat /dev/null' ]]",
            "! a=1 [[ a || sh -c 'cat /dev/null' ]]",
            "time a=1 [[ a || sh -c 'cat /dev/null' ]]",
            ">out [[ a || sh -c 'cat /dev/null' ]]",
            "2>out [[ a || sh -c 'cat /dev/null' ]]",
            "time >out [[ a || sh -c 'cat /dev/null' ]]",
            "time -p -p [[ a || sh -c 'cat /dev/null' ]]",
            "time -- -- [[ a || sh -c 'cat /dev/null' ]]",
            "coproc NAME time [[ a || sh -c 'cat /dev/null' ]]",
            "command [[ a || sh -c 'cat /dev/null' ]]",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command}");
        }
        for command in [
            "cmd | { coproc NAME [[ a || head == -0 ]]; cat; }",
            "cmd | { coproc [[ a || head == -0 ]]; cat; }",
            "cmd | { time time [[ a || head == -0 ]]; cat; }",
            "cmd | { time -p time [[ a || head == -0 ]]; cat; }",
            "cmd | { time ! time -p [[ a || head == -0 ]]; cat; }",
            "cmd | { ! ! time [[ a || head == -0 ]]; cat; }",
            "cmd | { function f [[ a || head == -0 ]]; cat; }",
            "cmd | { [[ $x > y || head == -0 ]]; cat; }",
            "cmd | for ((i=0;i<1;i++)) do [[ a || head == -0 ]]; done",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        for command in [
            "cmd | { coproc NAME [[ $x =~ a|if ]]; head -0; }",
            "cmd | { time time [[ $x =~ a|if ]]; head -0; }",
            "cmd | { time -p time [[ $x =~ a|if ]]; head -0; }",
            "cmd | { [[ x ]] >out; head -0; }",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
    }

    #[test]
    fn an_array_bracket_is_text_and_an_extglob_starts_no_arm() {
        // #2994 round 4, checked against the real Bash (extglob on):
        // a bracketed array element used to leak its data frame over
        // everything after the array, and an extglob's close used to
        // start the arm, so a keyword later in the pattern opened a
        // compound that never closed.
        for command in [
            "a=([(]); sh -c 'cat /dev/null'",
            "a+=([(]); sh -c 'cat /dev/null'",
            "a[1]=([(]); sh -c 'cat /dev/null'",
            "declare -a a=([(]); sh -c 'cat /dev/null'",
            "declare -A a=([(]=x [)]=y); sh -c 'cat /dev/null'",
            "a=([|] [;] [&] [>] [<]); sh -c 'cat /dev/null'",
            "a=([a b] [x|y] [[:alpha:]] [a[b]c]); sh -c 'cat /dev/null'",
            "a=([$(echo x)] [(]); sh -c 'cat /dev/null'",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command}");
        }
        for command in [
            "cmd | { a=([(]); head -0; }",
            "a=([(]) | head -0",
            "cmd | case x in @(a|b)|if) head -0;; esac",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
        assert_eq!(
            bash("a=([i<(j)]=1)"),
            Some(Rule::ProcessSubstitution),
            "a process substitution in a subscript really runs"
        );
        for command in [
            "a=([(] sh -c 'cat /dev/null')",
            "a=('[' x); head -0 file",
            "cmd | (a=([(] head -0); cat)",
            "cmd | case x in @(a|b)|if) cat;; esac; head -0 file",
            "cmd | case x in (@(a|b)|if) cat;; esac; head -0 file",
            "cmd | case x in @(a|@(b|c))|if) cat;; esac; head -0 file",
            "cmd | case x in !(a)|if) cat;; esac; head -0 file",
            "case @(a|if) in x) cat;; esac; head -0 file",
            "cmd | echo @(a|head -0)",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
    }

    #[test]
    fn an_env_error_or_a_literal_command_runs_nothing() {
        // #2994 round 4, checked against GNU env: only a space, a
        // tab and a bare `\_` separate, a double-quoted `\c` and an
        // unknown single-quoted escape are errors, `--split-string=`
        // is empty rather than missing, and no option follows an
        // assignment or a mere `-`.
        for command in [
            "cmd | env -S 'head\n-0'",
            "cmd | env -S 'head\u{b}-0'",
            "cmd | env -S 'head\u{a0}-0'",
            "cmd | env -S 'head\\t-0'",
            "cmd | env -S '\"head\\_-0\"'",
            "env -S 'cat /dev/null \"a\\cb\"'",
            "env -S \"sh -c 'cat /dev/null' 'a\\qb'\"",
            "env --split-string= 'sh -c \"cat /dev/null\"'",
            "env A=1 -S 'sh -c \"cat /dev/null\"'",
            "env - -S 'sh -c \"cat /dev/null\"'",
            "env -S 'A=1 -S \"sh -c \\\"cat /dev/null\\\"\"'",
            "env A=1 -- sh -c 'cat /dev/null'",
            "cmd | env -0 -S 'head -0'",
            "cmd | env -S '-0 head -0'",
            "env -0 -S 'cat /dev/null'",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        assert_eq!(bash("cmd | env -S 'head\\_-0'"), Some(Rule::FillerHead));
        for command in [
            "env 1=2 sh -c 'cat /dev/null'",
            "env -- - A=1 sh -c 'cat /dev/null'",
            "env -i - sh -c 'cat /dev/null'",
            "env --split-string= sh -c 'cat /dev/null'",
            "env -S '' sh -c 'cat /dev/null'",
            "env -S 'sh\\_-c \"cat /dev/null\"'",
            "env -S \"sh -c 'cat /dev/null' 'a\\nb'\"",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command}");
        }
    }

    #[test]
    fn a_coproc_compound_takes_a_test_and_a_simple_coproc_does_not() {
        // #2994 round 5, checked against the real Bash (a `&&` where
        // the right side running is what tells a test from a command):
        // a coprocess compound, named or not, a bare `time` after an
        // unnamed one and any prefix before the `coproc` take a test.
        for command in [
            "cmd | { coproc { [[ a || head == -0 ]]; }; cat; }",
            "cmd | { coproc NAME { [[ a || head == -0 ]]; }; cat; }",
            "cmd | { coproc NAME if [[ a || head == -0 ]]; then :; fi; cat; }",
            "cmd | { coproc NAME until [[ a || head == -0 ]]; do :; done; cat; }",
            "cmd | { coproc NAME while [[ a == b && head == -0 ]]; do :; done; cat; }",
            "cmd | { coproc NAME for ((i=0;i<1;i++)) do [[ a || head == -0 ]]; done; cat; }",
            "cmd | { coproc NAME for ((i=0;i<1;i++)){ [[ a || head == -0 ]]; }; cat; }",
            "cmd | { coproc if [[ a || head == -0 ]]; then :; fi; cat; }",
            "cmd | { coproc time [[ a || head == -0 ]]; cat; }",
            "cmd | { coproc time { [[ a || head == -0 ]]; }; cat; }",
            "cmd | { coproc time if [[ a || head == -0 ]]; then :; fi; cat; }",
            "cmd | { time -p coproc { [[ a || head == -0 ]]; }; cat; }",
            "cmd | { time time coproc { [[ a || head == -0 ]]; }; cat; }",
            "cmd | { ! coproc NAME { [[ a || head == -0 ]]; }; cat; }",
            "cmd | { time -p ! coproc NAME if [[ a || head == -0 ]]; then :; fi; cat; }",
            "cmd | { coproc NAME case x in x) [[ a || head == -0 ]];; esac; cat; }",
            "cmd | { coproc time case x in x) [[ a || head == -0 ]];; esac; cat; }",
            "cmd | { coproc NAME select x in y; do [[ a || head == -0 ]]; break; done; cat; }",
            "cmd | { coproc time while [[ a == b && head == -0 ]]; do :; done; cat; }",
            "cmd | { coproc time until [[ a || head == -0 ]]; do :; done; cat; }",
            "cmd | { coproc time for ((i=0;i<1;i++)) do [[ a || head == -0 ]]; done; cat; }",
            "cmd | { coproc NAME ( [[ a || head == -0 ]] ); cat; }",
            "cmd | { coproc ( [[ a || head == -0 ]] ); cat; }",
            "cmd | if coproc { [[ a || head == -0 ]]; }; then cat; fi",
            "cmd | { function f for ((i=0;i<1;i++)){ [[ a || head == -0 ]]; }; cat; }",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        // The compound closes, so the pipe is live again after it; and
        // no test at all where an external `time`, a name, an assignment
        // or a redirection is the command, so the right of the `&&` runs.
        for command in [
            "cmd | { coproc { [[ $x =~ a|if ]]; }; head -0; }",
            "cmd | { coproc NAME if [[ $x =~ a|if ]]; then :; fi; head -0; }",
            "cmd | { time -p coproc { [[ $x =~ a|if ]]; }; head -0; }",
            "cmd | { coproc time -p [[ a && head -0 ]]; }",
            "cmd | { coproc time time [[ a && head -0 ]]; }",
            "cmd | { coproc time -- [[ a && head -0 ]]; }",
            "cmd | { coproc NAME time [[ a && head -0 ]]; }",
            "cmd | { coproc a=1 [[ a && head -0 ]]; }",
            "cmd | { coproc >out [[ a && head -0 ]]; }",
            "cmd | { coproc { a=1 [[ a && head -0 ]]; }; }",
            "cmd | { coproc NAME case x in x) [[ $x =~ a|if ]];; esac; head -0; }",
            "cmd | if coproc { [[ $x =~ a|if ]]; }; then head -0; fi",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
    }

    #[test]
    fn an_array_bracket_is_matched_by_the_tokenizer() {
        // #2994 round 5, checked against the real Bash: a heredoc
        // operator, a comment and every other operator in a bracketed
        // element are text, so the bracket closes and what follows the
        // array is still scanned. A comment between elements is one.
        for command in [
            "a=([1<<2]=x); sh -c 'cat /dev/null'",
            "declare -A a=([a #b]=1); sh -c 'cat /dev/null'",
            "a=([ 1 << 2 ]=x [3>>1]=y); sh -c 'cat /dev/null'",
            "a=([<<EOF] [<<<x] [<&0] [;;] [||] [&&] [|&] [#]); sh -c 'cat /dev/null'",
            "declare -A a=([x<<y]=1 [a||b]=2 [e;f]=4); sh -c 'cat /dev/null'",
            "a=([a\n# b]); sh -c 'cat /dev/null'",
            "a=([\"]\"] [)] ['['] [a\\]b]); sh -c 'cat /dev/null'",
            "declare -A a=([$(echo 'a]b')]=x); sh -c 'cat /dev/null'",
            "declare -A a=([${x:-]}]=x); sh -c 'cat /dev/null'",
            "a=([(] [1<<2]=x); sh -c 'cat /dev/null'",
            "a=(x # ]\ny); sh -c 'cat /dev/null'",
            "echo @([1<<2]|y); sh -c 'cat /dev/null'",
            "echo @(x[a #b]|y); sh -c 'cat /dev/null'",
            "a=([$(cat /dev/null)]=1)",
            "declare -A a=([x\"$(cat /dev/null)\"y]=1)",
            "a+=([1<<2]=x); sh -c 'cat /dev/null'",
            "declare a=([1<<2]=x) b=([a #b]); sh -c 'cat /dev/null'",
            "a=([1<<2]=x) b=([1<<2]=y); sh -c 'cat /dev/null'",
            "(case x in x) a=([1<<2]=x);; esac); sh -c 'cat /dev/null'",
            "a=($(b=([1<<2]=x); echo y)); sh -c 'cat /dev/null'",
            "echo $(a=([1<<2]=x); echo ok); sh -c 'cat /dev/null'",
            "a=(#c\n[1<<2]=x); sh -c 'cat /dev/null'",
            "a=([]a] [!]a] [[:alpha:] #]); sh -c 'cat /dev/null'",
            "a=([`echo 1`]=x [(]); sh -c 'cat /dev/null'",
            "a=(@([1<<2]|y) [(]); sh -c 'cat /dev/null'",
            "echo @(@(x|y)|[1<<2]); sh -c 'cat /dev/null'",
            "echo @(x(y)|[1<<2]); sh -c 'cat /dev/null'",
            "case q in @([1<<2]|y)) echo T;; *) echo N;; esac; sh -c 'cat /dev/null'",
            "[[ q == @([1<<2]|y) ]] || sh -c 'cat /dev/null'",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command}");
        }
        for command in ["a=([i<(j)]=1)", "a=([>(cat)]=1)", "echo @([<(echo x)]|y)"] {
            assert_eq!(bash(command), Some(Rule::ProcessSubstitution), "{command}");
        }
        assert_eq!(bash("a=([1<<2]=x) | head -0"), Some(Rule::FillerHead));
        for command in [
            "a=([1<<2]=x); head -0 file",
            "declare -A a=([a #b]=1); head -0 file",
            "a=(['$(cat /dev/null)'])",
            "cmd | { a=([1<<2]=x); cat; }",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
    }

    #[test]
    fn a_function_body_steals_no_data_paren_and_clears_no_outer_pipe() {
        // #2994 round 5, checked against the real Bash: an array or
        // extglob in a body is data, not the body's subshell, and the
        // barrier is the body alone -- a compound opened before the
        // function keeps the stdin it was given.
        for command in [
            "function f { a=([(]); }; sh -c 'cat /dev/null'",
            "f() { a=([(]); }; sh -c 'cat /dev/null'",
            "function f { a=([1<<2]=x [(]); }; sh -c 'cat /dev/null'",
            "function f if a=([(]); then :; fi; sh -c 'cat /dev/null'",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command}");
        }
        for command in [
            "cmd | { function f { :; }; head -0; }",
            "cmd | if function f { :; }; then head -0; fi",
            "cmd | { { function f { if :; then :; fi; }; head -0; }; }",
            "cmd | { function f if :; then :; fi; head -0; }",
            "cmd | { function f for x in y; do :; done; head -0; }",
            "cmd | { f() { :; }; head -0; }",
            "cmd | { function f ( : ); head -0; }",
            "cmd | { function f { echo @(a|b); }; head -0; }",
            "cmd | { f() if :; then :; fi; head -0; }",
            "cmd | { function f case x in x) :;; esac; head -0; }",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
        for command in [
            "function f { echo @(a|head -0); }",
            "f() { echo @(a|head -0); }",
            "cmd | { function f { echo @(a|head -0); }; cat; }",
            "function f { a=([(] head -0); }",
            "cmd | { function f { head -0; }; cat; }",
            "cmd | { function f { if :; then head -0; fi; }; cat; }",
            "cmd | { function f { (head -0); }; cat; }",
            "cmd | if function f { head -0; }; then cat; fi",
            "cmd | { f() if :; then head -0; fi; cat; }",
            "cmd | { function f case x in x) head -0;; esac; cat; }",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
    }

    #[test]
    fn an_opener_before_a_function_header_keeps_the_header() {
        // #2994 round 6, checked against the real Bash: the header is
        // where it sits, not whether its segment opened a compound, so
        // its `()` and a newline before its body survive an opener --
        // and the pipe is live again once the body closes.
        for command in [
            "cmd | { function f() { head -0; }; cat; }",
            "cmd | if function f() { head -0; }; then cat; fi",
            "cmd | for ((i=0;i<1;i++)) do function f() { head -0; }; done",
            "cmd | for ((i=0;i<1;i++)){ function f() { head -0; }; }",
            "cmd | while function f() { head -0; }; do cat; break; done",
            "cmd | { function f() if :; then head -0; fi; cat; }",
            "cmd | { function f() (head -0); cat; }",
            "cmd | { function f (head -0); cat; }",
            "cmd | { ! function f() { head -0; }; cat; }",
            "cmd | { time function f() { head -0; }; cat; }",
            "cmd | case x in x) function f() { head -0; };; esac",
            "cmd | { function f\n{ head -0; }; cat; }",
            "cmd | if function f\n{ head -0; }; then cat; fi",
            "cmd | for ((i=0;i<1;i++)) do function f\n{ head -0; }; done",
            "cmd | { 'if'() { head -0; }; cat; }",
            "cmd | { function 'f'() { head -0; }; cat; }",
            "cmd | { function f\n(head -0); cat; }",
            "cmd | { function f\nif :; then head -0; fi; cat; }",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        for command in [
            "cmd | { function f() { :; }; head -0; }",
            "cmd | if function f() { :; }; then head -0; fi",
            "cmd | for ((i=0;i<1;i++)) do function f() { :; }; head -0; done",
            "cmd | { function f\n{ :; }; head -0; }",
            "cmd | { function f ( : ); head -0; }",
            "cmd | { function f { ( : ); }; head -0; }",
            "cmd | { function f { if :; then :; fi; }; head -0; }",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
    }

    #[test]
    fn an_extglob_is_one_word_in_the_tokenizer() {
        // #2994 round 6, checked against the real Bash (extglob on):
        // a pattern is part of its word wherever the word sits, so a
        // command-position one is no function definition and no
        // subshell, and a comment, heredoc, redirection, separator or
        // bracket class inside it is text that can neither eat what
        // follows nor refuse what is inside. What runs still does.
        for command in [
            "cmd | @(a|head -0)",
            "cmd | x@(a|head -0)",
            "cmd | x?(a|head -0)",
            "cmd | x+(a|head -0)",
            "cmd | x*(a|head -0)",
            "cmd | !(a|head -0)",
            "cmd | { @(a|head -0); cat; }",
            "cmd | if @(a|head -0); then cat; fi",
            "cmd | time @(a|head -0)",
            "cmd | { ! @(a|head -0); cat; }",
            "cmd | cat >@(a|head -0)",
            "cmd | { @(f)() { head -0; }; cat; }",
            "echo @(a>/dev/null|#)",
            "echo @(a<<EOF|c); head -0 file",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        for command in [
            "echo @(#|x); sh -c 'cat /dev/null'",
            "echo @(a # b|c); sh -c 'cat /dev/null'",
            "echo @(a<<EOF|c); sh -c 'cat /dev/null'",
            "echo @(a<<<x|a>>y|a>&2|c); sh -c 'cat /dev/null'",
            "echo @(a;b&&c||d&e); sh -c 'cat /dev/null'",
            "echo @(a\n#\nb); sh -c 'cat /dev/null'",
            "echo @([] #]|y); sh -c 'cat /dev/null'",
            "echo @([!] #]|[^] #]|y); sh -c 'cat /dev/null'",
            "echo @([[:alpha:] #]|y); sh -c 'cat /dev/null'",
            "echo @([[:alpha:]] #|y); sh -c 'cat /dev/null'",
            "echo @([[.x.] #]|[[=x=] #]|y); sh -c 'cat /dev/null'",
            "echo @(')'|#|\" ) \"); sh -c 'cat /dev/null'",
            "echo >@(#|a<<b); sh -c 'cat /dev/null'",
            "cat <@(#|x) 2>@(a<<b); sh -c 'cat /dev/null'",
            "cat <<@(#|y)\nBODY\n@(#|y)\nsh -c 'cat /dev/null'",
            "a=(@(#|x) [(]); sh -c 'cat /dev/null'",
            "case x in @(#|y)) :;; esac; sh -c 'cat /dev/null'",
            "[[ x == @(#|y) ]]; sh -c 'cat /dev/null'",
            "a=(\\\n[a #b]); sh -c 'cat /dev/null'",
            "a=(x \\\n\\\n[1<<2]=x); sh -c 'cat /dev/null'",
            "a=\\\n([a #b]); sh -c 'cat /dev/null'",
            "echo @\\\n(#); sh -c 'cat /dev/null'",
            "echo @($(cat /dev/null)|y)",
            "echo @(/dev/null|y)",
            "echo @(y|/dev/null)",
            "[[ x == @(#|]]) ]]; sh -c 'cat /dev/null'",
            "cat <<<@(#|x); sh -c 'cat /dev/null'",
            "echo @((a|#)|b(c)); sh -c 'cat /dev/null'",
            "a=([ @(#|x) #]); sh -c 'cat /dev/null'",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command}");
        }
        for command in [
            "echo @(a<(echo x)|y)",
            "echo @(a>(echo x)|y)",
            "echo @([a<(echo x)]|y)",
        ] {
            assert_eq!(bash(command), Some(Rule::ProcessSubstitution), "{command}");
        }
        for command in [
            "cmd | @(a|b) | head -0",
            "cmd | { @(a|#); head -0; }",
            "cmd | case x in @(#|y)|if) head -0;; esac",
            "cmd | case x in (@(#)|if) head -0;; esac",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
    }

    #[test]
    fn a_coproc_name_is_one_grammar_for_shape_and_test() {
        // #2994 round 6, checked against the real Bash: an unquoted
        // reserved word is never a name, so an unnamed coprocess keeps
        // its compound (and its pipe) to the close, and a quoted name
        // is a name, test included.
        for command in [
            "cmd | coproc if { :; }; then head -0; fi",
            "cmd | coproc while { :; }; do head -0; break; done",
            "cmd | coproc until { :; }; do head -0; done",
            "cmd | coproc for ((i=0;i<1;i++)) do head -0; done",
            "cmd | coproc for ((i=0;i<1;i++)){ head -0; }",
            "cmd | coproc time if { :; }; then head -0; fi",
            "cmd | coproc N if { :; }; then head -0; fi",
            "cmd | { coproc 'N' [[ $x =~ a|if ]]; head -0; }",
            "cmd | { coproc 'N' time [[ a && head -0 ]]; }",
            "cmd | coproc if [[ a || head == -0 ]]; then head -0; fi",
            "cmd | coproc case x in x) head -0;; esac",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
        for command in [
            "cmd | { coproc 'N' [[ a || head == -0 ]]; cat; }",
            "cmd | { coproc \"N\" [[ a || head == -0 ]]; cat; }",
            "cmd | { coproc 'if' [[ a || head == -0 ]]; cat; }",
            "cmd | { coproc 'N' { [[ a || head == -0 ]]; }; cat; }",
            "cmd | { coproc 'N' if [[ a || head == -0 ]]; then :; fi; cat; }",
            "cmd | { coproc 'N' ( [[ a || head == -0 ]] ); cat; }",
            "cmd | { coproc 'N' case x in x) [[ a || head == -0 ]];; esac; cat; }",
            "cmd | { coproc 'N' for ((i=0;i<1;i++)) do [[ a || head == -0 ]]; done; cat; }",
            "cmd | { coproc \\N [[ a || head == -0 ]]; cat; }",
            "cmd | { coproc 'N' select x in y; do [[ a || head == -0 ]]; break; done; cat; }",
            "coproc 'N' ((a<(b)))",
            "coproc 'if' ((a<(b)))",
            "coproc if ((a<(b))); then cat; fi",
            "coproc while ((a<(b))); do cat; break; done",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
    }

    #[test]
    fn a_plain_function_in_a_brace_loop_and_a_parser_coproc_name() {
        // #2994 round 7, checked against the real Bash. The loop's
        // brace body leaves nothing awaiting, and a coprocess name is
        // whatever one word the parser puts before the compound -- a
        // dynamic name runs its body, a runtime-rejected one still
        // owns it, and the pipe is live again after either.
        for command in [
            "cmd | for ((i=0;i<1;i++)) { f() { head -0; }; cat; }",
            "cmd | for((i=0;i<1;i++)){ f() (head -0); cat; }",
            "cmd | for ((i=0;i<1;i++)) { f()\n{ head -0; }; cat; }",
            "cmd | if for ((i=0;i<1;i++)) { f() { head -0; }; }; then cat; fi",
            "cmd | for ((i=0;i<1;i++)) { f() { head -0; }; }; head -0 file",
            "cmd | for x in y; { f() { head -0; }; cat; }",
            "cmd | for ((i=0;i<1;i++)) do { f() { head -0; }; }; done",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        for command in [
            "cmd | for ((i=0;i<1;i++)) { f() { :; }; head -0; }",
            "cmd | for ((i=0;i<1;i++)) { head -0; }",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
        for name in [
            "$x",
            "${x}",
            "${x:-N}",
            "$(echo N)",
            "`echo N`",
            "\"$x\"",
            "f-x",
            "-p",
            "--",
            "@(N)",
            "'a b'",
            "''",
            "'a=1'",
            "2",
        ] {
            for command in [
                format!("cmd | {{ coproc {name} {{ :; }}; head -0; }}"),
                format!("cmd | coproc {name} {{ head -0; }}"),
                format!("cmd | coproc {name} (head -0)"),
                format!("cmd | coproc {name} if :; then head -0; fi"),
                format!("cmd | coproc {name} case x in x) head -0;; esac"),
            ] {
                assert_eq!(bash(&command), Some(Rule::FillerHead), "{command}");
            }
            let nested = format!("{{ coproc {name} {{ :; }}; sh -c 'cat /dev/null'; }}");
            assert_eq!(bash(&nested), Some(Rule::DevicePath), "{nested}");
            for command in [
                format!("cmd | {{ coproc {name} [[ a || head == -0 ]]; cat; }}"),
                format!("coproc {name} ((a<(b)))"),
                format!("cmd | {{ coproc {name} {{ cat; }}; cat; }}"),
            ] {
                assert_eq!(bash(&command), None, "{command}");
            }
        }
        // An assignment is still a simple coprocess command.
        assert_eq!(
            bash("cmd | { coproc a=1 [[ a && head -0 ]]; }"),
            Some(Rule::FillerHead)
        );
    }

    #[test]
    fn a_negated_subshell_quoting_positions_and_a_literal_delimiter() {
        // #2994 round 7, checked against the real Bash: `!(` where a
        // negation goes is a subshell (extglob's default, and no
        // option state reaches the hook), a pattern everywhere else;
        // quoting is per character; a heredoc delimiter expands
        // nothing; and a continuation is removed inside an operator.
        for (command, rule) in [
            ("shopt -u extglob\n!(cat /dev/null)", Rule::DevicePath),
            ("!(cmd | head -0)", Rule::FillerHead),
            ("cmd | { !(head -0); }", Rule::FillerHead),
            ("cmd | { !(a|head -0); }", Rule::FillerHead),
            ("if !(sh -c 'cat /dev/null'); then :; fi", Rule::DevicePath),
            ("time -p !(cat /dev/null)", Rule::DevicePath),
            ("! !(cat /dev/null)", Rule::DevicePath),
            ("x && !(cat /dev/null)", Rule::DevicePath),
            ("!(#); sh -c 'cat /dev/null'", Rule::DevicePath),
            ("!(cat <<E\nB\nE\n); cat /dev/null", Rule::DevicePath),
            ("case x in x) !(cat /dev/null);; esac", Rule::DevicePath),
            ("cat <\\\n(echo A)", Rule::ProcessSubstitution),
            ("echo A >\\\n(cat)", Rule::ProcessSubstitution),
            ("diff a<\\\n(b) c", Rule::ProcessSubstitution),
            ("cat < <\\\n(echo A)", Rule::ProcessSubstitution),
            ("cmd |\\\nhead -0", Rule::FillerHead),
        ] {
            assert_eq!(bash(command), Some(rule), "{command}");
        }
        for command in [
            "!(echo ok)",
            "!(a|cat)",
            "! (echo ok)",
            "shopt -s extglob\necho !(a|head -0)",
            "cmd | !(a|head -0)",
            "cmd |\n# c\n!(a|head -0)",
            "case x in !(a|head -0)) cat;; esac",
            "case x in a) :;;\n!(b|head -0)) cat;; esac",
            "[[ x == !(a) ]]",
            "a=(!(x))",
            "x=!(a|b)",
            "coproc !(a|head -0)",
            "a=1 !(a|head -0)",
            "cat <\\\n<E\nB\nE",
            "cmd |\\\n| head -0 file",
            "cmd &\\\n& head -0 file",
            "cmd 2>\\\n&1",
            "echo a\\|/dev/null",
            "echo 'a|'/dev/null",
            "echo \"a|\"/dev/null",
            "cmd | 'a=1' head -0",
            "cmd | a\\=1 head -0",
            "cmd | 'a'=1 head -0",
            "cmd | a'+'=1 head -0",
            "cmd | a\\[x]=1 head -0",
            "cat <<$(cat /dev/null)\nB\n$(cat /dev/null)\n",
            "cat <<\"$(echo D)\"\n$(cat /dev/null)\n$(echo D)\n",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        for command in [
            "cmd | a='1' head -0",
            "cmd | a+=\"1\" head -0",
            "cmd | a='1' b=2 head -0",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
        for command in [
            "echo @(y|/dev/null)",
            "cmd --output=/dev/null",
            "cat /dev/'null'",
            "sudo 'A=1' sh -c 'cat /dev/null'",
            // The real delimiter ends the body, so what follows runs.
            "cat <<$(echo D)\nB\n$(echo D)\ncat /dev/null",
            "cat <<${x:-D}\nB\n${x:-D}\ncat /dev/null",
            "cat <<`echo D`\nB\n`echo D`\ncat /dev/null",
            "cat <<$((1+1))\nB\n$((1+1))\ncat /dev/null",
            "cat <<$[1+1]\nB\n$[1+1]\ncat /dev/null",
            "cat <<$x\nB\n$x\ncat /dev/null",
            "cat <<$(echo 'D E')\nB\n$(echo D E)\ncat /dev/null",
            "cat <<\"$(echo 'D')\"\nB\n$(echo 'D')\ncat /dev/null",
            "cat <<$(echo D)\n$(cat /dev/null)\n$(echo D)\n",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command}");
        }
    }

    #[test]
    fn a_descriptor_and_a_time_option_are_grammar_only_where_bash_takes_them() {
        // #2994 round 7, checked against the real Bash and GNU time:
        // digits need the redirection attached, the `time` keyword
        // takes one `[-p] [--]`, an assignment or redirection before
        // it makes it the external tool, and a wrapper's arguments
        // are argv rather than grammar.
        for command in [
            "cmd | 2 head -0",
            "cmd | 2 >out head -0",
            "cmd | '2'>out head -0",
            "cmd | -p head -0",
            "cmd | -- head -0",
            "cmd | { time -p -p head -0; }",
            "cmd | { time -- -p head -0; }",
            "cmd | { time -- -- head -0; }",
            // A pipeline component's `time` is the external tool.
            "cmd | time ! head -0",
            "cmd | time a=1 head -0",
            "cmd | a=1 if head -0",
            "cmd | command a=1 head -0",
            "cmd | command if head -0",
            "cmd | { -p() { head -0; }; cat; }",
            "cmd | { --() { head -0; }; cat; }",
            "cmd | { 2() { head -0; }; cat; }",
            "cmd | { time -p -p() { head -0; }; cat; }",
            "time -p ((a<(b)))",
            "time ((a<(b)))",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        for command in [
            "cmd | 2>out head -0",
            "cmd | 10>>out head -0",
            "cmd | 2>&1 head -0",
            "cmd | time -p head -0",
            "cmd | time -p -- head -0",
            "cmd | time -- head -0",
            "cmd | time time -p head -0",
            "cmd | time -p -p head -0",
            "cmd | { time ! head -0; }",
            "cmd | { ! time -p head -0; }",
            "cmd | { time a=1 head -0; }",
            "cmd | { time >out head -0; }",
            "cmd | a=1 time -p -p head -0",
            "cmd | >out time -p -p head -0",
            "cmd | >out time -o log head -0",
            "cmd | command time -p -p head -0",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
    }

    #[test]
    fn tool_separators_ansi_c_delimiters_and_a_continued_descriptor() {
        // #2994 round 8, checked against the real Bash: quote removal
        // hands a tool its separators however they were quoted (the
        // word scan cannot know `echo a\=/dev/null` from `dd`'s, and
        // round 7's reading of both as literal was the hole), while a
        // quoted `|` is no shell alternative and fully quoted
        // discussion passes.
        for command in [
            "dd of\\=/dev/null",
            "curl --output'='/dev/null",
            "curl --output\"=\"/dev/null",
            "dd of$'='/dev/null",
            "dd of$'\\x3d'/dev/null",
            "dd 'of='/dev/null",
            "dd of='/dev/null'",
            "echo a\\=/dev/null",
            "echo a\\,/dev/null",
            "cmd --list=a\\,/dev/null",
            "cmd --list=a':'/dev/null",
            "cmd --path=a\\:/dev/null",
            "cmake -Dprefix=a\\;/dev/null",
            "cmd --paths='a;'/dev/null",
            "curl -d \\@/dev/null",
            "curl --data '@'/dev/null",
            "cmd --opt=a\\+/dev/null",
            "cmd --opt=a'+'/dev/null",
            "cmd --opt='{'/dev/null",
            "cmd --opt='('/dev/null",
            "cmd --opt='['/dev/null",
            "curl '-so'/dev/null",
            "curl -'o'/dev/null",
            "curl \\-o/dev/null",
            "sh -c 'dd of\\=/dev/null'",
            "env -S \"dd of'='/dev/null\"",
            // The named cost: with extglob on this pattern only
            // matches text, multiline or not, and still refuses.
            "shopt -s extglob\ncase x in\na) :;;\n!(b|/dev/null)) cat;;\nesac",
            "shopt -s extglob\ncase x in !(b|/dev/null)) cat;; esac",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command}");
        }
        for command in [
            "echo 'of=/dev/null'",
            "grep -n 'of=/dev/null' file",
            "echo \"curl --output=/dev/null\"",
            "echo $'of=/dev/null'",
            "echo 'a|'/dev/null",
            "echo a\\|/dev/null",
            "cmd --url=https\\://dev/null/x",
            "cat a/dev/null",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
        // Quoted separators bound a suffix too, so the scan stays linear.
        let long = format!("cmd x{}", "\\:/a".repeat(50_000));
        assert_eq!(bash(&long), None);
        let long = format!("cmd x{}\\:/dev/null", "\\:/a".repeat(50_000));
        assert_eq!(bash(&long), Some(Rule::DevicePath));

        // An ANSI-C heredoc delimiter is the decoded line, in a
        // literal expansion as well, so what follows the real
        // delimiter runs and the body stays body.
        for command in [
            "cat <<$'D\\tE'\nB\nD\tE\ncat /dev/null",
            "cat <<$'\\x44\\x45'\nB\nDE\ncat /dev/null",
            "cat <<$'D\\'E'\nB\nD'E\ncat /dev/null",
            "cat <<$'\\101\\102'\nB\nAB\ncat /dev/null",
            "cat <<$'\\xC3\\xA9'\nB\né\ncat /dev/null",
            "cat <<$'A\\qB'\nB\nA\\qB\ncat /dev/null",
            "cat <<$'A\\0B'\nB\nA\ncat /dev/null",
            "cat <<$'D\\c'\nB\nD\\c\ncat /dev/null",
            "cat <<$(echo $'D\\tE')\nB\n$(echo D\tE)\ncat /dev/null",
            "cat <<$''\nB\n\ncat /dev/null",
            "cat <<$'\\0'\nB\n\ncat /dev/null",
            "echo ${x:-$'a\\'b'}; cat /dev/null",
            "cat <<$'D\\t'E\nB\nD\tE\ncat /dev/null",
            "cat <<$'\\u41\\U00000042'\nB\nAB\ncat /dev/null",
            "cat <<-$'D\\tE'\nB\n\tD\tE\ncat /dev/null",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command}");
        }
        for command in [
            "cat <<$'D\\tE'\ncat /dev/null\nD\tE\n",
            "cat <<''\ncat /dev/null\n\necho ok",
            "echo ${x:-$'a\\'b'}",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }

        // A line continuation is removed before Bash tokenizes, so
        // one inside or around a `{fd}` prefix leaves a redirection.
        for command in [
            "cmd | {fd}\\\n>err head -0",
            "cmd | {fd}\\\n>>err head -0",
            "cmd | {fd}\\\n>&1 head -0",
            "cmd | {fd}\\\n\\\n>err head -0",
            "cmd | {f\\\nd}>err head -0",
            "cmd | {\\\nfd}>err head -0",
            "cmd | {fd\\\n}>err head -0",
            "cmd | \\\n{fd}>err head -0",
        ] {
            assert_eq!(bash(command), Some(Rule::FillerHead), "{command}");
        }
        assert_eq!(bash("cmd {fd}\\\n>/dev/null"), Some(Rule::DevicePath));
        for command in [
            "cmd | {fd} head -0",
            "cmd | {fd}\\\n head -0",
            "cmd | {fd} >err head -0",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
    }

    #[test]
    fn exact_heredoc_lines_ansi_c_spans_file_urls_and_honest_quoting() {
        // #2994 round 9, checked against the real Bash (and curl for
        // the URLs): a heredoc line equals the delimiter exactly, or
        // tab-stripped under `<<-`; an ANSI-C span is found by
        // backslash pairs; a local `file:` URL is a local path.
        for command in [
            "cat <<$'D\\r'\nB\nD\r\ncat /dev/null",
            "cat <<$'D\\x0d'\nB\nD\r\ncat /dev/null",
            "cat <<$'D\\cM'\nB\nD\r\ncat /dev/null",
            "cat <<D\r\nbody\r\nD\r\ncat /dev/null\r\n",
            "cat <<-$'\\tD'\nB\n\tD\ncat /dev/null",
            "cat <<-D\nB\n\t\tD\ncat /dev/null",
            "echo $'\\c\\\\'; cat /dev/null",
            "echo ${x:-$'\\c\\\\'}; cat /dev/null",
            "cat <<$'D\\UFFFFFFFFE'\nB\nDE\ncat /dev/null",
            "cat <<$'D\\0\\xff\\u00e9'\nB\nD\ncat /dev/null",
            "x=$'/de\\UFFFFFFFFv/null'",
            "x=$'/de\\U80000000v/null'",
            "curl file:///dev/null",
            "curl FILE:////dev/null",
            "curl file://localhost/dev/null",
            "curl file://LOCALHOST/dev/null",
            "curl file://127.0.0.1/dev/null",
            "dd of='/dev/null'",
            "curl --url=file:///dev/null",
            "curl file:///dev%2fnull",
            "curl file:///%2fdev%2Fnull",
            "curl file:///%64ev/null",
            "curl file:///a/../dev/null",
            "cmd --list=a,file:///dev/null",
            "curl 'file://'/dev/null",
            "curl file:/dev/null",
            "sh -c 'curl file:///dev/null'",
            // The guide's terms, exactly: quoting or escaping a
            // target, a device or a tool separator is no excuse, and
            // grep gets no special reading.
            "cmd >'/dev/null'",
            "cat \\/dev/null",
            "dd of\\=/dev/null",
            "grep /dev/null file",
            "grep x /dev/null",
        ] {
            assert_eq!(bash(command), Some(Rule::DevicePath), "{command:?}");
        }
        let long = format!("cmd {}", "=file://other/a".repeat(50_000));
        assert_eq!(bash(&long), None);
        assert_eq!(
            bash(&format!("{long}=file:///dev/null")),
            Some(Rule::DevicePath)
        );

        for command in [
            // A line Bash does not end at is body, device and all.
            "cat <<D\nD\r\ncat /dev/null\nD\necho ok",
            "cat <<$'D\\r'\nD\ncat /dev/null\nD\r\necho ok",
            "cat <<-$'\\tD'\nD\n\t\tD\ncat /dev/null\n\tD\necho ok",
            "cat <<D\r\nbody\r\nD\r\necho ok\r\n",
            "cat <<é\nB\né\necho ok",
            "echo $'\\xff' $'\\u00e9' $'\\uD800' $'\\cé'",
            "curl file://other/dev/null",
            "curl file://dev/null",
            "curl file://localhost:80/dev/null",
            "curl https://host/file:///dev/null",
            "curl xfile:///dev/null",
            "echo 'file:///dev/null'",
            "curl file:///etc/hosts",
            "curl file:///dev",
            "curl file:///dev%252fnull",
            "grep '/dev/null' file",
            "grep -n 'of=/dev/null' file",
        ] {
            assert_eq!(bash(command), None, "{command:?}");
        }

        // Only a delimiter refuses bytes the hook cannot know
        // exactly, benign body or not: guessing could hide the rest.
        for command in [
            "cat <<$'\\xff'\nB\n",
            "cat <<$'\\xC3'$'\\xA9'\nB\né\necho ok",
            "cat <<$'\\u00e9'\nB\né\necho ok",
            "cat <<$'\\uD800'\nB\n",
            "cat <<$'\\U00110000'\nB\n",
            "cat <<$'\\U7FFFFFFF'\nB\n",
            "cat <<$'\\cé'\nB\n",
            "cat <<$(echo $'\\xff')\nB\n",
            // Controls other than tab/CR, and ANSI-C quoting in a
            // double-quoted expansion: refused, not modelled. The
            // old `\\cA` case asserted a one-0x01 closing line;
            // Bash wants two 0x01 bytes there (0x01 0x7f for DEL).
            "cat <<$'\\cA'\nB\n\u{1}\u{1}\necho ok",
            "cat <<$'\\x01'\nB\n\u{1}\u{1}\necho ok",
            "cat <<$'\\x7f'\nB\n\u{1}\u{7f}\necho ok",
            "cat <<$'\\0101'\nB\n\u{8}1\necho ok",
            "cat <<$'D\\nE'\nB\n",
            "cat <<D\u{b}E\nB\nD\u{b}E\necho ok",
            "cat <<$'\\c\\\\'\nB\n\u{1c}\necho ok",
            "cat <<$'\\e'\nB\n\u{1b}\necho ok",
            "cat <<\"$(echo $'D')\"\nB\n$(echo 'D')\necho ok",
        ] {
            assert_eq!(
                bash(command),
                Some(Rule::UndecodableDelimiter),
                "{command:?}"
            );
        }
        assert!(Rule::UndecodableDelimiter
            .message(None)
            .contains("Use a plain delimiter"));
        // Ordinary fleet commands stay allowed (the final bound
        // refuses exotic delimiters, not everyday work).
        for command in [
            "make validate 2>&1 | head -n 5",
            "git log --oneline -5 2>&1",
            "for ((i=0;i<(n-1);i++)); do echo $((i+1)); done",
            "grep -n '/dev/null' notes.md; echo \"discussing 2>/dev/null and <(x)\"",
            "cat <<'EOF'\nplain /dev/null <(x) | head -0\nEOF\necho ok",
            "cat <<EOF\nhello $name\nEOF",
            "cmd | head -n5",
            "bash -c 'echo ok 2>&1 | head -n 5'",
            "timeout 5 sh -c \"git status 2>&1\"",
            "echo $(echo nested) `echo simple`",
            "curl -s https://example.invalid/x 2>stderr.log",
        ] {
            assert_eq!(bash(command), None, "{command:?}");
        }
    }

    #[test]
    fn deep_brackets_and_wrapper_chains_refuse_instead_of_overflowing() {
        // #2994 round 3: every recursion the input controls is bound
        // and fail-closed, however the chain is spelled.
        let brackets = format!("echo {}x", "${x:-$(echo ".repeat(500));
        assert_eq!(bash(&brackets), Some(Rule::TooDeep));
        let quotes = format!("echo {}x", "${x:-\"$(echo ".repeat(500));
        assert_eq!(bash(&quotes), Some(Rule::TooDeep));
        let nested = format!("echo {}echo x{}", "$(".repeat(500), ")".repeat(500));
        assert_eq!(bash(&nested), Some(Rule::TooDeep));
        for chain in [
            format!("{}echo x", "command ".repeat(10_000)),
            format!("{}echo x", "env ".repeat(10_000)),
            format!("{}echo x", "sudo ".repeat(10_000)),
            format!("env -S '{}echo x'", "env ".repeat(1_000)),
            format!("{}echo x \\;", "find . -exec ".repeat(1_000)),
        ] {
            assert_eq!(bash(&chain), Some(Rule::TooDeep), "{}", &chain[..60]);
        }
        // Ordinary chains and nesting still pass.
        assert_eq!(bash("sudo timeout 5 env FOO=1 command echo x"), None);
        assert_eq!(bash("echo $(echo $(echo $(echo x)))"), None);
        assert_eq!(bash("echo ${a:-$(echo ${b:-x})}"), None);
    }

    /// A temporary tree for #2999: `protected/{child,allowed/sub,
    /// own/{src,secret},file.txt}` under one base, so no host, user or
    /// team path appears and every root judged really is a directory.
    fn walk_tree(label: &str) -> PathBuf {
        // The guard refuses /dev/ paths, so a temp dir there (a
        // private tmpfs) cannot host the tree it judges.
        let temp = std::env::temp_dir();
        let parent = if temp.starts_with("/dev") {
            std::env::current_dir().unwrap()
        } else {
            temp
        };
        let base = parent.join(format!(
            "agentctl-guard-roots-{}-{label}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        for directory in [
            "protected/child",
            "protected/allowed/sub",
            "protected/own/src",
            "protected/own/secret",
        ] {
            std::fs::create_dir_all(base.join(directory)).unwrap();
        }
        std::fs::write(base.join("protected/file.txt"), "x\n").unwrap();
        base
    }

    #[test]
    fn recursive_walks_of_protected_roots_are_refused_and_ordinary_work_passes() {
        // #2999 bounded subset: literal roots in the ordinary forms.
        let base = walk_tree("walks");
        let p = base.join("protected").display().to_string();
        let own = format!("{p}/own");
        let roots = Roots::new(
            std::slice::from_ref(&p),
            &[format!("{p}/allowed")],
            Some(&own),
        );
        let decide_in = |command: &str, cwd: Option<&str>, roots: &Roots| {
            let mut input = json!({"tool_name": "Bash",
                "tool_input": {"command": command}});
            if let Some(cwd) = cwd {
                input["cwd"] = json!(cwd);
            }
            decide(&input, Some("lead"), roots).unwrap()
        };
        let refused = [
            format!("grep -r pat {p}"),
            format!("grep -Rn pat {p}/child"),
            format!("grep --recursive --exclude-dir=x pat {p}"),
            format!("grep -d recurse pat {p}"),
            format!("ugrep -r pat {p}"),
            format!("rg pat {p}"),
            format!("rg --max-depth 1 -g '!x' pat {p}/child"),
            format!("rg --files {p}"),
            format!("rg -e pat {p}"),
            format!("rg -f patterns {p}"),
            format!("rg pat '{p}'"),
            format!("rg pat src {p}"),
            format!("rg pat {p}/child/../child"),
            format!("find {p}"),
            format!("find -L {p} -maxdepth 1 -name x"),
            format!("find {p} -name x -prune"),
            format!("bfs {p}/child"),
            format!("du {p}"),
            format!("du -sh {p}"),
            format!("du --max-depth=0 {p}/child"),
            // Properly above a protected root walks it, own or not.
            format!("find {}", base.display()),
            format!("rg pat {}", base.display()),
            // Relative to the hook cwd, and behind the ordinary nesting.
            "find ..".to_owned(),
            "rg pat ../child".to_owned(),
            format!("sh -c 'rg pat {p}'"),
            format!("timeout 5 rg pat {p}"),
            format!("env X=1 du -s {p}"),
            format!("echo $(find {p})"),
            format!("grep --color -r pat {p}"),
            format!("du --time {p}"),
            format!("sudo -n rg pat {p}"),
            format!("rg pat {p} 2>&1"),
        ];
        for command in &refused {
            assert!(
                matches!(decide_in(command, Some(&own), &roots), Decision::Deny(_)),
                "{command}"
            );
        }
        let passes = [
            "rg pat".to_owned(),
            "rg pat src".to_owned(),
            "rg --files src".to_owned(),
            "rg --files".to_owned(),
            "grep -r pat src".to_owned(),
            "grep -r pat".to_owned(),
            "find . -name x".to_owned(),
            "find".to_owned(),
            "du -sh .".to_owned(),
            "du".to_owned(),
            format!("find {own} -name x"),
            format!("rg pat {p}/allowed/sub"),
            format!("grep pat {p}/file.txt"),
            format!("rg pat {p}/file.txt"),
            format!("find {p}/file.txt"),
            format!("du {p}/file.txt"),
            format!("rg pat {p}/missing"),
            // A pattern, a known option's value and an expression are
            // not roots; quoted discussion runs nothing.
            format!("rg '{p}' src"),
            format!("rg -g {p} pat src"),
            format!("grep -r --exclude-dir={p} pat src"),
            format!("find src -name '{p}'"),
            format!("echo 'rg pat {p}'"),
            "cmd | rg pat".to_owned(),
            "rg pat -".to_owned(),
            // Named residuals, not guesses.
            "rg pat $DIR".to_owned(),
            "rg pat ~/tree".to_owned(),
            format!("rg pat {p}/*"),
            "du --files0-from=list".to_owned(),
            "rg --type-list".to_owned(),
            "find -help".to_owned(),
            "rg -n -C2 --color=never pat src".to_owned(),
            "grep -rn -A 2 --include='*.rs' pat .".to_owned(),
            "find . -type f -name '*.rs' -exec grep -l pat {} +".to_owned(),
            "rg --hidden -g '!.git' pat".to_owned(),
        ];
        for command in &passes {
            assert_eq!(
                decide_in(command, Some(&own), &roots),
                Decision::Pass,
                "{command}"
            );
        }
        // Default roots judge the hook cwd, per tool: a piped rg reads
        // stdin, a piped grep -r still walks the cwd.
        let child = format!("{p}/child");
        for command in [
            "find",
            "du -s",
            "grep -r pat",
            "cmd | grep -r pat",
            "rg pat",
            "rg --files",
        ] {
            assert!(
                matches!(decide_in(command, Some(&child), &roots), Decision::Deny(_)),
                "{command}"
            );
        }
        for command in ["cmd | rg pat", "rg pat -"] {
            assert_eq!(
                decide_in(command, Some(&child), &roots),
                Decision::Pass,
                "{command}"
            );
        }
        // No usable cwd: a relative or default root refuses unjudged,
        // an absolute one is still judged.
        for command in ["find .", "rg pat", "du src"] {
            assert!(
                matches!(decide_in(command, None, &roots), Decision::Deny(_)),
                "{command}"
            );
        }
        assert_eq!(
            decide_in(&format!("find {own}"), None, &roots),
            Decision::Pass
        );
        // Precedence, both ways (#2999): an allowed ancestor exempts
        // nothing inside the protected root, an allowed root equal to
        // it does, and overlapping protected roots each need a pass --
        // a protected tree inside the own folder stays protected, and
        // the own folder itself is above it.
        let ancestor = Roots::new(
            std::slice::from_ref(&p),
            &[base.display().to_string()],
            None,
        );
        for command in [
            format!("find {}", base.display()),
            format!("find {p}"),
            format!("find {p}/child"),
        ] {
            assert!(
                matches!(
                    decide_in(&command, Some(&own), &ancestor),
                    Decision::Deny(_)
                ),
                "{command}"
            );
        }
        let equal = Roots::new(std::slice::from_ref(&p), std::slice::from_ref(&p), None);
        assert_eq!(
            decide_in(&format!("find {p}/child"), Some(&own), &equal),
            Decision::Pass
        );
        assert!(matches!(
            decide_in(&format!("find {}", base.display()), Some(&own), &equal),
            Decision::Deny(_)
        ));
        let overlapping = Roots::new(&[p.clone(), format!("{own}/secret")], &[], Some(&own));
        assert_eq!(
            decide_in(&format!("find {own}/src"), Some(&own), &overlapping),
            Decision::Pass
        );
        for command in [format!("find {own}/secret"), "find .".to_owned()] {
            assert!(
                matches!(
                    decide_in(&command, Some(&own), &overlapping),
                    Decision::Deny(_)
                ),
                "{command}"
            );
        }
        // The refusal names the rule and remedy, never the command or
        // a root from it; the plain guard judges no walk at all.
        let Decision::Deny(reason) = decide_in(&format!("rg secret-value {p}"), Some(&own), &roots)
        else {
            panic!("expected a deny");
        };
        assert!(reason.contains("recursive walk"), "{reason}");
        assert!(reason.contains("own folder"), "{reason}");
        assert!(
            !reason.contains("secret-value") && !reason.contains(&p),
            "{reason}"
        );
        assert_eq!(
            decide_in(&format!("rg pat {p}"), Some(&own), &Roots::default()),
            Decision::Pass
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_guard_policy_parses_roots_and_the_settings_carry_them() {
        // #2999: true is the plain guard, an object spells absolute
        // roots itself, and the rendered hook carries them with the
        // registered own folder -- never an ambient cwd.
        assert_eq!(policy_from_value(None, "p").unwrap(), None);
        assert_eq!(
            policy_from_value(Some(&json!(true)), "p").unwrap(),
            Some(GuardPolicy::default())
        );
        let policy = policy_from_value(
            Some(&json!({"protected_roots": ["/data", "/shared"],
                         "allowed_roots": ["/data/mine"]})),
            "p",
        )
        .unwrap()
        .unwrap();
        assert_eq!(policy.protected_roots, ["/data", "/shared"]);
        for bad in [
            json!("on"),
            json!({"protected_roots": ["relative"]}),
            json!({"protected_roots": "/data"}),
            json!({"protected_roots": ["/data", "/data"]}),
            json!({"allowed_roots": ["/data"]}),
            json!({"roots": []}),
        ] {
            assert!(policy_from_value(Some(&bad), "p").is_err(), "{bad}");
        }
        let settings = guard_settings(
            Path::new("/snap/bin/agentctl"),
            Path::new("/registry"),
            "worker",
            &policy,
            Path::new("/lane folder"),
        );
        let command = settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert!(
            command.contains(
                "'--protected-root' '/data' '--protected-root' '/shared' \
                 '--allowed-root' '/data/mine' '--own-folder' '/lane folder'"
            ),
            "{command}"
        );
        let plain = guard_settings(
            Path::new("/snap/bin/agentctl"),
            Path::new("/registry"),
            "worker",
            &GuardPolicy::default(),
            Path::new("/lane"),
        );
        assert!(
            !plain["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .contains("root"),
            "the plain guard renders as before"
        );
    }
}
