---
title: 'headless-slot-box: let a headless lane run in its wrkslots box'
status: open
priority: 1
issue_type: feature
assignee: storage030
created_at: 2026-12-18T20:20:00+00:00
updated_at: 2026-12-18T20:20:00+00:00
---

# Description

[galaxy-preview storage030] A headless agent can't be given a slot. `agentctl start --mode headless --slot
NAME` refuses in code, and a profile with `write_sandbox: true` doesn't help,
because the headless branch never derives a slot from the working directory.
Interactive lanes get a confined filesystem view and per-slot limits; headless
lanes get neither, so they run in a project root with the whole home directory
writable.

This matters beyond tidiness. On a multi-team host, two headless lanes
auto-started at boot in project roots while every interactive lane sat in a slot
image. A rule that agents write only their slot plus blessed outputs can't be
enforced while one launch mode has no way to obey it.

What I want is the interactive behaviour for headless. `--slot` should box the
wrapper's harness process through `wrkslots run`, and `write_sandbox` should
derive the slot from `--cwd` and refuse a working directory outside
`worktrees/slots/<name>`, exactly as it does for panes. The unit that
`install-units --headless` writes has to carry the boxed command too, since a
boot restart that drops the box would quietly undo the start.

Things to decide while building it: which isolation modes each headless harness
tolerates, since Claude and Codex launchers fail in a user namespace and the
root relay exists for panes; whether the wrapper or only the harness child sits
inside the box, given the wrapper needs the registry; and how revive and restore
replay the launch. The support matrix needs its cells updated in the same change.

Acceptance: a headless Muse lane started with `--slot` writes its slot and the
project outputs, fails to write elsewhere in `$HOME`, keeps those limits after a
unit restart, and a `write_sandbox` profile refuses a start in a project root.

First slice, assessed 2026-12-18: the start branch can derive a slot and refuse
a random cwd today, but that's only the refusal half. The boxed half needs the
headless wrapper to launch its harness child through `wrkslots run` while the
wrapper itself stays outside for the registry and control socket, plus the
systemd unit carrying that shape through restart, revive, and restore. Landing
refusal without boxing would block headless lanes without giving them a home,
so the slice waits until wrapper launch and unit replay change together.

Owner 139, 2026-12-20: "That absolutely needs to be fixed." This is required
work and a dependency of #3333, not an interim refusal to ship and forget.
Wrapper launch and unit replay change together, with slot binding, the
harness child boxed while the wrapper stays the queue drainer, build-cache
directory and symlink, and restore/revive/replace plus console attach
carrying the slot. Live proof needs a real headless turn in a disposable
registry: slot writable, sibling and home writes refused or private, cache
present, queue delivered once, restart resuming the same session in the
same slot. Storage030 asked for a dedicated lane, since the wrapper owns
queue, socket, approvals, events, and resume.
