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
updated_at: 2026-12-05T13:00:00-05:00
---

# Description

On 2026-12-04 a consumer team's chat bridge held two owner requests in phase `submitting`, with no reply, from that morning on. Both had been admitted in a thread bound to one of its lanes, under the lane's name from before an `agentctl rename`. Neither was ever typed into a pane, while 75 of the 77 requests to that agent were delivered. agentctl had no operator command for the case: `chat settle` settles only `delivery_uncertain` requests.

Cause, on main at ec9b2d859:
- `deliver_request_with` resolves the target from the request's stored `target_agent` (`record.agent_for`, `rs/agentctl/src/chat_runtime.rs`).
- `ManagedAgents::message_state` follows a rename alias only when the rename kept one (`--keep-alias`), and only while it is live. For the former name it fails with `unknown agent "OLD"`.
- The request then goes back to `submitting` with that error on every pass. It has no bound, no terminal state, and no notice beyond the generic owner alarm.
- `rename` itself reports that chat bindings naming the old name are not changed.

The automatic follow (stored name versus generation token) is #2744's part B. This issue covers what an operator and an observer need. An observer can list stranded requests read-only, on any bridge state. An operator can retire one with a durable note, never typing it and without any duplicate submit, as the owner requires of every chat path. Retire v1 runs while the bridge is stopped; a later step (A2) lets the running bridge apply a retirement or a re-target.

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

