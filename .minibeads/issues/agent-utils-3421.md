---
title: 'nested-worktree-caches: clean-caches and audit walk the configured caches of nested linked worktrees'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-24T01:21:00+00:00
updated_at: 2026-12-24T01:45:00+00:00
closed_at: 2026-12-24T01:45:00+00:00
---

# Description

[galaxy-preview] A slot reached 92% of its 128 GiB ceiling while
`wrkslots clean-caches --only <slot> --dry-run --format json` reported
`cache_bytes: 0`, `paths: []` and no gate reason. The slot held 43
linked worktrees under `<checkout>/.muse/worktrees/*`, and caches at
the configured relative paths inside those trees accounted for
106.528 GiB of the 115.442 GiB used, while the slot's own checkout had
no `rs/target` at all. A careful hand census and reclaim brought the
slot back to 38%, which is exactly the manual work this command exists
to remove. Until the report can see nested linked worktrees, a slot
will keep filling toward its ceiling while the tool says there is
nothing to reclaim, and the disk ladder's remedy — run `audit`, then
`clean-caches` — will keep pointing at an empty list. The slot, team
and host names from that census are deliberately not in this issue,
because none of them changes the product shape.

The 0 in that run had two parts, and only one of them is still open.
The deployed copy was about two weeks behind main, so its cargo
predicate still required `.fingerprint` and missed every new-layout
target that #3001 cargo-build-dir-layout taught main to read. I
checked current main against the one large target the hand reclaim
kept: `_is_cargo_target_dir` accepts it, and the #1042
clean-caches-nested-targets signature walk finds it at its nested
path. Current main doesn't see that same tree's `.mypy_cache` or
`py/.pytest_cache`, though, and it wouldn't see a configured
`rs/target` whose signature is incomplete either. Configured globs
are expanded only at a checkout root, and the slot-wide walk that
goes deeper recognises nothing but cargo's own signature. A cache the
project configured shouldn't need a build tool's marker to count when
it sits inside a worktree Git itself lists.

# Design

- The shared cache plan is the place to fix this, because
  `clean-caches`, the `audit` cache census and the disk ladder's
  remedy all read it. For each checkout in the plan, take the direct
  children of `<checkout>/.muse/worktrees/` that Git lists as linked
  worktrees of that checkout's repository, and expand the checkout's
  configured cache globs inside each one through the same
  `_cache_directories_for_path` a top checkout goes through. Tracked
  source, submodule crossings, symlinks, mounts and checkout identity
  then keep their existing refusals, judged against the nested tree
  itself, and a literal glob still names its path literally, which is
  what lets `_clean_caches_skip_reason` accept an unmarked cache.
- Directory shape alone must not authorise anything. A plain
  directory someone left under `.muse/worktrees/`, a clone of
  another repository, and a stale directory Git no longer lists all
  contribute nothing, since none of them is a worktree of the
  repository whose policy would judge them. A linked worktree that
  Git does list but whose tree can't be verified keeps the ordinary
  refusal, rather than being quietly dropped from the total, and a
  container the plan can't inspect or list refuses the same way in
  both editions, since reading it as empty would publish a complete
  total that's missing every nested cache. The cold
  review caught what that costs at this scale, though: a slot nobody
  named now reports `BLOCKED` with the error under `--yes` instead of
  vetoing every other slot's clean. A named dry run keeps that row
  too, because it deletes nothing, and only a deleting `--only`
  refuses outright.
- The signature walk stays, and the two discoveries have to agree
  about overlap. A configured cache already selected is never
  reported twice, and a signed cargo target inside a selected cache
  — or holding one — keeps #1042's existing de-duplication.
- Gates and holds keep their meaning without new rules. The gate scan
  already judges a process by whether its working directory lies
  inside the slot root, so a gate or cargo process in a nested tree
  skips or refuses the slot exactly as one in the top checkout does,
  while a hold still protects the whole slot. Recycle doesn't change:
  it already refuses a slot holding a nested linked worktree before
  it plans caches.
