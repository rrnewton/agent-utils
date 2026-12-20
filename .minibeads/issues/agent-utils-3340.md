---
title: 'validate-concurrency-cap: measure the 24-step ceiling before anyone raises it'
status: open
priority: 1
issue_type: task
assignee: mu-debloat
labels:
- validate
created_at: 2026-12-20T15:46:00+00:00
updated_at: 2026-12-20T15:46:00+00:00
---

# Description

[galaxy-preview mu-debloat] Near-full gates aren't queue-bound and they
aren't chain-bound. Across 28 complete journals, a near-full run never has
more than 25 steps in flight, averages about 15 concurrent steps, and starts
a median 149 of its steps in the last five minutes. The longest step,
`rust.agentctl.test` at 18.6 minutes median, finishes around minute 25 of a
36-minute run, while the last step is a browser check that takes seconds.
`scripts/validate.py` defaults to 24 steps and 32 CPUs, and gate.py raises
the CPU budget to its quota without touching the step count, so the step
ceiling is the binding one. Host load explains little: near-full medians are
about the same across load thirds.

That makes step count a weak lever on its own. Dropping from about 400 steps
to 51-100 only cuts the median from 33.4 to 20.5 minutes, because smaller
plans still contain the long agentctl and wrkslots chains.

# Design

Measure before changing anything. Run the same tree at several step ceilings
on a gate host that isn't carrying landings, warm and cold, and record wall
time, CPU time, memory peak, and every red. Browser checks are the crowd in
the tail and also the flake exposure, so a wider run that goes red more often
isn't faster. Owner reply 346 says nothing real-time-sensitive gates and
checks must be robust on a hot host, which cuts both ways here: it's the
reason a wider default could be safe, and the reason it has to be proved
rather than assumed.

The other levers belong in the same measurement, because they trade against
each other: starting long steps earlier (the critical-path planner already
exists), sharding `rust.agentctl.test` and the agentctl differentials, and
cutting browser step count. Several long steps also spend most of their wall
time waiting, which is worth naming before anyone buys hardware.

# Acceptance Criteria

- A recorded comparison of ceilings on one tree, with reds classified, and a
  default that follows from it rather than from a guess.
- Whatever ceiling lands is derived from the budget the gate actually
  granted, not left as a constant that ignores it.

# Notes

[galaxy-preview mu-debloat] #1288 validate-10min owns the overall target;
this issue is the one measured lever inside it.
