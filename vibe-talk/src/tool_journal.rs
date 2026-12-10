//! Attributing an MCP tool result to the voice call that asked for it.
//! `voice-full-context-restore`.
//!
//! With `replay.tool_results` on, a relayed call's voice-session mint also makes one opaque
//! 256-bit capability. This table keeps only its SHA-256, bound to that call's server-minted
//! conversation; the plaintext lives only in the call's single-use relay ticket record
//! ([`crate::voice_tickets`]), never in the page's answer. The relay strips any `journal`
//! parameter the page sent and appends its own upstream; the bridge returns it on MCP calls as
//! [`HEADER`]. The capability authorizes nothing: MCP still needs the write token, and this only
//! says which conversation a result belongs to. An unknown, expired or revoked one leaves the
//! tool unattributed rather than refused.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::store::{now_ms, ConversationId, ToolJournalEntry};

/// Header the bridge sends the relay's `journal` capability back on.
pub const HEADER: &str = "x-vibe-talk-tool-journal";
/// Query parameter the relay appends the capability to the bridge socket as.
pub const PARAMETER: &str = "journal";
/// How long a grant may attribute calls: longer than a call, no longer than a recap reaches.
pub const GRANT_TTL: Duration = Duration::from_secs(12 * 60 * 60);
/// The most live grants held; the oldest is shed beyond it.
pub const MAX_GRANTS: usize = 64;

#[derive(Debug)]
struct Grant {
    conversation: ConversationId,
    minted: Instant,
}

/// Live grants, by capability hash only.
#[derive(Debug, Default)]
pub struct ToolJournalGrants {
    held: Mutex<HashMap<[u8; 32], Grant>>,
}

impl ToolJournalGrants {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Mint a capability for `conversation`. The returned plaintext is the caller's to put in
    /// the ticket record and nowhere else.
    pub fn mint(&self, conversation: ConversationId) -> String {
        self.mint_at(conversation, Instant::now())
    }

    fn mint_at(&self, conversation: ConversationId, now: Instant) -> String {
        use base64::Engine as _;
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("the system CSPRNG must be available to mint a grant");
        let capability = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        let mut held = self.lock();
        held.retain(|_, grant| now.saturating_duration_since(grant.minted) < GRANT_TTL);
        while held.len() >= MAX_GRANTS {
            let Some(oldest) = held
                .iter()
                .min_by_key(|(_, grant)| grant.minted)
                .map(|(hash, _)| *hash)
            else {
                break;
            };
            held.remove(&oldest);
        }
        held.insert(
            digest(&capability),
            Grant {
                conversation,
                minted: now,
            },
        );
        capability
    }

    /// The conversation a presented capability names, when live.
    #[must_use]
    pub fn resolve(&self, capability: &str) -> Option<ConversationId> {
        self.resolve_at(capability, Instant::now())
    }

    fn resolve_at(&self, capability: &str, now: Instant) -> Option<ConversationId> {
        if capability.len() != 43 {
            return None;
        }
        let presented = digest(capability);
        let mut held = self.lock();
        held.retain(|_, grant| now.saturating_duration_since(grant.minted) < GRANT_TTL);
        // No early exit: every live hash is compared, as pairing codes are.
        let mut found = None;
        for (hash, grant) in held.iter() {
            if constant_time_eq(hash, &presented) {
                found = Some(grant.conversation.clone());
            }
        }
        found
    }

    /// Revoke every grant for one conversation: it was forgotten.
    pub fn forget(&self, conversation: &ConversationId) {
        self.lock()
            .retain(|_, grant| &grant.conversation != conversation);
    }

