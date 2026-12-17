---
title: 'vibe-talk-thread-card-bound-agent: thread cards say which agent a thread is bound to and whether that binding is still live'
status: open
priority: 1
issue_type: feature
assignee: mu-cardbind
labels:
- vibe-talk
- agentctl
- chat
created_at: 2026-12-05T02:28:00-05:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

Requested by the owner (2:02-2:03 AM ET on 12-05, "ship this asap"). To learn whether a long thread is pinned to a sub-agent, the owner must scroll to its first message and load old messages to find a leading `!@NAME` word. The thread card in the Threads view shows "4m … 118 replies · 78 unread" and nothing about the binding. The owner asked for the binding metadata integrated into the viewer: when new messages are sent in a thread, the metadata should say which agent they are from, and vibe-talk should know whether a bound thread is still bound to its agent or has been disconnected, shown right on the thread card — on the bottom line, left of "N replies": `@agentname` when the binding is live, the same text grey and struck through when it is no longer connected (for example a later thread was bound to that agent).

The binding truth already exists: the chat bridge records every binding in `thread-bindings.json` (`rs/agentctl/src/chat_runtime/bang.rs`, `ThreadBinding`: agent name and token, state `active`/`ended`, ended reason), and vibe-talk already parses the root's `!@NAME` for thread pins (`bang_agent_of` in `vibe-talk/src/threads.rs`, `bangAgent` in the page). What is missing is any path for the bridge's live/ended/superseded state to reach the card. Vibe-talk must display bridge-published state only; it must not re-implement binding logic, and it must not spend Slack reads to learn it.

# Design

Split into three parts for the owner's fast track (design rev 6, cold-reviewed d1-d5, liaison-approved 1889/1892/1904). Vibe-talk displays bridge-published state only and never re-implements binding logic; no part spends a new Slack read.

**Part A — page + server marker from cached roots (ships first).** The server joins a `binding {agent, state, ended_reason?, superseded_by?, source}` field onto `ThreadSummary` (always serialized, null for none) and the root's `MessageThread` (double-option: absent = not computed, null = computed none) in the existing serve-time facts pass. A pin is a human-authored top-level root whose first word is `!@NAME` with a valid, non-reserved agent name. The newest pin per agent in the channel is `pinned`; an older pin for the same agent is `superseded`. A plain `@name` in A means "pinned at start", never "live" (title: "Pinned to @name when this thread started; live status comes later"; muted colour, liaison 1892 — ink is reserved for bridge-confirmed live in C). The pin lookup stays bounded: no read when the page has no pins, else one newest-first cache scan capped at 2,000 rows examined; a superseder in the unseen gap leaves the card muted pinned (stale, never falsely live). The envelope carries `newest_pins` so the page strikes held cards in the answer that brings the new root. Provider-supplied `binding` is stripped at ingest and set only by the facts pass. The page derives the binding by key presence in `threadChoice` and draws one marker span left of the replies chip on all three card surfaces (side cards, one-column thread list, open-thread header card): pinned `@agentname` muted; superseded muted + line-through; live (C) ink; ended (C) muted + line-through; unconfirmed (C) `@agentname?` muted; none no marker. The marker never adds a line or moves the chip (contained foot on the list card, nowrap facts on side cards, own flexible header column), state sentences live only in title/aria, and search finds the card by `@agent`. UI rules R5-R7, R10-R12, R15-R17 govern. The thread-pin default changes only by the reserved-name correction (a reserved `!@name` could never bind, so it no longer pins by default).

