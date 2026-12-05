---
title: 'agentctl-chat-binding-follows-token-not-name: a bound thread keeps pointing at a stopped agent name when its successor carries the old token, so owner requests stall un-typed with no visible notice'
status: open
priority: 1
issue_type: bug
assignee: cl-bridgeren
labels:
- agentctl
- chat
created_at: 2026-12-03T08:18:29-05:00
updated_at: 2026-12-05T00:12:00-05:00
---

# Description

A chat bridge thread bound to an agent (the bound agent) was left pointing at that agent's name after the agent stopped at the end of its role and a successor agent started in its place. The successor carries the bound agent's token among its former tokens (revive and succeed keep former tokens), so the bridge's liveness check still treats the binding as alive, while delivery still targets the stored agent name, which no longer exists. Owner requests admitted into the bound thread in that state sit as "not typed (submitting): unknown agent" for the bound name: the owner sees the first reaction but never the follow-up, and no visible notice is posted in the thread. At least one further request in the same state has sat in an uncertain-delivery state for many hours. This contradicts the userguide promise that "a binding also ends on its own when the agent stops, is replaced, or vanishes." The failure is owner-facing delivery loss: a request the owner believes was delivered was never typed anywhere and nobody was told.

# Design

- Confirm the cause from the code and a fixture before fixing: the binding liveness check resolves the bound agent by name and otherwise by token among current and former tokens of registry records and treats the binding as alive when that record is running, while request delivery targets the binding's stored agent name. List every place a bound thread's request is resolved to an agent and delivered, in both the Rust and the Python editions where the same logic exists.
- When a binding resolves by token to a running record whose name differs from the stored name, make delivery and the liveness check agree. Either deliver to the resolved record and update the binding's stored name with one notice in the thread, or end the binding with the notice; pick one, justify it in the change, and keep genuine rename-follow (the reason the token lookup exists) working.
- An owner request in a bound thread must never sit un-typed without a visible notice. If delivery to the bound agent fails for a reason that will not fix itself (unknown agent, stopped agent), end the binding and route the request to the bridge target (the coordinator) with a notice in the thread, or post a visible failure notice in the thread. No silent stall remains: nothing stays in a submitting state past one bridge pass without delivery or a visible notice.
- Add a coordinator-side command to end a binding (for example `agentctl chat unbind --bridge-state DIR THREAD_ID`) that is durable (it updates the persisted binding state) and posts the same end-of-binding notice, so nobody hand-edits the persisted thread-bindings file.
- Mirror the fix in the Python edition (`py/agentctl`) if it carries the same binding-resolution logic.

# Acceptance Criteria

- Fixture tests (fixture registry and bridge state, no live chat service) cover: the successor-holds-old-token incident case; rename-follow still delivering after a genuine rename; a stopped agent with no successor ending its binding; an owner request in a binding whose agent is gone being typed to the coordinator or producing a visible notice, asserting the notice text and that nothing remains in a submitting state past one pass; and the coordinator-side unbind command ending a binding durably with its notice.
- No test relies on a wall-clock budget; waits are on conditions or events.
- The delivery-path list, the cause verdict (confirmed or refuted, with the fixture as evidence), and the chosen follow-or-end behaviour with its justification are reported with the change.
- Focused agentctl tests, formatting and lint checks, and the package-contract test pass on the change; no real token values or chat-service identifiers appear in fixtures or code (fixtures use fakes).

# Notes

Incident sighting 2026-12-03 (morning, ET): two bound threads on a live bridge, six owner requests admitted over roughly half an hour sat un-typed against a stopped bound name while its running successor held the old token as a former token; the owner saw the first reaction and no follow-up. Agent and thread identifiers from the sighting are deliberately not recorded here; neutral labels (bound agent, successor) describe the roles. Related: the userguide's binding-lifetime promise for the chat bridge.

2026-12-04 status (cl-flaketriage, from git): nothing for this issue has landed on main, where its only commit is the issue file, d090bac18. Work in progress is on the branch `mu-bindfollow/2744`: 11 commits on 2026-12-03 (08f51d3e9..60b3802eb), several marked WIP or untested. Among them: following a bound thread only by its generation token, settling bound requests against their lineage queues, and reporting gone-agent uncertain requests at once. Everything in the acceptance criteria is still left: the fixture tests, the delivery-path list and cause verdict, and the checks on the change.

2026-12-05 reassignment, at coordb's request (the liaison, 2026-12-05): this issue is reassigned to cl-bridgeren as part B of the #2809 work, and mu-bindfollow winds down.

How part B is built:
- B harvests the branch `mu-bindfollow/2744` by reading and cherry-picking. Its worktree is left untouched.
- #2809's design rules are applied to it as review fixes.
- It is compiled and tested from scratch; it never was.
- B gets its own cold review on the harvested code. The earlier reviews of the uncompiled branch are design input only.

B's scope:
- **Resolver.**
  - A rename with an exact token match follows silently.
  - A revived successor (the `revived_from` chain) is followed only with evidence from the old generation's archived queue. An archived pending copy with the successor's queue empty means wait.
  - `name-reused`, `gone` and `ambiguous` deliver nothing.
- **When there is no automatic follow:** for a request that an owner-alarm warning or a strand notice already counted, and for one at least 30 minutes old that either keeps failing to resolve or was inherited from an earlier bridge run.
- **Waits** always write a reason that is not a busy-agent reason.
- **Bindings.**
  - A binding follows a rename: the stored name is updated and one notice is posted.
  - When a revived agent's binding ends, the line posted names a restart, with end reason `agent-revived`.
  - `chat unbind` stays in scope from the branch.
- **Stranded.** A health finding and one coordinator notice per request, with `STRANDED_AFTER` = 30 min and busy waits excluded.
- `record_processed_prompt` asks the bound agent's queue.
- No Python edition carries this logic: nothing under `py/` reads `thread-bindings.json`.

B reconciles this issue's "visible notice within one pass" criterion with #2809's 30-minute bound. The definitive classes (`gone`, `name-reused`, `ambiguous`) post a thread notice at the first pass; transient waits are noticed at the bound. The acceptance criteria above still apply.
