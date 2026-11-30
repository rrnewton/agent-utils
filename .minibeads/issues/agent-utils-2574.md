---
title: 'herdr-run-differential-env-leak: the cross differential diverges once in about 1,873 paired checks in a child-environment case'
status: open
priority: 2
issue_type: bug
labels:
- tests
- flake-triage
created_at: 2026-11-29T20:35:00-05:00
updated_at: 2026-11-29T20:35:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. The `cross.herdr-run.differential` check diverges about once in 1,873 paired checks, in a child-environment case, and passes on rerun. Two sightings on 2026-11-29:

- The child/non-utf8-value handed-over case, on a head that did not touch herdr-run, at 9:42 AM ET.
- The child/inherited-descriptors handed-over case, on a different head that also did not touch herdr-run, at 3:36 PM ET.

In both sightings the two editions' child-environment dumps differ, and runner-injected variables (`DAGRUN_*` and similar scheduler variables) are visible in one dump but not the other. Neither head changed herdr-run, and both cases passed on rerun, so the divergence tracks the runner environment the check ran under, not the code under test. Unassigned.

# Design

- Find where the differential's child-environment comparison takes its expected environment: whether it captures the parent environment wholesale, and which runner-injected variables can enter one edition's dump and not the other's.
- Scrub runner-injected variables from both dumps before comparing, or compare only the variables the case itself sets. The comparison must still catch a real difference in a case-owned variable, including a non-UTF-8 value.
- Keep the fix in the differential harness unless the product is shown to leak a variable the case did not set; if the product leaks, fix the product and say so in Notes.

# Acceptance Criteria

- The two handed-over child-environment cases pass repeatedly (5x unloaded and 5x under CPUQuota 25%, and on a hot host at load1 >= 237 where available) with load1 recorded per run in Notes, including runs launched under a scheduler that injects `DAGRUN_*` variables.
- A deliberately introduced difference in a case-owned child-environment variable still fails the differential.
- No gating verdict is decided by the ambient runner environment; the compared environment is exactly the case's own, plus an explicitly listed scrubbed set if scrubbing is the chosen fix.

# Notes

Filed 2026-11-29 from the daily follow-through check; the lane that found it has ended and both heads passed on rerun. Related: owner rule 346.
