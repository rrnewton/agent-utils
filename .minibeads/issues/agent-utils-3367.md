---
title: 'check-cli-help: the six repository checks that couldn''t explain themselves, and the typo that passed'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- validation
- cli
created_at: 2026-12-23T01:02:13+00:00
updated_at: 2026-12-23T01:02:13+00:00
---

# Description

[galaxy-preview mu-shadow] The CLI cleanup plan for the rest of the suite
leaves the repository checks their shape and asks for one thing, that each
`--help` says what contract it enforces with an exit code that means one
thing, because a person runs one by hand to debug it. I ran all 22 of them
at `6e8c7e864d`, and sixteen already did that: fifteen parsers show the
docstring, and `check_standalone.py` writes its own description. Six
didn't, and they weren't all merely unhelpful. `check_deps.py`
ignored its command line altogether, so `--help` and `--bogus` alike ran all
33 startup probes and reported them clean, while `check_no_any.py` read
`--help` as a path, found nothing under it, and answered "ok — 0 Python
files" at exit 0. A typo'd path did exactly that too, which is the one
answer a checker shouldn't give. Three schema checkers and the tool-version
checker printed a bare usage line, with no contract and no word on what
`--write`, `--self-test` or `--base` do, and the tool-version docstring
promised a `github/main` fallback the code doesn't have.

