---
title: 'command-guard-recursive-roots: refuse recursive walks of configured protected roots'
status: open
priority: 2
issue_type: feature
labels:
- agentctl
created_at: 2026-12-11T19:55:00-05:00
updated_at: 2026-12-11T21:40:00-05:00
---

# Description

A follow-up case for #2994 fleet-command-guard-hook, deliberately not folded
into it: a recursive content search or walk rooted somewhere far larger than
the lane's own work. `grep -r`, `rg`, `ugrep -r`, `find`, `bfs`, and `du`
(`-s` included: it suppresses output, not the walk), rooted at the
filesystem root, a home directory, a configured data or shared-scratch
root, or another team's ignored tree, can run for a very long time,
hammer shared storage, and read far outside the lane's remit. The same
command rooted at the caller's own lane folder is ordinary work.

Public code cannot hard-code host, user, or team paths, so this cannot be a
string list in the guard. It needs configuration and derivation first, which
is why it is its own issue.

# Design

Bounded, superseding the over-specified draft.

[spacecraft-preview] Amended 2026-12-11 under #2994
fleet-command-guard-hook's coordinator bound: an opt-in accident guard
for cooperative lanes, not a Bash or tool parser and not security. The
draft's exotic layers are dropped, not deferred as acceptance criteria:
`du --files0-from` contents (FIFO, metadata, bounds, abbreviations),
dynamic-root and `cd`/`pushd`/`popd` flow modelling, split tokens,
extglob results, exact tool-abbreviation and traversal-depth precedence,
and per-tool proof of every spelling. What ships is the simple slips,
fail-closed only where cheap, with the rest named residuals below. The
rationale above and the precedence rule are kept.

- Configuration is the object form of the existing profile key, mirroring
  `coordinator_lean`: `"command_guard": {"protected_roots": [...],
  "allowed_roots": [...]}`; `true` stays the plain guard and renders
  exactly as before. Roots are explicit absolute paths only, at most 64 a
  list, no duplicates, `allowed_roots` needing `protected_roots`. No
  filesystem-root or home default is derived: a fleet spells `/` or a
  home directory itself, knowing `/` allows recursive walks only in the
  lane's own folder and the allowed roots. Both editions parse, validate
  and report the roots; the Python edition still refuses a guarded launch.
- The caller's own folder is its registered working directory, embedded
  in the hook command at settings-render time (start and the one relaunch
  renderer), never the ambient hook cwd a walk could move. There is no
  separate slot or scratch derivation in v1: a fleet names any further
  tree in `allowed_roots`.
- Precedence is per protected root, so it cannot be had by accident: a
  walk properly above one is refused however allowed or own the walk root
  is; a walk at or under one passes only when an allowed root or the own
  folder is itself at or under that protected root and the walk is at or
  under it. An allowed or own ancestor exempts nothing inside, an allowed
  root equal to it or a configured subtree does, and overlapping
  protected roots each need a pass, so a protected tree inside the own
  folder stays protected. No depth exception in v1: `-maxdepth`,
  `rg --max-depth`, `du --max-depth`/`-S`/`-s`, `-prune`,
  `--exclude-dir`, `-g` negations and ignore files are none of them a pass.
- Walkers are the ordinary forms, reusing the #2994 scan (nested `sh -c`,
  substitutions and the common wrappers included): `grep`/`egrep`/
  `fgrep`/`rgrep` recursive only (`-r`/`-R` clusters, `--recursive`,
  `--dereference-recursive`, `-d recurse` with the last directories action
  winning), `ugrep -r` on the same operand logic, `rg` recursive by
  default (`--files`; `-e`/`-f` move the pattern), `find`/`bfs` paths
  before the expression past ordinary leading `-H`/`-L`/`-P`/`-D`/`-O`/
  `--`, and `du`. A pattern, a known common option's value (checked
  against the real grep, du and rg help) and a `find` expression are not
  roots; `--` ends options; an unknown option reads as a flag. Several
  roots are each judged. A missing root is the hook cwd, except a piped
  `rg` search (and piped `ugrep`) reads stdin while piped `grep -r` still
  walks the cwd and `rg --files` always does; an explicit `-` is stdin for
  a search and a literal name for `find`/`du`. No pattern, `--help`/
  `--version` and `rg --type-list`-style modes run no walk.
- A literal root (absolute, or relative to the hook cwd) is judged
  lexically after normalising `.`, `..` and repeated separators, with one
  metadata check: only an existing directory is a walk, so a named file,
  a missing root and anything else pass. A relative or default root with
  no usable cwd refuses rather than passing unjudged -- the one cheap
  fail-closed case.
- Residuals, named in the module and the guide: a `cd` earlier in the same
  command (relative and default roots still judge the hook cwd), dynamic,
  glob, `~`, brace and variable roots, `du --files0-from` (no default
  root judged in its place), GNU long-option abbreviations, a value an
  unknown option takes, ugrep/bfs options past the ordinary forms,
  aliases, scripts and other interpreters, symlinks' targets and other
  lexical spellings of one tree, and tools other than the named walkers.
  In the other direction a redirected-stdin `rg` with no path in an
  unallowed cwd can refuse; an explicit `-` says stdin plainly.
- A refusal names the rule and the remedy (root the walk at your own
  folder or a configured allowed root, name the one subtree or file, or
  read stdin with an explicit `-`), the lane coordinator for a false
  positive, and never echoes the command or a root from it.
- Per-harness support follows #2994: Claude only, through the same hook;
  the matrix records it in the same commit.

# Acceptance Criteria

- Each named walker in its ordinary forms at a configured protected root,
  at an ancestor, and at an unallowed descendant is refused, `-prune`,
  exclude, depth and `du -s`/`--max-depth=0` forms included; the same
  work under the own folder and at a configured allowed root passes, as
  do a non-recursive search, a named file, a missing root, a pattern or
  option value that looks like a path, quoted discussion and the named
  residuals. Precedence is tested both ways: an allowed ancestor refuses
  at the ancestor, the protected root and under it, an allowed root equal
  to it passes there and not above, and overlapping protected roots need
  each exemption.
- Default and relative roots are tested per tool against the hook cwd,
  piped stdin and no cwd included; several roots with one protected, a
  nested `sh -c`, wrappers and a substitution are covered. Profile
  parsing in both editions, settings rendering with the registered own
  folder (relaunch identical), the hidden hook's arguments, and a refusal
  that echoes nothing are tested.
- No host, user, or team path appears in code, tests, or docs: protected
  roots in tests are temporary directories.
- Opt-in off and the plain `true` guard launch exactly as before; the
  harness matrix is updated in the same commit.

# Notes

[spacecraft-preview] Filed 2026-12-11 ET from a fleet lead's case relayed by
the coordinator, as its own issue because configurable protected roots and
own-folder derivation are design work #2994 fleet-command-guard-hook should
not absorb mid-review.

[spacecraft-preview] Bounded subset implemented 2026-12-11 on top of #2994
fleet-command-guard-hook; open until that stack is gated and landed.
