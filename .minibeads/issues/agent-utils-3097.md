---
title: 'merge-queue-self-upgrade: serve drains onto a signed release, donors included in the answer'
status: open
priority: 1
issue_type: feature
labels:
- deployment
- merge-queue
- runner-upgrade
depends_on:
  agent-utils-3096: blocks
  agent-utils-3095: blocks
created_at: 2026-12-20T06:09:22+00:00
updated_at: 2026-12-20T06:09:22+00:00
---

# Description

[galaxy-preview] This is slice 4 of #3102 runner-self-upgrade. Merge-queue serve is the one runner with a real upgrade drain, so its adapter should be mostly translation — plus the donor fleet question, which isn't translation at all. A donor with a cap of zero stops claiming but stays alive on purpose, and revision matching makes the queue and its donors one fleet in practice, so moving serve alone and declaring victory would leave the fleet split across builds nobody tested together.

I checked the drain on `origin/main` `53ea063749` rather than taking the plan's word for it: [`drain.rs`](https://github.com/rrnewton/agent-utils/blob/53ea0637492452ed09cf655794d7224669727e0a/rs/merge-queue/src/drain.rs#L1) takes one request file naming the daemon's pid, honoured only by that daemon and cleared by a successor at startup, finishing in-flight validations and acting on their verdicts before it exits. That's the contract to generalise, with one correction the [plan](https://github.com/rrnewton/agent-utils/blob/07160fdfa57bfec4b2812fd8adb208c1d04aecaa/ai_docs/plans/2026-12-20-runner-self-upgrade.md#the-farm) names: "replace the binary first, then drain" is safe only where the running process keeps the file it started from, and versioned directories are what make that true by construction. Serve also doesn't report its own build yet, so #3095 runner-build-identity is a real prerequisite.

## Why this number

The seven numbers for this set came from one survey below 3200 across 1,417 refs, all reachable history, 263 worktrees, commit bodies, issue contents and coordinator reservations; #2966 release-key-custody records the method. Only 2966, 3062 and 3095-3099 appeared nowhere.

# Design

1. The adapter journals each step before it takes it: preflight the running version's health, request the drain bound to the serving pid, wait for in-flight validations and their verdicts, flip the pointer, restart, then block on a health signal that names the candidate build. A fault that was already there shouldn't be blamed on the candidate.
2. Drain timeouts wait on conditions, not clocks. A long validation is a reason to keep waiting or to abandon the upgrade cleanly, never a reason to signal the daemon mid-verdict.
3. The donor answer is written down before serve moves in production: exact-build agreement, a proved mixed-build window, or a coordinated drain of queue and donors together. Whichever it is, a donor on the wrong build must refuse by name rather than validating against code it wasn't tested with.
4. Rollback restores the old directory untouched and proves it healthy too, or keeps the journal and says the state wants a person. State schema changes refuse unless the adapter carries a proved backup and restore, or a schema the old binary provably still reads.

# Acceptance Criteria

- [ ] Serve with a validation in flight drains that validation to its verdict, flips, restarts, and reports the new build in its heartbeat; no claim or verdict is lost or duplicated.
- [ ] A drain request naming the wrong pid, a stale request from a predecessor, and a candidate that never proves healthy each end in a named refusal or a proved rollback, with the failed sequence burned.
- [ ] Donors either move with the queue or refuse by name on a build they weren't tested with, and a test drives the mixed-build case rather than assuming it can't happen.
- [ ] Recovery after a crash on either side of the flip reaches one serving daemon with the journal explaining which, and no second daemon claims work in between.

# Notes

Dependencies are #3096 between-runs-self-upgrade for a proved trust path, #3095 runner-build-identity, and the retention and channel decisions from #3062 runner-release-tooling. This issue doesn't generalise the drain into other runners; #3099 runner-upgrade-blockers owns the ones that can't drain yet.
