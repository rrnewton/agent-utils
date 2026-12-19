---
title: 'wrkslots-item-budget-closed-pipe-descendant: an item-budget timeout can leave a descendant that closed its pipes running'
status: open
priority: 2
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-19T07:30:40+00:00
updated_at: 2026-12-19T07:30:40+00:00
---

# Description

[galaxy-preview] The item budget's timeout cleanup doesn't cover a descendant which closed stdout and stderr, so that descendant can outlive the timeout that's supposed to have stopped its process group. This isn't Eden work, whatever slice found it: `_run_within_item_budget` serves Git removal and the other bounded commands wrkslots runs, while Eden calls take `_stop_process_group`, which already covers this shape. The hole predates #3187 wrkslots-eden-remove-aggregate-timeout and doesn't reopen its fix; it split out here so slice 5 of that stack wouldn't leave it living in a comment.

The mechanism is in `_communicate_within` in `py/wrkslots/cli.py`. A waiter thread owns `communicate()`, and `kill_group` asks that waiter rather than polling, because polling is what reaps a leader that died politely on SIGTERM while a descendant ignoring the signal still holds the pipes. Asking the waiter covers exactly that shape and no more. A descendant that closed both pipes lets the waiter see end-of-file the moment the polite leader dies, whereupon the waiter reaps the leader, the condition for sending SIGKILL no longer holds, and nothing signals the group again. A finished waiter has reaped the leader either way, so its group ID may name somebody else by then and signalling it afterwards wouldn't be safe.

What survives is a process wrkslots believes it stopped, holding whatever the command held — a checkout, a lock it took itself, disk it's still writing — while removal carries on around it and reports a timeout it treated as containment.

# Design

Closing this means draining the pipes inside `_communicate_within` itself instead of in `communicate()`, so nothing reaps the leader early and the group ID stays safe to signal through the grace, the way `_stop_process_group` already arranges it. That's real work in shared machinery rather than a patch to the condition, since the helper carries text and bytes, input, a CPU budget sampled live from `/proc`, a wall backstop, and callers that expect `communicate()`'s own behaviour on the ordinary path.

The existing guarantees beside it have to survive. One completed cleanup stays enough, because the exception path asks again whenever the waiter is still alive, and the flag is set only at the end so an interrupt that cut a cleanup short can still run it again. A descendant that left the process group and still holds the pipes also can't be allowed to hang the cleanup it escaped from.

# Acceptance Criteria

- A real polite leader beside a real descendant that ignores SIGTERM and closes stdout and stderr doesn't survive an item-budget timeout, asserted on the descendant itself rather than on elapsed time, with the descendant sleeping well past the assertion that judges it so a survivor can't exit on its own first.
- The descendant still holding the pipes, an escaped child holding them, and the single completed cleanup keep their current tests green.
- Ordinary text and bytes commands, with and without input, return exactly what `communicate()` returned, and the CPU and wall bounds refuse at the same points they do today.
- The comment in `kill_group` stops describing a hole, because the code beside it no longer has one.

# Notes

P2, because it needs a descendant that both ignores SIGTERM and closes its pipes, and no incident has named one yet. It's still worth doing properly rather than narrowing the comment, since a timeout that reports containment it didn't achieve is the sort of thing a later reader builds on.

I picked 3189 by re-surveying on 2026-12-19 rather than trusting the earlier survey, and I didn't use a bare `mb create`, whose next number comes from the highest in the checkout and would land inside the reserved 3300-3349 block. That earlier run had cleared 3188-3192, but 3188 and 3192 are taken in flight now. For 3189-3191 I checked issue and comment files through full reachable history across all 1,319 refs, ref names and commit bodies, all 255 registered worktrees plus the slot and nested checkouts, and coordinator and lane scratch prose, where the only hits were vendored changelogs and unrelated evidence files. 3189 appeared nowhere that means an agent-utils issue.
