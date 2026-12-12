---
title: 'command-guard-recursive-roots: refuse unpruned recursive walks of configured protected roots'
status: open
priority: 2
issue_type: feature
labels:
- agentctl
created_at: 2026-12-11T19:55:00-05:00
updated_at: 2026-12-11T19:55:00-05:00
---

# Description

A follow-up case for #2994 fleet-command-guard-hook, deliberately not folded
into it: a recursive content search or walk rooted somewhere far larger than
the lane's own work. `grep -r`, `rg`, `ugrep -r`, `find`, `bfs`, and `du`
without `-s`, rooted at the filesystem root, a home directory, a configured
data or shared-scratch root, or another team's ignored tree, without explicit
prunes, can run for a very long time, hammer shared storage, and read far
outside the lane's remit. The same command rooted at the caller's own lane
folder is ordinary work.

Public code cannot hard-code host, user, or team paths, so this cannot be a
string list in the guard. It needs configuration and derivation first, which
is why it is its own issue.

# Design

- The opt-in guard profile (or a fleet config it names) declares
  `protected_roots`: absolute directories a recursive walk may not root at or
  above without explicit prunes. The filesystem root and the agent's home are
  derivable defaults an opt-in profile may take; data, shared-scratch and
  other-team trees are configuration only, never literals in this repository.
- The caller's own folder is derived, not configured per lane: the agent's
  registered working directory and slot, plus its own scratch, from the
  registry record the hook already reads. A walk rooted at or under it passes.
- Recognise the walkers and their roots shell-aware, reusing the #2994 scan:
  `grep -r`/`-R` and long forms, `rg` (recursive by default; a file argument
  is not a walk), `ugrep -r`, `find`/`bfs` with no prune, `du` without `-s`.
  Explicit prunes (`-prune`, `--exclude-dir`, `-g` negations, ignore files the
  tool honours) count only where tests prove the tool's semantics; a prune
  that merely looks like one is not a pass. No root argument means the cwd,
  judged the same way.
- Root judgement is lexical after normalising `.`, `..` and repeated
  separators, with symlinks a named residual, as in #2994. A root that is an
  ancestor of a protected root is as bad as the root itself.
- Refusal names the rule and the remedy (root the walk at your own folder, name
  the subtree, or add explicit prunes), the lane coordinator for a false
  positive, and never echoes the command. Accident guard, not security:
  variables, scripts, other interpreters and dynamically built roots are
  residuals, named.
- Per-harness support follows #2994: Claude first through the same hook;
  Muse and Codex only when their scoped routes land.

# Acceptance Criteria

- Each named walker rooted at `/`, home, and a configured protected root
  without prunes is refused; the same walkers under the lane's own folder, at
  a named subtree below a protected root that configuration allows, or with
  proven prunes pass.
- `du -s`, a single-file `rg`, quoted discussion of these commands, and the
  mandated `2>&1` form pass.
- No host, user, or team path appears in code, tests, or docs: protected roots
  in tests are temporary directories.
- Opt-in off launches exactly as before; the harness matrix is updated in the
  same commit as any per-harness change.

# Notes

[spacecraft-preview] Filed 2026-12-11 ET from a fleet lead's case relayed by
the coordinator, as its own issue because configurable protected roots and
own-folder derivation are design work #2994 fleet-command-guard-hook should
not absorb mid-review.
