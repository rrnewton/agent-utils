---
title: 'agentctl-self-upgrade: the kinds that restart well take signed snapshots'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
- deployment
- runner-upgrade
depends_on:
  agent-utils-3096: blocks
  agent-utils-3095: blocks
created_at: 2026-12-20T06:09:22+00:00
updated_at: 2026-12-20T06:09:22+00:00
---

# Description

[galaxy-preview] This is slice 5 of #3102 runner-self-upgrade. Agentctl's services machinery is the reusable half of this whole design — immutable snapshots with proved reuse, one atomic link swap, health-gated rollback that re-checks the old service — and it currently rebuilds locally on the host that runs it, with nothing signed. This slice points the kinds that restart well at signed releases and reuses their health proofs rather than writing second ones that would drift.

The [survey](https://github.com/rrnewton/agent-utils/blob/07160fdfa57bfec4b2812fd8adb208c1d04aecaa/ai_docs/plans/2026-12-20-runner-self-upgrade.md#agentctl-services-and-the-unrecognized) judges the chat bridge and both watchers as restart, restore as between runs, and everything else refused or parent-owned. I checked the machinery on main: [`swap_link()`](https://github.com/rrnewton/agent-utils/blob/53ea0637492452ed09cf655794d7224669727e0a/rs/agentctl/src/services/refresh.rs#L2362) renames a new link over the old and syncs the parent, refresh preflights health and requires a soak with a stable process identity, and the bridge's health is the strongest in the tree — exact pid, plugin home, and an event younger than the restart. Two gaps are just as definite: snapshots carry one chat provider only, and restore needs an explicit refusal while its lock is held, since `activating` currently counts as inactive.

## Why this number

The seven numbers for this set came from one survey below 3200 across 1,417 refs, all reachable history, 263 worktrees, commit bodies, issue contents and coordinator reservations; #2966 release-key-custody records the method. Only 2966, 3062 and 3095-3099 appeared nowhere.

# Design

1. A signed release becomes a snapshot through the same staging and proof path a local build uses, minus the one habit that must not survive: nothing that arrived over a channel executes before its signature, policy and digests pass. Local snapshot building can keep asking its own fresh binary for a commit.
2. Snapshots extend to both chat providers, so a bridge upgrade doesn't quietly drop a provider its registry uses.
3. Each kind keeps its own health meaning, decided with the operator rather than by whoever writes the adapter: a bridge event younger than the restart, a completed watcher pass that doesn't report one episode twice, a restore that refuses while its lock is held. Durable cursors, leases and the delivery ledger are why a fresh bridge resumes rather than duplicates, and the adapter must prove it still does.
4. Unrecognized units stay refused and unmoved. Ordinary discovery silently skips units it can't classify and then reports success over a population it never saw ([`discover.rs`](https://github.com/rrnewton/agent-utils/blob/53ea0637492452ed09cf655794d7224669727e0a/rs/agentctl/src/services/discover.rs#L340)), and this slice must not widen that hole while it automates the classified half. The census that fails closed is in #3099 runner-upgrade-blockers.
5. Chat plugins and the warm worker move through their supervisor's manifest and its Close-then-restart path. Replacing a plugin under a running bridge isn't an upgrade, however tidy the file swap looks.

# Acceptance Criteria

- [ ] The bridge and both watchers take a signed release on one registry first, restart, and pass their existing health proofs naming the new build, with no duplicated delivery and no episode reported twice.
- [ ] A snapshot missing a provider the registry uses, a tampered plugin, and a restore whose lock is held each refuse by name before any unit restarts.
- [ ] An unhealthy candidate rolls back to the untouched snapshot, the old service is health-checked again after the rollback, and the failed sequence can't be retried by the next timer.
- [ ] A unit discovery can't classify is reported as unmoved in the upgrade result, and the result never claims success over units it didn't see.
- [ ] Turnover and refresh keep working for locally built snapshots, with the signed path named distinctly in status so an operator can tell which trust story a unit is running under.

# Notes

Dependencies are #3096 between-runs-self-upgrade, #3095 runner-build-identity, and #3062 runner-release-tooling. The headless wrapper isn't in this slice: refresh waits for idle, but nothing fences a new turn out between that answer and the restart, so it waits for the quiesce verb in #3099 runner-upgrade-blockers.
