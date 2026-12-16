---
title: 'wrkviz-export-temp-dirs-leak: a stopped archive export leaves its uncompressed temporary directories behind'
status: open
priority: 2
issue_type: bug
labels:
- wrkviz
created_at: 2026-11-22T21:05:00-05:00
updated_at: 2026-12-15T06:15:00-05:00
---

# Description

The combined archive export renders every team, uncompressed, into a host temporary directory (a Python TemporaryDirectory under the system temp dir), and the normalize step uses mkdtemp. When a run is stopped (a signal, a disk-floor stop, a scope kill), those directories are never removed: two decompressed export directories from earlier stopped runs were found left behind on a host, each holding a full uncompressed render.

# Design

- Put every temporary render under the run's own state directory (or honour TMPDIR) so it is counted against the run's disk budget and removed with it.
- Clean up on SIGTERM and SIGINT, and sweep stale render directories from earlier runs (by owner process liveness) at the start of the next run.
- Report the bytes reclaimed.

# Acceptance Criteria

- A test stops an export mid-render with SIGTERM and finds no temporary directory left behind.
- A second run removes the leftovers of an earlier killed run.

# Notes

Reported by a consuming team running the archive rebuild under disk watchers; filed by the coordinator.

## Slice 2026-12-15

Combined export in both editions renders under `output/.wrkviz-render/render-<pid>-...`, sweeps dead owners at start (live, reused, foreign, and symlink entries kept), and reports `temporary_bytes_reclaimed`. Python SIGTERM and SIGINT become cleanup exceptions. Still open: Rust signal-time cleanup (its leftovers are swept next run) and the Orc decompressed temporary root, which has no run state directory at its call site.

Review fold: render root is gitignored before creation and held in GC, symlink roots refuse, one pid grammar, apparent bytes only after proven removal, Rust unit and seeded twin export tests. Acceptance is not met by the Python signal unit test alone; SIGTERM mid-export and Rust signal-time remain unproven.

Rust signal-time cleanup now matches Python's outcome through a watcher thread: SIGTERM or SIGINT removes the run's own render directory and exits with 128 plus the signal. A subprocess test holds a render open, signals it, and finds no directory. Still open: a full export stopped mid-render in either edition, and the Orc decompressed temporary root.
