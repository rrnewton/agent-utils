---
title: 'agentctl-harness-switch-in-place: switch a live lane between Muse and Claude without losing its name, pane, queue, or chat bindings'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-15T06:35:00-05:00
updated_at: 2026-12-15T06:35:00-05:00
---

# Description

A lane should change harness in place, keeping its name, Herdr pane and tab, queue, slot, edges, and chat channel and thread bindings. Restart already proves pane reuse, queue carry, slot transfer, and journals; profile refresh refuses another harness, and native conversations cannot move between harnesses.

Design: `ai_docs/plans/2026-12-15-agentctl-harness-switch-in-place.md`.

# Acceptance Criteria

- Muse to Claude and Claude to Muse apply in the same pane, fresh conversation with handoff, queue IDs unchanged, slot transferred.
- Chat channel and active thread bindings still route by name and former token; no binding rewrite.
- Exact-token, idle, background, pending-journal, target-profile, and interrupted-switch refusals leave a resumable journal or change nothing.
- Codex refuses by name until observed fresh-session capture exists; headless and cloud refuse.
- Python and Rust agree, harness matrix and guides update, disposable real smoke both directions.

# Notes

## Slice 2026-12-15

Rust plan only: `restart NAME --switch-profile PROFILE --dry-run --expected-token TOKEN`. No exit or write. Apply, Python, and smoke remain.

Apply 2026-12-15: journal fence in revive and plain restart, pending revive resume, same-pane proof required, former token forced, handoff notice. Fake apply passes. Real disposable Muse pane exited and Claude launched in the same pane and tab with the fresh session, then Claude's workspace-trust dialog left the revive journal retained; no team pane was touched, and I did not answer trust for the owner.

Trusted disposable proof: Muse to Claude completed rc 0 in the same name, pane, and tab, with a fresh session and the old token in `former_tokens`. The seeded thread binding still named the agent and its former token, and Claude received and answered the handoff notice. The disposable was stopped after.

Wider pairs and review residuals (2026-12-15): distinct local Muse, Claude, Codex and agy panes switch through the same journal. Fresh candidates carry no selectors unless the harness assigns ids, so capture records the observed Herdr or held session. The exit now refuses a Muse, Claude or Codex composer draft, checks Muse's background panel, honours `--when-idle` and `--discard-queued-input`, and holds the lifecycle lock from the final idle proof through the bare shell. A refusal before typing removes the planned journal. The matrix, CLI help, plan output and changelog match the code.

Evidence and limits: a disposable Codex to Muse switch kept the pane and tab after status learned the proved idle composer. Agy wasn't installed on that host and the repository documents no installer, so a real agy proof still needs a host with the binary. Agy drafts and Codex or agy background work have no screen reader. Python still refuses the switch, and its plain restart doesn't yet have the draft check.

Delta review fold: capture now has reported, held, duplicate-held and absent tests for Codex and agy targets, with the marker id absent from every selector. An absent session warns at switch time, and the test pins the next revive as blocked until bind-session. The relay Codex idle widening is reverted, because a relay screen has no title check. An owed handoff moves its journal under the live token and names the rerun, which a test finishes.

A real Muse to Codex disposable kept pane w3:p1R and tab w3:t1B. It first captured nothing, because Codex writes its rollout at the first turn; capture now retries after the handoff, and the repeat recorded an observed Codex session different from the marker. The team Codex profile itself refuses, since it names environment variables a same-pane launch can't inject. Agy still has no real proof.

Narrow review fold (7271b5d7ca78): the post-handoff capture retry now mirrors the post-brief precedent, taking the lifecycle and identity locks through the reload, capture, duplicate-owner guard, and save, so a peer's late rollout isn't bound and a concurrent record change isn't lost under a stale copy. The handoff journal moves under the live token before the owed work starts, which covers a crash in that window as well as a returned error, and a journal that won't read back is an error rather than a rerun printed over nothing. A fake whose held set gains the rollout at the handoff proves the retry itself, and its peer-owned twin proves the guard leaves the lane unknown.
