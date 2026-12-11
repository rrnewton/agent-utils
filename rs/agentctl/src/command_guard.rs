//! Opt-in Claude command guard (#2994 fleet-command-guard-hook).
//!
//! A launch profile with `command_guard: true` renders a PreToolUse hook
//! that refuses a small set of command forms agents reach for by accident:
//! process substitution, `/dev/` device paths (including discarding stderr
//! to a device), a filler `| head -0`, and Read/Write/Edit under `/dev/`.
//! Merging stderr with `2>&1` is the mandated form and is never refused.
//!
//! This is an accident guard, not a security boundary. The Bash scan is
//! shell-aware for quotes, comments, escapes, heredocs, command
//! substitution, double-quoted `$(...)`, and nested `bash`/`sh -c`, but a
//! determined or indirect command can pass: variables and parameter or
//! brace expansion, `eval`, scripts and other interpreters, aliases and
//! functions defined elsewhere, a fully quoted device path passed as an
//! ordinary argument, symlinks, dynamically built words, and tools other
//! than Bash/Read/Write/Edit are residuals. Refusals name a rule and a
//! remedy only; they never echo the command or a path from it.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::lean::{shell_quote, Decision};

/// Seconds Claude Code waits for the hook before it counts as failed.
const HOOK_TIMEOUT_SECONDS: u64 = 10;
/// Directory under the registry holding guard-only rendered settings.
const SETTINGS_DIRECTORY: &str = "command-guard-settings";
/// How deeply substitutions and nested shells are scanned.
const MAX_DEPTH: usize = 16;

/// Where guard-only rendered settings live. A launch that is also
/// coordinator-lean keeps the lean file and puts both hooks in it.
pub(crate) fn settings_path(registry: &Path, agent: &str) -> PathBuf {
    registry
        .join(SETTINGS_DIRECTORY)
        .join(format!("{agent}.json"))
}

