//! Append-only audit log: one JSON line per decision, per account.
//!
//! Records hold the time (UTC and US Eastern), host, process ID, class, cost, command, a short
//! argument summary with every inline body replaced by `<N bytes>` and headers dropped whole,
//! the event, and for completed calls the exit status and time waited.
//!
//! The claim about secrets is deliberately narrower than "never a token", because no scrubber
//! could keep that one. Bodies, headers, credentials a URL or a named key carries, a parent
//! process's arguments and the environment don't reach a record, and [`append`] scrubs the
//! command, detail, caller and argument summary again as the last line behind the callers that
//! already cleaned them. Free text is different: a search query, a label name, a branch, a
//! file path and a plausible extension name are recorded as the caller spelled them, since a
//! bare token in one of those places looks exactly like a query and dropping free text would
//! cost the diagnostic value the log exists for. The log is rotated to `.1` past 10 MiB; write
//! it only while holding the account lock so rotation cannot race.

use crate::identity::strip_credentials;
use crate::timefmt::{eastern_stamp, rfc3339_utc};
use serde::Serialize;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Rotate the log past this size, bytes.
pub const ROTATE_BYTES: u64 = 10 * 1024 * 1024;
/// Longest argument summary kept, characters.
pub const SUMMARY_CHARS: usize = 300;

