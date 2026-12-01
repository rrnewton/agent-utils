---
title: 'wrkslots-ns-operator-identity-torn-read: three seal-ownership tests read their namespace helper''s JSON file before it is written'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- wrkslots
- tests
- flake-triage
created_at: 2026-12-01T09:57:00-05:00
updated_at: 2026-12-01T09:57:00-05:00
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
