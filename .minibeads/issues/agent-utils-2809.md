---
title: 'chat-bridge-rename-strands-requests: a bound request addressed to an agent by its former name stays submitting with no bound, and no command can list, retire or re-target it'
status: open
priority: 1
issue_type: bug
assignee: cl-bridgeren
labels:
- agentctl
- chat
- bridge
created_at: 2026-12-05T00:12:00-05:00
updated_at: 2026-12-05T00:12:00-05:00
---

# Description

On 2026-12-04 a consumer team's chat bridge held two owner requests in phase `submitting`, with no reply, from that morning on. Both had been admitted in a thread bound to one of its lanes, under the lane's name from before an `agentctl rename`. Neither was ever typed into a pane, while 75 of the 77 requests to that agent were delivered. agentctl had no operator command for the case: `chat settle` settles only `delivery_uncertain` requests.

Cause, on main at ec9b2d859:
- `deliver_request_with` resolves the target from the request's stored `target_agent` (`record.agent_for`, `rs/agentctl/src/chat_runtime.rs`).
- `ManagedAgents::message_state` follows a rename alias only when the rename kept one (`--keep-alias`), and only while it is live. For the former name it fails with `unknown agent "OLD"`.
- The request then goes back to `submitting` with that error on every pass. It has no bound, no terminal state, and no notice beyond the generic owner alarm.
- `rename` itself reports that chat bindings naming the old name are not changed.

The automatic follow (stored name versus generation token) is #2744's part B. This issue covers what an operator and an observer need. An observer can list stranded requests read-only, on any bridge state. An operator can retire or re-target one with a durable note, without stopping the bridge and without any duplicate submit (owner rule 396).

# Design

**A. `agentctl chat stranded --bridge-state DIR [--older-than 30m] [--all] [--json]`: read-only, non-mutating by construction.**

How it reads:
- It never opens `BridgeState` (opening writes, and inspection refuses other state versions).
- It never uses `ManagedAgents` (its lock writes, and alias resolution prunes expired aliases).
- It takes no locks.
- It decodes request records as raw JSON, leniently, so state written by another build reads fine.
- It reads registry records, archive records, alias files and archived queues read-only. Live queue lookups are marked advisory.

What it lists, for each pending or submitting request (older than the bound unless `--all`):
- key, message number, thread, phase, age, and recorded target and token;
- resolution class: `same`, `renamed` (to NEW), `revived` (successor), `name-reused` (names both generations), `gone`, `ambiguous` or `untracked`;
- queue evidence, last error and an excerpt.

Exit status: 0 when nothing is stranded, 3 when something is, 1 when the state is unreadable, 2 on a usage error.

**A2. `agentctl chat retire KEY --reason R [--by B] [--wait D] [--force]` and `agentctl chat retarget KEY --to AGENT --reason R [--by B] [--wait D]`, applied by the running bridge.** `--reason` is mandatory for both.

Hand-off:
- If no bridge holds the runner lease, nothing is written ("bridge not running").
- Otherwise the CLI appends a request with a `deadline_millis` to `<state>/strand-requests.json` under `.state.lock` and wakes the bridge with an `operate` datagram.
- The bridge claims the request and applies it between two rounds, when no prompt is being typed (the repoint slot).
- The CLI waits until the deadline:
  - an unclaimed request is withdrawn ("nothing changed"; an older bridge ignores the datagram, so the message says the bridge may need upgrading);
  - a claimed one is reported as claimed.
- The default wait is `DEFAULT_STALL_RESTART_AFTER` plus 30 s, defined from that constant.
- A claim past the deadline is refused.
- A replay recognises its own effect by the marker `operator request N`.
- The final write is a compare-and-set under `.state.lock`, on the (phase, target_agent, target_token) seen at claim.

