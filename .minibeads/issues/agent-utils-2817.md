---
title: 'agentctl-chat-bridge-authored-prefix: prefix every bridge-authored chat post with [agentctl]'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-05T03:27:00-05:00
updated_at: 2026-12-05T03:27:00-05:00
---

# Description

Owner-requested 2026-12-05: automated messages coming from the agent control layer should carry an identifying tag at the beginning, like `[agentctl]`, quoting the chat bridge's own notice "Bound to claude-provlead. Messages in this thread go to it; it replies here. Its parent has been told once." In the chat, a reader cannot tell a bridge-authored notice from an agent's words except where a notice happens to start with `[chat-bridge…]`; several bridge posts (binding notices, bang-command answers, approval prompts, the trace root) carry no tag at all.

Every message the chat bridge itself authors in the chat should start with `[agentctl] `: binding and unbinding notices, bang-command replies and owner-only refusals, owner alarms and their resolved lines, capture-miss and flood-guard warnings, approval prompts and outcomes, repoint notices, stale-composer notices, relay receipts posted as text, the trace daily root, watcher owner alarms posted through the bridge, and the retire reply arriving with #2809. Agent replies relayed through the bridge are the agent's own words and are not tagged. An operator `agentctl chat publish` of an explicit operator message is the operator's own text and is not tagged; only the bridge's own framing is.

# Design

One shared, idempotent helper in `rs/agentctl/src/chat_runtime.rs`, beside the existing agent-reply labeller `outbound_text`: `pub(crate) fn bridge_post_text(body: &str) -> String` with `pub(crate) const BRIDGE_POST_PREFIX: &str = "[agentctl] "`. It returns a body that already starts with the prefix unchanged (so builder-plus-poster double application is safe), normalises a bare `[agentctl]` start to carry the space, and leaves empty or whitespace-only bodies unchanged so tagging never makes a refused body valid. Existing `[chat-bridge…]` severity tags stay as the second tag (`[agentctl] [chat-bridge WARNING] …`).

Tag points are the posting choke points plus the builders the enumeration test drives: BangPost persistence and send (`admit_batch_scoped` save loop, `queue_bang_post`, `send_pending_bang_posts`, covering pre-upgrade queued files across the services-refresh restart), owner-alarm Notice builders and `post_alarm_notices` (covering a restored episode's saved warning in the resolved composite), capture-miss owner warnings and `post_owner_notices`, the approval poster, the repoint channel notice (the summary's log and JSON forms stay untagged), `notice_text` for the stale composer (so its byte budget counts the prefix), the relay receipt send (operation id derived from the tagged body), the trace root format site, and the watcher owner-alarm publish. The retire lane's local `[agentctl] ` const (#2809) folds into the helper.

Excluded after review: agent replies (already labelled `[label] …`, including late, screen-table and missed-block warning lines inside them), operator publish bodies (verbatim, ledger-compared), the `chat open-thread` root (the owner's own text), trace entries (agent transcript text), agent-facing queued notices (already `[chat-bridge…]`-tagged prompts, not chat posts), receipt and rejection reactions (emoji only), and CLI stdout or service logs. No stranded or settle post site exists on main; the stranded-message owner texts are the misroute quarantines and capture-miss warnings above.

The outbound cap is respected by tagging before validation at every poster and counting the 11-byte prefix inside budgeted constructions (stale-composer notice budget, trace post budget); no bridge-authored site builds a body to exactly the provider cap today.

A read-only site inventory on main (every wire call site of the reply and root-message transports, classified tagged or excluded with file and line) and the full test plan were prepared before this file.

# Acceptance Criteria

- A test enumerates every bridge-authored post site (bang and binding notices, alarms and resolved lines, capture-miss and flood-guard warnings, approvals, repoint, stale composer, relay receipt, trace root, watcher owner alarm, retire reply) and asserts each wire body starts with `[agentctl] ` exactly once; it is red on main before the change.
- A no-double-prefix test covers the helper directly and a pre-upgrade queued bang post flushed after restart.
- Negative tests show agent replies, operator publish bodies, the open-thread root and trace entries byte-identical to today.
- Existing exact-text tests and owner-facing documentation examples are updated to the tagged forms; agent-facing texts are unchanged.
- Focused agentctl test suites, clippy and formatting pass; the change goes live at the next services refresh.

# Notes

Owner-requested (P1). Coordinate with #2809 (retire v1): its owner thread reply uses `bridge_post_text`, replacing its local tag const. Helper name and module were reported to the coordinator as soon as they were picked, per the brief.
