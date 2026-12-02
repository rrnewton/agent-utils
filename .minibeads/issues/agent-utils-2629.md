---
title: 'chat-reply-carries-reply-to: every chat reply post carries reply-to = the message it answers'
status: closed
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-11-30T22:00:00-05:00
updated_at: 2026-12-02T17:00:00-05:00
closed_at: 2026-12-02T17:00:00-05:00
---

# Description

[watermelon-full-preview] Owner, 2026-11-30: replies are not linked back to the messages they answer, and the agent often does not say what it is replying to, especially with a dozen topics juggled in one thread. Give the message id instead of only the thread id, so vibe-talk can draw the direct back-arrow to the answered message irrespective of whether the chat back end supports a reply-to concept (the page half is #2630 chat-reply-page-arrow).

# Design

Contract (Step 0 approved): every `agentctl chat reply N` post carries Slack message metadata `{"event_type": "vibe_talk_op_key", "event_payload": {"reply_to": "<ID>"}}`, where `<ID>` is request N's message id converted to the snowflake-shaped `MessageId` vibe-talk keys rows by (`message_id_from_ts` in `vibe-talk/src/slack/ids.rs`): extract the bare `ts` from the stored provider-qualified `<channel>/messages/<ts>`, then encode `((ms - 1420070400000) << 22) | (micros % 1000)`. Sending the qualified form or the bare `ts` verbatim matches no row. `chat publish` gets an optional `--reply-to <message id>` with the same conversion. Reply posts carry no metadata today, so there is no collision with `agentctl_trace` (trace posts only); transcript classing is unchanged. Discord needs no metadata (native reply). The `ts` to `MessageId` vectors are pinned by a test on each side (ids.rs and agentctl), each naming the other, so formula drift reds. Full contract and test plan in the lane's Step 0 note to the coordinator, 2026-11-30.

# Acceptance Criteria

- A reply send for a request whose stored message id is qualified emits metadata `vibe_talk_op_key` with `reply_to` equal to the encoded `MessageId` (vectors: ts `1700000000.000100` gives `1174109840998400100`; ts `1794772223.198289` gives `1571613355846664481`).
- A target with no readable Slack `ts` sends with no `metadata` field at all, and a reply is never failed over reply-to.
- The outbound shim accepts the metadata (exactly `{event_type, event_payload}`, compact JSON at most 4096 bytes); an oversize or wrong-shape variant is refused.
- A Slack message carrying that metadata reads back with the target as its reply parent, no operation key, and no transcript class, exactly as an unmarked reply classes today.
- `chat publish --reply-to <message id>` posts with the same metadata; a plain publish is unchanged.
- Tests run on a scratch bridge (fake provider, outbound stub), never posting as the owner.

# Notes

Prior work: #204 reply-arrow (closed), #465 replication-c6-op-key-marker (closed), #658 chat-bridge-permalinks (open), #1705 chat-permalink-qualified-ids (open), #2035 agent-teams-service-reply-to (open; different name, no collision). Deferred header idea filed as #2631 chat-reply-slack-header.

[watermelon-full-preview] 2026-11-30: during #2629 validation, `chat_service::tests::the_owner_loop_queues_a_headless_coordinators_requests_without_herdr` failed once in a full `cargo test -p agentctl --lib` run (3157 passed) and passed solo in 0.58s; untouched by this change (same family as #2563). Recorded here so a later red on it is not read as a #2629 regression.

[watermelon-full-preview] 2026-12-02: landed on main as 58d8f43b0 (gated tree from 9cd5cf62f, owner-priority gate PASS, 280 steps). The relay half goes live after the bridge refresh; the vibe-talk half goes live after the next vibe-talk deploy, which waits for the owner cert. Status stays open until the liaison verifies it live.

## Resolution

2026-12-02: closed. Landed on main as e6d2a6f6a through 58d8f43b0 (gated tree from 9cd5cf62f). The relay half went live earlier, with the bridge refresh on the morning of 2026-12-02; the vibe-talk half is live on the team's vibe-talk instance since 4:56 PM ET 2026-12-02 (release d1bcbd04, deploy acf78340 -> d1bcbd04; liaison verified).