/// One audit record.
#[derive(Debug, Clone, Serialize)]
pub struct Record {
    /// UTC time, RFC 3339.
    pub ts: String,
    /// US Eastern wall time.
    pub et: String,
    /// Short host name.
    pub host: String,
    /// gh-paced process ID.
    pub pid: u32,
    /// `admit`, `throttle`, `refuse`, `pushback`, `exit`, `refresh`, `guard`, `admin-allow`.
    pub event: String,
    /// Request class.
    pub class: String,
    /// Tokens charged.
    pub cost: u32,
    /// Command (`pr comment`, `api GET repos/o/r`).
    pub command: String,
    /// Redacted, truncated argument summary.
    pub argv: String,
    /// Child exit status (`exit` events), or gh-paced's own refusal status.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rc: Option<i32>,
    /// Signal that killed the child, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    /// Who asked, for git-credential events: a validated `GH_PACED_CALLER`
    /// env tag when the caller set one, else the parent chain as program
    /// names, process IDs and working directories, never their arguments.
    /// Empty for other classes.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub caller: String,
    /// Seconds this invocation slept before it was admitted or refused.
    pub waited_secs: f64,
    /// Short human-readable detail (reason for a throttle, refusal or pushback).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

impl Record {
    /// A record stamped at `now`, with the remaining fields filled by the caller.
    pub fn at(now: f64, host: &str, event: &str) -> Self {
        Self {
            ts: rfc3339_utc(now),
            et: eastern_stamp(now),
            host: host.to_string(),
            pid: std::process::id(),
            event: event.to_string(),
            class: String::new(),
            cost: 0,
            command: String::new(),
            argv: String::new(),
            rc: None,
            signal: None,
            caller: String::new(),
            waited_secs: 0.0,
            detail: String::new(),
        }
    }
}

/// Longest parent working directory kept, characters. The program name
/// and the process ID beside it are short by construction.
pub const CALLER_CHARS: usize = 160;

/// A caller tag a record may hold, or `None`.
///
/// A tag is a short name a team gives itself — letters, digits and
/// `._/-`, starting with a letter or a digit — and anything longer or
/// stranger is caller text rather than a name, so the record says
/// `env:<tag>` instead. The shape is all this can judge: a bare token
/// and `team/<token>` both fit the charset and are recorded as spelled,
/// exactly as a label that happens to be a token is, and the guide says
/// not to put a credential there rather than promising one can't fit.
fn caller_tag(raw: &str) -> Option<&str> {
    let tag = raw.trim();
    (!tag.is_empty()
        && tag.len() <= 64
        && tag
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-')))
    .then_some(tag)
}

/// A program name a record may hold, from an executable's base name, or
/// `<process>`.
///
/// `/proc/<pid>/exe` names the file the kernel ran, which `exec -a` can't
/// forge the way it forges an argument list or a `comm`, but a base name
/// is still a string somebody chose. A program name starts with a letter
/// or a digit and holds letters, digits and `._+-` (`git`,
/// `git-remote-https`, `python3.11`, `g++`); anything else isn't shown.
fn shown_process(base: &str) -> String {
    let name = base.strip_suffix(" (deleted)").unwrap_or(base);
    if !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
    {
        name.to_string()
    } else {
        "<process>".to_string()
    }
}

/// The parent pid from a `/proc/<pid>/stat` body (the comm field may itself
/// contain spaces and parentheses, so parse after the last `)`).
pub fn parent_pid_of_stat(stat: &str) -> Option<u32> {
    let after_comm = stat.rsplit_once(')')?.1;
    let mut fields = after_comm.split_whitespace();
    let _state = fields.next()?;
    fields.next()?.parse().ok()
}

fn parent_pid(pid: u32) -> Option<u32> {
    parent_pid_of_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// One parent as a record may show it: the program the kernel ran, its
/// process ID, and its scrubbed working directory when that can be read.
fn parent_summary(pid: u32) -> String {
    let program = std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .as_deref()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .map_or_else(|| "<process>".to_string(), shown_process);
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd"))
        .map(|p| strip_credentials(&p.display().to_string()))
        .unwrap_or_default();
    if cwd.is_empty() {
        return format!("{program}[{pid}]");
    }
    let cwd: String = if cwd.chars().count() > CALLER_CHARS {
        format!("{}...", cwd.chars().take(CALLER_CHARS).collect::<String>())
    } else {
        cwd
    };
    format!("{program}[{pid}] @ {cwd}")
}

/// Identify who invoked a git-credential call: the `GH_PACED_CALLER` env
/// tag when the caller set one that looks like a tag, else the parent
/// chain (git, then the process that launched git) as
/// `program[pid] @ cwd <- program[pid] @ cwd`. Best-effort: any unreadable
/// step just shortens the chain.
///
/// A parent's arguments aren't read at all, and no redactor could make
/// them safe to read. A git parent can carry
/// `-c http.extraheader=Authorization: Bearer …`, a
/// `credential.helper='!echo …'`, an `env GH_TOKEN=… git fetch`, a header
/// split across two tokens, base64, or a bare positional, and the wrapper
/// doesn't know that program's grammar — it refused the very header on its
/// own api line and then copied it out of `/proc` into the record. What the
/// diagnostic actually needs is which program asked, from where, and that
/// much the kernel can answer without an argument list.
pub fn caller_identity() -> String {
    if let Ok(raw) = std::env::var("GH_PACED_CALLER") {
        if !raw.trim().is_empty() {
            return match caller_tag(&raw) {
                Some(tag) => format!("env:{tag}"),
                None => "env:<tag>".to_string(),
            };
        }
    }
    let mut parts: Vec<String> = Vec::new();
    let mut pid = std::process::id();
    for _ in 0..2 {
        let Some(ppid) = parent_pid(pid).filter(|p| *p != 0) else {
            break;
        };
        parts.push(parent_summary(ppid));
        pid = ppid;
    }
    parts.join(" <- ")
}

/// Join redacted arguments, clipping long tokens and the whole summary.
pub fn summarize(args: &[String]) -> String {
    let mut out = String::new();
    for a in args {
        let token: String = if a.chars().count() > 80 {
            let head: String = a.chars().take(60).collect();
            format!("{head}...<{} bytes>", a.len())
        } else {
            a.clone()
        };
        let token = token.replace(['\n', '\r', '\t'], " ");
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&token);
        if out.chars().count() > SUMMARY_CHARS {
            let clipped: String = out.chars().take(SUMMARY_CHARS).collect();
            return format!("{clipped}...");
        }
    }
    out
}

/// Append one record, rotating first when the log is too large. Errors are returned for the
/// caller to report; they never stop a call.
///
/// The command, detail, caller and argument summary get the scrubber once
/// more here, on a clone, as the last line behind the callers that already
/// cleaned each one at its source. The scrubber is idempotent, so a clean
/// record reads exactly as it did; what this costs is the words after a
/// named credential in a joined summary, which the per-token pass had
/// already stopped being able to vouch for.
pub fn append(path: &Path, record: &Record) -> Result<(), String> {
    let mut record = record.clone();
    record.command = strip_credentials(&record.command);
    record.detail = strip_credentials(&record.detail);
    record.caller = strip_credentials(&record.caller);
    record.argv = strip_credentials(&record.argv);
    let record = &record;
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() > ROTATE_BYTES {
            let mut rotated = path.as_os_str().to_owned();
            rotated.push(".1");
            let _ = std::fs::rename(path, rotated);
        }
    }
    let mut line = serde_json::to_vec(record).map_err(|e| format!("audit encode: {e}"))?;
    line.push(b'\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| {
            format!(
                "cannot open audit log {}: {e}",
                strip_credentials(&path.display().to_string())
            )
        })?;
    file.write_all(&line).map_err(|e| {
        format!(
            "cannot write audit log {}: {e}",
            strip_credentials(&path.display().to_string())
        )
    })
}