**Retire is safe for any drainer version by construction.**
- Without `--force`, it proceeds only when no copy of `chat-<key>` exists that a drainer could type: every live queue that could type it shows the item absent (the queue `cancel` outcome `Unknown`) or set aside into `cancelled/` (`SetAside`), and no archived pending copy exists that a revive carry could bring back. A queue tombstone is written first.
- In the tombstone-dependent states it refuses, and names the oldest drainer build that honours tombstones, 53bcc1a5e (2026-10-25). Those states are: `cancel` returns `Pending` because a drain holds the queue; the item is `Inflight`; an archived pending copy exists. `--force` proceeds anyway.
- `Processed` anywhere refuses.
- An incomplete rename or revive journal refuses.

**What retire writes, and what the owner sees.**
- The record gets main's valid pair: phase `delivery_uncertain` plus `settlement {as: abandoned, by, at_millis, reason}`. `delivery_error` records the evidence. No new record key, no new enum value.
- The owner is told in the request's thread, by a bridge reply with a fixed prefix, stored once (checked before storing):
  - "Not delivered: retired by B: R" when no copy could have been typed;
  - "May have been delivered; retired by B: R" otherwise (forced, or in-flight or failed evidence).

**Retarget** has no `--force`:
- Same generation (an exact token match, i.e. a rename): only the name is rewritten.
- A revived successor: needs evidence from the old generation's archived queue. An archived pending copy with the successor's queue empty refuses.
- Any other agent: the previous generation's queue must show the item absent, set aside or withdrawn.
- `gone`, `ambiguous` and `name-reused` refuse.
- It also refuses when the target queue already holds a tombstone for `chat-<key>`, or is the previous queue's own directory.
- It tombstones the previous queue before the move.

**Settled requests are final.** Delivery and the uncertain-resolution path never act on a request that has a settlement. main has no such check.

**Owner alarm.**
- A warning records the held keys in `<state>/strand-notices.json`, which is input to #2744's follow rule.
- The resolved line counts retirements by settlement time within the episode: "N delivered; M retired by an operator and NOT delivered" (or "may have been delivered"), instead of "being delivered again".

**Files.** New files only, at the state root: `strand-requests.json` and `strand-notices.json`.

# Acceptance Criteria

- `chat stranded`:
  - lists stranded requests with their resolution class on a fixture bridge state and registry;
  - leaves a write-protected fixture tree unchanged (paths, sizes, mtimes, content hashes);
  - its source contains none of the banned write or lock API paths;
  - it lists an older-format request record correctly.
- `chat retire` and `chat retarget`:
  - refuse without `--reason`;
  - write nothing when no bridge runs;
  - withdraw an unclaimed request at the deadline;
  - never claim a request past its deadline;
  - store no second owner reply on a replay;
  - refuse, through the compare-and-set, a request that changed after its claim.
- `chat retire`:
  - without `--force`, succeeds when no typable copy exists;
  - refuses each tombstone-dependent state, naming 53bcc1a5e, and refuses `Processed`;
  - with `--force`, the owner reply says "may have been delivered";
  - a copy that arrives after a retire is never drained;
  - the retired record carries no key outside main's request record and passes main's validation.
- `chat retarget` covers same-generation, revived with evidence, another agent (absent versus processed), the `gone`/`ambiguous` refusals and the leftover-tombstone refusal.
- A settled request is never typed again. Red on main.
- The owner alarm's resolved line distinguishes retired from delivered. Red on main.
- Every new test is red on main (for a new command: absent on main) and deterministic: injected clock, no sleeps, no wall-clock budgets.

# Notes

Filed at coordb's request (the liaison, 2026-12-05) from cl-bridgeren's design: three revisions and three cold reviews, with the liaison's rulings of 2026-12-04 and 2026-12-05.

The automatic follow is #2744's part B, reassigned to the same lane. Part B covers the resolver with revive evidence, binding follow, the stranded health finding and the coordinator notice. Order of work: the lister (A), then the operator commands (A2), then #2744's part B.

The consumer team retires its two stranded requests with `chat retire` once its bridge runs a build with A2. Its drainers already honour queue tombstones (since 53bcc1a5e).

Related: #2744, #917 (bound threads), #784 (`chat settle`), #677 (repoint hand-off), #1777 (rename aliases), #1413 (revive keeps queued prompts).
