---
title: 'local-ci-hub-s5-run-engine: admission, exact-commit runs, lifecycle, newest-green/first-bad'
status: open
priority: 1
issue_type: task
assignee: mu-rustport
labels:
- local-ci-hub
- rust-primary
created_at: 2026-11-29T10:14:55-05:00
updated_at: 2026-11-29T10:14:55-05:00
---

# Description

Slice S5 of the #1365 parity plan. After S4 (#2537, landed 2026-11-29) the Rust edition can append, spool, publish and read back qualifying receipts, but nothing in it can start a validation run: there is no run engine, no admission, no checkout materialization, and no run lifecycle beyond the registered `local-ci-hub/run/v1` handle type. The Python edition has a runner, but it executes in place (its records honestly stamp `commit_anchored: false`) and writes admission floor evidence of kind `none`, which the qualifying predicate refuses — so it is a semantics reference for lifecycle and exit classes, not an engine to copy.

S5 makes the Rust edition run validations end to end: admit under configured limits, materialize an exact-commit clean checkout, execute the configured validate command (per cell when configured), construct the terminal `run.result` row (top-level `profile` and `selection_mode`), spool and publish it through the S4 writers, and answer `newest-green` / `first-bad`. A run that cannot prove its floor or its exact commit writes no qualifying row. Exit class 75 (could-not-run) is never a failure row and never a pass.

# Design

