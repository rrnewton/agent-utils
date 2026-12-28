---
title: 'eden-salvage-call-bounds: measure the 120-second Sapling cap on current code before moving it'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
- eden
created_at: 2026-12-23T04:02:45+00:00
updated_at: 2026-12-28T22:49:01+00:00
---

# Description

[galaxy-preview mu-condor] The cleanup pass behind #3372
eden-salvage-working-copy-parent also lost four Eden removals to the
120-second Sapling cap, in `sl export --git` and in a bundle or
export during salvage verification. Those slots kept their archives
and receipts, so nothing was lost. The bound still deserves its own
issue, because raising it on this evidence alone would be a guess.

That pass ran `08307a188a01`, which predates #3187
wrkslots-eden-remove-aggregate-timeout by the whole custody slice.
Salvage there unioned every unrecorded draft in the shared store
into the slot's own work, exported merges against a first parent,
and cloned a verification scratch even where no patch needed
proving. Current code feeds the bundle and exports from the ledger
alone, gives an owned merge a header record, and skips the clone for
custody-only, untracked-only and merge-only archives. A timeout from
the old census therefore says very little about a slot's own stack.

## What current code still bounds badly

Every Sapling call takes the same 120 seconds, whatever it moves. A
status or a revset that needs longer isn't answering, while an
export of one large owned draft, the seed bundle that carries a
public base's whole ancestry, an unbundle, and the verification
clone of the backing graph are all sized by data and by lazy fetches
the offline configuration deliberately doesn't disable. The pools
above them are 900 seconds before anything destructive and 240 for
locked proof calls, so a single honest data call can refuse a
removal with most of its pool unspent. #3187 left no flag to raise
any of this on purpose, and that part should stand: an operator
raising a bound back into a hang isn't a remedy.

# Design

Measure first, on current code, with the ledger's own draft count,
patch and bundle sizes, host load, phase and pool readings beside
each refusal. The refusal already names the call, the phase and what
the pools spent, which is most of what a sizing decision needs.

If that evidence shows honest data calls refusing, split the cap by
call class in `_eden_call_cap` rather than moving one number. Probes
and revsets keep a short cap. Export, bundle, unbundle, clone, goto
and import take a larger one that still clips to whatever the pools
have left, so the aggregate bound keeps meaning what it means today
and a locked proof can't borrow the pre-destructive allowance. The
seed bundle and the verification clone deserve a look of their own
first, since narrowing what they transfer would beat giving them
more time, and the clone comment already explains why a narrow pull
couldn't goto a public root.

# Acceptance Criteria

- A current-code removal that refuses on a data call records the
  call, the owned draft count, the sizes involved, the host load and
  the pool readings, or the issue closes on evidence that the old
  census was the whole story.
- Any new cap is per call class, clips to the pools, and is pinned
  by injected clocks rather than real waits. There's still no flag.
- The guide's bound list and the documented-defaults check move with
  the constants in the same commit.
- Scratch fixtures only. A real slot isn't a timing experiment, and
  nobody retries a refused removal blind to collect a number.

## Closure

Closed against #3494 eden-mount-removal-defects, which carries the
measurement and the split this issue designed. A rerun on current
code lost ten removals to the 120-second cap on `sl bundle`, each
having spent about 133 of its 900 pre-destructive seconds on a host
at load 48-123, so the old census wasn't the whole story and honest
data calls were refusing with most of the pool unspent. The rerun
didn't record each slot's owned draft count or bundle size beside
its refusal, and the closure doesn't pretend it did: ten slots
refusing at the same roughly 133 seconds, whatever they held, is
the cap firing rather than a size threshold, which is what the
sizing decision needed.

`_eden_call_cap` now prices Sapling by call class. Probes and
revsets keep 120 seconds, while a data call takes no cap smaller
than the pre-destructive pool, and the allowance stays the smallest
of the cap and whatever the pools have left, so a locked proof
still can't borrow the unlocked allowance and the destructive
reserve still clips. Injected clocks pin every class, the locked
remainder, the destructive clip and a bundle that spends the pool
refusing on the pool; the guide's bound list and the
documented-defaults check moved with the constants, and there's
still no flag.

Narrowing what the seed bundle and the verification clone transfer
wasn't attempted, and it wasn't an acceptance criterion here. It
would still beat giving them time, so #3494 names it as a residual
bounded by the pool meanwhile, and whoever wants it should file it
against a removal that refuses on the pool itself.
