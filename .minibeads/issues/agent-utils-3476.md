---
title: 'farmd: a Linux update whose program dies before our code runs is never undone'
status: open
priority: 2
issue_type: bug
created_at: 2026-12-28T09:17:55.395302021+00:00
updated_at: 2026-12-28T09:17:55.395302021+00:00
---

# Description

A Linux worker that updates itself counts its starts and puts the previous program back after three starts without an answer from the farm (`rs/farmd/src/update_trial.rs`). That code is inside the new program. A release that dies before it runs (wrong CPU level, damaged file, crash during start) can never undo itself: systemd restarts it for ever and the machine is lost to the farm until somebody logs in.

Measured 2026-12-28 with real programs (0.67.1 on a throwaway server): a stand-in program that answers `--version` and `ping` but exits when started as a worker was installed and not taken back. The other cases passed: a program that doesn't answer `--version` is refused, and one that starts but refuses the settings is taken back after three starts.

What protects today: the two calls before the swap (`--version`, `ping`), and the operator's rule that a release runs on the operator's own machines for a full day first.

## Proposal

1. **Before the swap:** start the downloaded program once more with this worker's real settings in a mode that loads them, contacts the farm and exits without claiming a job. That covers most of what kills a program early, and it needs no change on installed machines.
2. **After the swap, outside the new program:** the running worker writes a small shell script and a systemd drop-in (`ExecStopPost=`) beside its unit. The script restores `.prev` when the pending marker is older than five minutes and the program has never counted a start. Installed machines get both from the last program that still works, so no owner has to do anything.

Step 1 first; step 2 only if step 1 leaves a case we have really seen.

## Acceptance

The rehearsal's two "dies at start" cases end on the previous version, with the next job done, and the good update still ends on the new version.
