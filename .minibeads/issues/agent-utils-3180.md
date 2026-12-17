---
title: 'codex-goal-pending-retype: an idle-gated goal neither retypes itself nor strands the followups behind it, and answer takes the Replace picker as panes draw it'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- codex
- goals
assignee: mu-goalpicker
created_at: 2026-12-17T23:46:34+00:00
updated_at: 2026-12-17T23:46:34+00:00
---

# Description

[galaxy-preview mu-goalpicker] A lead reported on 2026-12-17 that a pending `agentctl goal` retyped the same Codex goal the lane already had. Codex answered with its "Replace goal?" picker, `agentctl answer` wouldn't take that picker, and the messages behind it then failed as `dialog_open` once their blocked passes ran out. The retype is the root defect, because a registered goal delivery never asks Codex what goal the thread already holds before it types `/goal OBJECTIVE` again. The picker isn't a harmless second chance either. Once it's open, every later prompt is refused before typing, so one redundant goal can take down the whole queue behind it.

The lead then added the companion finding, because it's the same lane and the same queue. An idle-gated slash or goal at the head blocked ordinary Codex followups for thirty minutes, even though a working Codex pane takes those followups happily. The drain stops at the first readiness refusal whatever it is, so a goal that only needs an idle pane holds work that never needed one, and neither `status` nor the watcher names that head-of-line block; the watcher treats every busy pass as silent.

Reading the delivery path turned up two more ways the same episode happens even though #1939 agentctl-codex-replace-goal-picker landed the recorded picker. First, the working wait only looks for its own picker after the first wait for `working` fails. A lane that's already pursuing a goal can report `working` with the picker standing open, and the wait then returns success without confirming anything, so read-back proves the goal taken from the picker itself and the pane stays blocked. Second, the strict picker reader assumes each option's description fits on the option's own row, in full. A narrow pane wraps that description onto the next row or cuts it with an ellipsis, and the reader then calls the live picker no picker at all, which is exactly the shape in which `prompts` can't name it and `answer` refuses it. The live screen from the episode wasn't in the brief, so this issue doesn't claim which of those shapes it was; it closes the gaps the code demonstrably has and keeps the quoted-text refusals #1939 added.

# Design

- Before a drain types the exact inflight message `agentctl goal` registered for a Codex lane, it reads the native goal through the recorded transport, or the default app-server proxy, with a ten-second bound. An objective that equals the registered one exactly marks the pending message delivered with `goal unchanged (native <status>)` evidence and types nothing, whatever the native status is, as Muse's Keep choice already preserves progress. Any doubt falls through to the ordinary delivery: no session, a failed or timed-out query, an absent goal, or a different objective. An ordinary send whose text merely matches a registered objective gets no such authority, because only the exact inflight registered message is checked. A picker already open also falls through, so the existing not-staged refusal stands and nothing types over it.
- `agentctl goal --goal-command-json` records the transport it was given, as `bind-session` already did. A later drain has no such option of its own, so without this it would ask a different transport than the one that queued the goal.
- The working wait reads the screen for its own strict picker whether the first wait succeeded or not, and confirms it only when the offered objective is the one sent with Replace highlighted. Nothing else gains auto-answer authority.
- The picker reader in both editions joins an option description that wraps onto following rows, accepts a description the pane cut with an ellipsis or dropped entirely when the option label itself is exact, and still requires the exact title, objective line, both options in order, and the confirm footer, with no composer below it. `prompts` and `answer` therefore take the picker at the widths panes actually draw, while a quoted picker above a live composer stays history.
- A slash or goal item with ordinary prompts behind it gets a readiness probe rather than the drain's whole wait, and when a working pane is the only thing holding it, the drain records a `head_of_line_slash_held` reason naming the prompt and its command, then moves on. Ordinary prompts behind it deliver in their own order, slash items keep their order among themselves, and the goal still waits for an idle pane. Nothing else gets passed over: a dialog, a foreign draft, a missing pane and every other refusal stop the drain as before, an `idle_only` drain passes nothing, an owner's raw prompt keeps its place among the owner's requests, and a slash with nothing ordinary behind it still waits out its budget, so `agentctl goal` doesn't return early. The drain result names the held slash when nothing later blocked it instead.
- `agentctl status` names the same block from the live pane and the queue order, as `head_of_line_block` with the prompt, its command, how many ordinary prompts wait behind it, and the recorded reason when a drain has left one. The watcher reports a stale held slash once per hold under its own kind, saying ordinary prompts pass it, instead of filing every busy pass under silence.
- The harness support matrix Codex cells say all of this in the same change.

# Acceptance Criteria

- A pending registered Codex goal whose native objective already equals it drains as delivered, with nothing typed and no key sent, in both editions. A different or absent native goal, and a query that fails, still type the goal as before.
- A registered goal whose pane reports `working` at once, with its own Replace picker open, is confirmed by that delivery instead of leaving the picker standing over the queue.
- `agentctl prompts` names a Replace picker whose option descriptions wrapped or were cut, and `agentctl answer --option 2` answers it end to end, re-reading before each key. The recorded full-width picker, near misses, and quoted pickers keep their verdicts.
- An ordinary Codex followup queued behind a pending goal delivers while the pane works, in both editions, and the send doesn't wait out the goal's readiness budget first. The goal stays pending and delivers once the pane is idle. A slash held by a dialog, and an `idle_only` drain, still stop the queue.
- `agentctl status` carries `head_of_line_block` for that queue, and the watcher's held-queue report names a stale held slash with its prompt and age.
- The harness support matrix matches the code.

# Notes

[galaxy-preview mu-goalpicker] Number surveyed below 3200 on 2026-12-17 across 424 branch tips, ref names, main's issues and the coordinator's scratch reservations: 3170-3179 and 3195-3199 were taken, and 3180 was the next free number. Related work: #1939 agentctl-codex-replace-goal-picker, #1596 readback-composer-raw-clients, and #2874 agentctl-send-pending-no-recipient for the `dialog_open` filing behind the picker. One limit stays plain: a lane whose native session agentctl can't name, or whose transport can't answer, still retypes, because nothing has proved the goal is already there. The working-wait and `answer` halves are what keep that case from stranding the queue.
