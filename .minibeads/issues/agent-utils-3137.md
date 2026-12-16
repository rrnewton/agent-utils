---
title: 'agentctl-replace-new-task: dispatch a new task to a lane by ending its session and starting a fresh one'
status: in_progress
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-16T15:30:00-05:00
updated_at: 2026-12-16T15:45:00-05:00
---

# Description

Coordinators keep sending unrelated work to a lane that's already running,
because `agentctl send` is one command and doing it properly is several.
Finished lanes also lie around holding panes, slots and warm caches.

`agentctl replace NAME --file brief.md` should feel almost the same as
dispatching to the existing agent, while ending that session and starting
a fresh one. It has to work when the harness or model changes, and it has
to be safe for unrelated work: the agent is renamed, and its slot is
recycled with cruft cleaned, build output and caches kept, and the base
commit checked out on a fresh branch.

Most of the session part exists. #3090 agentctl-harness-switch-in-place
proves same-pane reuse, former-token chat succession, queue carry, slot
rebind, a resumable journal and a fresh conversation. It only allows a
different harness, it requires `--expected-token`, and it delivers a
canned notice instead of the caller's brief.

# Design

Restart always, never an in-harness clear. Raw-slash delivery proves a
command was taken, not that it worked, and a clear would leave background
work, goals, crons and profile drift standing beside a record whose
session id may already be stale.

- Only finished lanes by default. Idle is the verified status
  `agentctl status` reports, read from the recorded pane, and a dead
  harness counts as finished. `--when-idle` waits on purpose. `--force`
  interrupts the turn through the urgent path's guards, stops background
  items and discards queued UI input, though it never answers an approval
  prompt and it doesn't decide agentctl's queue.
- The verb takes send's shape: a name, then text or `--file`, plus
  `--name`, `--task`, `--base`, `--branch`, `--profile`, `--model`,
  `--effort`, `--purpose`, `--handoff-file`, `--cancel-pending`,
  `--finish-pending-first`, `--move-bindings`, `--end-bindings`,
  `--keep-checkout`, `--dry-run` and an optional `--expected-token`.
- Discard is the default. Pending prompts refuse and list themselves,
  because nothing queued for the old task may reach the new context.
- The brief queues after the harness exits and before the revive, under a
  deterministic id, so revive's queue carry puts it first.
- Renaming keeps rename's chat-binding guard whole. A binding doesn't
  follow quietly: it refuses unless the caller moves or ends it.
- Slot recycling is a wrkslots verb, since wrkslots owns checkout
  identity, cleanliness proofs, salvage and generations. Dirty or
  unpublished work refuses and is never deleted. Gitignored cruft outside
  the configured caches goes to a verified archive before it comes out.
  Configured caches stay at the same path, which is the economic point.
- Every step journals, and rerunning the same command finishes an
  interrupted replace. A dry run prints the manifest first.

# Acceptance Criteria

- [ ] Slice 1: replace a finished local interactive lane in the same
  pane, tab and slot, with a different session id and the brief first.
  Working lanes refuse, `--when-idle` waits, and `--force` interrupts.
- [ ] Slice 1: replace across harnesses and models through `--profile`,
  `--model` and `--effort`, with a warning when the name's harness prefix
  no longer matches.
- [ ] Slice 1: prompts queued for the old task never reach the new
  context by default, interrupted replaces resume from the journal, and
  bare revive and plain restart refuse a standing same-harness journal.
- [x] Slice 2: `--name` renames the lane, Muse panes included, with chat
  bindings refused, moved or ended explicitly and the tab label following.
- [x] Slice 3: `wrkslots recycle` in both editions, with a dry-run
  manifest of keeps and deletes, then agentctl orchestration. Dirty,
  unpublished, held, gated and mismatched slots refuse by name.
- [ ] The agentctl and coordinator skills teach fresh context by a fresh
  harness-prefixed lane or a replaced and renamed finished one. The
  harness matrix, guides and changelog match the code at each slice.

# Notes

Image-backed slots recycle through Python only, and the lifecycle fuzz
doesn't know about recycle yet.

Later, on their own issues: `--ask-handoff` for interactive panes,
headless replace, archiving a dirty patch inside recycle, and Eden slots.
