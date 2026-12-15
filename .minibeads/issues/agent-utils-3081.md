---
title: 'wrkslots-host-override: untracked per-host configuration instead of uncommitted hunks'
status: open
priority: 2
issue_type: feature
labels:
- wrkslots
created_at: 2026-12-15T08:00:00+00:00
updated_at: 2026-12-15T08:00:00+00:00
---

# Description

A shared checkout carries uncommitted host-local `.wrkslots.yml` hunks
(machine, Eden mount root and cap, image host, CPU quota prefixes). Any
pull, checkout or clean can lose or conflict them.

This is not covered by the closed earlier work: #1152
worktrees-image-host-scope shipped only the `machines:` host-scoped form and
explicitly deferred the host-local overlay file ("the overlay file can follow
if asked"), and #1163 wrkslots-machine-auto only let `machine` be absent or
`auto` in the shared file. Neither gives the remaining host-local keys a
place outside the tracked file.

## Acceptance

- Tracked file holds shared defaults; untracked local override deep-merges.
- Host keys only by allowlist; unknown keys refuse by name.
- Status and doctor name the override file and keys.
- A migration command moves differing host keys out safely.
- Absent override is byte-identical behaviour; focused tests both editions.

The following are required design decisions, to be settled, documented, and
tested in the implementing change before it lands. This issue deliberately
does not pick defaults for them; an implementation that leaves any of them
implicit does not meet acceptance:

- File and untracked guarantee: the override's exact name and location, and
  how it is ensured untracked (for example a `.gitignore` entry, an
  exclude-file entry, or a location outside the checkout), including what
  happens if it is found tracked or staged — it must not silently take
  effect as a shared file.
- Exact allowlist: every key the override may set, named exhaustively, with
  keys that must not differ between hosts refused by name rather than merely
  undocumented.
- Merge semantics: deep-merge rules for nested sections and for lists
  (replace, append, or refuse), scalar/list or section/scalar type
  conflicts, and precedence against environment variables and command-line
  flags.
- Older readers: a wrkslots too old to know the override must not silently
  ignore a present one and act on the shared defaults. Decide the
  minimum-version floor that applies when an override is present and how an
  older reader is made to refuse (or state, with evidence, why refusal is
  impossible and what guards the gap instead). This is the main safety item:
  silent ignore can point roots, caps, or mounts at another host's values.
- Config writers: every command that writes configuration (init, convert,
  repair, and any other writer) preserves the override untouched and never
  folds its values into the tracked file.
- Migration: the migration command's atomicity and rollback (no state where
  a host key exists in neither file, or in both with different effect, after
  an interrupted run), a dry-run mode that shows exactly what would move,
  and refusal rather than guessing when a differing key is not allowlisted.
- Trust and permissions: who may own and write the override, since it can
  redirect roots and caps; decide ownership, mode, and symlink checks, and
  refuse an override that fails them rather than reading it anyway.
- Rust parity scope: which Rust readers and writers must agree (settings and
  config-validation readers, applies-here and merge decisions, writer
  preservation), what is done in the same change versus filed, and the
  cross-edition tests proving both editions resolve the same effective
  configuration and refuse the same files — beyond focused tests in each
  edition separately.

[spacecraft-preview] Design filed; no live change.
