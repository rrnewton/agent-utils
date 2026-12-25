---
title: 'tick-deliver-cli: a health name no longer hides its status, and a flushed tick survives its run'
status: closed
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- cli
- tick-hub
created_at: 2026-12-24T03:28:45+00:00
updated_at: 2026-12-25T05:07:13+00:00
closed_at: 2026-12-25T05:07:13+00:00
---

# Description

[galaxy-preview mu-shadow] The tick-deliver setup template is the next
light CLI slice, and its lead finding is that a health check's name
decided whether anybody heard about it. The filter trusted the third
word of a `HEALTH:` line, but a name is free text from the config, so
"nightly build" vanished from the message while it was stale and an
ok check called "cache stale" was delivered. The tick itself was
fine in `last-tick.txt` either way. Nobody reads that file on a
schedule, which is the whole reason the delivery script exists.

The same habit — trusting shape it hadn't judged — ran through the
rest. Asking for `--help` named an agent called `--help`, flushed a
real tick, and queued the work to it, while extra words were ignored
and an empty word quietly became the default it resembled. A line
type this copy of the template didn't know was dropped, which is the
wrong direction for a copied script: tick-hub moves and the copy in a
harness doesn't. Writes also went unchecked after the flush. Cadence
is spent inside tick-hub, so an extraction, message or record write
that failed there lost work that a fresh tick no longer holds, and a
directory wearing `message.txt`'s name could take a rename into
itself and read as success. Two runs pointed at one state directory
could interleave through the same files, since only the timer's own
unit is serialized.

## Why this slice, and the number

A fresh survey picked it, and the survey read assignments rather
than the repository alone. No branch among the 705 with a delta since
Dec 18 touches the template or its test, and the real selector prices
these four paths at 50 steps, listed exactly in the packet. An
older listing put the template alone at 35; its test brings the
tick-hub component with it. Earlier surveys passed it over as a timer's protocol, which
is fair about its argv and misses the point about its state: people
copy this template, run it by hand while debugging, and keep it for
months. The load generator was set aside because a new test there
needs the cross graph, which 39 recent branches carry, and the
wrkviz standalone and profile-report shapes keep their earlier
version and overlap problems.

The number came from the survey starting at 3424, with #3424
cpu-footprint-cli and #3425 standalone-check-cli already assigned.
It covered 2,223 refs and 670 worktrees, beside 24,499 agentctl
files in every queue state, 12,076 scratch notes and 22,211 lane
directory names. I rechecked at 10:26 PM ET on Dec 23 — local
origin/main still 8b20378e21ab, 24,502 agentctl files, #3426 only
where the #3425 claim said the next survey wants it or later — and
claimed 3426 in the queues before touching any code. The next survey
wants #3427 or later, checked fresh.

# Design

The health line is judged from its fixed tail. tick-hub escapes
quotes in the detail, so the last ` detail="` opens the real detail
even when the name carries a lookalike with its own fake fields, and
the three fields before it have to be the status, the age and the
threshold in the spellings tick-hub writes. A HEALTH line that
doesn't end that way, and any line type this copy doesn't know, goes
out as an error naming it under its reminder header. Known quiet
lines stay quiet, so the message doesn't grow for a healthy tick.

The whole command line is judged before state exists or cadence
moves. `-h` and `--help` alone print the usage with defaults,
examples and exit codes; extra, empty and option-like words refuse
at exit 2, with `./-name` named for a path that really starts with a
dash. There's no `--json`, because the queued message is the output
and `last-tick.txt` already holds the tick itself.

A flushed tick now outlives the run that flushed it. The tick's id
is recorded before tick-hub runs, its output lands in
`pending-tick.txt` before anything reads it, and every write after
that is checked with the pending tick named in the refusal. The next
run finishes that tick under its own id instead of flushing a fresh
one. The pending tick clears only when it held nothing to deliver or
when a receipt proves its own message terminal — distinct pending
work stands beside a terminal record — and it can rebuild a
`message.txt` that went missing beside its record. Only tick-hub's
own failure holds nothing, since it persists cadence only on
success, and its output stays in `last-tick.txt` for diagnosis.

One run per state directory holds a lock, and a second run refuses
rather than waits: the holder is doing this work, and a hung one
should be visible instead of queued behind. The state files are
judged before they're used, and a record that isn't one plain id
refuses by name rather than spending cadence beside a message the
script can't name.

Compatibility is the point of a template, so the argv, the defaults,
the message shape for lines the old script classified the same way,
the queue flags and the exit codes of tick-hub and agentctl don't
move. An existing state directory keeps working: its record and
message mean what they meant, and the pending files simply don't
exist until the next flush. The one behaviour a harness might notice
is a louder message where tick-hub has learned a line this copy
hasn't, or where a health check was being hidden by its name.

# Acceptance Criteria

- A stale or missing health check is delivered whatever its name
  carries, an ok one isn't, and a malformed or unrecognised line is
  delivered as a named error under its header.
- Help runs no tick and creates no state, and a command line the
  script can't use refuses at exit 2 before anything runs.
- A failure after the flush keeps the tick, and the next run delivers
  that tick under its original id without flushing a fresh one. A
  quiet pending tick clears, a terminal receipt clears its own
  pending tick only, and a missing message is rebuilt from it.
- A second run on one state directory refuses, and a state file that
  isn't regular, or a record that isn't one id, spends no cadence.
- The receipt rules don't move: pending spends no cadence, unknown
  and failed-not-reached resend under the recorded id, and a failed
  filing that reached the pane isn't duplicated.

# Notes

Fixtures drive scripted fakes for agentctl and tick-hub, so nothing
here proves a live timer, a real queue, or the Rust tick-hub's lines
on a host. Whoever lands this still owes one real run on a harness
copy, including a health check whose name contains a space. The
setup skill's prose wasn't touched, since other branches carry it;
the template's own header now states the pending-tick and lock rules,
and the skill can catch up when those branches land.

One window stays open and is worth naming. If the process dies after
tick-hub persisted its cadence but before the rename into
`pending-tick.txt` lands, the output sits in `pending-tick.txt.tmp`
without proof that tick-hub succeeded, and this slice doesn't guess
at it. The rename is the first thing after success, so the window is
small, but it isn't closed.

## Resolution

[galaxy-preview] The slice landed in
`df338d8642522d60ef3e37e33ad20dd57eaaeb1a`. The one admitted gate is the
landing credit, not any standalone farm: run `1798172592296439842-dec2c309`
passed 143 of 143 selected steps on `c19cd94f59d55c3a4c545c4ff9a735f06ef3c37a`
(tree `ccf92c466ba889d00477915b35df138383ed7060`) over
`78cea9617ff1aadad0cb3cd902e292479fd32560`, with no failed, aborted or
runtime-skipped step and nothing waived. The gated tip itself then landed on
main as `c19cd94f59d5`. In that gate `test_tickhub_deliver.py` passed 50 cases
inside `python.tick-hub.test`, which passed whole.

What stays unverified is live proof, and it's still owed: one real timer run on
a harness copy, including a health check whose name contains a space, against a
real queue. The fixtures drive scripted fakes for agentctl and tick-hub. Two
limits the Notes name also stand exactly as written: the setup skill's prose
can catch up when the branches carrying it land, with the template's header
holding the pending-tick and lock rules meanwhile, and the small window between
tick-hub persisting its cadence and the rename into `pending-tick.txt` isn't
closed. This issue closes because the change it's about is delivered and gated.
