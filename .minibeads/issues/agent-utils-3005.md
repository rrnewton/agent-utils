---
title: 'gate-temp-scratch-admission: private gate temp honours owned scratch, and heavy gates check free space first'
status: open
priority: 1
issue_type: bug
labels:
- gate
created_at: 2026-12-12T08:20:00+00:00
updated_at: 2026-12-12T08:20:00+00:00
---

# Description

Observed 2026-12-12 ET: the host temp drill area (`/tmp/aut-<uid>`) was
absent at 02:36, held 81.1e9 apparent bytes at 02:45:38, and was emptied by
03:07:57. Free space on the data filesystem fell from 603.1e9 to 590.2e9,
below the owner's 600 GB floor, then recovered 7.8e9. A later check the same
morning again showed gate pytest workers under `/tmp/aut-<uid>/...` despite
the lane's configured `TMPDIR`. Apparent bytes include sparse files, so they
are not allocated bytes; the free-space fall is the allocated evidence.

Root cause, from code, not guessed:

- Ordinary runs: `scripts/private_tmp.py` `base_dir()` honours only
  `$AGENT_UTILS_TMP_BASE`, else `~/.aut`. A lane's `TMPDIR` is overwritten by
  the private root, never consulted for its location.
- The scoped exception is the observed path. `HOST_TEMP_STEPS`
  (`python-lifecycle.*`, `python.wrkslots.shard-*`, `python.wrkslots.host-*`,
  `rust.wrkslots.test`, `repository.check.wrkslots-debug-test`) run under
  `scripts/with-private-tmp --host-temp`. `HOST_TEMP` is literally `/tmp`,
  and `host_temp_base()` is `/tmp/aut-<uid>` unless a test-only base is set.
  The docstring says so: fixtures name `/tmp` as their trusted sticky parent,
  so roots must sit on its filesystem whatever `TMPDIR` says. Interim until
  #2415 wrkslots-tests-temp-independent.
- The bound is per root, not aggregate. `with-private-tmp` polls allocated
  `tree_bytes()` every 10 seconds and stops one command past
  `HOST_TEMP_LIMIT_BYTES` (5e9). Nothing sums concurrent roots, gates, or
  steps, and `scripts/gate.py` admission has no free-space check on the temp
  or checkout filesystem. Several admitted gates can therefore cross a host
  floor together while each root stays legal.
- Cleanup exists for ordinary ends, SIGTERM, and later sweeps of dead-owner
  roots. A SIGKILL leaves the root until a later sweep, by design.

This is a slice and input to #2998 deterministic-resource-provisioning, not a
second ledger. The free-space admission below should land as that ledger's
gate-temp commitment, or as a stopgap it later absorbs, with one owner.

# Design

- Private temp location honours configured owned scratch: an explicit scratch
  temp configuration wins, then a set `TMPDIR` where its path length and
  filesystem allow, then today's default. Never silently use host `/tmp` when
  a scratch temp is configured; a step that truly needs the sticky host parent
  (#2415 exception) names that need in its output, and admission charges it.
- Heavy gate admission checks free space on the actual temp and checkout
  filesystems (statvfs, same filesystem counted once) and refuses or defers
  by name below a configured floor. The refusal names filesystem, free bytes,
  floor, and the commitment it declined. Sparse apparent size and allocated
  size are named separately wherever a size is reported.
- Aggregate temp commitment across concurrent gates is bounded through #2998,
  not per root alone.
- Cleanup on kill: a killed gate's roots are reclaimed promptly by the next
  admission or sweep, and the reclaim is reported with allocated bytes.

# Acceptance Criteria

- With a scratch temp configured, gate and test private roots are under it;
  no step silently writes host `/tmp`. A named sticky-parent exception, while
  it remains, is visible in output and charged to admission.
- A heavy gate below the configured floor on temp or checkout filesystem
  refuses or defers by name before building; at or above it, admission is
  unchanged.
- Concurrent roots cannot together cross the aggregate bound unnoticed.
- Killed-run roots are reclaimed and reported; regression tests cover
  configured scratch, floor refusal, same-filesystem counting, sparse versus
  allocated reporting, and kill cleanup.

# Notes

[spacecraft-preview] Filed 2026-12-12 ET from observed host temp growth and
the code above. Related: #2383 private-run-tmpdir, #2415
wrkslots-tests-temp-independent, #2998 deterministic-resource-provisioning.
