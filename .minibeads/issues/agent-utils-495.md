---
title: 'revive-stat-parse-flake: a revive dry run can be blocked by an unparsable process stat in the cross differential'
status: open
priority: 2
issue_type: bug
labels:
- agentctl
- flake
- validation
created_at: 2026-10-24T12:38:03.782271146+00:00
updated_at: 2026-12-13T13:24:16.000000000+00:00
---

# Description

[opus 5.5] Found by #494 test-time-agent-utils on 2026-10-24, in a full-graph gate on the loaded validation host: cross.agentctl.differential failed with one divergence out of 760, primary/revive/rust-to-python/ready/dead-dry-run/plan: one edition's revive dry run returned action "blocked" with reason "cannot parse process stat for pid N" instead of a plan. That message comes only from parse_process_stat in rs/agentctl/src/client.rs, which refuses a /proc/<pid>/stat read that is empty or truncated, as a read of a process exiting at that moment can be. The commits under test did not touch the cross harness or agentctl's runtime code, and the step passed in the previous gate of the same tree and the baseline gate. Log kept at /tmp/cl-topt-au/gate3-revive-flake.log on the validation host. Suspect: a revive harness process the fixture just retired is read between its exit and its reaping; the Rust edition reports a parse failure where the Python edition (or a retry) sees an exited process.

# Acceptance Criteria

A process that exits while its stat is read is classified the same way by both editions (exited, not unparsable), with a test that reads a stat of an exiting process; the revive dry-run case passes repeatedly under load.

## Second site, and what has changed since

[spacecraft-preview] 2026-12-13, from #499 agentctl-fixture-poison-flake, whose acceptance asked for this test to be named here. The same message was seen in a unit test, not only in the cross differential: on 2026-10-24 a full-graph gate of 0e438c48 on the loaded validation host failed `client::tests::real_supported_shell_with_background_descendant_is_not_idle` in `rs/agentctl/src/client.rs`, which panicked with AdapterError "cannot parse process stat for pid N" (Unavailable) while holding the `EXECUTABLE_FIXTURE` guard, so a second test then failed on the poisoned lock. That second failure is fixed and closed under #499 agentctl-fixture-poison-flake; the stat reading itself was not touched there. Both tests passed 3 of 3 alone and the next gate of the same tree passed, as with the revive case above.

Whoever takes this should re-judge it against the current readers before building anything, because they are not the ones either issue was filed against. `parse_process_stat` now lives in the agent-queue crate and `rs/agentctl/src/client.rs` only maps its error; #1495 revive-differential-proc-stat-parse-under-load classified a record that cannot be opened, reads back empty or vanishes on the bounded re-read as a process that exited, in both editions, while a record that stays readable and unparseable still refuses; and #1506 rust-client-proc-readers-under-load made the descendant scan treat a vanished or empty record as exited and a malformed one as inconclusive, so `process_has_no_descendants` no longer errors at all. That may already be this issue's whole substance. It is left open here, because its acceptance also asks for the revive dry-run case passing repeatedly under load, and no such run was made for this note.
