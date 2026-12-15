---
title: 'farmd-doctor-state-permissions: the governed doctor probe creates worker state 755, which the worker then refuses'
status: open
priority: 2
issue_type: bug
labels:
- farmd
created_at: 2026-12-15T07:45:31+00:00
updated_at: 2026-12-15T08:17:20+00:00
---

# Description

[spacecraft-preview] Running governed `farmd doctor` before the worker
has ever run — the order the runbook prescribes — leaves the worker
unable to start. On the measured host the doctor probe created the
worker's state directory mode 755, and the worker then refused it as
must-be-700, in a restart loop under its unit. The check that exists to
prove a box can run jobs is what made the box not run them, and the
refusal names the mode without naming who created it, so the operator
goes looking at their own provisioning. Under #3008 job-farm-prototype,
as a follow-on from the doctor probe in #3077 farmd-fuse-trunc-probe.
The number was verified free before filing (no 3079 file or reference in
this tree or on current main, below the 3200 block; assembly may
renumber it beside parallel lanes).

Verified in code at main (`0effcbfcb`), and the chain is short.
`doctor_lines` sends a governed config's real `state_dir` to the mount
probe (`rs/farmd/src/governor.rs:2007`), deliberately, because attempts
live there (`rs/farmd/src/governor.rs:1983`). `probe_ext4_image` then
creates `<scratch>/.farmd-disk-probe-<unique>/work` with a plain
`create_dir_all` (`rs/farmd/src/governor.rs:2284`,
`rs/farmd/src/governor.rs:2287`), so an absent `state_dir` is created as
a side effect, at umask-default mode — 755 under a typical 022. Cleanup
removes only the probe subdirectory
(`rs/farmd/src/governor.rs:2310`), leaving the wide state root behind
whether the probe passed or refused. The worker's first act is
`secure_state_root(&cfg.state_dir)` (`rs/farmd/src/worker.rs:767`),
which creates an absent root 700 but refuses an existing wider one as
`state-permissions: ... must be 700 (chmod 700 it)`
(`rs/farmd/src/lib.rs:163`, `rs/farmd/src/lib.rs:171`). Doctor first,
worker never — and the loop is unbounded in practice because the unit's
start limit does not take effect as printed
(#3080 farmd-unit-startlimit). An ungoverned config, or
`disk_quota: "none"`, never probes and never creates anything
(`rs/farmd/src/governor.rs:2004`), which is why this only bites the
governed enrollment path.

# Design

Whoever creates a state root creates it the way its owner requires, or
does not create it. The doctor path calls `secure_state_root(state_dir)`
before probing: an absent root is created 700 exactly as the worker
would have, an existing 700 root is untouched, and an existing wider
root is named by doctor as `state-permissions` — a doctor finding and a
nonzero verdict — instead of being silently probed under, silently
chmodded, or left for the worker to trip over later. Doctor claiming
the quota while the worker cannot open the state is the same false
healthy the mount probe was added to end.

The fix belongs at the doctor layer, not inside `probe_ext4_image`. The
probe's other callers are the test capability gates, which pass a shared
`TMPDIR` (`rs/farmd/tests/governor.rs:304`, and the containers gate
likewise); a `secure_state_root` inside the probe would refuse those
outright and skip the governed suites everywhere. `probe_ext4_image`
keeps its scratch contract — it may assume the directory it is given,
and its doctor caller is the one that knows the scratch is a state
root. Not creating the state at all (probing elsewhere, or refusing an
absent root) is the weaker alternative: the probe is only evidence
about attempts if it mounts where attempts live, and refusing an absent
root would make doctor useless in exactly the pre-enrollment order it
is for. If the fixer chooses it anyway, the issue records why.

# Acceptance Criteria

- Governed doctor against an absent `state_dir`, under a typical 022
  umask, leaves the root mode 700 whether the mount probe passes or
  refuses, and a worker started afterwards accepts it; a test covers
  the absent-root case without needing a correct FUSE stack.
- Governed doctor against an existing 755 root names
  `state-permissions`, exits nonzero, and neither chmods it nor probes
  under it as if healthy; an existing 700 root and the ungoverned /
  `disk_quota: "none"` paths behave as before.
- The test capability gates that probe under a shared `TMPDIR` still
  run: `probe_ext4_image` itself gains no state-root requirement.
- Operations text that says doctor writes under `state_dir` also says
  it creates an absent root 700 and refuses a wider one, so the
  runbook's doctor-then-worker order reads as safe on purpose.
- Patch version bump and changelog line per `rs/farmd/AGENTS.md`.

# Notes

## Implementation note (2026-12-15, unrun)

[spacecraft-preview] Implemented in farmd 0.10.1, with #3078
farmd-credential-location and #3080 farmd-unit-startlimit; left open
because no test, build, or gate was run (light checks only: rustfmt,
`sh -n`, a static unit verify). `doctor_lines` now calls
`secure_state_root(state_dir)` before `probe_ext4_image` on the
ext4-image path only, so an absent root is created 700 whether the
probe passes or refuses, an existing wider root returns the
`state-permissions` error as the quota line with `quota_ok` false —
the nonzero verdict — and is neither chmodded nor probed under, and
`disk_quota: "none"` still creates nothing. `probe_ext4_image` itself
is untouched, so the shared-scratch capability gates keep their
contract. Doctor help, the user guide, and both operations passages
(enrollment order and the mount probe) say so. The unrun unit test
`doctor_creates_absent_state_700_and_names_a_wider_one` needs no FUSE
stack: a pinned fuse2fs that is not there refuses the probe by name,
and it covers the absent root (700, then accepted by the worker's own
`secure_state_root`), an existing 755 root (named, unhealthy, mode
untouched, no probe directory created), an existing 700 root, and
`none` creating nothing. Risks until it runs: it does not set the
process umask (parallel tests share one), so 700 is asserted under
the suite's umask rather than a forced 022; and `doctor_lines` also
runs `systemd-run --help` and the presence probe, here a file probe
at an absent path, so a host where those behave unexpectedly could
still surprise the test even though its assertions do not depend on
them beyond the refusal verdict.
