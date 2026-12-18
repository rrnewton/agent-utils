# Live memory admission in the scheduler

Modeled packing already decides what may overlap inside one run. Live
admission adds two host facts at each step start: current headroom and
other runners' per-step reservations. It shouldn't replace modeled
caps, because actual use at spawn says nothing about a step's peak.

## State

A ready step can be launchable, modeled-wait, external-wait, or
refused. External wait means the step fits the run budget alone, but
live headroom or another process's ledger record blocks it now. An
empty scheduler with only external waits isn't a terminal starve: it
records one named wait per step, sleeps on the ordinary loop cadence,
and re-reads headroom. A step larger than the host budget or run
budget remains refused, since waiting can't help.

## Ledger

Each granted step records pid, process starttime, run identity, step
tag, and modeled cap in the existing flock-serialized admission
ledger. The scheduler releases that record on the same once-only
retire path that returns modeled bytes. Dead-holder sweep already
reclaims crashed runs, and tag plus run identity keeps two runs of one
step distinct. Whole-run `--admission` must not double-count: a run
either reserves its whole budget up front or reserves steps as they
start, and the CLI should name that choice explicitly.

## Acceptance

Both editions need a fixture where external headroom blocks the only
ready step, then clears without a terminal starve; a peer ledger
record that blocks and then releases; and a step that never starts
above live headroom. Those tests need compilation and controlled
ledger paths, so they stay held while heavy work owns the host.