/// The last `n` records of a log (unparseable lines are skipped).
///
/// Each line reads through `JsonValue`, so its keys come back
/// sorted at every depth and its numbers as an integer or the
/// nearest `f64` however they were spelled. Status shouldn't
/// print the same record two ways by build, and a line shouldn't
/// vanish from it because a key nobody reads held serde's private
/// number map with a word in it.
pub fn tail(path: &Path, n: usize) -> Vec<serde_json::Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..]
        .iter()
        .filter_map(|l| {
            crate::identity::parse_json::<crate::identity::JsonValue>(l.as_bytes())
                .ok()
                .map(|value| value.0)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_clips_and_flattens() {
        let args: Vec<String> = vec![
            "pr".into(),
            "comment".into(),
            "a\nb".into(),
            "x".repeat(200),
        ];
        let s = summarize(&args);
        assert!(s.starts_with("pr comment a b "));
        assert!(s.contains("...<200 bytes>"));
        let many: Vec<String> = (0..200).map(|i| format!("arg{i}")).collect();
        assert!(summarize(&many).chars().count() <= SUMMARY_CHARS + 3);
    }

    /// A parent's arguments aren't read at all, so what's left to check
    /// is the shape of the two names a record does hold.
    #[test]
    fn a_caller_is_a_tag_or_a_program_name() {
        for tag in ["merge-queue", "team/123", "a.b_c-1", "x"] {
            assert_eq!(caller_tag(tag), Some(tag), "{tag:?}");
        }
        assert_eq!(caller_tag(" merge-queue "), Some("merge-queue"));
        // The named limit, pinned rather than smoothed over: a bare
        // token fits the charset, so the shape check isn't a promise
        // that a credential can't stand here.
        assert_eq!(caller_tag("PLANTED9X7"), Some("PLANTED9X7"));
        assert_eq!(caller_tag("team/PLANTED9X7"), Some("team/PLANTED9X7"));
        for tag in ["", "a b", "token=CANARY-X", "-x", "/x", "a:b", "a@b"] {
            assert_eq!(caller_tag(tag), None, "{tag:?}");
        }
        assert_eq!(caller_tag(&"x".repeat(65)), None);
        for name in ["git", "git-remote-https", "python3.11", "g++"] {
            assert_eq!(shown_process(name), name, "{name:?}");
        }
        assert_eq!(shown_process("git (deleted)"), "git");
        for name in [
            "",
            "a b",
            "user:PLANTED@x",
            "-git",
            "a/b",
            "Authorization: x",
        ] {
            assert_eq!(shown_process(name), "<process>", "{name:?}");
        }
        assert_eq!(shown_process(&"x".repeat(65)), "<process>");
        // This process stands in for a parent: program, pid and cwd, with
        // no argument list anywhere in the answer.
        let summary = parent_summary(std::process::id());
        assert!(
            summary.contains(&format!("[{}]", std::process::id())),
            "{summary}"
        );
    }

    #[test]
    fn caller_parent_pid_survives_parenthesized_comm() {
        let stat = "4242 (weird (name) here) S 1234 4242 4242 0 -1 4194304";
        assert_eq!(parent_pid_of_stat(stat), Some(1234));
        assert_eq!(parent_pid_of_stat("no parens at all"), None);
    }

    #[test]
    fn append_and_tail() {
        let dir = std::env::temp_dir().join(format!("gh-paced-audit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("a.audit.jsonl");
        let _ = std::fs::remove_file(&path);
        for event in ["admit", "exit"] {
            let mut r = Record::at(1_790_000_000.0, "host", event);
            r.class = "read".into();
            append(&path, &r).expect("append");
        }
        // The backstop, behind callers that already cleaned each field:
        // a dirty command, detail, caller and summary all lose the
        // canary, while a mention and a placeholder read as they did.
        let mut r = Record::at(1_790_000_001.0, "host", "refuse");
        r.command = "api GET ssh://user:CANARY-X@tenant/repos/o/r".into();
        r.detail = "Authorization: Bearer CANARY-X".into();
        r.caller = "git[1] @ /repo token=CANARY-X".into();
        r.argv = "pr view https:user:CANARY-X@tenant/o/r @mention <arg>".into();
        append(&path, &r).expect("append");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(!text.contains("CANARY-X"), "{text}");
        assert!(text.contains("repos/o/r"), "{text}");
        assert!(text.contains("@mention <arg>"), "{text}");
        let t = tail(&path, 5);
        assert_eq!(t.len(), 3);
        assert_eq!(t[1]["event"], "exit");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One hand-edited line's numbers and keys, as exact bytes.
    /// `"rc":-0` printed `-0.0` alone and `0` combined, a word in
    /// the private number map made the whole line vanish there,
    /// a long decimal kept its spelling, and the order was the
    /// file's in one build and sorted in the other.
    #[test]
    fn an_audit_lines_numbers_answer_the_same_in_either_build() {
        let dir =
            std::env::temp_dir().join(format!("gh-paced-audit-numbers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("a.audit.jsonl");
        let key = "$serde_json::private::Number";
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n{}\n",
                r#"{"z":1,"rc":-0,"waited_secs":0.12345678901234567,"a":{"y":-0.0,"b":123456789012345678901234567890},"huge":[1e308,1.5e308],"s":"-0"}"#,
                format_args!(r#"{{"rc":0,"x":{{"{key}":"hunter"}},"y":{{"{key}":"1.5"}},"w":{{"{key}":"1e999"}}}}"#),
                r#"{"rc":1,"x":1e999}"#
            ),
        )
        .expect("write");
        // The over-range line still doesn't show, and its
        // neighbours still do.
        assert_eq!(
            tail(&path, 5)
                .iter()
                .map(|record| record.to_string())
                .collect::<Vec<_>>(),
            [
                r#"{"a":{"b":1.2345678901234568e+29,"y":0.0},"huge":[1e+308,1.5e+308],"rc":0,"s":"-0","waited_secs":0.12345678901234566,"z":1}"#
                    .to_string(),
                format!(
                    r#"{{"rc":0,"w":{{"{key}":"1e999"}},"x":{{"{key}":"hunter"}},"y":1.5}}"#
                ),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
