---
title: 'writable-set-confinement: a write_sandbox profile means a confined view or a refusal, and new lanes run boxed by default'
status: open
priority: 1
issue_type: feature
assignee: mu-shadow
labels:
- agentctl
- wrkslots
created_at: 2026-12-28T17:08:06+00:00
updated_at: 2026-12-29T13:43:53+00:00
---

# Description

[galaxy-preview mu-shadow] The mount-namespace box landed long ago, so confinement isn't a build-a-sandbox problem. It's a launch-policy problem, and a live team found the shape of it the expensive way: its project configured `cgroup`, none of its profiles set `write_sandbox`, and most of its lanes ran with no slot at all. Turning the flag on wouldn't have fixed that team either, because the resolver only special-cased root. A profile that declared it wanted a write sandbox, in a project configured for limits only, got no file-system view and no warning, while the strict-disk checker counted the flag alone and called the lane boxed.

The first slice makes the flag honest. A configured cgroup coerces to userns where that view stands — Muse in either mode, and an interactive Antigravity lane, which already coerced from root — and refuses by name where it doesn't. Claude Code and Codex panes meet that refusal with the root relay named, since agentctl won't invent a sudo launch nobody asked for. Headless Claude, Codex, Pi and Antigravity, and Pi in a pane, have no view a default should move them into. An Eden slot on a cgroup project refuses, because only the slot manager knows whether a slot holds one and cgroup is the form where Sapling can take its store lock; the older root-to-userns coercion for Eden stands. A coordinator project box isn't a lane, so the teeth don't reach it. Spelling cgroup stays the named exception in every case, which is how a monorepo lane says so, and a recorded isolation counts as spelled, so revive and restore don't move a lane that already stands.

## What remains

This issue stays open, because honest code isn't a boxed team.

1. **Ordinary work in the box, beyond the pilot.** A pilot lane has since run a real coding turn in the view on a current host: a routed build, four writes outside the set refused by name, a private home layer the coordinator checked from outside, and heartbeat and send from inside. It then wrote its handoff and released its slot from inside, once #3491 handoff-filesystem-boundary fixed the ancestor walk the close-out found; #3493 finish-relay has since given a boxed lane its own finish, which the pilot didn't exercise. What the pilot didn't exercise is a relayed finish, a gate or a nested worktree in the box, and that's where the remaining friction should show: a gate's admission state is bound only when the launcher exported `$GATE_ADMISSION_DIR`, and the private `.cache` hides browsers a gate may depend on. `$WRKSLOTS_DENY_LOG=1` already exists for learning missing paths without guessing, and that friction list is the deliverable.
2. **New lanes boxed by default, in the profiles.** The pilot's team has flipped its project default to userns, with Claude and Codex profiles spelling cgroup, but none of its profiles sets `write_sandbox` yet and its older lanes still run where they stand. The durable switch is per profile, with Eden, Claude, Codex and coordinator lanes as named exceptions carrying reasons, and it waits for the gate-in-the-box list above and for the exported-outputs channel, since confinement freezes scratch for a lane just as effectively as deleting it would.
3. **A writable ceiling in the box itself.** Configured binds can still widen a box past its neighbours: a `read_write` at the home directory, an outputs entry naming the worktrees tree, or an exported gate directory pointing home all pass today. The userns view also trusts its read-only sweep where root audits the finished view. Both want their own slice in wrkslots, with the Rust sandbox state mirrored.

The box stays an accident boundary for cooperative agents, and this issue shouldn't promise more. The systemd user bus, a host-pane command runner, shared harness settings and Git hooks all remain routes out by design.

# Notes

The reason one host kept cgroup is worth recording, because it had already expired. A throwaway userns lane confined correctly there but couldn't finish the slot protocol, since the control directory is read-only in the box. The host relay that fixes exactly that landed the same evening (#2935), the host notes stopped mentioning the isolation switch, and nobody flipped it afterward until the pilot above did. Convenience isn't a reason to leave the box off any more, and the setup skill said otherwise until this slice.
