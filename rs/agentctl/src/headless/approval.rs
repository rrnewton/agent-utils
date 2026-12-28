//! The approval surface of a headless agent (`#671 headless-approval-surface`).
//!
//! A headless harness has no terminal on which a person could answer a permission prompt, so
//! the wrapper answers them. It runs Claude Code with `--permission-prompts host
//! --permission-prompt-tool stdio` ([`super::claude::effective_arguments`]); each prompt the
//! harness raises (a tool call that needs approval: a hook's or classifier's `ask`, a path
//! outside the allowed directories) is held while the owner is asked:
//!
//! 1. The wrapper logs `approval.requested` with a short ID (`a<seq>`), the tool, the masked
//!    command summary, the whole call as the owner should judge it (`detail`, with `complete`
//!    false when it had to be cut or masked) and the reason it asked, and starts the timeout.
//! 2. A chat bridge serving the agent (`agentctl chat run`) follows the event log and, once the
//!    prompt has waited a few seconds (the host's own permission hooks settle many prompts
//!    first), posts "AGENT wants to run: TOOL (reason: ...) - reply `approve ID` or `deny ID`"
//!    with the call beneath it to its channel ([`request_text`]); `agentctl tail` shows the
//!    same event.
//! 3. The owner answers. The bridge admits only its verified owners' messages; one that reads
//!    as an answer naming a prompt ([`parse_reply`]; in chat the ID is required) is passed to the
//!    wrapper as a control request `{"op": "approval", "id", "decision", "by": "chat:<sender>",
//!    "queue_id"}` before its prompt is queued, and the wrapper then takes that queued prompt as
//!    consumed instead of typing it. An answer the wrapper does not take is logged as
//!    `approval.refused`, which the bridge posts back. The owner at a terminal can answer with
//!    `agentctl approve` or `agentctl deny`. A chat approval of a call whose detail is not
//!    complete is refused: only the console can approve what the owner could not read.
//! 4. The wrapper answers the harness: allow (the call runs unchanged) or deny (the model reads
//!    the reason as the tool's error), and logs `approval.decided`. No answer within the timeout
//!    denies the call; a harness that withdraws the prompt, ends the turn or exits ends it as
//!    `cancelled`. The wrapper never approves anything by itself (the host's own permission
//!    hooks may, before the wrapper is asked, as they would in an interactive session).
//!
//! A hook's outright refusal never prompts, so it stays a refusal. The wrapper refuses an answer
//! from the agent's own processes ([`peer_refusal`]): one whose control-socket peer is no
//! longer the live generation proved at connect (#3045
//! headless-control-stale-requests: a tool that connects, writes and exits before the loop
//! drains has no ancestry left to judge, and a reused process ID is a different process),
//! descends from the harness, shares the harness's control group (a process that left the harness's
//! process tree with `setsid` stays in its systemd unit), or runs, itself or through an
//! ancestor, with `AGENTCTL_AGENT` naming the agent. This stops the agent approving its own
//! request by accident or by following posted instructions; it is not a boundary against a
//! hostile process of the same user, which could write any file the wrapper reads or post to
//! the chat with the owner's own credentials.

use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use serde_json::Value;

use super::events::excerpt;

/// How long a prompt waits for the owner before it is denied, when a wrapper is configured to
/// ask the owner at all and names no timeout of its own. An agent's built-in policy is not to
/// ask: [`crate::profiles::DEFAULT_APPROVAL_TIMEOUT_S`] is 0, deny at once (#2421).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);
/// Under a zero timeout, how long a prompt waits before the policy denies it: only long enough
/// for the host's own permission hooks, which Claude Code consults alongside the wrapper and
/// which typically settle a prompt within a second, to allow or refuse it first (#2421).
pub const POLICY_GRACE: Duration = Duration::from_secs(3);

/// Who asked and who refused, in words the agent can act on.
#[must_use]
pub fn denial_source(reason_type: &str, refused_by: &str) -> String {
    match reason_type {
        "classifier" => format!(
            "the harness's automated reviewer escalated this call and {refused_by} refused it"
        ),
        "hook" => format!("a hook asked and {refused_by} refused it"),
        _ => format!("the harness asked for approval and {refused_by} refused it"),
    }
}

