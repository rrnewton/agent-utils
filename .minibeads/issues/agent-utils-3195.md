---
title: 'agentctl-eden-slot-launch: --slot launches an Eden agent slot on purpose, with Muse monorepo mode named'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
- wrkslots
- eden
created_at: 2026-12-16T23:30:00Z
updated_at: 2026-12-16T23:30:00Z
---

# Description

[galaxy mu-edenslots] `agentctl start --slot` doesn't refuse an Eden agent slot, and that's mostly where the support ends. The launch path is generic enough to reach one, but nothing in agentctl knows the slot holds an Eden checkout, no test or live probe covers the combination, and the help and guides still describe plain-worktree and image-backed slots only. A coordinator who wants a Muse lane doing monorepo work in an Eden slot therefore has no mode the project actually stands behind.

I checked the code rather than the help lines, because the two don't agree. In Rust, `slot_shell_command` in `rs/agentctl/src/subagents.rs` asks wrkslots for `shell-command SLOT --format json` without asking what the slot holds, and `launch` enters that box before it starts any harness. Python mirrors the shape in `_slot_shell_command` and its start path in `py/agentctl/subagents.py`. On the wrkslots side, `slot_view` in `py/wrkslots/imagecmd.py` does carry an Eden checkout, its backing store, and other slots' Eden state into the view, while `_cmd_shell_command` finds the active record and prints a `wrkslots run` line for it. Owner transfer dispatches by the recorded VCS (#2520 wrkslots-eden-transfer-owner-vcs), stop asks an Eden-aware `slot-blockers`, and restore restarts per-slot Eden daemons before reviving lanes (#1977 eden-daemon-restart). Eden agent slots clearly exist in the design. Agentctl just meets them by accident: a search of `rs/agentctl/`, `py/agentctl/`, and the agentctl differentials finds Eden only in restore.

That accidental path leaves four concrete holes:

- The agent lands in the wrong directory and gets no alias. `shell-command` returns the slot directory, agentctl records it as the working directory, and `sandbox.run` starts there too, but an Eden mount has lived outside the project at `<eden_mount_root>/<slot-type>/<slot>` since #1730 wrkslots-eden-mount-outside-git-worktree. The slot directory keeps records and `.eden-state`; it isn't the checkout. Wrkslots can bind the checkout at a fixed path with `run --checkout-alias` and `shell-command --checkout-alias` (#1685 sandbox-checkout-alias), yet agentctl has no option, profile key, or record field for it in either edition, so revive couldn't replay an alias even if a coordinator supplied one by hand. The Rust wrkslots `shell-command` doesn't accept the option at all, and it also runs every checkout's repository through the Git stored-repository rule without the recorded-VCS dispatch Python uses for an Eden backing store.
- Root isolation fails late. `shell-command` happily prints the relay line, because it never builds the view, and agentctl creates the record and pane before the root helper's `_force_root_policy` in `py/wrkslots/sandbox.py` refuses every Eden view key. The agentctl guide promises that slot problems refuse before any record or tab exists. This one doesn't.
- Userns starts Muse without giving it Sapling. Muse's boxed form is real and proven on a Git slot: agentctl runs the runtime beside the launcher with Muse's own shell sandbox disabled (#1583 boxed-muse-lane-identity). The Eden view binds the checkout writable and keeps the per-slot daemon socket reachable, which #1569 eden-boxed-lanes-audit observed working, but `build_spec` masks the backing store unconditionally and `_mask_eden_backing` leaves an empty `.hg` skeleton so `sl root` survives. The function says plainly that store-reading commands already fail. An in-image backing gets the same mask, despite #1567 eden-backing-in-image designing it as the scoped writable bind, so `sl status`, diffs, commits, and anything else that reads the store aren't monorepo work a userns lane can do. Root isn't the escape hatch, since the helper refuses Eden outright, and a relayed Muse can't receive `send` yet in any case.
- Cgroup is the only candidate nobody has proved. Limits-only placement leaves the host file system alone, so Sapling and build tools keep their ordinary paths, and the #1569 probe completed a full Muse cycle under cgroup on a throwaway Git slot while `sl` worked in a cgroup Eden box. Nobody has run those halves together. Agentctl also leaves Muse's normal launcher and shell sandbox in place under cgroup, with its workspace at the slot directory rather than the outside checkout, so whether the lane can write the checkout and run its tools from that workspace is exactly what a probe has to answer.

The documents don't rescue a reader here. `--slot` help in both editions says "plain-worktree or image-backed", the agentctl user guide says the box is the same for plain worktrees and a disk image and names Git directories as the writable set, and the harness-support matrix has no Eden row at all. Meanwhile the wrkslots guide describes its three extra Eden rules under a view built for userns or root, even though root refuses the keys, and agentctl help still calls root Claude-and-Codex-only after `RELAY_HARNESSES` gained Muse.

# Design

Make Eden a named case in the launcher instead of a shape the generic code happens to tolerate, and settle the Muse mode from a real probe rather than from three partial ones.

Agentctl should learn what the slot holds before it writes a record. The cleanest place is the `shell-command` JSON, since wrkslots already loaded the record and owns the judgement: it can name the checkout kind and mount, refuse an isolation mode the slot can't take, and keep agentctl from inventing a second Eden parser. Whatever the wire shape, a root Eden launch has to refuse at preflight with the modes that remain, and both wrkslots editions have to answer the same way, checkout alias and backing-store judgement included.

The launch also needs the checkout as a first-class place to work. That means a recorded working directory that is the mount or a caller-chosen alias, an agentctl spelling for the alias that a profile or a start can set, and revive, restore, and restart replaying exactly what start recorded. I don't think cgroup should quietly become the documented answer without saying what it costs, either. It gives limits and a slot slice, but it gives no file-system view, so read visibility into other checkouts and the backing store stays whatever the host allows. If cgroup is the supported monorepo mode for now, the guide should say so in those words; if mount-sandboxed monorepo work is the goal, the backing-store bind belongs to #1567 and the root view to #1689 box-eden-read-visibility, and this issue should track the launcher half against them rather than re-owning their work.

# Acceptance Criteria

- [ ] A throwaway Eden agent slot carries a Muse lane end to end in the mode this issue declares supported: start, send, read, stop, owner transfer, and revive, with the lane reading and writing its checkout, running `sl root` and `sl status`, and building one real buck2 target from its recorded working directory.
- [ ] Every mode that isn't supported refuses before agentctl creates a record or a pane, naming the slot, the mode, and the supported alternative. Root on an Eden slot is the regression case.
- [ ] The checkout alias reaches `shell-command` from agentctl start, lands in the record, and replays on revive and restore. Rust and Python agree on both sides of the call, differentials included, and the Rust wrkslots loader judges an Eden backing store by the Eden rule.
- [ ] Hermetic tests cover an Eden-shaped slot in agentctl start and revive with a fake wrkslots, so the combination stops depending on restore being agentctl's only Eden code. A root refusal and an alias replay each have a case that fails on today's code.
- [ ] Help, the agentctl and wrkslots guides, and the harness-support matrix name the same supported modes per harness, including what cgroup doesn't isolate and why userns can't do Sapling store work yet.

# Notes

Prior work, so this issue doesn't swallow it: #1569 eden-boxed-lanes-audit owns the support table and its final probe rerun, #1567 eden-backing-in-image owns the in-image backing, #1685 sandbox-checkout-alias owns the wrkslots alias bind and already anticipated this launcher follow-on, #1689 box-eden-read-visibility owns read visibility and the root view, and #1423 eden-daemon-containment still has the daemon outside every slot limit. What's left, and what none of them covers, is agentctl launching the lane.

I checked in-flight work before filing. No unmerged commit touching agentctl's launch code adds Eden or a checkout alias, and the live slot working trees don't either; the recent Eden branches cover salvage, removal, in-image mounts, and health probes. I picked 3195 below 3200 with the portal-types and shortrefs lanes' method: issue and comment files across every ref (1,062 refs, 713 unique trees), 13,801 commit subjects and every branch name checked for claims, every slot working tree with dirty and untracked names included, and a prose grep for the number across those trees. It appeared nowhere, while 3196 through 3199 are already taken in flight.

### First slice (2026-12-16, mu-shortrefs)

The Eden launch plumbing stands in both editions, with one Rust-only
exception named below, and the issue stays open for the live proof
and the rest. `shell-command` names the checkout
and the landing directory and validates the alias before printing,
under the view's own rules in both editions, masked and
symlinked-parent paths included; a direct `run` shares the
one-Eden-checkout guard and refuses Eden under root outright, and a
slot-type mismatch refuses in both. The Rust loader's Eden backing
fix rode onto this stack as well, so parity doesn't need scoping to
the Python slot manager any more. Agentctl records the landing
directory with the slot path and any `--slot-checkout-alias`, so
revive and restart replay it, restore derives the slot from the
recorded path before reviving through that same path, and
coordinator turnover carries the alias. Root refuses in agentctl,
and the exception is the coercion that can save such a launch: only
Rust implements `write_sandbox`, so only Rust runs a non-relay
harness under userns when the project says root — Muse has a relay,
so it keeps root — which is why wrkslots keeps root printable.
Python had treated the key as unknown and launched unboxed; it now
refuses a profile declaring it at start and on revive. Cgroup works at the mount and confines nothing,
userns may take an existing empty host directory as the alias while
the masked backing store keeps Sapling store work out of reach, and
a `/tmp` alias or a missing mount refuses before a record or a tab
stands. A record from before the change refuses revive with the way
out rather than a changed-mapping message.

Hermetic tests are the whole evidence, and Muse runs in them: cgroup
at a mount outside the project, a userns alias across two revives,
Python's missing-mount and revive-twice cases, the early refusals,
and restore's slot derivation beside revive's replay rather than a
whole restore into
an Eden slot. A real coerced write-sandbox launch runs agy in Rust,
since that's the harness the coercion belongs to, beside Python's
refusal of that key. No live Eden slot or lane
ran, so mount-sandboxed monorepo work, a build tool through the alias
(#1685), the backing store (#1567), read visibility (#1689) and the
daemon outside the caps (#1423) all keep their owners, and the matrix
claims a partial Muse cell that says exactly that, with Claude Code
and Codex unproven.
