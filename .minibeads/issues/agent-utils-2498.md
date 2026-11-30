---
title: 'nested-git-audit-verdict-deletable: the nested-git policy differential sometimes gets DELETABLE from the audit where the census should leave the expired row UNKNOWN'
status: open
priority: 1
issue_type: bug
assignee: cl-flaketriage
labels:
- wrkslots
- tests
- census
created_at: 2026-11-28T15:30:00-05:00
updated_at: 2026-11-30T16:25:00-05:00
---

# Description

`py/wrkslots/tests/test_validate_nested_git_policy.py::test_audit_and_validation_removal_agree_on_one_tree` builds a validation slot whose cache holds nested Git metadata that reaches outside the cache. It marks the owner dead and asserts that the audit row's verdict is UNKNOWN: what the census found leaves the expired row's state unknown (#1107).

Twice on 2026-11-28 the audit returned DELETABLE instead (`assert 'DELETABLE' == 'UNKNOWN'`), with the session git stand-in on (no fallback):
- the `[core-worktree]` parameter, gate 1795890126740230136-2a0515e3, `python.wrkslots.shard-1`;
- the `[linked-worktree]` parameter, gate 1795894776097312074-bd122e61, `python.wrkslots.shard-1`.

Both passed in solo reruns on the same commits. The `[linked-worktree]` parameter also failed once before the stand-in, in an earlier #2065 gate.

So under some host condition the audit's census does not leave the row UNKNOWN, and the row is judged deletable. The cause is not established.

# Design

- Repro first: run the case repeatedly in its shard's wrapper on a busy host (with process churn, as for #2488). On a failure, capture the census evidence the audit used for that row.
- Name the cause. Then fix the product, if the audit can clear a row it should not, or the test, if its premise depends on host state.
- No wall-clock budget; no new persisted field.

# Acceptance Criteria

- The cause is named from a reproduction.
- The case passes on a busy host in its namespaced shard, in a gate.

# Notes

Filed by `cl-flaketriage` at the coordinator's request (2026-11-28; number pre-assigned), after the second occurrence. The first is noted in #2065.

Related:
- #1107: the audit's unknown state after a census.
- #2065: the hot-host census tests.

2026-11-30, cl-flaketriage for coordb: observe-only, no fix without a cause.
- Repro attempt on main (ab8219823): all 7 parameters of `test_audit_and_validation_removal_agree_on_one_tree`, 20 runs (140 cases), in the shard's own user and PID namespace (`unshare --user --map-root-user --pid --fork --mount-proc` plus `scripts/pid_namespace_init.py`), under nice. Every run passed, 76 to 87 s each, at load1 156 to 197. That never reached 237, so there is no hot-host claim.
- Every retained gate red of this test:
  - 1795890126740230136-2a0515e3 on c949532ed (`[core-worktree]`) and 1795894776097312074-bd122e61 on ee2fff80c (`[linked-worktree]`), both 2026-11-28: the two recorded above;
  - 1795960370912799041-1f7ee6f5 on efac9ec0a (`[git-link]`, 2026-11-29). That was #2309's own gate, and f2e428ecb fixed it, so it is not evidence for this issue.
  - None since 2026-11-29 9:33 AM ET.
- Since ee2fff80c, nothing has changed the git stand-in, the wrkslots test conftest or this test, and f2e428ecb (#2309) is the only `cli.py` change to the nested-Git judging.
- What a red means: the nested-Git judge turns every failure into a refusal (UNKNOWN). A DELETABLE row therefore means the audit's judgment of the verified cache never ran, returned early, found no such `.git` in the census, or ruled the repository disposable. Which one is not yet shown.
- The diagnostic in 46101fc1e (gate queued) makes the next red name its branch: the first assert prints the row's cache fields and what `_judge_audited_nested_repositories` and `_judge_nested_git_repository` saw and did.
