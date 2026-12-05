---
title: 'wrkslots-eden-remove-salvage-holds-global-locks: an unbounded Sapling call in Eden removal holds the registry locks and freezes every slot mutation on the host'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
- eden
created_at: 2026-12-05T13:58:17+00:00
updated_at: 2026-12-05T13:58:17+00:00
---

# Description

A `wrkslots remove` of a dead-owner Eden slot with a clean Sapling status entered the Eden remove sequence's salvage step and hung there for about fifty minutes. Its Sapling child sat in futex waits with about twenty sockets open and little I/O, holding only read locks on the shared backing: the shape of a network wait, against a lazy store whose service timeout is an hour. While it hung, wrkslots held the registry's global locks (`config.lock` and `ACTIVE.global.lock`), so every heartbeat and slot mutation on the host was refused and slot heartbeats passed their time-to-live. The hang ended with a signal to the Sapling child; wrkslots exited with no journals written and the slot unchanged.

The cause is structural. `_cmd_remove` holds the mutation locks across `_begin_finish`, and Eden records never take the deferred-deletion path, so the Eden remove sequence runs inline under those locks. Every Eden and Sapling call in that sequence, and in the preconditions before it, goes through a runner with no timeout: `eden info`, `sl status`, `sl id`, the salvage `sl diff` / `sl export` / `sl bundle`, `eden redirect list`, `eden du`, and the remove sequence's `eden remove`, daemon stop, and unit calls. The one existing bound, a 120-second cap, reaches only draft-accounting queries. Sapling calls on a lazy backing can reach the network (lazy tree and file fetches, commit-cloud sync), so any of them can stall for the service's full timeout while the host-wide locks are held. Git network calls have the same shape in one case: with no item budget and no per-command timeout, a fetch or push under the locks is unbounded.

# Design

This is a small, standalone fix, landed separately from the Eden dead-owner salvage work that builds on it.

- Bound every child call on the remove path. Eden, Sapling, and daemon-unit calls in the Eden preconditions and remove sequence run through one bounded runner: the child starts in its own session with a pidfd opened at spawn; on expiry it receives SIGTERM through that handle, then SIGKILL to its process group only while its leader is unreaped, and is reaped. Bounds: 120 seconds for daemon, status, and working-copy `diff` calls (the existing accounting cap), and 600 seconds for `export` and `bundle`. The longer bound is for local work only: with the network off, bundling a large draft stack reads full file contents from local packs and exporting a large stack generates a patch per commit, both minutes of local I/O and CPU on a monorepo-scale store with no network involved; status-class calls on a clean or small tree are fast and stay at 120 seconds. Draft-accounting calls keep their cap and gain the same group kill. Git fetch, push, and ls-remote with no item budget gain a 600-second wall bound with a named timeout refusal, so no locked remove holds the global locks across an unbounded network call of any kind. The test seam that injects a shorter bound (`WRKSLOTS_TEST_EDEN_TIMEOUT_SECONDS`) is honoured only to lower a bound, never to raise or disable one, so no production invocation can widen it.
- Network off by default. Bounded Sapling calls carry `HGPLAIN=1` and a verified network-off configuration set: `extensions.commitcloud=!` (the extension is absent from `sl debugextensions` when set), `commitcloud.enablestatus=false`, `commitcloud.subscription_enabled=false`, `remotefilelog.backgroundprefetch=false`, `remotefilelog.pullprefetch=false`, `remotefilelog.dolfsprefetch=false`, `remotefilelog.retryprefetch=false`, and `edenapi.timeout` aligned to the call bound. Each key was verified to exist in this Sapling (help text, `sl config` readback, and the extension-disable probe), because a misspelled key is silently ignored and would leave the network on. A new `remove` flag, `--eden-allow-network` (default off), drops those settings for an operator who knows a slot needs lazy fetches; the bounds still apply. A fetch-style failure without the flag refuses by name, naming the flag.
- Fail closed, by name, journaled. A timed-out or killed salvage raises a refusal naming the command and its bound, states that the slot is unchanged, and exits through the ordinary refusal path. The finish journal is retained at its prepared phase instead of being cleared, so the attempt stays inspectable. Recovery re-runs the same bounded sequence, never an unbounded path, and refuses by name the same way. No journal or state shape changes.
- No lock restructuring in this fix: the bounds and the network defaults keep it small and reviewable. Releasing the global locks around the Eden sequence and re-checking under them, the way Git deletion already defers outside the locks, is the named follow-up; until it lands, a legitimate large bundle can still hold the locks for up to its 600-second bound.

# Acceptance Criteria

- A fake `sl` that blocks until released, under an injected short bound, makes `remove` of a scratch Eden slot refuse by name (the timed-out command and its bound in the message, ordinary refusal exit), with the fake's process group dead, the slot record and mount unchanged, and the finish journal retained.
- While the fake blocks, a concurrent heartbeat against the same registry succeeds after the bound kills the child, without the fake ever being released. The test asserts this outcome, never elapsed time. On the unfixed code the heartbeat cannot complete while the fake blocks. Recovery of the retained journal while the fake still blocks refuses by name through the same bounded sequence, and completes after the fake is released.
- Without `--eden-allow-network`, bounded Sapling calls carry the verified network-off configuration set; with the flag they do not, and the bounds apply either way. A fetch-style failure without the flag names the flag in its refusal. The test seam can only lower a bound: a seam value above the bound has no effect.
- A Git network call on a locked remove path with no item budget is bounded and refuses by name on expiry.
- Existing Eden removal, recovery, and salvage tests stay green, including the not-mounted resume.

# Notes

P1. Until this lands and is verified in the running wrkslots, no Eden slot is removed or retired on the host: any such remove can freeze every slot mutation behind one stuck Sapling child.

Two follow-ups are named here so they are not lost. First, the lock-release restructuring: move the Eden remove sequence outside the global locks and re-check under them, as Git deletion already defers; this fix bounds the hold instead of removing it, and a legitimate large bundle can still hold the locks for up to 600 seconds. Second, the create path holds the same locks across unbounded Eden calls (redirection unmount and fixup during Eden create); it is outside this bug's remove scope and gets the same bounded runner in its own change.

The Eden dead-owner salvage issue builds its verified salvage on this bounded runner. Its design assumes no Sapling call on the remove path can hold the global locks unbounded, and its lock-hold bound is stated in those terms.
