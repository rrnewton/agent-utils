---
title: 'wrkslots-eden-create-unbounded-locks: Eden create holds the registry mutation locks across unbounded daemon and Sapling calls, the clone included'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
- eden
created_at: 2026-12-19T07:40:06+00:00
updated_at: 2026-12-19T07:40:06+00:00
---

# Description

[galaxy-preview] Eden removal got per-call caps and aggregate pools in #3187 wrkslots-eden-remove-aggregate-timeout, but create never did, so a hung daemon or a lazy-store network wait during `wrkslots create --eden` can still hold the registry's mutation locks for as long as the call underneath it waits. Every heartbeat and slot mutation on the host waits behind it, which is the freeze #2827 wrkslots-eden-remove-salvage-holds-global-locks fixed on the remove side. That issue named the create path as a follow-up outside its scope, no separate issue carried it, and the slice closing #2827 would otherwise have left it living in a closed issue and a commit message.

The locks aren't in doubt. `_cmd_create` runs its `commit` through `_run_prevalidated_mutation`, whose contract is that commit runs under the exclusive mutation locks, and the Eden branch of that commit checks the host cap, writes the create journal and calls `_provision_eden_slot` before any of those locks go. `_eden_runner` in `py/wrkslots/cli.py` defaults to `timeout=None` and passes that straight to `subprocess.run`, so a call that doesn't ask for a bound doesn't get one. The removal runner always asks. The create callers don't.

I verified the unbounded calls rather than copying #2827's two, and there are more than the redirection pair it named. `_assert_eden_host_cap` reaches `eden.checkouts_by_state_dir`, which runs one unbounded `eden list` for each managed state dir, so another slot's hung daemon can stall this create before it writes anything. `eden.provision_checkout` runs `eden clone`, `eden info` and `eden redirect list` unbounded, where the clone is the longest and most network-exposed call on the path. Each escaping redirection then gets an unbounded `eden redirect unmount` and `eden redirect fixup`, whose count follows the repository rather than any budget. Discovery adds `sl --cwd root` and, beside a `.git` marker, `git rev-parse` through `_eden_runner`, while an in-image mount runs both `sl` root forms through `_eden_host_runner`, whose `_eden_manager_runner` call likewise gets no timeout; the commit asserts discovery a second time after provisioning. The born-with-a-ledger capture runs `eden.draft_stack_nodes`, an unbounded `sl log`, and its failure being non-fatal doesn't help here, because a hang never reaches the handler that records it. Rollback is unbounded too: `_eden_stop_slot_daemon` runs `eden remove -y`, `eden stop` and `eden list` on a provision failure, on the second discovery refusal, and from `_abort_eden_create` when recovery rolls a create journal back, so the path that's supposed to clean up a stuck create can stick on the same daemon.

Some neighbouring work is already bounded and isn't this issue's. The host mount table behind the protocol and rollback checks clips `slotimage`'s own timeout, image and bind operations carry their sudo and host bounds, and the daemon restart and capture-drafts commands have their own routes that a fix should survey before claiming, since this issue covers create and its rollback.

# Design

Give the create path the bounded treatment removal got, with numbers that fit a create rather than removal's copied over. A clone legitimately takes far longer than a probe, and a cold clone of a lazy backing may fetch, so capping `eden clone` at a probe's number would refuse healthy creates; that's the decision this issue has to make from evidence, whether it's a generous clone cap, moving provisioning out of the locks behind the journal the create already writes first, or both. The journal ordering helps either way, since it's durable before the daemon starts and names the slot path, config dir and mount.

Whatever the shape, no Eden, Sapling or manager call under the mutation locks should run without a bound, and the sum should have one too, because redirections and managed state dirs both scale with things the operator doesn't control. A timeout should refuse by name through the existing provision-failure path, stopping the whole process group the way `_eden_runner`'s bounded branch already does, and it has to leave the rollback exactly as recoverable as an ordinary failure does: cleaned creates clear their journal, incomplete ones keep a `cleanup-failed` journal naming what remains. The rollback's own calls need bounds that can't be spent by the work they're cleaning up, or a spent budget would leave a daemon nobody stopped.

# Acceptance Criteria

- Every Eden, Sapling and manager call a locked Eden create makes carries a timeout -- the host-cap census, clone, `info`, `redirect list`, each redirection unmount and fixup, both discovery assertions in both mount forms, the draft capture, and the rollback `remove`/`stop`/`list` -- and a test proves it from the calls themselves rather than from a list somebody maintains by hand, so a new call can't join the path unbounded.
- The locked total has a stated bound that redirections and managed state dirs can't stretch past, and the guide states the numbers with the same documented-defaults pins the removal bounds carry.
- A timed-out clone, redirection call and rollback call each refuse by name, stop their process group, and leave the same journal state an ordinary failure at that point leaves, with `recover --abort-create` still able to finish the job.
- A healthy cold create still succeeds at whatever clone bound the fix chooses, with the evidence for that number recorded rather than the number borrowed from removal.
- Existing Eden create, rollback and discovery tests stay green, and no test runs a real daemon.

# Notes

P1, because the failure is the host-wide lock freeze the removal work existed to stop, and create reaches it through a clone rather than an edge case. It's still unobserved: no incident has named a hung create yet, and the evidence here is code reading against the #3187 stack, not a running daemon.

I picked 3190 from the re-survey slice 5 already ran for #3189, then rechecked 3190 and 3191 on 2026-12-19 rather than trusting it, and I didn't use a bare `mb create`, whose next number would land inside the reserved 3300-3349 block. Issue and comment files through full reachable history across all 1,319 refs, ref names and commit bodies, all 255 registered worktrees plus the slot and nested checkouts, and scratch prose turned up nothing for 3190 that means an agent-utils issue; the scratch hits were vendored changelogs and unrelated evidence.
