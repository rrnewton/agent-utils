---
title: 'transients-exited-lost: the reload check ends finished remain-after-exit work instead of losing it'
status: open
priority: 2
issue_type: bug
labels:
- agentctl
assignee: mu-lightqueue
created_at: 2026-12-17T17:01:57+00:00
updated_at: 2026-12-17T17:01:57+00:00
---

# Description

[galaxy mu-lightqueue] `agentctl services transients --check` reported "LOST: 84 of 272" in a 2026-12-17 reload window, and the window stopped for an explicit exception before it could go on. All 84 were unchanged `active/exited`, `MainPID=0`, with no `ControlGroup` before or after. They're finished remain-after-exit work, so no reload could have lost their processes, because they didn't have any when the record was taken.

The root is in `rs/agentctl/src/services/transients.rs`. `alive_state()` looks at `ActiveState` alone, so `active/exited` counts as live, and `verdict()` then returns LOST for `CgroupPresence::NoPath` without ever looking at the current unit. The same record's two `active/exited` units that kept an empty cgroup (`populated=false`, `processes=0`) read ended, which shows how arbitrary the split is: keeping an empty directory is the only difference. #2441 agentctl-services-refresh-reload-safe built the check and #3023 services-transients-fail-closed made unreadable evidence LOST, and neither one considered a substate that says the work is over while the name stays.

The same flaw sits on the other side of the window, even though that day's record doesn't show it. A unit that was running in the record and finishes during the window reads `active/exited` with its cgroup gone, and the gone branch called that LOST because systemd still said "active". That's the normal end of remain-after-exit work, and the checker's own rule already ends a gone cgroup when the name is absent, inactive or failed.

# Design

- One predicate decides whether systemd's view of a unit still counts as alive, and the verdict uses it for the record and for the current unit alike. Finished remain-after-exit work isn't alive.
- Nothing running needs positive evidence beside the substate: `active/exited`, systemd's own `MainPID=0`, no populated cgroup, and either no cgroup named or a cgroup that read as empty. A named cgroup that didn't read stays protected, because #3023's rule is that unreadable evidence is LOST, never ended, and this fix doesn't get to carve a hole in it. A missing field isn't that evidence either: `collect` used to default an absent `ControlGroup` to the cleared cgroup and an absent or unparseable `MainPID` to no main process, and the record reader defaulted a missing `main_pid` to 0, so the predicate could end a unit on values nobody reported. The systemd fields the verdict trusts are now required, with a scope alone allowed to lack a main pid, since it hasn't got one.
- The protection the existing comments ask for stays exactly: `activating` with no processes yet, `active/running` with no cgroup recorded, and an exited unit whose cgroup is populated or that still names a main pid. Processes still in the recorded cgroup are LOST whatever substate systemd now prints.

# Acceptance Criteria

- The reload window's rows read ended: recorded `active/exited` with no cgroup (unchanged, absent, or inactive now), recorded `active/exited` with an empty cgroup, and a unit live in the record that finishes during the window with its cgroup gone.
- An exited substate alone drops no protection: populated (lost when unlisted, kept when still named in the same cgroup with accounting), unreadable named cgroup, named main pid, and systemd still naming a gone cgroup all read LOST, beside the activating and running-with-no-cgroup rows.
- A service whose `systemctl show` lacks `Id`, `ActiveState`, `SubState`, `ControlGroup` or `MainPID`, or gives an unparseable pid, is refused by name instead of reading as finished, and so is a saved record without `main_pid`; a scope without `MainPID` still collects, and finished work through the whole check ends with exit 0.
- The services guide and the CLI help say what ended and LOST now mean, the unreadable-evidence rule included and scoped to a unit that was live, since both had drifted behind #3023.