    /// Revoke all grants: every conversation, or the store, was forgotten.
    pub fn forget_all(&self) {
        self.lock().clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<[u8; 32], Grant>> {
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn digest(capability: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(
        ring::digest::digest(&ring::digest::SHA256, capability.as_bytes()).as_ref(),
    );
    out
}

fn constant_time_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0_u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Argument names a journal may keep. An allowlist, so a tool that grows an argument keeps it
/// out until someone decides otherwise. `text` and `user_request` are the owner's words, already
/// in the transcript or the send record; `document_key` is an opaque session handle.
const KEPT_ARGUMENTS: &[&str] = &[
    "before",
    "cap",
    "channel_id",
    "channel_ids",
    "heading",
    "hours",
    "limit",
    "message_id",
    "message_ids",
    "per_channel_limit",
    "query",
    "reply_to",
    "since",
    "thread_id",
    "unread_only",
    "until",
];

fn kept_value(value: &Value) -> Option<Value> {
    match value {
        Value::String(text) => Some(Value::String(
            crate::pairing::redact_codes_in(text)
                .chars()
                .take(500)
                .collect(),
        )),
        Value::Number(_) | Value::Bool(_) => Some(value.clone()),
        Value::Array(items) => Some(Value::Array(
            items
                .iter()
                .take(64)
                .filter_map(|item| match item {
                    Value::String(text) => Some(Value::String(
                        crate::pairing::redact_codes_in(text)
                            .chars()
                            .take(128)
                            .collect(),
                    )),
                    Value::Number(_) => Some(item.clone()),
                    _ => None,
                })
                .collect(),
        )),
        _ => None,
    }
}

/// The journal entry for one `tools/call` and its result, or `None` when the request was not a
/// call to a known tool or the answer carried no text result. A protocol error (unknown tool,
/// forbidden scope) has no result and is not journalled; an error RESULT is, deadline included,
/// because that is what the model was handed.
#[must_use]
pub fn entry_for(
    request: &Value,
    result: Option<&Value>,
    known: impl Fn(&str) -> bool,
) -> Option<ToolJournalEntry> {
    if request.get("method").and_then(Value::as_str) != Some("tools/call") {
        return None;
    }
    let params = request.get("params")?;
    let tool = params.get("name").and_then(Value::as_str)?;
    if !known(tool) {
        return None;
    }
    let result = result?;
    let text = result
        .get("content")?
        .as_array()?
        .iter()
        .find(|part| part.get("type").and_then(Value::as_str) == Some("text"))?
        .get("text")?
        .as_str()?;
    let mut arguments = Map::new();
    if let Some(given) = params.get("arguments").and_then(Value::as_object) {
        for name in KEPT_ARGUMENTS {
            if let Some(value) = given.get(*name).and_then(kept_value) {
                arguments.insert((*name).to_owned(), value);
            }
        }
    }
    Some(
        ToolJournalEntry {
            tool: tool.to_owned(),
            arguments: Value::Object(arguments).to_string(),
            // Tool text is already fenced and neutralized where it quotes a channel; redact
            // again so nothing a tool composed itself can carry a pairing code to rest.
            result: crate::pairing::redact_codes_in(text),
            is_error: result
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            at_ms: now_ms(),
            result_cut: false,
            shown: Vec::new(),
        }
        .bounded(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn id(raw: &str) -> ConversationId {
        ConversationId::parse(raw).expect("id")
    }

    #[test]
    fn a_grant_resolves_only_its_own_capability_until_it_expires_or_is_forgotten() {
        let grants = ToolJournalGrants::new();
        let now = Instant::now();
        let cap = grants.mint_at(id("conv1"), now);
        assert_eq!(cap.len(), 43, "256 bits, base64url without padding");
        assert_eq!(grants.resolve_at(&cap, now), Some(id("conv1")));
        assert_eq!(grants.resolve_at(&"x".repeat(43), now), None);
        assert_eq!(grants.resolve_at("short", now), None);
        assert_eq!(grants.resolve_at(&cap, now + GRANT_TTL), None);

        let cap = grants.mint_at(id("conv1"), now);
        let other = grants.mint_at(id("conv2"), now);
        grants.forget(&id("conv1"));
        assert_eq!(grants.resolve_at(&cap, now), None, "forgotten is revoked");
        assert_eq!(grants.resolve_at(&other, now), Some(id("conv2")));
        grants.forget_all();
        assert_eq!(grants.resolve_at(&other, now), None);
    }

    #[test]
    fn the_grant_table_is_capped() {
        let grants = ToolJournalGrants::new();
        let now = Instant::now();
        let first = grants.mint_at(id("c0"), now);
        for n in 1..=MAX_GRANTS {
            grants.mint_at(id(&format!("c{n}")), now + Duration::from_millis(n as u64));
        }
        assert_eq!(grants.lock().len(), MAX_GRANTS);
        assert_eq!(grants.resolve_at(&first, now), None);
    }

    #[test]
    fn only_a_known_tools_text_result_is_journalled_with_allowlisted_arguments() {
        let request = json!({"method":"tools/call","params":{"name":"post_reply","arguments":{
            "channel_id":"42","text":"secret words","user_request":"send it",
            "document_key":"handle","reply_to":"7","surprise":true}}});
        let result =
            json!({"content":[{"type":"text","text":"SENT pair=abcDEF123 ok"}],"isError":false});
        let entry =
            entry_for(&request, Some(&result), |name| name == "post_reply").expect("journalled");
        assert_eq!(entry.arguments, r#"{"channel_id":"42","reply_to":"7"}"#);
        assert!(!entry.result.contains("abcDEF123"), "{}", entry.result);
        assert!(entry.shown.is_empty() && !entry.is_error);
        assert!(entry_for(&request, Some(&result), |_| false).is_none());
        assert!(
            entry_for(&request, None, |_| true).is_none(),
            "a protocol error"
        );
        let deadline =
            json!({"content":[{"type":"text","text":"not read in time"}],"isError":true});
        assert!(
            entry_for(&request, Some(&deadline), |_| true)
                .expect("an error result is what the model heard")
                .is_error
        );
    }

    #[test]
    fn the_tool_budget_keeps_the_newest_fenced_and_counts_the_rest() {
        let entry = |at_ms: i64, result: &str| ToolJournalEntry {
            tool: "search".to_owned(),
            arguments: "{}".to_owned(),
            result: format!("{} {result}", crate::untrusted::FENCE),
            is_error: false,
            at_ms,
            result_cut: false,
            shown: Vec::new(),
        };
        let entries = vec![entry(1, &"old ".repeat(100)), entry(2, "newest answer")];
        let block = crate::replay::tool_block(&entries, 300);
        assert_eq!((block.results, block.dropped, block.messages), (1, 1, 0));
        assert!(block.suffix.contains("STALE") && block.suffix.contains("newest answer"));
        assert!(block.suffix.contains("\n| "), "{}", block.suffix);
        assert_eq!(
            block.suffix.matches(crate::untrusted::FENCE).count(),
            2,
            "a result's own fence was not neutralized: {}",
            block.suffix
        );
        assert_eq!(crate::replay::tool_block(&[], 300).results, 0);
    }
}
