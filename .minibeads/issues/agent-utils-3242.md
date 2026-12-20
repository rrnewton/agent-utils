---
title: 'validate-commit-cli: validate commit and range, with --json for machines and obscure options under adv'
status: open
priority: 1
issue_type: task
assignee: mu-debloat
labels:
- validate
created_at: 2026-12-20T15:46:00+00:00
updated_at: 2026-12-20T15:46:00+00:00
---

# Description

[galaxy-preview mu-debloat] There's no `validate` command, no subcommands,
and no way to name a commit or a range. `--base HEAD~1` isn't the same
thing: `changed_paths` always unions uncommitted and untracked work, always
ends at `HEAD`, and always re-derives a merge base, so it can't say what one
commit changed on a dirty tree or at all for a commit that isn't checked
out. The human surface is eleven flags on one flat parser whose description
is a 105-line docstring, and CI greps the printed plan because there's no
machine surface.

# Design

One program with verbs, since a new `common/bin/validate` walks into the
editions contract and a global selection rule: `validate` for this tree
against main, `validate commit REV`, `validate range A..B` (net diff) and
`A...B` (from the merge base, the pull-request question), `validate all`,
and `validate adv ...`. Every verb takes `--list`, `--json` and
`--keep-going`, and nothing else. Groups, the self-test, disabled opt-ins,
slot-root allowance, evidence directories and the environment switches move
under `adv`, documented there rather than scattered through a docstring.

Semantics are the work. A commit's paths come from the range with no working
tree in it, a merge is judged against its first parent and says so, a root
commit diffs against the empty tree, and renames stay uncollapsed. The
diff-routed files come from blobs on both sides, with the target's lock as
`lock_text`; `selection_for` already accepts both. Planning any commit from
anywhere is safe. Running one that isn't checked out can't be done honestly
in place, so the first slice refuses unless `HEAD` is the target and the
tree is clean, naming the command that would get you there. Materialising a
detached worktree is its own question, because it meets gate admission, the
slot-root refusal and whoever owns checkout lifecycles here.

`--json` prints the structured plan `--evidence-dir` already builds, plus
each chosen step's labels and a `needs` object derived from steps rather
than groups. Stdout is JSON and nothing else in that mode. `--base`, `--all`,
`--list` and `--keep-going` stay as aliases, because workflows, gate's argv
sniffing, `validate_request.py`'s option table and merge-queue's documented
`STEP` lines are all readers; the help stops teaching them.

# Acceptance Criteria

- `validate commit REV --list` on a dirty tree plans exactly that commit,
  and the range spellings differ where git says they should.
- The human help fits a screen, `--json` parses with nothing else on stdout,
  and CI reads JSON instead of grepping.
- Every existing caller keeps working, shown by its own tests.

# Notes

[galaxy-preview mu-debloat] Gate's surface wants the same treatment at
smaller ambition, and its gate is far cheaper, so it can go whenever someone
has the context. Settling the base spelling belongs here too: gate says
`github/main`, validate says `origin/main`, and a person shouldn't have to
know which remote name a checkout uses.
