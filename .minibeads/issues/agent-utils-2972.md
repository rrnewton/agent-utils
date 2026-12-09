---
title: 'mb-sync-fqdn-sweep: mb-sync publishes the fully qualified host name and commits other agents uncommitted tracker edits'
status: open
priority: 1
issue_type: bug
labels:
- minibeads
created_at: 2026-12-09T16:15:26+00:00
updated_at: 2026-12-09T16:15:26+00:00
---

# Description

Two defects in the external `mb-sync` script that replicates a minibeads
tracker between hosts and flushes it to GitHub. The script does not live in
this repository or in the pinned minibeads submodule, so, as with
#2929 minibeads-mb-sync-herdr-run, the deliverable here is this record plus a
patch packet for the tracker owner to apply.

First, the fully qualified host name is published. A write commit sets
`user.email=minibeads@$(hostname -f)` and a `host: $(hostname -f)` body
line, the render commit does the same from a `hostname -f` variable, and peer
replication names refs `refs/peers/<fully qualified name>`. The flush pushes
those commits to GitHub. History is not rewritten; that is the owner's call,
and old commits keep what they already carry.

Second, a write sweeps up work it did not do. The commit step runs
`git add -A` over the whole tracker scope and commits the whole index, so
another agent's uncommitted edit to a different issue, staged or not, lands
under this write's actor and message. The render commit after a merge stages
every issue file the same way.

# Design

- Transport keeps the fully qualified name where reachability needs it:
  peer URLs, the configured host list comparison, and remote execution.
  Everything published or named in a ref uses the short name, the first
  label: commit email, commit body, render commit, `refs/peers/<short>`
  on pull, push and status. Absorb still finds an exact old ref when an
  unpatched peer pushed one, so a mixed fleet keeps merging.
- A commit names what the write touched, and only that is staged and
  committed, as a partial commit over those paths so other staged work
  stays staged and uncommitted. `mb-sync snapshot FILE` records the tracker
  scope before a write and `mb-sync commit MSG --since FILE` commits exactly
  what changed since it, for a wrapper that cannot know the paths;
  `mb-sync commit MSG -- PATH...` takes exact paths when it can. A commit
  with neither is refused instead of guessing the whole tracker. Rendering
  covers only the issues the write or its comment threads touched, and a
  rendered issue joins the same commit.
- The merge render commit commits only files the rendering itself changed,
  skipping a file that was already dirty before rendering rather than
  publishing that edit under the merge.
- The wrapper call site moves with the packet: snapshot immediately before
  the write, after any pull, then commit since that snapshot, or pass exact
  paths. Applying the script without the call site leaves commits refused,
  fail closed, never sweeping.

# Acceptance Criteria

- Commit identity and body contain the short host name only, with no fully
  qualified name anywhere in the commit object; peer refs created by pull
  and push are `refs/peers/<short>`, and absorb is asked for the short name.
- A concurrent uncommitted edit to another issue file, and a staged edit to
  a third, are not swept into a write commit by either selector, and remain
  in their prior state afterwards.
- A new issue, a deleted issue and a comment thread whose rendering changes
  its issue all land in the scoped commit that touched them.
- A commit with no touched-file selector is refused and commits nothing.
- Old history is untouched.