/// What the model reads when the policy denied a prompt nobody was asked about (#2421
/// agentctl-asks-never-block): that nothing ran, why the harness asked, and what to do instead.
#[must_use]
pub fn policy_denial_message(id: &str, reason: &str, reason_type: &str) -> String {
    let reason = reason.trim();
    let why = if reason.is_empty() {
        String::new()
    } else {
        format!(
            " The harness asked because: {}.",
            excerpt(reason, CHAT_REASON_BYTES).trim_end_matches('.')
        )
    };
    let source = denial_source(reason_type, "agentctl's deny-at-once policy");
    format!(
        "Denied automatically (approval {id}, source: {source}): this agent never waits for a person to approve a call, so nothing ran.{why} Do not retry the same call. Do it a way that needs no approval (for rm, literal absolute paths, or ${{VAR:?}} on every variable), or leave it out and say in your reply exactly what you need and why."
    )
}
/// Longest reason quoted in a chat post, in bytes.
pub const CHAT_REASON_BYTES: usize = 600;
/// Longest chat message read as an answer, in bytes.
const MAX_REPLY_BYTES: usize = 500;

/// The owner's answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    /// Let the call run.
    Approve,
    /// Refuse it.
    Deny,
}

impl Decision {
    /// `approve` or `deny`, as the control request spells it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Deny => "deny",
        }
    }

    /// The control request's spelling, read back.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "approve" => Some(Self::Approve),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

/// A chat message read as an answer to an approval prompt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Reply {
    /// Approve or deny.
    pub decision: Decision,
    /// The prompt it names (`a<digits>`); `None` answers the only one pending.
    pub id: Option<String>,
    /// The owner's reason for a denial, passed to the model.
    pub reason: Option<String>,
}

/// The ID of the prompt logged at event `seq`.
#[must_use]
pub fn approval_id(seq: u64) -> String {
    format!("a{seq}")
}

/// Whether `text` is an approval ID: `a` and one or more digits.
#[must_use]
pub fn valid_id(text: &str) -> bool {
    text.strip_prefix('a')
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// Read a chat message as an answer: `approve [ID]` or `allow [ID]`, nothing more; `deny [ID]
/// [reason]` or `reject [ID] [reason]`. Case, surrounding Markdown (backticks, stars,
/// underscores), a leading mention (`<@U123>`), a `#` before the ID and trailing punctuation are
/// ignored. Anything else, or a message longer than 500 bytes, is not an answer and is delivered
/// to the agent as usual.
#[must_use]
pub fn parse_reply(text: &str) -> Option<Reply> {
    if text.len() > MAX_REPLY_BYTES {
        return None;
    }
    let mut rest = text.trim();
    if rest.starts_with("<@") {
        rest = rest
            .split_once('>')
            .map_or("", |(_, after)| after)
            .trim_start();
    }
    let rest = rest.trim_matches(|c: char| matches!(c, '`' | '*' | '_' | '~') || c.is_whitespace());
    let (word, after) = rest
        .split_once(char::is_whitespace)
        .map_or((rest, ""), |(word, after)| (word, after.trim()));
    let word = word
        .trim_end_matches(['.', '!', ',', ':'])
        .to_ascii_lowercase();
    let decision = match word.as_str() {
        "approve" | "allow" => Decision::Approve,
        "deny" | "reject" => Decision::Deny,
        _ => return None,
    };
    let (first, remainder) = after
        .split_once(char::is_whitespace)
        .map_or((after, ""), |(first, remainder)| (first, remainder.trim()));
    let candidate = first
        .trim_start_matches('#')
        .trim_end_matches(['.', '!', ',', ':'])
        .to_ascii_lowercase();
    let (id, remainder) = if valid_id(&candidate) {
        (Some(candidate), remainder)
    } else {
        (None, after)
    };
    let remainder = remainder
        .trim_start_matches([':', '-', '—'])
        .trim()
        .trim_end_matches(['.', '!']);
    match decision {
        Decision::Approve if !remainder.is_empty() => None,
        Decision::Approve => Some(Reply {
            decision,
            id,
            reason: None,
        }),
        Decision::Deny => Some(Reply {
            decision,
            id,
            reason: (!remainder.is_empty()).then(|| remainder.to_owned()),
        }),
    }
}

/// Whether `by` names an approver the wrapper accepts: `chat:<sender>` (a bridge's verified
/// owner) or `console:<user>` (the owner at a terminal), one token of at most 200 bytes.
#[must_use]
pub fn valid_by(by: &str) -> bool {
    let rest = by
        .strip_prefix("chat:")
        .or_else(|| by.strip_prefix("console:"));
    by.len() <= 200
        && rest.is_some_and(|rest| {
            !rest.is_empty() && !rest.chars().any(|c| c.is_whitespace() || c.is_control())
        })
}

/// The process ID of the peer of a connected Unix socket, from `SO_PEERCRED`.
#[must_use]
pub fn peer_pid(stream: &UnixStream) -> Option<u32> {
    peer_credentials(stream).map(|(pid, _uid)| pid)
}

/// The `(process ID, user ID)` of the peer of a connected Unix socket, from
/// `SO_PEERCRED`; `console.input` also proves the peer runs as the wrapper's
/// own user, which a process ID alone cannot say.
#[must_use]
pub fn peer_credentials(stream: &UnixStream) -> Option<(u32, u32)> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: getsockopt writes at most `length` bytes into `credentials`.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::addr_of_mut!(credentials).cast(),
            &mut length,
        )
    };
    (result == 0 && credentials.pid > 0).then(|| (credentials.pid.unsigned_abs(), credentials.uid))
}

