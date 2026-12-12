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

Classify the failure of the call agentctl already makes. The
`slot-blockers` judgement is read-only and runs before every
retirement side effect, so it already is the preflight; no extra
process is spent probing. Exit 2 with argparse's
`invalid choice: 'slot-blockers'` or clap's
`unrecognized subcommand 'slot-blockers'` in stderr is skew, matched
by substring because the engine resolver writes its own line to
stderr first. A small shared classifier per edition
(`_wrkslots_missing_subcommand` / `wrkslots_missing_subcommand`,
parameterised by subcommand) makes that judgement, and stop refuses
with exit 75 as before -- refused, nothing changed, retryable after
a fix -- in text identical in both editions: it names the executable
path, the missing command and #2945 lane-retire-slot-coupling, says
nothing was changed, and gives the remedies (update that wrkslots,
re-pin `wrkslots` in `.agentctl/profiles.json` to a current one, set
`AGENTCTL_WRKSLOTS_BIN` to a current one for that command, or retire
the lane alone with `agentctl stop NAME --keep-slot`, #3000
agentctl-stop-keep-slot). Every other failure keeps its old message
exactly, and an already-gone slot still proceeds.

Scoped to `slot-blockers`, the newest subcommand agentctl calls and
the only stop refusal of this shape. The other wrkslots call sites
are not the same shape and are deliberately left: `shell-command`
fails a launch, `transfer-owner` records a refused owner bind (and
a missing `--expected-generation` flag is an unknown-argument error
this subcommand classifier does not read), and `image status`
records a restore action's outcome; none has stop's remedies, and
each can adopt the classifier with its own message when it skews.
Noted in passing, not this defect: the Rust edition never consults
PATH for wrkslots (#742) while the Python edition falls back to it.

# Acceptance Criteria

- A fake old wrkslots (resolver line, then the real argparse usage
  error, exit 2) refuses stop in both editions with the verbatim
  message naming the executable path, `slot-blockers`, and every
  remedy; exit code 75; the record is still running and no pane
  closed; `--keep-slot` then retires the lane without calling
  wrkslots again.
- The classifier reads clap's wording too, and nothing else: another
  exit code, another subcommand, or a plain failure is not skew, and
  a generic `boom` failure keeps its old message exactly.
- One sentence in the user guide's keep-the-slot section.

# Notes

Filed 2026-12-11 from a live stop refused by a stale wrkslots. The
number was checked free against current main, which carries #3002
orphan-reaper-latency and no #3004 wrkslots-skew-refusal; the
intervening number was in flight elsewhere.