- Both editions agree. `clean-caches` is still Python-only, but the
  Rust audit mirrors the cache plan for registered, unregistered and
  journaled slots, so the Rust mirror learns the same nested
  expansion or the editions will report different cache bytes for the
  same slot.
- Audit budgets stay honest. Nested expansion runs inside the
  subject's existing planning allowance, so a census that runs out
  reports the size as unknown under #1106 audit-cache-allowance-load rather than publishing the
  partial list it happened to reach.

# Acceptance Criteria

- A fixture slot whose top checkout has no caches, while a listed
  linked worktree under `.muse/worktrees/` holds configured cargo,
  mypy and pytest caches, reports every path with its bytes in a dry
  run and removes exactly those directories when named, leaving the
  nested source and its Git registration intact.
- An unmarked directory at a literally configured path inside a
  listed nested worktree counts, while a wildcard match with no build
  tool's marker stays a named residual.
- A plain directory, a different repository's clone and a directory
  Git doesn't list contribute nothing, even when their names and
  cache shapes match the policy, and a symlinked `.muse/worktrees`
  or nested entry is never followed.
- The same cache never appears twice when the configured expansion
  and the cargo signature walk both find it.
- `audit` reports the nested bytes for the slot, so the disk ladder's
  audit-then-clean-caches remedy names real reclaimable space, and
  the Rust audit agrees with the Python plan.
- A gate or cargo process whose working directory is inside a nested
  tree keeps the slot's existing skip and refusal behaviour.

# Notes

[galaxy-preview] The number was surveyed rather than inherited. A
fresh fetch put main's highest issue at #3404 pty-stdout-deadlock,
while 2,213 refs and 661 worktrees showed in-flight lanes holding
#3405 through #3420 and nothing claiming #3421 anywhere I read. A
two-week-old deployed copy caused the observed 0 in part, so landing
this fix isn't the whole remedy for any host still running an old
checkout; #3001 cargo-build-dir-layout already covers that half, and
whoever operates such a host still has to move it forward.

[galaxy-preview] Closed on this branch, with the heavy validation still
owed whoever lands it. Five Python cases cover a dry run, audit and a
real clean over signed and unmarked nested caches beside the plain,
cloned and symlinked shapes, a gate inside a nested tree, an
unregistered slot, a bulk sweep that blocks one bad tree and cleans
the rest, and a symlinked container; the first three failed on the old
code. Three differentials assert byte magnitudes in each edition
before any scrub, for registered, unregistered and journaled slots,
since the scrubbed sentinel can't tell a counted cache from a zero,
and the registered one carries a signed target so an equal path has
to count once. A cold review found no deletion-safety blocker, and
its three blockers are fixed above: the bulk `BLOCKED` row, the mount
check narrowed to mounts covering the tree, and those fixtures. The
neighbouring cache, bulk and budget cases, cargo check, clippy, mypy
and the light repository checkers are clean. Nobody ran the farm or a
gate here, because the disk that produced this issue is still the
constraint, so the whole-plan farm and a gate in position come next,
and audit planning cost on a fleet with hundreds of nested trees is
worth measuring there, since Git observations aren't charged to the
allowance. Audit's registered rows still plan only the configured
globs in Python while the Rust mirror adds the default target and the
signature walk, which this change deliberately didn't move.

[galaxy-preview] The successor closes the next review's two findings.
Its probe showed the bulk guard also refused `--only <slot>
--dry-run` outright, where the old code printed a `BLOCKED` row as
JSON, so the guard now names a deleting run and the bulk case prices
the blocked slot by name before it checks the refusal. The same
probe put the container at mode 0 and got an empty plan, so both
editions now refuse a `.muse/worktrees` they can't inspect or list
in the same words, while an absent, symlinked or non-directory
container still holds nothing; a Python case covers audit, the dry
run and an unreadable `.Muse`, and a fourth differential holds the
Rust mirror to the same cache error. Only the focused Python cases
and the light checkers ran here, because the farm is still held on
disk and nobody should read this note as a Rust build or a gate.