**Part B — agentctl stamps.** The bridge stamps its posts with Slack message metadata: `binding {agent, state: active|ended|opening|none, reason?, superseded_by?, opened, opened_at}` (binding identity for order-independent merge) plus `from_agent` on agent replies. Stamps are built at send time from the newest binding record (bind ack, `!end`, auto-unbind, #2713 replaced, `chat unbind` all stamp by construction; a refused `!@x` stamps `none`); `chat open-thread` roots stamp `opening`, never `active`. One shared metadata-downgrade helper covers replies, bang posts and roots (deterministic plain-retry id), and the chat-event push record carries the exact metadata sent. The generation token is never stamped; stamps sit far inside the shim's 4,096-byte outbound metadata cap.

**Part C — vibe-talk ingest, store, join.** Stamps parse at ingest (reads already send `include_all_metadata=true`; pushed copies parse through the chat-event metadata key), persist as the newest per-thread observation (identity merge: ended beats active for one binding, later bindings win), and join over A's root inference: active → live, ended → ended/superseded, opening → unconfirmed, none → no marker. Stamps count only from trusted bridge senders. No new upstream reads: stamps ride reads and pushes already made, the join reads cache only.

Coordination: #2713's replaced notices stamp `superseded_by` through the shared send-time builder (B lands after #2713 or rebased onto it; A ships without waiting). #2744 part B's rename-follow and definitive endings stamp through the same builder; every binding change either posts or is re-stamped by the next bridge post. #2809's retire reply stamps through the reply path. #2810's revive notices must stamp like every other ending or follow (see Notes).

# Acceptance Criteria

Part A:

- Server (cargo test on the real router with `tests/slack_fake`, the page's exact requests): older + newer `!@` root in one answer → older superseded, newer pinned; newer root only in cache (absent from the answer) still supersedes; newer root only in the answer counts; unanswered newer root counts; same-millisecond tie by numeric id; deleted newer root un-strikes; Done newer root still strikes; bot-authored or reserved `!@` never pins; plain root → summary `null` serialized, facts-path root explicit null, off-facts copy omits the key; delta bringing a new root carries `newest_pins`; a page with no pins makes no pin read and a page with pins examines at most 2,000 rows (cap-hit stays muted pinned); a bridge summary carrying `binding: live` serves without it; provider call set unchanged (no added `conversations.replies`); contract validators regenerated and checked. Each test red on main first.
- Page (node tests): derivation by key presence (summary null beats a held mirror; absent falls through); title/aria sentences per state (pinned never says live; no state sentence in `threadLabel`); marker placement and writers on all three surfaces; clicking the marker lights the card, title toggles exactly once, chip opens with lit unchanged; delta flip strikes the held card in place (same row node), other-channel `newest_pins` strikes nothing, NaN start strikes nothing, live copy without the key keeps the marker, facts null clears it; search by `@agent`; `page_build` green after ids regeneration.
- Evidence A: Discuss-enabled screenshot scene (in-scene posts through the real post route, shared seed untouched, full shard walk without `--only`): light/dark × phone/desktop × keyboard open/closed, pinned/superseded/none (+ truncated, reserved-none) on all three surfaces; per-shot assertions — marker text right edge within gap + 1px of chip/count (Range-measured), no overlap with age/title, chip line and card height identical across states (short and long titles; header count within two lines at 360px/150%), chip unmoved ≤0.5px, no error banner. R17 cannot-judge set stated; advisory design review recorded. Focused suites green, then one owner-priority gate on the coordinator's GO; landing only on the coordinator's word.

Parts B and C (after A):

- Bridge: send-time stamps (ack active, `!end`/auto-unbind/replaced/`chat unbind` ended with reason and `superseded_by`, refused `!@x` none, in-thread bind active); bound reply stamps active + `from_agent` (reply-to preserved), unbound reply `from_agent` only, top-level fallback drops `binding`; open-thread root stamps `opening`; shared downgrade posts plain on metadata refusal for replies, bang posts and roots with the next queued post still going out and a restart-safe deterministic plain id; chat-event record carries the exact metadata sent. Each test red on main first.
- Server C: stamp parsing refuses oversize, bad version, reserved/bad agent, unknown state, missing identity, untrusted authors; identity merge (replayed active after ended stays ended, opening alone unconfirmed, rebind wins, none suppresses the root pin); carrier survives cache round-trip and copy merges; channel erase removes observations; join overrides A inference both ways; a pushed ended stamp flips the card with zero provider calls; real-router five-state evidence with the screenshot matrix completed (live/ended/unconfirmed stills, live→ended flip stillness). No test touches a live server.

# Notes

Owner request 2:02-2:03 AM ET 12-05 via coordb; the number was pre-assigned. Motivation: at 1:56-1:58 AM ET on 12-05, the owner's walk up the long thread to find the root's `!@` pin used up the Slack `conversations.replies` rate bucket. app.log shows "a step back's walk of older history ended … refusals=4 outcome=chat_error" (86 s); then the page's cache-first re-read failed, because the server refused `conversations.replies` while that bucket was known to be empty. The owner saw "Refresh failed". So the card marker saves both the scroll and the owner's Slack quota — which is why "no new Slack reads" is a requirement, not a preference: a marker bought with replies reads would spend the bucket it exists to save.

Related: #2713 agentctl-chat-one-thread-per-agent (replaced endings and their notices), #2744 agentctl-chat-binding-follows-token-not-name (rename-follow and revive endings), #2809 chat-bridge-rename-strands-requests (operator retire/retarget), #917 chat-bang-commands (bindings), #1550 thread-list-pins (the root parse and pin default this reuses). #2810 (binding survives revive) had no issue file on main when this was designed; under either of its outcomes the bridge's revive/follow notice must carry the stamp (active under the successor's name if the binding survives, ended with reason `agent-revived` if it ends) — vibe-talk displays the stamp and decides no revive policy. Known limits: if the bridge never runs again after an agent stops, no ending stamp is posted and the card keeps the last stamp until the bridge next passes; the bridge is the only writer that can end a binding. A renamed agent's card shows its old name until #2744 part B / #2809 settle rename behaviour (A: pinned under the old name; C: live under it until the follow notice stamps the new name). In A, a refused `!@x` shows plain `@x` and can strike the older thread until B's `none` stamp lands with C; supersessions by `chat open-thread` or an in-thread `!@` are invisible until C. The unconfirmed `@name?` look (C, for an `opening` stamp) is a deliberate addition beyond the owner's two looks. Per-message display of `from_agent` on message rows is a follow-up; the stamp is carried now so it needs no second bridge change. Design history: rev 6 (cold review d1, delta d2, follow-ups d3-d5), liaison approvals 1889 (split A), 1892 (muted pinned), 1904 (code word).

## Update (2026-12-17 reconciliation)

Part A shipped and is current: thread cards name the pinned agent and strike
it when a newer thread took the pin, with no new Slack reads
(`vibe-talk/tests/thread_binding.rs`). One deviation stands on purpose —
`ThreadSummary.binding` is omitted rather than serialized as null
(`585731fc08`), so older summaries decode and the page falls back to the
root record. The full screenshot matrix, R17 set, and design review were
never recorded.

Parts B and C no longer describe the plan. The bridge doesn't stamp Slack
metadata; it publishes `binding-health.json` (#3056 chat-binding-health,
landed in `e8bb5768a2`), and authorship rides chat events (#3060
chat-authorship-events, agentctl half in `81a16a7927`). What remains, in
order: #3057 vibe-talk-binding-health, which is the owner-visible half and
hasn't started — vibe-talk reads no binding health today, so a card still
can't tell live from disconnected; #3060's vibe-talk slices (stamp store,
wake consumer, display) for `from_agent`; and two gaps neither successor
names, namely suppressing a refused `!@x` pin and deciding whether the
unconfirmed `@name?` look still earns its place. Live, ended, and
unconfirmed markers don't exist on the card yet.
