//! Headless agents: a harness driven over its structured protocol instead of a terminal
//! (`#565 headless-coordinator`; design in
//! `ai_docs/transient/2026-10-26-headless-coordinator/README.md`).
//!
//! - [`events`]: the typed JSONL event log a headless agent writes (M1).
//! - [`tail`]: `agentctl tail NAME`, a read-only follower of that log (M1).
//! - [`render`]: how `tail` draws events: colors, turn headers, Markdown, folded tool output.
//! - [`reply`]: reply and send commands recognised in tool calls, logged as `reply.sent`.
//! - [`watch`]: what `agentctl watch-agents` reads from the log of a headless agent.
//! - [`control`]: the wrapper's control socket (wake, status, interrupt, stop, approval).
//! - [`approval`]: permission prompts held for the owner's answer (`#671
//!   headless-approval-surface`).
//! - [`adapter`]: the harness-adapter seam every headless harness implements (`#1232`).
//! - [`claude`]: Claude Code's stream-json protocol, translated.
//! - [`muse`]: Muse's MSP protocol (`muse serve`), translated (`#1234`).
//! - [`pi`]: Pi over its RPC mode.
//! - [`agy`]: Antigravity over its serial print-mode stream.
//! - [`codex`]: Codex over one `codex exec --json` per turn (`#1233`).
//! - [`push`]: the wake a chat-relevant event sends each discovered bridge (`#3178`).
//! - [`wrapper`]: the wrapper, the queue's only drainer (M2).
//!
//! A headless agent's record has `adapter: harness-wrapper` and `mode: headless`. Its files sit
//! in its registry directory beside the record:
//!
//! ```text
//! <registry>/agents/<agent>/agent.json      the record
//! <registry>/agents/<agent>/queue/          the durable queue (inbox.v2 lane); only the wrapper drains it
//! <registry>/agents/<agent>/events/         the event log
//! <registry>/agents/<agent>/control.sock    the wrapper's control socket, while it runs
//! <registry>/agents/<agent>/headless.lock   held by the running wrapper
//! ```

pub mod adapter;
pub mod agy;
pub mod approval;
pub mod claude;
pub mod codex;
pub mod control;
pub mod events;
pub mod muse;
pub mod pi;
pub mod push;
pub mod render;
pub mod reply;
pub mod stderr_tail;
pub mod tail;
pub mod watch;
pub mod wrapper;

/// The `adapter` value of a headless agent's record.
pub const ADAPTER: &str = "harness-wrapper";
/// The `mode` value of a headless agent's record.
pub const MODE: &str = "headless";
/// Harnesses this build can run headless.
#[must_use]
pub fn harnesses() -> Vec<&'static str> {
    adapter::harness_names()
}

/// What `agentctl capabilities` reports about headless support in this build.
#[must_use]
pub fn capabilities() -> serde_json::Value {
    let mut document = serde_json::json!({
        "adapter": ADAPTER,
        "harnesses": harnesses(),
        "event_log": format!("v{}", events::VERSION),
        "commands": ["start --mode headless", "run-headless", "tail", "interrupt", "compact",
                     "send", "drain", "status", "stop", "install-units --headless", "takeover", "handback", "turnover",
                     "approvals", "approve", "deny"],
        // #2421: the built-in policy denies at once (0); a profile or registry
        // `approval_timeout_s` from 10 s asks the owner, `owner_timeout_s` being
        // the wrapper's own default when it asks and names none.
        "approvals": {"default_timeout_s": crate::profiles::DEFAULT_APPROVAL_TIMEOUT_S,
                      "deny_at_once_grace_s": approval::POLICY_GRACE.as_secs(),
                      "owner_timeout_s": approval::DEFAULT_TIMEOUT.as_secs(),
                      "answers": ["chat: approve|deny ID", "console: agentctl approve|deny NAME ID"]},
        // #2214: this build's headless start path ensures the agent's
        // console viewer tab (#1973). Restore probes a wrapper snapshot's
        // binary for this marker; a snapshot without it predates the
        // ensure path and is named stale, with the refresh command.
        "viewer_ensure": true,
    });
    for harness in adapter::adapters() {
        document[harness.name()] = harness.capabilities();
    }
    document
}

#[cfg(test)]
mod tests {
    /// The user guide's example coordinator settings, which operators copy.
    fn example_settings() -> serde_json::Value {
        let guide = crate::USER_GUIDE;
        let section = &guide[guide.find("## Headless Claude agents").unwrap()..];
        let start = section.find("```json\n").unwrap() + "```json\n".len();
        let end = start + section[start..].find("\n```").unwrap();
        serde_json::from_str(&section[start..end]).unwrap()
    }

    #[test]
    fn example_settings_parse_and_carry_deny_rules() {
        let settings = example_settings();
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        assert!(deny.iter().any(|rule| rule == "Bash(git push --force*)"));
        assert!(deny
            .iter()
            .all(|rule| !rule.as_str().unwrap().starts_with("Write(")));
        assert!(!settings["permissions"]["allow"]
            .as_array()
            .unwrap()
            .is_empty());
    }
}
