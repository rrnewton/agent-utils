---
title: 'wrkslots-same-user-cargo-home-followups: Rust mirror parity gaps left by the same-user cargo-home teardown'
status: open
priority: 2
issue_type: task
assignee: unassigned
labels:
- wrkslots
- validate
- cleanup
created_at: 2026-12-01T14:13:30-05:00
updated_at: 2026-12-01T14:13:30-05:00
---

# Description

#2597 validate-cargo-home-same-user-teardown taught validation teardown
to remove a caller-owned private cargo home without a root-owned sticky
parent, in both the Python edition and the wrkslotsd mirror. The cold
reviews of that change left five parity gaps in the Rust mirror, none of
which weaken the Python behaviour; each leaves state less clean than the
Python edition leaves it, or refuses where the Python edition proceeds:

1. When the Rust sticky route's `begin_exclusion` or
   `assert_excluded_unused` refuses (validation_exclusion.rs), the fence
   is left standing; the Python edition rolls the fence back, restoring
   the home to its canonical path for the next retry.
2. Rust fence rollbacks discard their error
   (`let _ = rollback_validation_fence`), so a failed rollback is
   indistinguishable from a clean one; the Python edition reports the
   rollback failure alongside the refusal that caused it.
3. `clear_private_home_dir` deletes earlier entries before refusing on
   a mount inside the home; the Python edition's bound clear validates
   the whole tree first and refuses with nothing deleted.
4. The new Rust tests write under `std::env::temp_dir()`, which is a
   shared sticky directory unless TMPDIR redirects it; they should use
   a scratch directory, as the Python tests' private layouts do.
5. Rust recover never implements `--discard-partial`
   (recover_main_write.rs runs `refuse_partial_state` and then ignores
   the flag), so under Rust the flag refuses on temp leftovers exactly
   as at base; the Python edition discards the leftovers and proceeds.

# Design

Bring the mirror to parity item by item, keeping verdicts identical to
the Python edition:

- Roll the fence back when the Rust sticky begin or unused-check
  refuses, and surface a rollback failure with the refusal.
- Give the Rust same-user clear the same two-phase shape as the bound
  clear it mirrors: validate identities and mounts over the whole tree
  before deleting anything.
- Point the new Rust tests at a scratch directory instead of the shared
  temp dir.
- Implement `--discard-partial` in Rust recover with the same leftover
  shapes and refusal text as the Python edition, ahead of journal
  recovery (and ahead of any refusal the same-user pre-lock pass could
  raise, matching the Python order).

# Acceptance Criteria

- A refused Rust sticky begin or unused-check leaves the home at its
  canonical path with the journal at the prepared phase, as in Python.
- A failed Rust rollback names the rollback failure alongside the
  original refusal.
- A Rust same-user removal that meets a mount inside the home refuses
  with every entry still present.
- The Rust same-user tests create nothing under the shared temp dir.
- Rust `recover --discard-partial` discards the same leftover shapes
  as Python and then proceeds, with a test beside the Python one.

# Notes

Filed 2026-12-01 from the #2597 cold reviews; the number is from the
coordinator. The Python-side review items from the first cold review
(per-level mount identity in the verdict walk, sealing the held home
before the census, the fresh-recover verdict's lock placement, and the
remaining swap-race tests) ride along in this issue's lane unless the
coordinator splits them out.