/// The PreToolUse settings the guard adds. The command ends in
/// `|| exit 2`, so a hook that cannot run blocks the call.
pub(crate) fn guard_settings(agentctl: &Path, registry: &Path, agent: &str) -> Value {
    let words = [
        agentctl.display().to_string(),
        "--registry".to_owned(),
        registry.display().to_string(),
        "command-guard-hook".to_owned(),
        "--agent".to_owned(),
        agent.to_owned(),
    ];
    let quoted: Vec<String> = words.iter().map(String::as_str).map(shell_quote).collect();
    json!({
        "hooks": {"PreToolUse": [{
            "matcher": "Bash|Read|Write|Edit",
            "hooks": [{
                "type": "command",
                "command": format!("{} || exit 2", quoted.join(" ")),
                "timeout": HOOK_TIMEOUT_SECONDS,
            }],
        }]},
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Rule {
    ProcessSubstitution,
    DevicePath,
    FillerHead,
    DeviceFile,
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
pub(crate) fn decide(input: &Value, coordinator: Option<&str>) -> Result<Decision, String> {
    let tool = input["tool_name"]
        .as_str()
        .ok_or("the hook input has no tool_name")?;
    let rule = match tool {
        "Bash" => {
            let command = input["tool_input"]["command"]
                .as_str()
                .ok_or("the Bash call has no command")?;
            scan(command, 0)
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
                return Ok(Decision::Pass);
            };
            under_dev(&absolute).then_some(Rule::DeviceFile)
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

/// Whether a word carries an absolute `/dev/` path, at its start or after
/// a separator such as `=` (for example `--output=/dev/null`).
fn word_has_device(word: &str) -> bool {
    let chars: Vec<char> = word.chars().collect();
    chars.iter().enumerate().any(|(index, character)| {
        if *character != '/' {
            return false;
        }
        let before_ok = index == 0
            || matches!(
                chars[index - 1],
                '=' | ',' | ':' | '{' | '(' | '[' | '+' | '@'
            );
        if !before_ok {
            return false;
        }
        // A URL authority (scheme://dev/...) is not a local path.
        if index > 0 && chars[index - 1] == ':' && chars.get(index + 1) == Some(&'/') {
            return false;
        }
        let suffix: String = chars[index..]
            .iter()
            .take_while(|c| !matches!(c, '=' | ',' | ':' | '}' | ']' | '\u{1}'))
            .collect();
        under_dev(&suffix)
    })
}

#[derive(Clone, Debug)]
struct Word {
    text: String,
    /// Some part was unquoted (a device path there is a path, not a pattern).
    unquoted: bool,
    /// Some part was quoted or escaped (a heredoc delimiter then has no expansion).
    quoted: bool,
    redirect_target: bool,
}

#[derive(Clone, Debug)]
enum Token {
    Word(Word),
    Pipe,
    Separator,
}

struct Heredoc {
    delimiter: String,
    quoted: bool,
    strip_tabs: bool,
}

struct Scanner {
    chars: Vec<char>,
    position: usize,
    depth: usize,
    rule: Option<Rule>,
}

fn scan(command: &str, depth: usize) -> Option<Rule> {
    if depth > MAX_DEPTH {
        return None;
    }
    let mut scanner = Scanner {
        chars: command.chars().collect(),
        position: 0,
        depth,
        rule: None,
    };
    let tokens = scanner.tokenize();
    scanner.rule.or_else(|| segments_rule(&tokens, depth))
}

/// Scan only the substitutions in `text`: an unquoted heredoc body, a
/// here-string's expansion, arithmetic, or a parameter expansion, where
/// the surrounding text is data or arithmetic rather than commands.
fn scan_substitutions(text: &str, depth: usize) -> Option<Rule> {
    if depth > MAX_DEPTH {
        return None;
    }
    let mut scanner = Scanner {
        chars: text.chars().collect(),
        position: 0,
        depth,
        rule: None,
    };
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
    fn matching(&self, start: usize, open: char, close: char) -> usize {
        let mut depth = 0usize;
        let mut index = start;
        while index < self.chars.len() {
            match self.chars[index] {
                '\\' => index += 2,
                '\'' => index = self.skip_single(index),
                '"' => index = self.skip_double(index),
                '`' => index = self.skip_backtick(index),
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

    fn skip_single(&self, start: usize) -> usize {
        let mut index = start + 1;
        while index < self.chars.len() && self.chars[index] != '\'' {
            index += 1;
        }
        (index + 1).min(self.chars.len())
    }

    fn skip_backtick(&self, start: usize) -> usize {
        let mut index = start + 1;
        while index < self.chars.len() {
            match self.chars[index] {
                '\\' => index += 2,
                '`' => return index + 1,
                _ => index += 1,
            }
        }
        self.chars.len()
    }

    fn skip_double(&self, start: usize) -> usize {
        let mut index = start + 1;
        while index < self.chars.len() {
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
    fn expansion(&mut self) {
        let start = self.position;
        let (open, close) = match self.peek(1) {
            Some('{') => ('{', '}'),
            Some('[') => ('[', ']'),
            _ => ('(', ')'),
        };
        let arithmetic = open == '(' && self.peek(2) == Some('(');
        let end = self.matching(start + 1, open, close);
        let inner_end = if end > start + 2 && self.chars.get(end - 1) == Some(&close) {
            end - 1
        } else {
            end
        };
        let inner = self.text(start + 2, inner_end);
        self.position = end;
        let rule = if open == '(' && !arithmetic {
            scan(&inner, self.depth + 1)
        } else {
            scan_substitutions(&inner, self.depth + 1)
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
        self.note(scan(&inner, self.depth + 1));
    }

    fn single_quoted(&mut self, word: &mut Word, ansi_c: bool) {
        word.quoted = true;
        self.position += 1;
        while let Some(c) = self.peek(0) {
            self.position += 1;
            match c {
                '\'' => return,
                '\\' if ansi_c => {
                    if let Some(next) = self.peek(0) {
                        word.text.push(next);
                        self.position += 1;
                    }
                }
                _ => word.text.push(c),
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
                        word.text.push(next);
                        self.position += 2;
                    }
                    _ => {
                        word.text.push('\\');
                        self.position += 1;
                    }
                },
                '$' if matches!(self.peek(1), Some('(' | '{' | '[')) => {
                    self.expansion();
                    word.text.push('\u{1}');
                }
                '`' => {
                    self.backtick();
                    word.text.push('\u{1}');
                }
                _ => {
                    word.text.push(c);
                    self.position += 1;
                }
            }
        }
    }

    fn word(&mut self) -> Word {
        let mut word = Word {
            text: String::new(),
            unquoted: false,
            quoted: false,
            redirect_target: false,
        };
        while let Some(c) = self.peek(0) {
            if c.is_whitespace() || "|&;<>()".contains(c) {
                break;
            }
            match c {
                '\\' => {
                    match self.peek(1) {
                        Some('\n') => self.position += 2,
                        Some(next) => {
                            word.quoted = true;
                            // An escaped metacharacter is data, but the word is
                            // still unquoted text for a device path (\/dev/...).
                            word.unquoted = true;
                            word.text.push(next);
                            self.position += 2;
                        }
                        None => self.position += 1,
                    }
                }
                '\'' => self.single_quoted(&mut word, false),
                '"' => self.double_quoted(&mut word),
                '`' => {
                    word.unquoted = true;
                    self.backtick();
                    word.text.push('\u{1}');
                }
                '$' if self.peek(1) == Some('\'') => {
                    self.position += 1;
                    self.single_quoted(&mut word, true);
                }
                '$' if self.peek(1) == Some('"') => {
                    self.position += 1;
                    self.double_quoted(&mut word);
                }
                '$' if matches!(self.peek(1), Some('(' | '{' | '[')) => {
                    word.unquoted = true;
                    self.expansion();
                    word.text.push('\u{1}');
                }
                _ => {
                    word.unquoted = true;
                    word.text.push(c);
                    self.position += 1;
                }
            }
        }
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
                let compared = if heredoc.strip_tabs {
                    line.trim_start_matches('\t')
                } else {
                    &line
                };
                if compared.trim_end_matches('\r') == heredoc.delimiter {
                    break;
                }
                body.push_str(&line);
                body.push('\n');
            }
            if !heredoc.quoted {
                self.note(scan_substitutions(&body, self.depth + 1));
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

    fn tokenize(&mut self) -> Vec<Token> {
        let mut tokens = Vec::new();
        let mut heredocs: Vec<Heredoc> = Vec::new();
        // Some(literal): the next word is a redirection target; a
        // here-string's word is literal input, not a path.
        let mut redirect: Option<bool> = None;
        while let Some(c) = self.peek(0) {
            if self.rule.is_some() {
                break;
            }
            match c {
                ' ' | '\t' | '\r' => self.position += 1,
                '\n' => {
                    self.position += 1;
                    redirect = None;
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
                    if self.peek(1) == Some('|') {
                        self.position += 2;
                        tokens.push(Token::Separator);
                    } else {
                        self.position += if self.peek(1) == Some('&') { 2 } else { 1 };
                        tokens.push(Token::Pipe);
                    }
                }
                '&' => {
                    if self.peek(1) == Some('>') {
                        self.position += if self.peek(2) == Some('>') { 3 } else { 2 };
                        redirect = Some(false);
                    } else {
                        redirect = None;
                        self.position += if self.peek(1) == Some('&') { 2 } else { 1 };
                        tokens.push(Token::Separator);
                    }
                }
                ';' => {
                    redirect = None;
                    while matches!(self.peek(0), Some(';' | '&')) {
                        self.position += 1;
                    }
                    tokens.push(Token::Separator);
                }
                '(' | ')' => {
                    redirect = None;
                    self.position += 1;
                    tokens.push(Token::Separator);
                }
                '<' | '>' => {
                    if self.peek(1) == Some('(') {
                        self.rule = Some(Rule::ProcessSubstitution);
                        break;
                    }
                    redirect = self.redirection(c, &mut heredocs);
                }
                _ => {
                    let mut word = self.word();
                    if word.text.is_empty() && !word.quoted {
                        continue; // a lone line continuation
                    }
                    match redirect.take() {
                        Some(literal) => {
                            word.redirect_target = true;
                            if !literal && word_has_device(&word.text) {
                                self.rule = Some(Rule::DevicePath);
                            }
                        }
                        None if word.unquoted && word_has_device(&word.text) => {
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
        if operator == '<' && self.peek(0) == Some('<') {
            self.position += 1;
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
            let delimiter = self.word();
            if !delimiter.text.is_empty() {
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

fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let name = name.strip_suffix('+').unwrap_or(name);
    let name = name.split('[').next().unwrap_or(name);
    !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The words of a segment from its command name on: leading assignments,
/// descriptor numbers and plain prefixes (`env`, `command`, `exec`, `time`,
/// `!`, braces) skipped with their simple options.
fn command_words<'a, 'b>(words: &'a [&'b Word]) -> &'a [&'b Word] {
    let mut index = 0;
    while index < words.len() {
        let text = words[index].text.as_str();
        if is_assignment(text)
            || (!text.is_empty() && text.chars().all(|c| c.is_ascii_digit()))
            || matches!(
                text,
                "!" | "{" | "}" | "time" | "coproc" | "then" | "do" | "else"
            )
        {
            index += 1;
            continue;
        }
        if matches!(basename(text), "env" | "command" | "exec") {
            let kind = basename(text).to_owned();
            index += 1;
            while index < words.len() {
                let option = words[index].text.as_str();
                if option == "--" {
                    index += 1;
                    break;
                }
                if kind == "env" && is_assignment(option) {
                    index += 1;
                } else if matches!(option, "-u" | "-C" | "-a" | "--unset" | "--chdir") {
                    index += 2;
                } else if option.starts_with('-') && option.len() > 1 {
                    index += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        break;
    }
    &words[index.min(words.len())..]
}

fn zero_count(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c == '0')
}

/// `head` keeping zero lines: `-0`, `-n 0`, `-n0`, combined short forms,
/// `--lines 0` and `--lines=0` (the widening past plain `-0` is named in
/// #2994). A negative count keeps all but a tail and is not filler.
fn filler_head(arguments: &[&Word]) -> bool {
    let mut index = 0;
    while index < arguments.len() {
        let text = arguments[index].text.as_str();
        index += 1;
        if text == "--" {
            break;
        }
        if let Some(count) = text.strip_prefix("--lines=") {
            return zero_count(count);
        }
        if text == "--lines" {
            return arguments
                .get(index)
                .is_some_and(|next| zero_count(&next.text));
        }
        if text.starts_with("--") {
            continue;
        }
        let Some(short) = text.strip_prefix('-').filter(|short| !short.is_empty()) else {
            continue;
        };
        if zero_count(short) {
            return true;
        }
        if let Some(at) = short.find('n') {
            // Only flags before the n: `-cn` takes the n as a byte count.
            if short[..at].chars().all(|c| matches!(c, 'q' | 'v' | 'z')) {
                let rest = &short[at + 1..];
                return if rest.is_empty() {
                    arguments
                        .get(index)
                        .is_some_and(|next| zero_count(&next.text))
                } else {
                    zero_count(rest)
                };
            }
        }
    }
    false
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

fn segment_rule(words: &[&Word], after_pipe: bool, depth: usize) -> Option<Rule> {
    let words = command_words(words);
    let (command, arguments) = words.split_first()?;
    match basename(&command.text) {
        "head" if after_pipe && filler_head(arguments) => Some(Rule::FillerHead),
        "bash" | "sh" => nested_shell_command(arguments).and_then(|inner| scan(inner, depth + 1)),
        _ => None,
    }
}

fn segments_rule(tokens: &[Token], depth: usize) -> Option<Rule> {
    let mut after_pipe = false;
    let mut words: Vec<&Word> = Vec::new();
    for token in tokens.iter().chain(std::iter::once(&Token::Separator)) {
        match token {
            Token::Word(word) if !word.redirect_target => words.push(word),
            Token::Word(_) => {}
            Token::Pipe | Token::Separator => {
                if let Some(rule) = segment_rule(&words, after_pipe, depth) {
                    return Some(rule);
                }
                // A newline after a pipe continues the pipeline.
                if !(words.is_empty() && matches!(token, Token::Separator)) {
                    after_pipe = matches!(token, Token::Pipe);
                }
                words.clear();
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bash(command: &str) -> Option<Rule> {
        scan(command, 0)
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
                matches!(decide(&input, Some("lead")).unwrap(), Decision::Deny(_)),
                "{tool} {path}"
            );
        }
        for input in [
            json!({"tool_name": "Read", "tool_input": {"file_path": "/work/dev/null"}}),
            json!({"tool_name": "WebFetch", "tool_input": {"url": "x"}}),
            json!({"tool_name": "Bash", "tool_input": {"command": "cmd 2>&1"}}),
        ] {
            assert_eq!(decide(&input, Some("lead")).unwrap(), Decision::Pass);
        }
        assert!(decide(&json!({"tool_name": "Bash", "tool_input": {}}), None).is_err());
    }

    #[test]
    fn a_refusal_names_the_rule_remedy_and_coordinator_never_the_command() {
        let input = json!({"tool_name": "Bash", "tool_input": {
            "command": "cmd --token secret-value 2>/dev/null"}});
        let Decision::Deny(reason) = decide(&input, Some("lead")).unwrap() else {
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
}
