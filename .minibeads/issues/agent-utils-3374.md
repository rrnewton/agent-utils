---
title: 'wrkslots-empty-agent-row-recovery: an interrupted removal can leave an empty row that blocks its neighbour'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
- recovery
created_at: 2026-12-23T04:02:45+00:00
updated_at: 2026-12-23T04:02:45+00:00
---

# Description

[galaxy-preview mu-condor] The cleanup pass behind #3372
eden-salvage-working-copy-parent found an agent row whose checkout
directories stand but are empty, with no `.git` among them, after an
interrupted removal. Ordinary removal refuses it because the
checkout doesn't identify the recorded repository worktree. A second
row then fails behind it, since its recorded local remote is the
first row's checkout and that path isn't a Git repository any more.

Both rows' thin bundles were verified independently in their source
repositories, so the work itself isn't the problem. Custody is. No
sanctioned route I found retires a present-but-empty agent row, and
none repoints a recorded local remote at verified salvage.

## Why the existing verbs don't reach it

`recover-absent-agent-row` is the near miss. Its storage proof,
`_assert_absent_agent_storage`, refuses while any recorded path
exists or is a symlink, which is the right strength for a row whose
storage is gone and exactly what this row isn't. The rest of that
verb is already the shape this needs: an exact record digest, a
dead owner generation, a process and mount census, every recorded
HEAD preserved on a rescue ref or proven contained, Git's kept
administration judged for anything beyond that HEAD, and a journal
that makes interruption safe.

`recover` works from journals, and the ownerless verbs work on
paths no record claims. Neither one owns a recorded row whose
directories survived its repositories.

# Design

Extend the absent-row proof rather than adding a second recovery
lifecycle beside it. A recorded path counts as gone for this purpose
only when wrkslots proves the narrow shape: a real directory, no
symlink anywhere in the chain it judges, nothing in it but empty
directories, and no Git administration, handoff, cache or build
output hiding in the emptiness. Anything else keeps today's refusal,
because "mostly empty" is somebody's work until proven otherwise.

Preservation has to come before the directories go, and it can't
read the checkout. The recorded HEAD therefore needs the same proof
the absent verb already demands, from the remote where that remote
still answers. Where it doesn't, because the remote was another
slot, a verified salvage bundle named by exact digest should be able
to stand in: wrkslots reads the bundle back itself, checks that it
holds the recorded HEAD, and records the bundle in the archive
rather than trusting an operator's word that it verified somewhere.
That's also what unblocks the neighbouring row, whose remote should
resolve through the same evidence instead of through a directory
that no longer holds a repository.

# Acceptance Criteria

- Scratch fixtures cover empty directories, one stray file, a
  symlink, a handoff, and surviving Git administration. Only the
  first recovers.
- A recorded local remote that's gone recovers only from a bundle
  wrkslots verifies itself against the recorded HEAD, and a bundle
  that holds something else refuses by name.
- The archive says the directories stood empty and names the bundle,
  so nobody later reads the row as storage that was simply absent.
- Both editions agree where Rust serves the verb, and no hand edit of
  a registry, a journal or a remote URL is part of the remedy.
- The two real rows aren't touched until a fixture removal and a
  read-only plan against them agree.
