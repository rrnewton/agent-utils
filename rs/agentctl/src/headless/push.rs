//! Wrapper-to-bridge push notification (`#3178 headless-push-events`).
//!
//! The typed event log is the durable output queue: one append carries the
//! sequence, turn, causation and time together, and every follower resumes
//! from its own cursor. This module only supplies the missing notification,
//! so a bridge learns that a chat-relevant event landed instead of waiting
//! for its next scan. A lost, refused or undiscovered wake therefore costs
//! latency and nothing else; startup replay, reconciliation and the retained
//! polls still read the same log, and capture and receipt deduplication keep
//! wake plus replay to one effect.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// Environment variable that turns the notification off with `off`. The log
/// is written exactly as before either way.
pub const PUSH_VARIABLE: &str = "AGENTCTL_HEADLESS_PUSH";

/// Whether an event the wrapper just appended should wake a chat bridge.
///
/// A chat prompt starting is what earns its receipt, a marker block is the
/// reply itself, and an approval needs the owner. Everything else — tool
/// calls, ordinary prose, turn boundaries, lifecycle — is left to the
/// bridge's ordinary cadence, so a busy non-chat lane never drives a bridge.
#[must_use]
pub fn should_notify(kind: &str, causation: Option<&str>, data: &Value) -> bool {
    match kind {
        "input.started" => causation.is_some_and(|cause| cause.starts_with("chat-")),
        "assistant.text" => data["text"]
            .as_str()
            .is_some_and(|text| text.contains("<CHAT_REPLY_")),
        "approval.requested" | "approval.decided" | "approval.refused" => true,
        _ => false,
    }
}

/// Whether push notification is on in this process.
#[must_use]
pub fn enabled() -> bool {
    std::env::var(PUSH_VARIABLE).ok().as_deref() != Some("off")
}

/// The registry an agent directory sits in, in either layout: layout 2 puts
/// agents under `agents/`, and the old layout put them in the registry
/// itself.
#[must_use]
pub fn registry_of(agent_directory: &Path) -> Option<PathBuf> {
    let parent = agent_directory.parent()?;
    if parent.file_name().and_then(|name| name.to_str()) == Some(agent_queue::registry::AGENTS) {
        parent.parent().map(Path::to_path_buf)
    } else {
        Some(parent.to_path_buf())
    }
}

/// The state directories of the bridges discovery proves for the registry
/// `agent_directory` sits in. A bridge discovery cannot see — an unregistered
/// state, or the index turned off — is absent here and keeps its polls.
#[must_use]
pub fn bridge_states(agent_directory: &Path) -> Vec<PathBuf> {
    let Some(registry) = registry_of(agent_directory) else {
        return Vec::new();
    };
    crate::chat_lookup::candidates_for_registry(&registry)
        .into_iter()
        .map(|candidate| candidate.state)
        .collect()
}

/// Send one coalesced wake for `agent` to each bridge state in `states`, and
/// say how many datagrams were sent. Sending is nonblocking and best effort:
/// no listener, a full socket queue, or a state that has gone away all read
/// as not sent, and none of them may fail the event that caused the wake.
pub fn notify_states(states: &[PathBuf], agent: &str) -> usize {
    states
        .iter()
        .filter(|state| crate::chat_service::wake_headless(state, agent))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_chat_events_wake_a_bridge() {
        assert!(should_notify("input.started", Some("chat-abc"), &json!({})));
        assert!(!should_notify("input.started", Some("send-1"), &json!({})));
        assert!(!should_notify("input.started", None, &json!({})));
        assert!(should_notify(
            "assistant.text",
            None,
            &json!({"text": "x\n<CHAT_REPLY_001>\ny\n</CHAT_REPLY_001>"})
        ));
        assert!(!should_notify(
            "assistant.text",
            Some("chat-abc"),
            &json!({"text": "still working"})
        ));
        assert!(should_notify("approval.requested", None, &json!({})));
        assert!(!should_notify("tool.started", Some("chat-abc"), &json!({})));
        assert!(!should_notify(
            "turn.completed",
            Some("chat-abc"),
            &json!({})
        ));
    }

    #[test]
    fn the_registry_is_found_in_either_layout() {
        assert_eq!(
            registry_of(Path::new("/r/.agentctl/agents/worker")),
            Some(PathBuf::from("/r/.agentctl"))
        );
        assert_eq!(
            registry_of(Path::new("/r/.agentctl/worker")),
            Some(PathBuf::from("/r/.agentctl"))
        );
        assert_eq!(registry_of(Path::new("/")), None);
    }

    #[test]
    fn a_wake_reaches_a_listening_bridge_and_an_absent_one_costs_nothing() {
        use std::os::unix::net::UnixDatagram;
        let root = std::env::temp_dir().join(format!(
            "agentctl-push-{}-{}",
            std::process::id(),
            crate::headless::events::now_millis()
        ));
        let state = root.join("bridge");
        std::fs::create_dir_all(&state).expect("state");
        let socket = UnixDatagram::bind(state.join(".wake.sock")).expect("bind wake socket");
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("timeout");
        let absent = root.join("gone");
        assert_eq!(
            notify_states(&[absent, state.clone()], "worker"),
            1,
            "only the listening bridge is counted"
        );
        let mut buffer = [0_u8; 128];
        let length = socket.recv(&mut buffer).expect("wake datagram");
        assert_eq!(&buffer[..length], b"headless:worker");
        let _ = std::fs::remove_dir_all(&root);
    }
}
