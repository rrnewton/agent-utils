---
title: 'command-guard-recursive-roots: refuse recursive walks of configured protected roots'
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
(`-s` included: it suppresses output, not the walk), rooted at the
filesystem root, a home directory, a configured data or shared-scratch
root, or another team's ignored tree, can run for a very long time,
hammer shared storage, and read far
outside the lane's remit. The same command rooted at the caller's own lane
folder is ordinary work.

Public code cannot hard-code host, user, or team paths, so this cannot be a
string list in the guard. It needs configuration and derivation first, which
is why it is its own issue.

# Design

- The opt-in guard profile (or a fleet config it names) declares
  `protected_roots` and `allowed_roots`, absolute directories. A protected
  root covers its whole tree: a walk at it, above it, or at any descendant
  is refused unless the root is at or under the caller's own folder or an
  `allowed_roots` entry. A merely named or deeper subtree is no pass (an
  immediate child can be nearly the whole tree, and a depth count proves
  nothing), so a subtree a fleet wants walked is configured by path. The
  filesystem root and the agent's home are derivable defaults an opt-in
  profile may take, with that meaning stated where it takes them: taking
  `/` allows recursive walks only in the lane's own folder and the
  configured allowed roots. Data, shared-scratch and other-team trees are
  configuration only, never literals in this repository.
- The caller's own folder is derived, not configured per lane: the agent's
  registered working directory and slot, plus its own scratch, from the
  registry record the hook already reads. A walk rooted at or under it passes.
- Recognise the walkers and every root shell-aware, reusing the #2994 scan,
  with each tool's operand grammar proved by tests (a search pattern, an
  option's value and a `find` expression are not roots; `rg --files` and
  `-e`/`-f` forms move the pattern): `grep -r`/`-R` and long forms, `rg`
  (recursive by default), `ugrep -r`, `find`/`bfs`, and `du` in every
  form -- `-s`/`--summarize`, `--max-depth` and `-S` bound what `du`
  prints, never what it traverses, so none of them is a pass. Neither is
  a prune: `-prune`, `--exclude-dir`, `-g` negations and honoured ignore
  files each exclude something while leaving the rest of a protected
  tree to walk, and the guard cannot prove the remainder small. The one
  possible exception is a traversal-depth limit the tool itself enforces
  (`find`/`bfs -maxdepth`, `rg --max-depth`, proved per tool; not `du`'s
  reporting depth) at or under a configured limit, and with no limit
  configured there is no exception.
- A missing root is per tool, never "the cwd" by assumption: `find`/`bfs`
  and `du` default to the cwd, `grep -r` with no operand walks the cwd
  even when piped, and `rg` with no path reads a piped or redirected
  stdin instead (each proved, `ugrep` included, before it is coded; an
  explicit `-` is stdin). The cwd is the hook input's, resolved for
  relative roots too, and a default or relative root with no usable cwd
  blocks rather than passing unjudged. A literal `cd` earlier in the same
  command moves it (normalised, subshells scoped); a dynamic `cd` makes
  it unknown, so a later default or relative root blocks, while an
  absolute root is still judged.
- File or directory is not lexical: a literal root is stat'ed (metadata
  only) at hook time. An existing regular file is no walk for any of
  these tools and passes; a directory is judged; a root that does not
  exist walks nothing and passes; anything else (a glob or dynamic word
  the scan cannot resolve to one literal path) is a named residual, not
  guessed at. Root judgement is otherwise lexical after normalising `.`,
  `..` and repeated separators: the stat answers the type only, so a
  symlink into a protected tree stays a named residual, as in #2994.
- Refusal names the rule and the remedy (root the walk at your own folder
  or a configured allowed root, or bound the traversal where the profile
  allows one), the lane coordinator for a false positive, and never
  echoes the command. Accident guard, not security: variables, globs,
  scripts, other interpreters, symlinks and dynamically built roots are
  residuals, named.
- Per-harness support follows #2994: Claude first through the same hook;
  Muse and Codex only when their scoped routes land.

# Acceptance Criteria

- Each named walker at `/`, home and a configured protected root, at an
  ancestor of one, and at an unallowed descendant (an immediate child
  included) is refused, `-prune`/`--exclude-dir`/ignore forms and
  `du -s`/`--max-depth=0` included; the same walkers under the lane's own
  folder and at a configured allowed root pass, as does a proved
  traversal-depth limit only where one is configured.
- A default root is tested per tool against the hook cwd, piped stdin
  included, with a literal `cd`, a dynamic `cd` and no cwd; a relative
  root, several roots with one protected, and a pattern that looks like
  a path are covered. An existing single file (for `rg`, `grep -r`,
  `find` and `du` alike), a nonexistent root, quoted discussion of these
  commands, and the mandated `2>&1` form pass.
- No host, user, or team path appears in code, tests, or docs: protected roots
  in tests are temporary directories.
- Opt-in off launches exactly as before; the harness matrix is updated in the
  same commit as any per-harness change.

# Notes

[spacecraft-preview] Filed 2026-12-11 ET from a fleet lead's case relayed by
the coordinator, as its own issue because configurable protected roots and
own-folder derivation are design work #2994 fleet-command-guard-hook should
not absorb mid-review.
