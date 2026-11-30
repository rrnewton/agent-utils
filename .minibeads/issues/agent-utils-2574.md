---
title: 'herdr-run-differential-env-leak: the cross differential diverges once in about 1,873 paired checks in a child-environment case'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- tests
- flake-triage
created_at: 2026-11-29T20:35:00-05:00
updated_at: 2026-11-30T10:55:00-05:00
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

## Resolution

Fixed in c9672a6f8 (2026-11-30, cl-flaketriage). It landed as 967b429c3 replayed onto main. The change's one file, `cross/herdr_differential.py`, is identical to the gated one; the trees differ only by main's other commits:

    $ git rev-parse 967b429c3:cross/herdr_differential.py
    f93d1ab92dc2666fbdc5d80ff2cb6dd0df467002
    $ git rev-parse c9672a6f8:cross/herdr_differential.py
    f93d1ab92dc2666fbdc5d80ff2cb6dd0df467002

Gate pass on 967b429c3: 48 path-selected steps, no failed, incomplete or known-red step. `cross.herdr-run.differential` passed there ("OK - 1873 paired checks agree"). Test only; neither edition changed.

- The title's guess was wrong: nothing leaked from the runner. In every red, the two editions' dumps differed in one line only, `SigBlk`. The environment blocks matched line for line, and the runner's `DAGRUN_*` variables appeared in both, identical.
- Cause. The stand-in `git` (`_PROBE_GIT`) is a `/bin/sh` script, and its `grep` read the shell's own `/proc/$$/status` while the shell forked it and waited for it. Bash changes its own blocked mask meanwhile: SIGCHLD while it waits (0x10000), SIGINT, SIGTERM and SIGCHLD around the fork (0x14002), or nothing yet (0). Which one grep saw came down to scheduling, so one edition failed at random under load. Neither edition hands a blocked mask over: since `#2494` both clear it before exec. That commit's body read the native child's 0x10000 as a handed-over SIGCHLD; it was bash's own waiting mask.
- Fix: the probe records `SigIgn` only. Its comment says why, and that bash ignores SIGQUIT by itself, so that bit is always set. The handed-over blocked mask stays checked by `_blocked_signals_not_handed_over`, whose stand-in is the Python interpreter and reads its own status before anything else runs. No environment scrubbing: the environments never differed.
- Evidence at CPUQuota 25%, load1 147 to 235 (not a hot-host claim):
  - Main's probe: 34 divergences in about 420 iterations of the child cases, every one the `SigBlk` line. The bare probe without herdr-run read an odd mask in 2.8% of 10,000 runs; a Python stand-in read 0 in all 10,000.
  - The fixed probe: 300 iterations (11,400 checks), 4 x 50 sharing one 25% scope (7,600 checks), and 5 unloaded (190 checks), all with 0 divergences. The full step passed unloaded.
- Negatives, all caught at 25%:
  - one case-owned variable changed on the rust side: every `child/*/handed-over` diverges;
  - the rust edition started with SIGUSR1 ignored: all 9 child cases diverge, on that bit only (0x200);
  - the Python edition's mask reset made a no-op: `child/signals-blocked/python/none-handed-over` fails with `SigBlk` 0x4002.
