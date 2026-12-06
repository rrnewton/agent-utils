---
title: 'agentctl-chat-bridge-authored-prefix: prefix every bridge-authored chat post with [agentctl]'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-05T03:27:00-05:00
updated_at: 2026-12-06T13:37:00-05:00
---

# Description

Owner-requested 2026-12-05: automated messages coming from the agent control layer should carry an identifying tag at the beginning, like `[agentctl]`, quoting the chat bridge's own notice "Bound to claude-provlead. Messages in this thread go to it; it replies here. Its parent has been told once." In the chat, a reader cannot tell a bridge-authored notice from an agent's words except where a notice happens to start with `[chat-bridge…]`; several bridge posts (binding notices, bang-command answers, approval prompts, the trace root) carry no tag at all.

Every message the chat bridge itself authors in the chat should start with `[agentctl] `: binding and unbinding notices, bang-command replies and owner-only refusals, owner alarms and their resolved lines, capture-miss and flood-guard warnings, approval prompts and outcomes, repoint notices, stale-composer notices, relay receipts posted as text, the trace daily root, watcher owner alarms posted through the bridge, and the retire reply arriving with #2809. Agent replies relayed through the bridge are the agent's own words and are not tagged. An operator `agentctl chat publish` of an explicit operator message is the operator's own text and is not tagged; only the bridge's own framing is.

Owner amendment 2026-12-05 1:33 PM ET (fast track, the owner's chat UI): "By the way I like these automated warnings but I want them to always have a WHO tag first [agentctl chat bridge] WARNING: Also it wouldn't be a bad idea for the message to be in italics to emphasize that it is coming from a different place (deterministic infra not agents)". The tag therefore becomes `[agentctl chat bridge] ` on every bridge-authored post, with a level after it (`NOTICE:`, `WARNING:` or `ERROR:`), the body in italics in chat with the tag outside the italics, and the same WHO tag (without italics) on the bridge's notices typed into agent panes, which read `[chat-bridge WARNING]` today. Pane and chat use one wording.

# Design

One shared, idempotent helper in `rs/agentctl/src/chat_runtime.rs`, beside the existing agent-reply labeller `outbound_text`: `bridge_post_text(level, body)` for chat posts and `bridge_pane_text(level, body)` for pane notices, over `pub(crate) const BRIDGE_TAG: &str = "[agentctl chat bridge] "` and a `BridgeLevel` of NOTICE, WARNING or ERROR. It returns a body that already carries the tag unchanged in level (so builder-plus-poster double application is safe), renames legacy `[chat-bridge…]` and interim `[agentctl]` leads (a restored alarm episode, a queued post from an older build), and leaves empty or whitespace-only bodies unchanged so tagging never makes a refused body valid. There is a single tag: `[chat-bridge WARNING]` renames to `[agentctl chat bridge] WARNING:`, never a double tag.

Levels map from the existing notice kinds: WARNING for alarm episode warnings, misroute quarantines, the capacity warning, the gap owner notice, capture-miss and flood-guard warnings, the stale-composer notice, refused approvals, retire delivery failures, and the agent-facing high-water and capture prompts; ERROR for the store-full pane alarm, the gap pane alarm, closure alarm lines, and watcher owner alarms; NOTICE for everything else (bang answers and refusals, binding notices except auto-unbind, repoint except refusal, receipts, approval requests and decisions, resolved lines, the trace root, the parent notice, held-reply and closure summaries, reminders).

Italics apply per line to prose only, with the tag outside them: list and heading markers stay with their content italic, code fences and their contents, table rows, quoted text, and lines holding an underscore outside a code span (a snake_case word, a link's underscored URL) stay plain, marked by the tag alone. `_…_` is the form Slack mrkdwn, Discord and Google Chat all render. Applying the helper twice changes nothing the second time.

Tag points are the posting choke points plus the builders the enumeration test drives: BangPost persistence and send (`admit_batch_scoped` save loop, `queue_bang_post`, `send_pending_bang_posts`, covering pre-upgrade queued files across the services-refresh restart), owner-alarm Notice builders (each carrying its level) and `post_alarm_notices` (covering a restored episode's saved warning in the resolved composite), capture-miss owner warnings and `post_owner_notices`, the approval poster, the repoint summary and channel notice, `notice_text` for the stale composer (so its byte budget counts the tag), the relay receipt send (operation id derived from the tagged body), the trace root, and the watcher owner-alarm publish. Pane notices rename at their builders: the parent notice, the gap pane alarm, high-water and capacity pane notices, closure summaries, the held-reply announcement, coordinator capture prompts, reply reminders and mid-turn reply notices. The retire lane's local `[agentctl] ` const (#2809) folds into the helper.

Excluded after review: agent replies (already labelled `[name] …` by the bridge, #2840's author line, including late, screen-table and missed-block warning lines inside them, whose own `[chat-bridge warning:` lead renames to the new tag), operator publish bodies (verbatim, ledger-compared), the `chat open-thread` root (the owner's own text), trace entries (agent transcript text), receipt and rejection reactions (emoji only), and CLI stdout or service logs. The bridge tag is multi-word inside its brackets and an agent name is one token, so a bridge notice and an agent reply never read alike, including for an agent named `agentctl`. No stranded or settle post site exists on main; the stranded-message owner texts are the misroute quarantines and capture-miss warnings above.

The outbound cap is respected by tagging before validation at every poster and counting the 11-byte prefix inside budgeted constructions (stale-composer notice budget, trace post budget); no bridge-authored site builds a body to exactly the provider cap today.

A read-only site inventory on main (every wire call site of the reply and root-message transports, classified tagged or excluded with file and line) and the full test plan were prepared before this file.

# Acceptance Criteria

- A test enumerates every bridge-authored post site (bang and binding notices, alarms and resolved lines, capture-miss and flood-guard warnings, approvals, repoint, stale composer, relay receipt, trace root, watcher owner alarm, retire reply) and asserts each wire body starts with `[agentctl chat bridge] ` and its level exactly once, with no `[chat-bridge` tag left; it is red on main before the change. Builder tests cover the pane notices' renamed tags.
- An italics round-trip test covers multi-line bodies, inline code, links and existing underscores, and the plain fallbacks (code fences, tables, quoted text); a no-double-prefix test covers the helper directly and a pre-upgrade queued bang post flushed after restart.
- Negative tests show agent replies, operator publish bodies, the open-thread root and trace entries byte-identical to today.
- Existing exact-text tests and owner-facing documentation examples are updated to the tagged forms; agent-facing texts are unchanged.
- Focused agentctl test suites, clippy and formatting pass; the change goes live at the next services refresh.

# Notes

Owner-requested (P1); amended 2026-12-05 to the owner's `[agentctl chat bridge]` wording with italics, quoted in the Description. Coordinate with #2809 (retire v1): its owner thread reply uses `bridge_post_text` at WARNING level, replacing its local tag const. Coordinate with #2840 (bridge author line on agent replies): replies carry `[agent-name] `, bridge notices carry `[agentctl chat bridge] LEVEL:` in italics, and the two formats stay distinct. Helper name and module were reported to the coordinator as soon as they were picked, per the brief.
