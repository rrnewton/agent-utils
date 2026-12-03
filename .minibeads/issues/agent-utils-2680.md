---
title: 'wrkslots-ns-operator-identity-torn-read: three seal-ownership tests read their namespace helper''s JSON file before it is written'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- wrkslots
- tests
- flake-triage
created_at: 2026-12-01T09:57:00-05:00
updated_at: 2026-12-03T08:09:00-05:00
closed_at: 2026-12-03T08:09:00-05:00
---

# Description

Owner rule 346: every gating check passes on a hot host. `python.wrkslots.host-1` failed on a gate of an unrelated head (2026-12-01, the #2536 pair befa481a2) in `py/wrkslots/tests/test_validate_batch_seal_ownership.py::test_namespace_local_operator_pid_is_not_proven_dead_from_the_host` with `json.decoder.JSONDecodeError: Expecting value: line 1 column 1 (char 0)` on the empty string.

Cause: a torn read in the test. Its inline namespace helper writes `ns-operator.json` with `pathlib.Path.write_text` (line 954), which creates the file and then writes it; the test's poll loop leaves as soon as the file exists and reads it (line 975), so on a busy host it can read the file between the create and the write. Two more tests in the file use the same helper pattern: `test_host_recover_never_retires_a_live_namespace_batchs_seal` (writer line 1089, read line 1110) and `test_a_killed_namespace_batch_is_recoverable_with_the_override` (writer line 1238, read line 1259).

The product has no such race: no product code writes or polls these files. The operator identity is read live from the kernel by `_read_process_identity` (`py/wrkslots/cli.py`), and the validation-batch seal journal that records it is written by `_write_validate_batch_seal_journal` through `_atomic_write_json` and `_atomic_write_bytes` (an exclusive temporary file, fsync, then `os.replace`), so a reader sees the old or the new seal, never a torn one. Line numbers are at main 5b96ed514.

# Design

- Each of the three helpers writes its JSON to a temporary file beside the target and renames it into place with `os.replace`, so the file appears only whole; or each poll waits for the file to parse as the expected JSON object (a condition wait, the same hang backstop).
- Every assertion of the three tests stays as it is; this is a safety component, so the change touches only how the tests learn the helper's identity record.

# Acceptance Criteria

- The three helpers publish their identity file atomically (or the polls wait for parseable JSON), with a short comment naming the torn read.
- The three tests pass repeatedly with the host above 75% CPU (runs and load1 in Notes), and the rest of the file is unchanged.

# Notes

Filed 2026-12-01 by cl-flaketriage for coordb; the number is from coordb. Same family as the torn admission-state reads fixed in gate.py by #1954. Related: owner rule 346.

2026-12-03 (cl-flaketriage): the fix is 88178bfe4. Each of the three helpers writes `<file>.part` and renames it into place with `os.replace`, so the file appears only whole. A comment names the torn read, and every assertion is unchanged.

Focused runs on 88178bfe4: 10 rounds of the three tests, all passed, 30 of 30. They ran with no-new-privs set and the wrkslots sudo guard on; no test was skipped. Per run, load1 was:

| run | start | end |
|---|---|---|
| 1 | 160.5 | 158.8 |
| 2 | 158.8 | 160.2 |
| 3 | 160.2 | 170.2 |
| 4 | 170.2 | 170.1 |
| 5 | 170.1 | 171.8 |
| 6 | 171.8 | 162.8 |
| 7 | 162.8 | 161.1 |
| 8 | 161.1 | 160.7 |
| 9 | 160.7 | 155.1 |
| 10 | 155.1 | 159.4 |

Those runs show only that the change breaks nothing. They are not the fix's proof under load. The fix is structural: the identity file now appears only whole, by rename, so no reader can see it created but not yet written, at any load. The quota rounds below are the load proof the Acceptance Criteria ask for.

Hot-line evidence, 2026-12-03, asked for in review. The host was under the load1 237 line, so each round ran starved in its own transient CPU-quota scope (CPUQuota=25%, a quarter of one CPU), with no-new-privs set and the sudo guard on. That made each round take 81-109 s instead of about 21 s.

The fix (88178bfe4), 10 rounds of the three tests: all passed, 30 of 30, and none tore.

| round | load1 start | load1 end | result |
|---|---|---|---|
| 1 | 181.9 | 225.5 | 3 passed |
| 2 | 225.5 | 204.0 | 3 passed |
| 3 | 204.0 | 220.3 | 3 passed |
| 4 | 220.3 | 197.7 | 3 passed |
| 5 | 197.7 | 189.9 | 3 passed |
| 6 | 189.9 | 192.6 | 3 passed |
| 7 | 192.6 | 185.2 | 3 passed |
| 8 | 185.2 | 191.2 | 3 passed |
| 9 | 191.2 | 192.9 | 3 passed |
| 10 | 192.9 | 189.7 | 3 passed |

The old file (88178bfe4~1, main before the fix), the same way: it tore once in 10 rounds. Round 3 failed `test_namespace_local_operator_pid_is_not_proven_dead_from_the_host` at its read (line 975) with `json.decoder.JSONDecodeError: Expecting value: line 1 column 1 (char 0)`. That is the gate's signature, which proves the cause. Rounds 1-2 and 4-10 passed. load1 ran 157-195 across those rounds.

## Resolution

[claude-opus-5-5, cl-flaketriage] 2026-12-03: landed on main as 2e6648282 (the fix) through 218b935cf, three commits. They replay the gated tree 56af114d4, and the change's files are identical to it. That tree passed a path-selected gate: 75 steps, none failed or incomplete. The selection covered py/wrkslots (component wrkslots, all 16 shards and the 3 host shards), with no unclassified-path fallback. Each of the three helpers now writes `<file>.part` and renames it into place with `os.replace`, so a reader never sees the identity file created but not yet written. Every assertion is unchanged.

Load proof, run in CPUQuota=25% scopes: the fix passed 10 of 10 rounds of the three tests (30 of 30) with no tear. The old file tore once in 10 rounds, with the gate's exact signature (`JSONDecodeError: Expecting value: line 1 column 1 (char 0)` at its read), which proves the cause. Ten rounds at the host's load (load1 155-172) also passed, 30 of 30.