**Retire v1. `agentctl chat retire KEY --reason R [--by B] [--force]`, run while the bridge is stopped** (the liaison's ruling of 2026-12-05, reversing the service-applied design for this first step). `--reason` is mandatory.

- It takes the bridge's runner lease and holds it throughout, so it refuses while a `chat run` holds the lease; no delivery pass runs between its checks and its write. The bridge's owner stops the bridge, retires, and starts it again; the normal start admits whatever arrived meanwhile.
- Queues looked at: every registered queue that could still type `chat-<key>`:
  - the agent the request resolves to by its generation token (as `chat stranded` classifies it: same, renamed, revived successor, or every candidate when ambiguous);
  - the agent the recorded name, or a live alias of it, reaches now, since a bridge delivers by the recorded name;
  - read only: the archived queues of the recorded generation and its revive chain.
- It reads every one of them before writing anything. Each of these refusals changes nothing:
  - `Processed` anywhere;
  - without `--force`, a state only a tombstone could keep from typing: an item in flight, an archived pending copy a revive may still carry, a queue it cannot read, a headless or agentcloud target (whose input it does not read; `--force` writes no tombstone there), or no queue to read in a `--registry` the state does not live under;
  - an incomplete rename, revive or restart journal, a missing `--registry`, or a state under another registry's `bridges/`;
  - an owner notice that could not be stored: replies closed, or a `--reason` the reply checks refuse.
- Only then does it write a queue tombstone in each readable queue, setting a waiting copy aside. Drainers honour tombstones since 53bcc1a5e (2026-10-25).
- Races after the reads (the liaison's ruling of 2026-12-05): a drain that takes a queue between the read and the tombstone makes the retirement go ahead as "may have been delivered". A registry or request change refuses, lists what was written and says it stays, and marks the request `delivery_uncertain` at once with the bridge's report to the owner stored, so the owner is told when the bridge starts rather than after the uncertain bound.
- The write is a compare-and-set under `.state.lock` on (phase, settlement, target_agent, target_token). The record gets main's valid pair: phase `delivery_uncertain` plus `settlement {as: abandoned, by, at_millis, reason}`, the evidence in `delivery_error`, and `uncertain_reported_at_millis`, so a bridge without the settled check never resolves it again. No new record key, no new enum value.
- The owner is told once in the request's thread, by a stored bridge reply opening "[agentctl] Not delivered: ..." or "[agentctl] May have been delivered: ..." (forced, or failed or in-flight evidence). A rerun only completes a missing reply.
- Exit status: 0 retired (the owner told, or outbound chat off), 75 retired but the notice could not be stored (run it again), 1 refused or failed.

**Settled requests are final.** Delivery never acts on a request that has a settlement. main has no such check.

**A2, still to do: the running bridge applies a retirement or a re-target.**
- `chat retire ... --wait D` and `agentctl chat retarget KEY --to AGENT --reason R [--by B] [--wait D]` hand the operation to the running bridge: an entry with a `deadline_millis` in `<state>/strand-requests.json` under `.state.lock`, an `operate` datagram, a claim between rounds, withdrawal of an unclaimed entry at the deadline, no claim past it, and a compare-and-set on what the claim saw. The default wait is `DEFAULT_STALL_RESTART_AFTER` plus 30 s.
- **Retarget** has no `--force`. Same generation (a rename): only the name is rewritten. A revived successor needs evidence from the old generation's archived queue. Another agent: the previous generation's queue must show the item absent, set aside or withdrawn. `gone`, `ambiguous` and `name-reused` refuse, as do a leftover tombstone for `chat-<key>` in the target queue and a target that is the previous queue's own directory. It tombstones the previous queue before the move.
- **Owner alarm.** A warning records the held keys in `<state>/strand-notices.json`, input to #2744's follow rule. The resolved line counts retirements by settlement time within the episode: "N delivered; M retired by an operator and NOT delivered" (or "may have been delivered"), instead of "being delivered again".
- New files only, at the state root: `strand-requests.json` and `strand-notices.json`.

# Acceptance Criteria

- `chat stranded`:
  - lists stranded requests with their resolution class on a fixture bridge state and registry;
  - leaves a write-protected fixture tree unchanged (paths, sizes, mtimes, content hashes);
  - its source contains none of the banned write or lock API paths;
  - it lists an older-format request record correctly.
- `chat retire` (v1):
  - refuses without `--reason`, and refuses while the bridge holds its runner lease, writing nothing;
  - without `--force`, succeeds when no typable copy exists, and sets aside a waiting copy, including one queued for a reused name after a rename;
  - refuses `Processed` and each state only a tombstone could keep from typing, naming 53bcc1a5e, with nothing written to any queue;
  - with `--force`, the owner reply says "may have been delivered", and a headless target gets no tombstone;
  - a copy that arrives after a retire is never drained;
  - stores no second owner reply on a rerun;
  - a drain race finishes as "may have been delivered"; a rename race and a changed request refuse, say what stays, and mark the request uncertain at once with the owner's report stored;
  - refuses with nothing changed when the owner's notice could not be stored, and exits 75 when it could not be stored after the write;
  - changes no other request, no other queue item and no other agent's queue;
  - the retired record carries no key outside main's request record and passes main's validation.
- A settled request is never typed again. Red on main.
- A2: `chat retire --wait` and `chat retarget` write nothing when no bridge runs, withdraw an unclaimed entry at the deadline, never claim past it, refuse through the compare-and-set a request that changed after its claim, and cover same-generation, revived with evidence, another agent (absent versus processed), the `gone`/`ambiguous` refusals and the leftover-tombstone refusal; the owner alarm's resolved line distinguishes retired from delivered (red on main).
- Every new test is red on main (for a new command: absent on main) and deterministic: injected clock, no sleeps, no wall-clock budgets.

# Notes

Filed at the coordinator's request (the liaison, 2026-12-05) from the assigned lane's design: three revisions and three cold reviews, with the liaison's rulings of 2026-12-04 and 2026-12-05.

The automatic follow is #2744's part B, reassigned to the same lane. Part B covers the resolver with revive evidence, binding follow, the stranded health finding and the coordinator notice. Order of work: the lister (A, landed), retire v1 while the bridge is stopped (the liaison's ruling of 2026-12-05), the service-applied retire and retarget (A2), then #2744's part B.

The consumer team can retire its two stranded requests with `chat retire` once it runs a build with retire v1: its bridge's owner stops the bridge for the retirement. Its drainers already honour queue tombstones (since 53bcc1a5e).

Related: #2744, #917 (bound threads), #784 (`chat settle`), #677 (repoint hand-off), #1777 (rename aliases), #1413 (revive keeps queued prompts).
