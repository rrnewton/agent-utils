---
title: 'agentctl-chat-one-thread-per-agent: opening a new thread for an agent ends its other direct threads'
status: closed
priority: 1
issue_type: bug
assignee: mu-onethread
created_at: 2026-12-02T08:27:05-05:00
updated_at: 2026-12-02T08:27:05-05:00
---

# Description

Requested by the owner (owner thread 444 via the liaison 1473), owner priority. The chat bridge is the owner-facing transport, and today one agent can hold several live direct threads at once: both `!@NAME` (rs/agentctl/src/chat_runtime.rs, the `already` check admits a new binding whenever the message's own thread is unbound) and `chat open-thread` (BridgeState::open_bound_thread, same file) push a new active binding even when NAME already has one. The "already bound" check is per thread, not per agent, so two live threads route to one agent and neither thread learns that the other exists.

# Design

One active direct thread per agent, in the Rust edition only (the Python edition has no thread-binding path: no ThreadBinding, no `!@` handling, no `chat open-thread`):

- Opening a new binding for NAME (both paths: `!@NAME` and `chat open-thread`) ends NAME's other active bindings with ended_reason "replaced", in the same state-lock transaction that adds the new one. Within one admitted batch the last opener wins: a binding opened earlier in the same batch is itself ended when a later opener for the same agent arrives. The new binding is never in its own replaced set.
- The bridge posts in each ended thread: "This direct session with NAME ended because a new thread was started: <link to the new thread>", where the link is the new thread's permalink when a workspace is configured, else its thread id. The post intent is durable and exactly once per ended binding: reuse the existing BangPost record (bang-posts/<operation_id>.json, create-only write under the state lock, delete after send) with a deterministic operation id derived from the ended binding and the notice body, so a provider replay, or a restart between ending and posting, regenerates the same intent and never posts twice. No new persisted field or record: ended_reason is already an optional string an older reader keeps as an opaque ended reason.
- Later owner messages in a replaced thread are ordinary requests to the bridge's target, exactly as after `!end` (routing only matches active bindings); they are never dropped.
- `!end` (ended_reason "owner-end") and agent-stop auto-unbind ("agent-stopped") behaviour is unchanged.
- The user guide section (rs/agentctl/src/embedded_chat_userguide.md, "Owner commands"), the `!help` text, and the agentctl-chat skill change in the same commit as the code.

# Acceptance Criteria

- `!@NAME` with another active thread for NAME: the other binding ends "replaced" in the same transaction, the new binding is the agent's only active one, and the ended thread holds exactly one durable notice naming the new thread; red before the fix.
- `chat open-thread` for NAME behaves identically, including when the prior thread was opened by `!@NAME` and vice versa.
- A restart between ending and posting still delivers the notice exactly once (reopen the state, flush, flush again: one post, then none).
- Two openers for NAME in one batch: the last wins, one notice per ended binding (including the same-batch loser), and the winning binding is active and never ended by its own notice path.
- A later owner message in a replaced thread is admitted as an ordinary bridge-target request (no bound target), never dropped.
- `!end` and agent-stop tests stay green unchanged; tests use fakes and recorded timestamps only, no wall clock.

# Notes

Owner thread 444 via the liaison 1473; pre-assigned to mu-onethread. Reader skew: no new persisted field or record, so an older pinned bridge reads a "replaced" ending as an opaque ended_reason, keeps the binding ended, and posts a queued notice verbatim through its existing bang-post flush; new code on old state is unaffected, and there is no new barrier to removal.

Pre-existing window, unchanged by this fix and named here at the coordinator's request: `chat open-thread` publishes the root message before it takes the state lock (BridgeState::open_bound_thread). A crash between the publish and the locked save leaves the root message posted with no binding and no first request; a retry posts a second root. The orphaned thread is harmless (owner messages there route to the bridge's target as ordinary requests) and, with this fix, the agent's prior binding is untouched by the crashed attempt because no replacement has been recorded yet.

Tests live in the existing rs/agentctl/src/chat_runtime.rs test module (no new test file, so no validation manifest change). Focused suites first, then one gate; landing only on the coordinator's word.

[spacecraft-preview] Implementation divergence from the design above, recorded at review: the fix does add persisted fields, because `ended_reason` alone cannot regenerate a notice whose post file never landed (a crash between the binding save and its queueing, as on the `chat open-thread` path) — nothing would record which thread replaced it, and a later config change would mint a different body and operation id. `ThreadBinding` gains two optional fields, `replaced_by` and `replaced_notice_body`, both `serde(default, skip_serializing_if = "Option::is_none")`, set in the same locked save that ends the binding and cleared once the notice sends or is dropped as stale. There is no new record and no post-kind field: the notice is the existing `BangPost`, recognised by its one minted wording and then proved by operation id against its thread's newest binding. The reader-skew note above needs that correction: an older pinned bridge still reads a "replaced" ending as an opaque ended reason, keeps the binding ended, ignores the unknown keys, and posts a queued notice verbatim, and new code on old state is unaffected; but an older bridge that resaves `thread-bindings.json` (any bind, end, auto-unbind, or parent-notice mark) drops the two optional fields, so the regeneration source is lost with that resave. The loss is bounded to the notice: routing and the ended state stand, a notice file already queued still posts (new code proves it by root without the source), and only a notice whose file is lost or corrupt and whose source an older resave dropped cannot be regenerated.

Verified on main: replacement tests pass.