This was the smaller of the two candidates for the next slice, and it's
disjoint from the agent-scratch work (#3366 agent-scratch-cli) still waiting
on the farm. dirsize wants a JSON form for its errors, but that's Rust, and
nothing here needs a compiler to prove it. The number is surveyed rather
than inherited. Issue files that have ever existed in reachable history run
through 3366 apart from a 9999 fixture, commit messages across every ref
don't cite 3367, and none of the 496 worktrees carries an issue file for
it. Reading only main would have missed that, because main stops at 3353.

# Design

- The six parsers show their docstrings the way their siblings do, with the
  docstring carrying the contract, the usage and what exits 0, 1 and 2
  mean, and every flag described. There's no second copy of the text to
  drift, and no check gets a tutorial, because other programs start these.
- `check_no_any.py` refuses to pass nothing. A path that doesn't exist,
  isn't Python or holds no Python file outside the ignored directories is a
  usage error, checked per path, so one empty directory beside a real one
  still refuses. Its defaults stay relative to the current directory, which
  the help now says, and running it outside a checkout says so instead of
  passing. A file named outright is checked even under `__pycache__`, as
  before, and a file it can't read or parse is a failure that names it
  rather than a traceback.
- A line that contradicts itself does no work. `--self-test --write` used to
  run the self-test and stay quiet about the write it had dropped, and
  `--self-test` beside `--base` did the same kind of thing, so both groups
  are mutually exclusive now and `check_deps.py` takes no arguments at all.
  A cold review then found the same dropped request in two checks whose help
  was already fine, so `check_editions.py --self-test --write-tsv` and
  `check_site.py --self-test --stage DIR` refuse too; both live in
  repository infrastructure, so neither pulls a new group in. An empty
  `--base=` for the tool-version check is a base somebody named, and it
  fails closed instead of falling through to the environment.
  No caller spells any of these forms: the gate, the Makefile, `setup py`
  and the cross and vibe-talk steps all keep their exact lines, and the
  checks themselves, their output and their exit codes for lines that meant
  something don't move.
- The guard covers every `scripts/check_*.py` rather than these six, so the
  next check somebody adds inherits it. It lives in
  `py/tests/test_cli_surface.py`, which repository infrastructure already
  owns, because a new test file would mean editing the graph, and the graph
  selects everything. A glob isn't a guard unless the selector plans the
  step, though, and the four schema checkers had an exact empty prefix rule
  and no component owner, so a change to one of them alone planned hygiene
  and nothing else. Repository infrastructure owns them in
  `validation/components.json` now, beside the checks that already lived
  there, which costs a schema-only change 45 steps instead of 29, the same
  as every sibling. The manifest entry selects narrowly through the diff,
  so this whole commit still plans 49 steps. `PATH_STEPS` entries would be
  more precise, but editing `scripts/validate.py` selects every group.

The farm then found a test that wasn't hermetic, and neither red was this
change's doing. The farm exports `AGENT_UTILS_LOCAL_PREFLIGHT_DIR`, which
`gate.py` reads before `GATE_LOCAL_PREFLIGHT_DIR`, while the gate-admission
tests set only the second name, so an ambient directory decided them. It
wasn't empty, either: the cross-skip step running beside them drives
`validate.main(["--all"])` over a fake graph, and the pass wrote a fresh
local-pass marker for the real tip tree in the middle of the run. The tip's
refusal cases admitted, and the base controls, which had no marker for their
own tree, refused the fresh-pass case instead. Both names now point at the
directory a gate test owns, and the cross-skip loader records no local pass
or ledger row at all, because a fake graph that passes hasn't validated the
checkout — with no farm variable set, that marker landed in the host's own
local-validate-passes and would have admitted a later full gate. A guard in
`record_local_validate_pass` itself, or in `conftest.py`, would close the
class for every future caller; both files select far beyond this slice
(`scripts/validate.py` selects every group), so that belongs with a change
already paying for them, and the two test files here were already selected.

What's left is more than the rest of the exit-code sentence, which is all
this section claimed before a cold review ran the contradictory lines
rather than reading for them. Fifteen checks still don't say what their
exits mean, and `check_rust_only.py` says 1 on any failure and 0 otherwise
without mentioning 2, while `check_standalone.py` writes its own
description, so its exit 75 for a run that got no result appears in no help
screen. Touching it or the package checks pulls the package groups into the
selection for a paragraph of text, so that belongs with a change that's
already paying for them rather than here, where the whole selection is 49
steps.

Contradictory lines that drop no write also remain, and they're recorded
here rather than fixed in this slice: a `--base` beside `--self-test` in
`check_client_names.py`, `check_confidential_names.py` and
`check_issue_numbers.py` (the first also lets `--drift-report --base`
through, beside a hand-written refusal for `--self-test --drift-report`),
`check_rust_only.py --self-test --functional`, and
`check_standalone.py --list --subset wrkslots --keep`. Each one ignores an
argument instead of dropping work somebody asked to keep, and the standalone
one carries the package groups with it. Two no-Any edges are also known and
accepted for now: an unreadable subdirectory reads as clean, because
`rglob` swallows the permission error, and an explicit directory under an
ignored name such as `build/` can't be checked at all, though naming its
files works and failing closed beats the old zero-file pass. The
cli-surface step's estimate and description in the graph are stale too, for
whoever edits that fragment next.

# Acceptance Criteria

A test runs `--help` on every check script and requires exit 0, a usage line,
nothing on stderr and the contract in the text, then pins the flags and the
full exit-code clauses of the six, every unknown and contradictory line at
exit 2 with empty stdout and no success words, and the no-Any check over
clean, loose, broken, undecodable, missing, non-Python, empty and
cache-only paths, plus a fixture checkout proving the defaults really cover
`py`, `scripts` and `cross`. A bogus `$VALIDATE_BASE` has to fail, so the
resolution itself is pinned and not just the help string. A contract case in
`test_validation_graph_contract.py` composes the plan the way `main` does,
`fragment_steps`, `path_steps`, the disabled drop and the gate-exclusive
partition included, and requires every `scripts/check_*.py` path alone to
reach the cli-surface step in the final phases, since the next
classification would otherwise reopen the hole quietly — and labelling the
guard `gate-exclusive` would disable it by default just as quietly. The real
caller forms run locally too (`check_no_any.py .`, the cross and vibe-talk
lines, the defaults, `check_deps.py` itself, the schema self-tests and the
editions and site checks beside theirs), with strict mypy
on the touched files. No tool version moves, because repository
infrastructure doesn't carry one, and `check_tool_versions.py` says so
itself. A regression poisons the ambient preflight directory in both
directions, a fresh marker for the exact tree and then an empty directory,
and another requires a fake-graph pass to leave the ambient directory and
ledger absent. The farm still owes a rerun of the selected gate on the
amended tree, which is where the schema freshness steps run their cargo
generators and where the Python types step reads the whole tree; its first
run's two type errors were identical on the base.
