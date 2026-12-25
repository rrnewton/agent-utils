---
title: 'adapter-cache-cli: a limit nobody can use deletes nothing, and a removal counts once the entry is gone'
status: closed
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- cli
- validation
created_at: 2026-12-24T04:00:18+00:00
updated_at: 2026-12-25T05:07:13+00:00
closed_at: 2026-12-25T05:07:13+00:00
---

# Description

[galaxy-preview mu-shadow] The validation adapter cache is the next
light CLI slice, and its lead finding is that a size cap nobody can
use reads as a cache that's always over it. The limit reader took
whatever `float()` gave it, and every comparison against NaN is
false, so `AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES=nan prune` deleted a
fresh entry and reported success, in a probe I ran against a scratch
root. A negative or zero cap did the same, a NaN entry count traced
back, and a typo like `1.5GiB` silently took the default somebody
thought they'd replaced. That matters more than the script's size
suggests, because the same limits bound the prune a publish runs on
its own, so an ambient bad variable could empty a host cache that
three components build through.

The reports weren't trustworthy either. The tree removal ignores its
own errors, so a read-only parent left the entry standing while the
prune printed "removed" and the size accounting spent its bytes
anyway. A symlinked entry was counted in the statistics and reported
removed while the link stayed, since nothing told a link apart from
an entry a publisher wrote. And the script judged its command line
last, if at all: a disabled cache answered any words at all with exit
0, `--help` was a usage error where it wasn't, a root that was a file
read as an empty cache, and a prune a gate ticket held still exited
0, so a caller couldn't tell a held prune from a done one.

## Why this slice, and the number

A fresh survey picked it, and the survey read assignments rather
than the repository alone. Validation-adapters is the one component
no recent branch touches — none of the 707 with a delta since Dec 18
touches the cache or its test — and the real selector prices these
four paths at 112 steps, mostly the dependents that build through
the cache rather than the cache itself. The lighter-looking
candidates weren't honest slices. The demo recorder prices at 44,
but no step would run a new test beside it and classifying one
touches the component manifest 178 recent branches carry; the PID 1
init prices at 71 and is internal, already polished, and the wrong
place to spend risk; the resolver and the source fingerprint price
at 414, because everything dispatches or trusts through them.

The number came from the survey starting at 3427, which #3427
rust-only-smoke-cli already holds. It covered 2,225 refs and 672
worktrees, beside 24,593 agentctl files in every queue state, 12,167
scratch notes and 22,324 lane directory names. I rechecked at 10:54
PM ET on Dec 23 — local origin/main still 8b20378e21ab, 24,601
agentctl files, #3428 only where the #3427 claim and packet said the
next survey wants it or later — and claimed 3428 in the queues before
touching any code. The next survey wants #3429 or later, checked
fresh.

# Design

Every limit is judged before anything acts on it, and all four are
judged together, since a bad free-space floor shouldn't be
discovered after the prune it was supposed to bound has already
deleted entries. A limit somebody set must be finite and in range,
the entry count must be whole, and an empty variable still reads as
unset, because timers export blanks they never meant. The cache
still never fails a build, though: the build path catches the
refusal like any cache failure and simply doesn't publish, and the
log line says the cap is unusable instead of raising where a build
step would die on it.

A prune judges its whole plan first and then deletes, which is what
lets `--dry-run` name the same entries the real thing would take,
ticket or not. The size pass works from the root's size less the
plan's own bytes, because a plan has to assume its removals work if
the dry run is to match it. A failed removal is exactly where that
differs from the old code, which deleted everything but the size
pass before measuring the root again, so a stuck entry there
could make the size pass take another entry instead. The plan spends
the stuck entry's bytes: the cache can stay over its cap, no other
entry goes to compensate, the failure shows at exit 1, and the next
prune sees the bytes that are really there, while a publish
re-measures the root before it writes. A removal only counts once the
entry is actually gone, and a prune a ticket holds exits 1 too, while
the ticket check itself still happens inside the real prune rather
than only in the script.

Links under the root aren't entries at either level, since a
publisher only ever renames a real staging directory into place, so
a link points at something the cache didn't write. The root itself
may still be a link, because that's the operator's own choice, and
a relative root becomes absolute when the module loads, so it keeps
meaning the directory it meant then. A leading `~/` expands to the
home directory at the same moment, where the cache used to treat it
as a literal relative directory of that name, so a quoted tilde in a
timer now means what its author meant. A linked entry won't verify
for a lookup either, and a linked name directory refuses a publish
instead of writing through it.

