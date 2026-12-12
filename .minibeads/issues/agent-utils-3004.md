---
title: 'wrkslots-skew-refusal: a wrkslots too old for slot-blockers refuses stop by name, with the remedy'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- wrkslots
created_at: 2026-12-11T23:56:38-08:00
updated_at: 2026-12-11T23:56:38-08:00
---

# Description

Agentctl and wrkslots are installed and updated independently: an
agentctl snapshot carries agentctl alone, so nothing advances the
wrkslots it resolves. In the observed case `AGENTCTL_WRKSLOTS_BIN`
was unset and a project's `.agentctl/profiles.json` pinned `wrkslots`
to that project's own tracked wrapper, an older pinned copy than the
current agentctl -- not a PATH lookup, and no locator change would
have helped, because the pin rightly wins. A wrkslots predating #2945
lane-retire-slot-coupling has no `slot-blockers` command, and stop
wrapped its parser usage error like every other judgement failure:
"judging wrkslots slot ... failed: <stderr>; resolve the slot first,
then stop". The remedy pointed at a slot that was perfectly fine, the
stale executable was never named, and the parser's choose-from list
rode along in the message.

Wrkslots has no surface that detects this sooner. There is no
capabilities command, and its version string does not change across
the skew, so a version comparison cannot answer the question and a
new capabilities command would be missing from exactly the copies
that need detecting. There is no paired wrkslots to locate either,
and an explicit operator pin would rightly win over one anyway:
silently substituting a newer wrkslots that then mutates a registry
is a worse failure than refusing.

# Design

Classify the failure of the call agentctl already makes --
`--project-root PROJECT slot-blockers SLOT --json`, captured with
`NO_COLOR` so forced colour cannot split parser words with ANSI codes.
The judgement is read-only and runs before every retirement side
effect, so it already is the preflight; no extra process is spent
probing. The classifier (`_wrkslots_slot_blockers_skew` /
`wrkslots_slot_blockers_skew`, one per edition) is scoped to that call,
because the Rust shape means skew only in its context, and matches by
substring because the engine resolver writes its own line to stderr
first:

- Old Python has no such subcommand: exit 2 with argparse's
  `invalid choice: 'slot-blockers'`.
- A Rust copy predating the command, the Python-CLI translator, or its
  `slot-blockers` row never reaches a subcommand name -- clap has no
  global `--project-root` -- so it refuses the leading word at the top
  level: exit 2 with `unexpected argument '--project-root'` beside
  `Usage: wrkslotsd <COMMAND>` (captured verbatim from the pre-fix
  binary, plain and under `WRKSLOTS_PYCOMPAT=1` alike; an
  `unrecognized subcommand` wording is unreachable for this call and
  is pinned as not skew). The top-level usage line is what makes this
  uniquely skew in context: a current copy can say the same
  `unexpected argument` one level down, refusing an option-like slot
  or project value under `Usage: wrkslotsd slot-blockers ...`, and
  that bad value stays generic, as do another exit, command, or
  argument and a plain failure.

That second shape also exposed a current route bug, fixed here rather
than classified around: `slot-blockers` was absent from wrkslotsd's
pycompat `PY_IDENTITY`, so even a current Rust engine failed agentctl's
call at the top level (the soak and readers routes never sent it to
Rust; only an explicit Rust engine or a direct binary pin was hit).
The translation is exact -- `--project-root P slot-blockers SLOT
--json` becomes the native variant's `slot-blockers SLOT --json
--root P`, slot and `--json` untouched, a `--machine` global likewise,
and the variant has no other Python argument to misread -- so one row
is the whole fix. Routing is not cutover: the native handler keeps its
fixture-only guard, so a current Rust engine on a live registry now
refuses at exit 3 by that name (generic message, nothing changed)
instead of looking stale, and only a fixture registry answers, at
differential parity. Hence the refusal says a stale copy "cannot
answer" the command, which covers the intermediate Rust copy that has
it natively but unrouted.

Stop refuses with exit 75 as before -- refused, nothing changed,
retryable after a fix -- in text identical in both editions: it names
the executable path, `slot-blockers` and #2945
lane-retire-slot-coupling, says nothing was changed, and gives the
remedies (update that wrkslots, re-pin `wrkslots` in
`.agentctl/profiles.json` to a current one, set
`AGENTCTL_WRKSLOTS_BIN` to a current one for that command, or rerun the
same command with `--keep-slot`, #3000 agentctl-stop-keep-slot -- the
same command, because the judgement also gates the dead-adoption,
native, and legacy stop modes and a guarded stop's token, whose flags
a bare printed `agentctl stop NAME` would drop). Every other failure
keeps its old message exactly, and an already-gone slot still proceeds.

Scoped to `slot-blockers`, the newest subcommand agentctl calls and
the only stop refusal of this shape. The other wrkslots call sites
are not the same shape and are deliberately left: `shell-command`
fails a launch, `transfer-owner` records a refused owner bind (and
a missing `--expected-generation` flag is an unknown-argument error
this call-scoped classifier does not read), and `image status`
records a restore action's outcome; none has stop's remedies, and
each needs its own call's shape when it skews.
Noted in passing, not this defect: the Rust edition never consults
PATH for wrkslots (#742) while the Python edition falls back to it.

# Acceptance Criteria

- A fake old wrkslots (resolver line, then the real argparse usage
  error, exit 2, `NO_COLOR` required on the call) refuses stop in both
  editions with the verbatim message naming the executable path,
  `slot-blockers`, and every remedy; exit code 75; the record is still
  running and no pane closed; `--keep-slot` then retires the lane
  without calling wrkslots again.
- The classifier reads only this call's two real stale shapes -- the
  clap one verbatim, top-level usage line included -- and nothing
  else: another exit, command, or argument, the unreachable
  subcommand wording, a subcommand-level option-like value, the
  fixture-only guard, or a plain failure is not skew, and a generic
  `boom` failure keeps its old message exactly.
- Wrkslotsd translates agentctl's exact spelling to the native
  variant (unit: exact argv, `--machine` included; differential: same
  document as the native spelling and same kinds as Python on a
  fixture registry).
- One sentence in the user guide's keep-the-slot section.

# Notes

Filed 2026-12-11 from a live stop refused by a stale wrkslots. The
number was checked free against current main, which carries #3002
orphan-reaper-latency and no #3004 wrkslots-skew-refusal; the
intervening number was in flight elsewhere.
