---
title: 'between-runs-self-upgrade: one timer one-shot takes a signed release end to end'
status: open
priority: 1
issue_type: feature
labels:
- deployment
- runner-upgrade
depends_on:
  agent-utils-3062: blocks
  agent-utils-3095: blocks
created_at: 2026-12-20T06:09:22+00:00
updated_at: 2026-12-20T06:09:22+00:00
---

# Description

[galaxy-preview] This is slice 3 of #3102 runner-self-upgrade, and it's the first runner that actually moves. A timer one-shot exercises the whole trust path with no drain, no health ambiguity and no outage when it's wrong, which is exactly why it goes before anything long-running. Tick-hub is the cleanest candidate in the survey — one tick per invocation under a timer — while dagrun and gate admission are between-runs too but must never be signalled, since a signal tears a cgroup scope down and there's no resume.

The plan's [survey](https://github.com/rrnewton/agent-utils/blob/07160fdfa57bfec4b2812fd8adb208c1d04aecaa/ai_docs/plans/2026-12-20-runner-self-upgrade.md#everything-else) and the core's eligibility table in [`eligibility.rs`](https://github.com/rrnewton/agent-utils/blob/07160fdfa57bfec4b2812fd8adb208c1d04aecaa/rs/runner-upgrade/src/eligibility.rs) agree on the move: replace between runs, provided nobody signals the invocation already in progress. I checked that table rather than trusting the prose, and it fails closed — an unknown slug refuses, restore is between-runs, and the Python runners refuse because an interpreter plus a checkout isn't a binary. "Refuse while busy" is a first-class outcome with a retry here, not an error path to apologise for.

## Why this number

The seven numbers for this set came from one survey below 3200 across 1,417 refs, all reachable history, 263 worktrees, commit bodies, issue contents and coordinator reservations; #2966 release-key-custody records the method. Only 2966, 3062 and 3095-3099 appeared nowhere.

# Design

1. One runner, chosen in the issue and justified against the survey. Wiring three at once would turn the first proof into three debugging sessions sharing one symptom.
2. The adapter is the reviewable step that turns an eligibility entry into behaviour. It owns where the versioned store lives, what the timer or caller points at, how a running invocation is detected without signalling it, and what health means for a one-shot — a completed pass naming its build under #3095 runner-build-identity, not a process that merely started.
3. The old version stays addressable until the candidate proves healthy, and completion is recorded before any deletion starts. An unhealthy candidate flips back to an untouched directory and burns its sequence, so the same bad release can't be retried by every timer forever; the fix is a new release with a new number.
4. Rollout follows whatever #3062 runner-release-tooling recorded for channels, soak and halt authority, on one machine first. A halted rollout leaves runners where they are and says so.
5. The verb split gets its first real exercise here. Activation re-judges a candidate staged before a revocation, a floor advance and a wire change, a busy runner keeps its candidate and activates it later with no refetch, and retention keeps the current and previous proved versions while a crash during collection can't strand recovery.

# Acceptance Criteria

- [ ] The chosen runner goes enroll, stage, activate, retain end to end on a real signed release, and its next invocation reports the new build. A candidate staged before a revocation, a floor advance or a wire change refuses activation by name without flipping anything.
- [ ] An invocation already in progress is never signalled, and a test proves the swap waits or refuses with a retry rather than forcing anything.
- [ ] A candidate that fails its health signal rolls back to the untouched old version, the old version proves healthy again, and the failed sequence refuses its own retry.
- [ ] Startup recovery after a flip nobody proved doesn't keep the unproved candidate, and the journal says what happened in words an operator can act on.
- [ ] The runbook covers halting a rollout, reading the store by hand, and what fix-forward means once the floor has advanced.

# Notes

Dependencies are #2966 release-key-custody and #3062 runner-release-tooling, with #3095 runner-build-identity for the health proof. Success here proves the trust path and the store; it proves nothing about drains, which is why #3097 merge-queue-self-upgrade is its own slice rather than a follow-on commit.
