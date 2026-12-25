---
title: 'wrkslots-e2e-cli: half a worker line no longer runs the whole suite'
status: closed
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- cli
- wrkslots
created_at: 2026-12-24T05:01:53+00:00
updated_at: 2026-12-25T05:07:13+00:00
closed_at: 2026-12-25T05:07:13+00:00
---

# Description

[galaxy-preview mu-shadow] The wrkslots end-to-end harness is the
next light CLI slice, and its lead finding is that half of the
internal worker line ran the whole suite. Only `--worker-project`
switched the mode, so `--worker-slot s` on its own was ignored in
silence while the harness made a temporary project and started
mounting images. A line somebody got wrong shouldn't cost minutes
of real process and image work to say so.

The rest of the line wasn't judged whole either. NaN and infinite
`--seconds` passed the one comparison `main()` made, because NaN
isn't negative, and a worker was judged on nothing at all: negative
seconds, an empty project that `Path("")` turned into the current
directory, and suite options beside it all reached `_worker`.
Argparse accepted abbreviations, repeated options taking the last
one, help beside an extra word, and numbers in any spelling Python
takes, `1_0` and `+1` and other scripts' digits included. The
failures after the line were just as loose. A worker whose start
barrier timed out raised before the `try` that writes its result,
so its parent reported a missing file instead of the reason, an
unmount census that raised replaced the scenarios' verdicts with a
traceback, and an interrupt skipped teardown entirely, leaving
whatever the scenario had mounted still mounted.

## Why this slice, and the number

A fresh survey picked it, and the survey read assignments rather
than the repository alone. The earlier surveys walked scripts and
executables, so they never priced the test harnesses that carry
their own command lines; this one does, and `test_e2e_stress.py`
already carries its gated case, so no manifest line is needed.
None of the 712 recent branches with a delta since Dec 18 touches
either file, and the real selector prices the four paths at 79
steps, with every wrkslots shard selected in the same plan. The
load generator still has no test home at 47 and the demo mock none
at 44, the lifecycle fuzz harness is on eight recent branches and
the wrkviz adapter on 23, the PID 1 init is protocol at 71, and
the wrkslots shadow helper's version bump reaches hundreds of
branches.

The number came from the survey starting at 3431, which #3431
scaling-workload-cli already holds. It covered 2,231 refs and 678
worktrees, beside 24,774 agentctl files in every queue state,
12,409 scratch notes and 22,569 lane directory names. I rechecked
at 11:55 PM ET on Dec 23 — local origin/main still 8b20378e21ab,
24,779 agentctl files, #3432 only where the #3431 claim, packet
and report said the next survey wants it or later — and claimed
3432 in the queues before touching any code. The next survey wants
#3433 or later, checked fresh.

# Design

The harness judges its whole line, suite or worker, before anything
is made. The four `--worker-*` options stand together or not at
all, `--seconds` is the only suite option a worker takes, and empty
worker values refuse instead of becoming the current directory.
Numbers are plain decimal with leading zeros fine: the seed keeps
its sign and stops at the signed 64-bit range, since it goes into a
directory name, workers run from 1 to 256, and seconds run from 0
to 86400 with an exponent allowed. The exponent isn't generosity.
The parent hands each worker `str(seconds)`, so `1e-05` has to come
back as the float it left as, and the cases pin that round trip.

The text spelling doesn't move. The gated case greps
`wrkslots e2e passed; seed=7`, a kept root is still named beside a
pass, and a failure still names the retained root with one failure
per line on stderr. `--json` adds one `wrkslots-e2e/v1` document
that names what passed, what was skipped, what an interrupt left
unrun and every failure, because a pass that doesn't say what it
didn't run isn't much evidence while four scenarios sit skipped
under #2918 agent-utils-tests-signal-only-proven-spawn. The roster
is known before anything runs, so `skipped` is the same four names
however the run ends. `not_run` starts as every runnable scenario
and loses one as the suite starts it, which means a scenario that
started appears in neither list, since it either passed or a
failure line names it. Those scenarios don't change here, and
neither do the two that run.

Failures keep their meanings apart. A bad line is exit 2, a
scenario, teardown or host failure is exit 1 with the root
retained, and an interrupt is 130. Teardown reports rather than
raises, so an unmount census that times out stands beside the
scenarios' verdicts instead of replacing them, and the mount
check still runs afterwards, because that's what keeps the root
from being deleted under a live mount. Each teardown step answers
for itself, which is also what a second interrupt meets: a Ctrl-C
during one detach records that project and moves on to the
remaining ones without retrying the unmount the operator just
escaped, and an interrupt in the listing, the mount check, a trace
note or the removal still hands back the suite document. The
detaching snippet's verdict is primary and this process's mount
table is a second opinion, because a table can look clean while a
copy, a loop device or a fuse2fs server outlived the mount here.
Mounts that remain earn another attempt, and so does a residual
with no failed unmount beside it, because slotimage waits for a
released device to clear only outside a coordinator box while
its relocate gives the same question five seconds, the detach
being asynchronous. The snippet asks what still holds each image
every time, so a later attempt can't hide an earlier residual
and one that really cleared doesn't stay reported. A failed
unmount over a clean table ends the attempts instead, since some
of those failures arrive only after unmount has already waited
two minutes for a server, and a bound loop device nobody can
identify stays invisible to the device check either way. A worker writes its result on every path it
controls, the start barrier included, and the line judges a result
with no file name before that. Stdout is judged before the suite
runs, since a suite that mounts images shouldn't spend minutes for
a line nobody can read, while a kept pass the harness still can't
write names the retained root on stderr.