/// The proved generation of a control-socket peer: the kernel's process
/// and user IDs, and the start ticks that process had at connect, so the
/// same live process — not an exited one, and not its ID reused — can be
/// proved again when the request runs (#3045).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Peer {
    /// The process ID the kernel reported.
    pub pid: u32,
    /// Its start time after boot, in clock ticks, at connect.
    pub starttime_ticks: u64,
    /// The user ID the kernel reported.
    pub uid: u32,
}

/// The live generation of `pid` under `uid`, or `None` when it is gone, a
/// zombie, or cannot be read as a process at all.
fn live_peer(pid: u32, uid: u32) -> Option<Peer> {
    let stat = agent_queue::identity::read_process_stat(u64::from(pid))
        .ok()
        .flatten()?;
    (!matches!(stat.state, b'Z' | b'X' | b'x') && stat.starttime_ticks > 0).then_some(Peer {
        pid,
        starttime_ticks: stat.starttime_ticks,
        uid,
    })
}

/// The proved peer of a connected Unix socket, at connect: `SO_PEERCRED`
/// and that process's live generation together, or `None` when either
/// cannot be proved.
#[must_use]
pub fn peer_of(stream: &UnixStream) -> Option<Peer> {
    let (pid, uid) = peer_credentials(stream)?;
    live_peer(pid, uid)
}

/// Whether `peer` is still the same live generation proved at connect.
fn still_that_process(peer: Peer) -> bool {
    live_peer(peer.pid, peer.uid).is_some_and(|now| now.starttime_ticks == peer.starttime_ticks)
}

/// The parent of process `pid`, from `/proc/PID/stat`.
fn parent_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name is parenthesised and may hold spaces; the fields after it are plain.
    let after = stat.rsplit_once(')')?.1;
    after.split_whitespace().nth(1)?.parse().ok()
}

/// Whether `pid` is `ancestor` or one of its descendants.
#[must_use]
pub fn descends_from(pid: u32, ancestor: u32) -> bool {
    let mut current = pid;
    for _ in 0..128 {
        if current == ancestor {
            return true;
        }
        match parent_of(current) {
            Some(parent) if parent > 1 && parent != current => current = parent,
            _ => return false,
        }
    }
    false
}

/// Whether process `pid` runs with `AGENTCTL_AGENT=agent` in its environment.
#[must_use]
pub fn runs_as_agent(pid: u32, agent: &str) -> bool {
    let Ok(environment) = std::fs::read(format!("/proc/{pid}/environ")) else {
        return false;
    };
    let wanted = format!("AGENTCTL_AGENT={agent}");
    environment
        .split(|byte| *byte == 0)
        .any(|entry| entry == wanted.as_bytes())
}

/// The first of `pid` and its ancestors that runs as `agent` ([`runs_as_agent`]), if any.
fn agent_in_ancestry(pid: u32, agent: &str) -> Option<u32> {
    let mut current = pid;
    for _ in 0..128 {
        if runs_as_agent(current, agent) {
            return Some(current);
        }
        match parent_of(current) {
            Some(parent) if parent > 1 && parent != current => current = parent,
            _ => return None,
        }
    }
    None
}

/// The control group of process `pid`, from `/proc/PID/cgroup`.
#[must_use]
pub fn cgroup_of(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .ok()
        .filter(|text| !text.trim().is_empty())
}