- Prior art is binding where it exists: the host-limits file and live admission of #1754 (closed, Python edition), the run handle format of #1770 (`local-ci-hub/run/v1`, one Rust schema source, verdict and cleanup state orthogonal), and the receipt fields of #1806 (schema-6 terminal records, canonical result spellings). New fields are additive and stay readable by the consumer's pinned older reader.
- Materialization (coordinator leaning, to be confirmed by the step-0 audit): plain `git worktree add --detach` at the exact commit under the configured state root as the generic default; wrkslots, if ever, is a later optional adapter. Every created checkout is journaled in the run handle before it is created, so a kill at any point leaves cleanup debt in the handle, never silent litter.
- Admission v1 (coordinator leaning): slot count + disk floor + gate-run count, with config keys kept forward-compatible with the full host-limits mirror. No live headroom sampling unless the audit shows correctness needs it; anything added later is condition-based, never wall-clock budgets. The current-main floor is observed under the admission lock at record time; a run that cannot prove its floor writes no qualifying row.
- Lifecycle: `run start` (synchronous first; detached start in the lifecycle step), `run list`, `run status`, `run stop`, `run sweep` over the handle records. Stopping kills the run's whole process group; liveness is lock/process-group ownership, never a bare stored pid. Cleanup state moves independently of the verdict state.
- Steps land separately, in this order: (0) read-only audit table of verbs/exits/config against the consumer and Python references; (1) `newest-green` / `first-bad` with their exit dialects (0/3/4 and 3/4/75) plus read-only handle list/status; (2) admission + exact-commit checkout + synchronous run + writer-constructed rows (this also fixture-pins #2537's remaining top-level row duty); (3) detached start, stop, and sweep with deferral semantics. Cold reviews at steps 2 and 3.

# Acceptance Criteria

- Toy repository end to end, entirely in Rust: `run start --wait` at an exact commit materializes a clean checkout, runs the configured validate command, and the appended+published row then qualifies through `receipt verify`; a dirty or moved checkout can never produce a qualifying row.
- Admission honours the configured slot cap and disk floor under concurrent starts: refusal is exit 75 with no checkout and no failure row; an admitted run's floor evidence is observed under the lock and judges exactly as the predicate requires.
- Lifecycle: start/list/status/stop/sweep transitions match the reference verbs and exit classes; stopping a run kills its whole process group; a killed runner leaves journaled cleanup debt that sweep retires without touching the recorded verdict.
- `newest-green` and `first-bad` answer golden fixtures including flaky/unknown tips, with the reference exit codes; absence is never green.
- Writer-constructed `run.result` rows carry top-level `profile` and `selection_mode`, fixture-pinned.
- No gating test waits on wall-clock progress budgets (condition waits with generous backstops only); focused crate tests, `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` pass per step.

# Notes

Slice S5 of the #1365 campaign; number pre-assigned by the coordinator (2026-11-29). Sequenced after #2537 per the parity plan. Step 0 (audit only, no code) starts on the coordinator's go; the coordinator's leanings on materialization, admission scope and floor evidence are recorded in the Design section for the audit to confirm or argue.

Step 1 follow-ups recorded 2026-11-29 from the fourth cold review, to land as step 1b (the first commit after step 1): parse `cell:` queries as a JSON array compared as strings and refuse an unparseable one, with help/docs/hint showing a quoted example (today the documented slash form and harmless formatting variants silently match nothing); print matched identities one per line; test canonical non-comparing typed-cell states as non-evidence; drop the always-empty `name` from typed-cell identities or document its trailing empty string; refuse non-string identity fields instead of folding them to empty; print `branch=` in first-bad text output. Carried nits from the same review: the comma-joined `matched=`/spaced `hint=` human fields, `AMBIGUOUS` sharing exit 2 with usage errors, device nodes being opened before their type check, silent `origin/HEAD` fallback, and a qualified query that matches nothing being indistinguishable from a typo.

Step 1 + 1b landed 2026-11-29 as `5bca95098` (six-commit stack; full gate red only on the known-red `vibe-talk.check.discuss-browser`, green on its solo rerun).

Step 2 landed 2026-11-29 as `6fc443468` (six commits; full gate green on `3c0156c71`, failed and incomplete empty): the evaluated generic floor evidence (`local-ci-hub/admission-floor/v1`, ten keys including the required `fetched` boolean, `current-main` only, one shared validator behind `row_qualifies` and qualified-rows, fail-closed on malformed/unbound evidence and on any other contract), admission (life-lock slot counting, cleanup-debt bound, disk floor; the floor fetched before the lock, observed and ancestry-proven under it), journal-first exact-commit materialization in a detached worktree, synchronous `run start --wait` (process-group containment with a disarmable kill guard, streamed log, result adapter, writer-constructed `run.result` rows with top-level `profile`/`selection_mode` at both levels — closing #2537's remaining top-level-row duty), and `run verify-floor` re-proof at the CLI layer. Could-not-run (admission refusal, unprovable floor, drift, deadline, signaled validator) writes a terminal handle and no ledger row.

Step 3 lands as five slices, each separately gated and reviewed: 3a sweep + orphan reconciliation + lock-ownership liveness, 3b clone materialization with its own ref store (plus the dirfd-relative removal walk deferred from 3a), 3c detached start, 3d stop, 3e the #1754 host-limits file with hard bounds only. CPU/memory live charging waits for a later run-scope slice (its own issue): the engine has no cgroup/systemd scope for `run_scope.*` to bind to today, and sampled headroom admission would refuse ordinary work on hot hosts.

Step 3a landed 2026-11-30 as `10f283f2d` (seven commits `db9e4a8d4`..`10f283f2d`; the full gate failed only four vibe-talk browser steps and their solo rerun passed all four): `run sweep` terminalizes runs nobody owns and retires their journaled checkouts, oldest debt first, idempotently and safe against concurrent sweeps, deciding under the admission lock and retiring outside it under each run's claim lock; a per-run claim lock closes the Admitted window between the run-id claim and the life lock; `run list`/`run status` report liveness from lock ownership (live/orphaned/terminal/invalid), never a stored pid; a crash in the row-appending window stays Recording as `row-append-unknown` for `run sweep --resolve` instead of an invented could-not-run; kept-needs-operator debt (unknown verdicts, gitless leftovers, unknown materialization kinds) does not eat the cleanup admission budget. Retirement containment is judged against the canonical state root captured at layout validation, `git worktree remove` runs only from the configured source repository, and the threat model (static on-disk confusion, not an active same-user racer) is in the README. Half-removed gitless checkouts stay cleanup-pending until 3b's dirfd walk.