# Acceptance Criteria

- Half a worker line, suite options beside a worker, empty worker
  values, and NaN, infinite, negative or past-a-day seconds refuse
  at exit 2 without making a project.
- The text pass and failure lines are unchanged, `--json` names
  what passed, what was skipped and what an interrupt left unrun,
  and the defaults don't move.
- Abbreviations, repeats, help beside anything else, a bare `--`,
  missing values, a worker result with no file name, and numbers
  in other spellings refuse without a traceback.
- An unmount that raises, a device or server that's still holding
  an image after the attempts a residual earns, and mounts left
  behind are named failures however clean this process's table
  looks, while a device that finishes detaching during those
  attempts isn't. An interrupt in a scenario, a trace
  note, one detach, the mount check or the removal answers 130
  with the suite document, the remaining projects still get their
  detach attempt, a root that can't be made or removed exits 1,
  and a worker that never got the go writes its result.

# Notes

The new cases stub the two scenarios that run, so nothing in them
mounts an image, while the detach cases drive the real helper and
its real snippet over a fake `slotimage`, since stubbing the helper
whole wouldn't pin what the snippet reports. The real case above
them is unchanged. I
didn't run the refusal cases against the old script, because most
of them are exactly the lines it accepts and it would have run the
real suite for each; the probe shows those lines in process,
stopped at the temporary root, and the ten safe cases failed on
the old code for behavioural reasons. Nothing here proves a real
suite passes on this tip, that a worker's seconds spelling
survives a live concurrent stress, or that an interrupt during a
real unmount leaves no mount behind. The held farm's wrkslots
shards carry the real case, but they can't show what a real
unmount leaves behind: the tests' conftest defaults slots to
worktrees, so that case's teardown has no images to detach at
all, where a hand soak defaults to image slots. Whoever lands
this still owes a real image teardown by hand, in a coordinator
box in particular.

Two calls want a reviewer's push. The bounds are mine rather than
the product's — 256 workers, a day of active time, a 64-bit seed —
and a soak that genuinely wants more would need one raised on
purpose, which the help now says out loud. No tool version moves
either, because the harness lives under `py/wrkslots/tests/` and
no shipped wrkslots code moved; `lifecycle_fuzz.py` imports its
project, trace and teardown helpers, and none of those signatures
changed. The mount table still answers "no mounts" where it can't
be read, and I didn't touch its escape parsing either, which other
callers rely on as they are. The snippet's verdict being primary
is what makes an unreadable table, or a path whose tab or
backslash the parser doesn't unescape, safe here: neither can
erase a failed unmount or a device that still holds an image.
What the table alone still can't show is a mount that no slot
image here accounts for, so that contract stays a limit rather
than a proof.

A few windows stay outside this. An interrupt during the final
write itself can still reach `main()`, because nothing can both
honour it and guarantee the document it interrupted. The worker's
`finally` can also raise while terminating its tree, after the
result is written, and fixing that honestly means restructuring
what the worker reports rather than swallowing the failure.

## Resolution

[galaxy-preview] The slice landed in
`4c7243f6a1bfa174bea2fb5acd821b0b13e4383c`. The one admitted gate is the
landing credit, not any standalone farm: run `1798172592296439842-dec2c309`
passed 143 of 143 selected steps on `c19cd94f59d55c3a4c545c4ff9a735f06ef3c37a`
(tree `ccf92c466ba889d00477915b35df138383ed7060`) over
`78cea9617ff1aadad0cb3cd902e292479fd32560`, with no failed, aborted or
runtime-skipped step and nothing waived. The gated tip itself then landed on
main as `c19cd94f59d5`. In that gate `test_e2e_stress.py` passed 64 cases
across the wrkslots shards, and the real case above the new ones,
`test_real_process_and_git_invariants`, passed by name rather than resting on a
shard total.

What stays unverified is live proof, and it's still owed: a real image teardown
by hand, in a coordinator box in particular, a live concurrent stress that
carries a worker's seconds spelling, and an interrupt during a real unmount
that leaves no mount behind. A green shard says nothing about a real unmount
here, because the tests' conftest defaults slots to worktrees, so that case's
teardown had no images to detach where a hand soak defaults to image slots, and
its concurrent-stress scenario stayed among the skipped ones. The correction
the review made also stands: a kept run whose residual never clears can spend
about thirty seconds in the sweep rather than ten, because the seed registers
it twice. This issue closes because the change it's about is delivered and
gated.