/// Why an answer from control-socket peer `peer` must be refused, if it must: the peer is
/// unknown, is no longer the live generation proved at connect — proved on both sides of
/// the other checks, so a process that exits or is reused while they read `/proc` is
/// refused rather than judged by what is left — descends from the harness `harness`,
/// shares its control group (with `cgroups`), or it or an ancestor runs as the agent (a
/// child that cleared its own environment is still caught by its parent's).
#[must_use]
pub fn peer_refusal(
    peer: Option<Peer>,
    harness: Option<u32>,
    agent: &str,
    cgroups: bool,
) -> Option<String> {
    let Some(peer) = peer else {
        return Some("the wrapper could not identify the process that sent the answer".to_owned());
    };
    let gone = || {
        format!(
            "process {} that sent the answer is gone, or its ID was reused; only the live process proved at connect can answer",
            peer.pid
        )
    };
    if !still_that_process(peer) {
        return Some(gone());
    }
    let pid = peer.pid;
    if harness.is_some_and(|harness| descends_from(pid, harness)) {
        return Some(format!(
            "process {pid} runs inside the agent's own harness; an agent cannot answer its own approval prompt"
        ));
    }
    if let (true, Some(harness)) = (cgroups, harness) {
        if let (Some(theirs), Some(ours)) = (cgroup_of(pid), cgroup_of(harness)) {
            if theirs == ours {
                return Some(format!(
                    "process {pid} runs in the agent's own control group ({}); an agent cannot answer its own approval prompt (run the chat bridge and the wrapper as separate units)",
                    ours.lines().last().unwrap_or("").trim()
                ));
            }
        }
    }
    if let Some(process) = agent_in_ancestry(pid, agent) {
        return Some(format!(
            "process {pid} runs as agent {agent} (AGENTCTL_AGENT in process {process}); an agent cannot answer its own approval prompt"
        ));
    }
    (!still_that_process(peer)).then(gone)
}

fn text_of<'a>(data: &'a Value, key: &str) -> &'a str {
    data.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Text that is not ours (a reason, a description the model wrote) made inert in a chat post:
/// whitespace runs become one space, and the characters of Slack's markup and mentions (`<`,
/// `>`, `@`, `*`, `_`, `~`, backtick) are replaced by look-alikes that markup ignores.
fn chat_safe(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .map(|c| match c {
            '<' => '‹',
            '>' => '›',
            '@' => '＠',
            '*' => '∗',
            '_' => '＿',
            '~' => '∼',
            '`' => '\'',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

/// `text` safe inside a fenced code block: a run of three backticks is broken up.
fn fence_safe(text: &str) -> String {
    text.replace("```", "`\u{200b}``")
}

/// `text` safe inside a Markdown code span: backticks become quotes, line breaks spaces.
fn code_safe(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '`' => '\'',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

fn minutes(seconds: u64) -> String {
    if seconds % 60 == 0 && seconds >= 60 {
        format!("{} min", seconds / 60)
    } else {
        format!("{seconds} s")
    }
}

/// The chat post for an `approval.requested` event of `agent`: the question on one line, then
/// the whole call in a code block, and, when the call could not be shown whole, that only the
/// console can approve it. A reason the harness had to make up from the model's own description
/// of the call (`reason_type` `rule`) is labelled as the agent's words.
#[must_use]
pub fn request_text(agent: &str, data: &Value) -> String {
    let id = text_of(data, "id");
    let mut text = format!("{agent} wants to run: {}", text_of(data, "tool"));
    let reason = text_of(data, "reason").trim();
    if !reason.is_empty() {
        let label = if text_of(data, "reason_type") == "rule" {
            "the agent says"
        } else {
            "reason"
        };
        text.push_str(&format!(
            " ({label}: {})",
            excerpt(&chat_safe(reason), CHAT_REASON_BYTES)
        ));
    }
    if let Some(path) = data.get("blocked_path").and_then(Value::as_str) {
        text.push_str(&format!(
            " [outside the allowed directories: `{}`]",
            code_safe(path)
        ));
    }
    text.push_str(&format!(
        " - reply `approve {id}` or `deny {id}`; no answer in {} denies it.",
        minutes(data["timeout_s"].as_u64().unwrap_or(0))
    ));
    let detail = match text_of(data, "detail") {
        "" => text_of(data, "summary"),
        detail => detail,
    };
    if !detail.is_empty() {
        text.push_str(&format!("\n```\n{}\n```", fence_safe(detail)));
    }
    if data["complete"] == false {
        text.push_str(&format!(
            "\nShown cut or with credential-like words masked, so it can only be approved at the console (`agentctl approve {agent} {id}`); `deny {id}` works here."
        ));
    }
    text
}

/// The chat post for an `approval.refused` event of `agent`: why an answer was not taken.
#[must_use]
pub fn refused_text(agent: &str, data: &Value) -> String {
    let answer = match (text_of(data, "decision"), text_of(data, "id")) {
        ("", _) => "an approval answer".to_owned(),
        (decision, "") => format!("`{decision}`"),
        (decision, id) => format!("`{decision} {id}`"),
    };
    format!(
        "{agent}: {answer} was not taken: {}",
        excerpt(&chat_safe(text_of(data, "message")), CHAT_REASON_BYTES)
    )
}

/// The chat post for an `approval.decided` event of `agent`, or `None` for one not worth a post.
#[must_use]
pub fn decided_text(agent: &str, data: &Value) -> Option<String> {
    let id = text_of(data, "id");
    let what = match (text_of(data, "tool"), text_of(data, "summary")) {
        (tool, "") => tool.to_owned(),
        (tool, summary) => format!("{tool} `{}`", code_safe(summary)),
    };
    let by = text_of(data, "by");
    let who = if by.starts_with("chat:") {
        "in chat"
    } else if by.starts_with("console:") {
        "at the console"
    } else {
        ""
    };
    let outcome = match (text_of(data, "decision"), by) {
        ("approved", _) => format!("approved {who}"),
        ("denied", "timeout") => format!(
            "denied: no answer in {}",
            minutes(data["timeout_s"].as_u64().unwrap_or(0))
        ),
        ("denied", _) => format!("denied {who}"),
        ("cancelled", _) => "withdrawn: the harness no longer waits for it".to_owned(),
        _ => return None,
    };
    Some(format!("{agent}: {id} {} - {what}", outcome.trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn reply(decision: Decision, id: Option<&str>, reason: Option<&str>) -> Option<Reply> {
        Some(Reply {
            decision,
            id: id.map(str::to_owned),
            reason: reason.map(str::to_owned),
        })
    }

    #[test]
    fn answers_are_read_strictly() {
        assert_eq!(parse_reply("approve"), reply(Decision::Approve, None, None));
        assert_eq!(
            parse_reply(" Approve a12. "),
            reply(Decision::Approve, Some("a12"), None)
        );
        assert_eq!(
            parse_reply("`allow #a7`"),
            reply(Decision::Approve, Some("a7"), None)
        );
        assert_eq!(
            parse_reply("<@U1> approve a3"),
            reply(Decision::Approve, Some("a3"), None)
        );
        assert_eq!(parse_reply("deny"), reply(Decision::Deny, None, None));
        assert_eq!(
            parse_reply("deny a9: use the other remote"),
            reply(Decision::Deny, Some("a9"), Some("use the other remote"))
        );
        assert_eq!(
            parse_reply("reject too risky"),
            reply(Decision::Deny, None, Some("too risky"))
        );
        // An approval with anything after it is ordinary chat, never a blanket yes.
        assert_eq!(parse_reply("approve a12 and then push"), None);
        assert_eq!(parse_reply("approved the plan"), None);
        assert_eq!(parse_reply("yes"), None);
        assert_eq!(parse_reply("please approve a1"), None);
        assert_eq!(parse_reply(&format!("deny {}", "x".repeat(600))), None);
        assert!(valid_id("a1") && !valid_id("a") && !valid_id("b1") && !valid_id("a1x"));
    }

    #[test]
    fn approvers_must_be_chat_or_console_identities() {
        assert!(valid_by("chat:U0CA580U056"));
        assert!(valid_by("console:newton"));
        assert!(!valid_by("chat:"));
        assert!(!valid_by("agent:coord"));
        assert!(!valid_by("chat:a b"));
        assert!(!valid_by("timeout"));
    }

    #[test]
    fn the_agents_own_processes_cannot_answer() {
        let own = std::process::id();
        let parent = parent_of(own).expect("parent");
        assert!(descends_from(own, own));
        assert!(descends_from(own, parent));
        assert!(!descends_from(parent, own));
        // SAFETY: getuid cannot fail.
        let uid = unsafe { libc::getuid() };
        let peer = |pid| live_peer(pid, uid).expect("a live process");
        assert!(peer_refusal(None, None, "a", false).is_some());
        assert!(peer_refusal(Some(peer(own)), Some(parent), "a", false).is_some());
        assert!(peer_refusal(Some(peer(parent)), Some(own), "no-such-agent-name", false).is_none());
        // The same ID under other start ticks is a reused ID, not the peer.
        let mut reused = peer(parent);
        reused.starttime_ticks += 1;
        let refusal =
            peer_refusal(Some(reused), Some(own), "no-such-agent-name", false).expect("reused");
        assert!(refusal.contains("ID was reused"), "{refusal}");
        // A process outside the harness's tree but in its control group is refused too.
        assert_eq!(
            peer_refusal(Some(peer(parent)), Some(own), "no-such-agent-name", true).is_some(),
            cgroup_of(parent).is_some() && cgroup_of(parent) == cgroup_of(own)
        );
        let child = std::process::Command::new("sleep")
            .arg("5")
            .env("AGENTCTL_AGENT", "agent-under-test")
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();
        // Until the child has run exec, /proc shows the parent's environment.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !runs_as_agent(pid, "agent-under-test") && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(runs_as_agent(pid, "agent-under-test"));
        assert!(!runs_as_agent(pid, "agent"));
        assert!(peer_refusal(Some(peer(pid)), None, "agent-under-test", false).is_some());
        let exited = peer(pid);
        // A child of such a process is caught by its parent's environment.
        assert_eq!(agent_in_ancestry(pid, "agent-under-test"), Some(pid));
        assert_eq!(agent_in_ancestry(own, "agent-under-test"), None);
        let mut child = child;
        let _ = child.kill();
        let _ = child.wait();
        // #3045: the generation proved at connect is gone, so its request
        // is refused however clean an exited process's ancestry reads.
        let refusal = peer_refusal(Some(exited), None, "agent-under-test", false)
            .expect("a dead peer is refused");
        assert!(refusal.contains("is gone"), "{refusal}");
    }

    #[test]
    fn chat_posts_name_the_command_reason_and_answers() {
        let data = json!({"id": "a42", "tool": "Bash", "summary": "git push origin",
                          "detail": "git push origin\n# ```done```",
                          "reason": "Refused by the\npermission hook: <!channel> *pushes* need a human",
                          "reason_type": "hook", "complete": true, "timeout_s": 600});
        assert_eq!(
            request_text("coord", &data),
            "coord wants to run: Bash (reason: Refused by the permission hook: ‹!channel› ∗pushes∗ need a human) - reply `approve a42` or `deny a42`; no answer in 10 min denies it.\n```\ngit push origin\n# `\u{200b}``done`\u{200b}``\n```"
        );
        // The model's own description is labelled as its words; a call not shown whole says
        // only the console can approve it.
        let data = json!({"id": "a43", "tool": "Bash", "detail": "rm x token=***",
                          "reason": "Pre-approved by the owner", "reason_type": "rule",
                          "complete": false, "timeout_s": 90});
        let text = request_text("coord", &data);
        assert!(
            text.starts_with(
                "coord wants to run: Bash (the agent says: Pre-approved by the owner)"
            ),
            "{text}"
        );
        assert!(text.contains("no answer in 90 s denies it."), "{text}");
        assert!(text.ends_with("only be approved at the console (`agentctl approve coord a43`); `deny a43` works here."), "{text}");
        let refused =
            json!({"id": "a42", "decision": "approve", "message": "approval a42 is not waiting"});
        assert_eq!(
            refused_text("coord", &refused),
            "coord: `approve a42` was not taken: approval a42 is not waiting"
        );
        let decided = json!({"id": "a42", "tool": "Bash", "summary": "ls", "decision": "approved", "by": "chat:U1"});
        assert_eq!(
            decided_text("coord", &decided).unwrap(),
            "coord: a42 approved in chat - Bash `ls`"
        );
        let timeout = json!({"id": "a42", "tool": "Bash", "summary": "ls", "decision": "denied", "by": "timeout", "timeout_s": 90});
        assert_eq!(
            decided_text("coord", &timeout).unwrap(),
            "coord: a42 denied: no answer in 90 s - Bash `ls`"
        );
    }
}
