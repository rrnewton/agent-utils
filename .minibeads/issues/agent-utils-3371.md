---
title: 'project-box-launch-loses-process: a coordinator box start dies pinning a process that is already gone and leaves an orphan tab'
status: open
priority: 1
issue_type: bug
assignee: mu-shadow
labels:
- agentctl
- wrkslots
created_at: 2026-12-23T02:36:45+00:00
updated_at: 2026-12-23T02:36:45+00:00
---

# Description

[galaxy-preview mu-shadow] The same fleet audit behind #3370
topic-subcoordinators recorded one launch failure worth keeping, and I
checked that nothing tracks it: the error text appears in no issue file in any
reachable history, and the open box issues are about defaults rather than a
start that loses its process. This issue carries the sanitized record. It
doesn't carry a reproduction, because nobody chased it at the time and I
haven't either.

The first sub-coordinator of that reorganization was started in a project box
(`agentctl start --project-box`, a Muse pane in the harness root, taking
reports in the same start) and failed with "cannot pin custom process
<pid>: No such process". That's `open_pidfd` in
`rs/agent-queue/src/identity.rs`, so the pane's process was already gone by
the time agentctl went to pin it. The project's configured default isolation
was root, which the profile's launch environment refuses, and the userns path
then lost the process. I want that sentence read as the audit's account rather
than as a mechanism somebody proved: the audit says root was refused and
userns lost it, and I haven't established whether the refusal and the loss
were one start or two, or what the pane printed before it died.

Recovery worked the way agentctl designed it. The dead record retired through
the exact `--retire-dead-native` command its own status offered, which
archives the record and closes no pane, and the five seats then started
plainly. What that left behind is the second half of the bug: one unmanaged
orphan tab for the hygiene timer, which the tab dry run previewed closing.
Nobody on that host runs in a coordinator box, so the path has no live user
there, and that's probably why a start can die this way without anyone
noticing sooner.

# Design

- A reproduction first, in a disposable project: a profile whose launch
  environment refuses the configured default isolation, a project-box start,
  and the pane's own output kept. If it won't reproduce, the issue should say
  so and close rather than sit as folklore.
- A refusal that happens before a pane stands, where the isolation and the
  profile already disagree. A coordinator shouldn't learn about that
  disagreement from a pidfd error naming a process it never saw.
- Whatever cleanup a failed box start owes its tab. `--retire-dead-native`
  closing no pane is deliberate, so either the failed start closes the tab it
  created or its error names the tab it's leaving.

# Acceptance Criteria

- [ ] The failure reproduces in a disposable project, or the issue records
      honestly that it doesn't.
- [ ] An isolation the profile refuses is refused by name before a pane or a
      record stands.
- [ ] A failed box start leaves no unmanaged tab it hasn't named.
