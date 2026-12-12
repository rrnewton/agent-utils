---
title: 'command-guard-own-folder-slot: render the resolved slot as the guarded own folder'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-12T03:14:00-08:00
updated_at: 2026-12-12T03:14:00-08:00
---

# Description

A guarded Claude start rendered its settings before the slot was
resolved, so `--slot` without `--cwd` pointed the command guard's own
folder at the caller's folder instead of the registered slot. That
breaks #2999 command-guard-recursive-roots, under which the own folder
embedded in the hook is the lane's registered working directory: a
recursive walk of the lane's actual slot could be refused as outside
it, while the caller's folder was exempted instead.

# Design

Keep the folder the first render pointed at and the operator's own
settings source (`guard_render` in `start_inner`), but only when a
guard is present, since coordinator-lean renders no folder. Once slot
resolution has settled the working directory, if it moved, render the
same settings file again for the slot through
`rendered_settings_arguments`, from the operator's settings rather
than from the rendered file, so the operator's settings still merge
exactly once. The arguments keep the same `--settings` path in the
same place, so a root relay line already built from them launches
with the updated file.

Nothing else moves. A start whose working directory does not move
renders once, as before; relaunches already render from the record,
whose working directory is the slot; and the Python edition refuses
`command_guard`, so there is no second copy to fix.

# Acceptance Criteria

- A `--slot` start without `--cwd` registers the slot as the working
  directory, and the rendered guard hook names that slot as
  `--own-folder`, not the caller's folder.
- The record's arguments keep the one rendered `--settings` path, and
  the operator's own settings still merge into the re-rendered file.
- A lean-only or unmoved start is not re-rendered.

# Notes

[spacecraft-preview] Delivered in the commit that adds this issue,
with `a_slot_start_renders_the_slot_as_the_guards_own_folder` in the
command-guard tests. Based on the original ordering without the held
trust fix; both touch the render/slot seam in `start_inner`, so
landing the second may need a textual rebase, though the changes
compose.