The script judges the whole command line before it looks at the
cache's state. `-h` and `--help` alone print the usage with the
environment, the exit codes and an example; unknown commands, extra
words, a flag the command doesn't take and a repeated flag all
refuse at exit 2, disabled cache included. A root that doesn't exist
yet is still an empty cache, while a root that isn't a directory
refuses by name, and so does a root the script can't reach at all, as
with a real cache under a parent directory that can't be searched.
That classification goes through `stat` inside a handler rather than
the pathlib predicates, because those raise there on Python 3.12 and
answer `False` on 3.14, and the document's `exists` field reuses the
one answer instead of looking again after the work. The walk under
the root owes the same honesty a level down, since a directory that
can be listed but not searched hides every child in it: each name
directory and entry gets one `lstat`, which answers the link
question and hands back the entry's age in the same call, a child
that vanished between the listing and the look is simply skipped
because publishers and rival prunes move entries all the time, and
anything else the script can't tell reaches the handlers that turn
it into a refusal at exit 2. A removal is judged the same way, so
only a genuine not-there counts as gone and an entry that became
unreachable between the plan and the removal shows as a failure
rather than a removal nobody checked. The plan is judged whole
before anything goes, so a walk that can't finish deletes none of
the half it happened to see, and a ticket still comes first: a held
prune doesn't look at the root at all, while a dry run does and
refuses. Both commands answer `--json` with one versioned document, refusals included, and
`ticket_present` in the prune document says whether a ticket was
there when the prune looked, a missing root or a disabled cache
included; a ticket holds a real prune of a missing root exactly as
it holds one of an empty root, while a disabled cache has nothing to
hold and stays at exit 0. The statistics don't read limits they never
use, so a bad cap doesn't block looking at the cache.

Compatibility is the point for a cache three components build
through, so the keys, the entry layout, the manifest and index, the
prune order, the text lines and the build fallback don't move. The
behaviour a caller might notice is a refusal where a limit couldn't
be used, a prune that reports a failure it used to call a removal
without taking another entry to compensate, an exit 1 where a ticket
held the prune, a missing root included, a refusal for a root that
can't be reached or a cache the walk can only half see, or a quoted
`~/` root that now means the home directory.

# Acceptance Criteria

- A NaN, infinite, zero, negative or typo'd limit deletes nothing
  and publishes nothing, while the build still runs and an empty
  variable still takes the default.
- An entry that stays isn't reported removed, and a symlinked entry
  or name directory isn't counted, pruned or verified.
- Help works when the cache is disabled, and a bogus command line
  fails there too, with one JSON error document when `--json` was
  asked for.
- A dry run names the plan a real prune would take, stuck entry's
  bytes included, a ticket holds the real thing at exit 1 and shows
  in `ticket_present` for a missing root or a disabled cache too,
  and the statistics keep their text lines while `--json` names each
  entry's kind and bytes.
- A missing root is an empty cache, a root that isn't a directory or
  can't be reached under an inaccessible parent refuses at exit 2
  with the one document, a readable-but-not-searchable root or name
  directory refuses the same way on either Python without pruning
  the open half of a mixed cache, and output that can't be written
  doesn't keep its exit.

# Notes

The tests drive the script itself against scratch roots and the
fixture's admission directory, with the existing fake build for the
publish path, so nothing here proves a real host cache or a gate
building through one. Whoever lands this still owes a look at the
held farm's dependents in particular, since the 112 steps are mostly
the components that build through the cache, and a refusal in the
publish path should show up there as a build that didn't publish
rather than a failed build.

An entry that's itself unreadable still shows in the statistics
with zero bytes, since its size can't be read inside it, though its
prune is loud about the failure at exit 1. A limit beside that also
stays and is worth naming. A prune's plan is judged at a moment, so another publisher can change the cache between a dry run
and the real thing, and the size pass still counts a young staging
directory it won't delete, which can take real entries to get under
a cap the staging directory is holding open. That's the old
behaviour too, and fixing it wants a decision about whose bytes a
staging directory in use are.

## Resolution

[galaxy-preview] The slice landed in
`d79364907c53c0efd60831e857efe59b62f2995e`. The one admitted gate is the
landing credit, not any standalone farm: run `1798172592296439842-dec2c309`
passed 143 of 143 selected steps on `c19cd94f59d55c3a4c545c4ff9a735f06ef3c37a`
(tree `ccf92c466ba889d00477915b35df138383ed7060`) over
`78cea9617ff1aadad0cb3cd902e292479fd32560`, with no failed, aborted or
runtime-skipped step and nothing waived. The gated tip itself then landed on
main as `c19cd94f59d5`. In that gate `python.validation-adapters.test` passed
75 cases, `test_adapter_cache.py`'s 65 among them, and the first shard of each
dependent passed beside both producers' build-rust steps. The build-stamp
combination the packet asked for by name ran in the gate checkout before
launch, because `python.build-stamp.test` isn't in the selected plan: the
adapter cache, artifact bundle, build-stamp and both producer files gave 272
passed together. That run is supporting evidence, and the admitted gate above
is still the landing credit.

What stays unverified is live proof, and it's still owed: a host cache under a
real gate, with a dry run beside a queued ticket. All three build-rust steps in
the gate reported the adapter cache unused, so the gate didn't publish through
a host cache or prune one, and the scratch-root fixtures are what's actually
shown. The staging-directory bytes question in the Notes also stands as a
decision nobody has taken, not as a fix this slice claimed. This issue closes
because the change it's about is delivered and gated.
