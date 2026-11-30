---
title: 'validate-cargo-home-same-user-teardown: validation teardown refuses a caller-owned private cargo home and leaks it, blocking its lease slot'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- wrkslots
- validate
- cleanup
created_at: 2026-11-30T12:29:55-05:00
updated_at: 2026-11-30T12:29:55-05:00
---

# Description

Each failed validation run leaks one private cargo home (about 2.4 GB) and
blocks a cargo-home lease slot until a hand cleanup.

The validation teardown (the wrkslots validation cleanup behind validate-run,
and any mirror of it) refuses to remove a caller-owned mode-0700 cargo home
under `<project>/ignored/validate/cargo-homes/`:

```
REFUSED: validation exclusion found no trusted root-owned, same-filesystem
sticky parent for .../.validate-cargo-XXXX.ownerless-validate.<id> ...
found 0 qualifying candidates: <shared dir> (uid 0, gid 0, mode 1777 ...):
validation exclusion root is on another filesystem
```

with a remedy asking for a root-owned mode-1777 directory (sudo). The home is
then retained, and the cargo-home lease refuses any slot whose link still
names an existing home, so one failed run permanently consumes one lease slot
as well as the disk.

The root-owned sticky exclusion root defends against another user swapping
paths during an ownerless cleanup. That defence is only needed when the path
crosses a directory another user can write. A caller-owned private home under
a caller-owned, non-shared parent chain has no such exposure, yet teardown
refuses it exactly as it refuses a home under a shared sticky directory.

# Design

Teardown keeps today's trusted root-owned sticky-parent path unchanged, and
additionally accepts a home for fenced, no-follow removal when all of these
hold:

- the home is owned by the caller (effective uid);
- the home's mode is 0700;
- every ancestor directory from the home's parent up to the mount (filesystem)
  root is owned by the caller or root and has no group-write and no
  other-write permission bit — in particular no shared sticky directory in
  between.

Anything failing those checks keeps today's refusal exactly; nothing weakens
for shared or multi-user parents, and the existing root-owned sticky path
still serves those.

The check is fd-relative where it can be: open the parent chain with
`O_NOFOLLOW|O_DIRECTORY` and `fstat` each level, rather than trusting path
strings, so a swapped or symlinked component is refused instead of followed.

Tests use a fake or temporary layout only — never another team's tree, never
sudo, never a real second user. A different owner is simulated through a
check seam (an injectable owner/euid), not by creating foreign-owned files.
No wall-clock budgets (owner rule 346).

Two lock-scope requirements ride along with the fix (evidence in Notes):

- Decide the exclusion verdict (root-sticky OR the same-user rule above)
  BEFORE taking the shared wrkslots lock. A home that will be refused must
  refuse without the lock, promptly — not after minutes holding it.
- Find what in the ownerless removal path does minutes of work under the
  lock even when it ends refused, and move any slow phase outside the lock.
  Measure in load-invariant terms (syscalls, files walked), not wall time.

# Acceptance Criteria

- A same-user mode-0700 cargo home under a same-user mode-0755 parent chain
  is removed by teardown, and its cargo-home lease slot is freed for reuse.
- The same home under a group-writable or other-writable ancestor is refused,
  with today's refusal unchanged.
- A home owned by another uid (simulated through the check seam) is refused.
- A symlinked home, or a symlinked parent component, is refused.
- The existing root-owned sticky-parent acceptance and refusal behaviour is
  unchanged, and the focused wrkslots / validate suites pass.
- The exclusion verdict is decided before the shared wrkslots lock is taken:
  a home that will be refused is refused without holding the lock.
- The slow phase of the ownerless removal path runs outside the lock,
  evidenced in load-invariant terms (syscalls, files walked), and a refused
  removal does no minutes-scale work under the lock.

# Notes

Filed 2026-11-30; the number is pre-assigned. Reported from a consuming
validation setup where each failed run leaked one home and one lease slot
until a hand cleanup.

Lock evidence from the reporting setup's cleanup runs (2026-11-30): each
validation teardown held the shared wrkslots lock for about 6.4–7.0 minutes,
and other lanes' heartbeats were refused (lock busy) inside those windows.
Per teardown, about 2.3–2.4 minutes sat in the ownerless removal of the
private cargo home, refused at the exclusion step above; the checkout and
the cargo home were retained on every attempt, which is how the leaked
homes arise. (The lock files are empty flocks, so "held the lock" for the
census portion is inferred from event gaps and heartbeat refusals; the
cargo-home windows are recorded events. The census portion is tracked by
#2081 wrkslots-census-scope-under-churn, not here.)

Update 2026-11-30: the reporting setup has since created a root-owned
mode-1777 exclusion fence on the same filesystem as its cargo homes, so
today's sticky-parent path now serves it. The same-user rule in Design
remains the no-sudo path for setups without such a fence.
