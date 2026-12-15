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

## Progress

[spacecraft-preview] Core delivered in wrkslots 0.13.0, both editions:
an untracked `.wrkslots.local.yml` deep-merges exactly the evidenced
host keys (`eden_host_cap`, `eden_mount_root`, `machine`,
`sandbox.limits.slot_cpu_quotas`, `worktrees_image.machines`), lists
replacing and mappings merging; a shared or unknown key refuses by
dotted name, and the merged document takes the ordinary validation.
The tracked file must name `min_wrkslots_version: 0.13.0` or later,
the version that first reads it (0.12.0-0.12.6 shipped without it),
because an older reader would ignore the override outright.
Untracked is enforced when the file is present: the Git index at
the project root is asked, and a committed, staged, intent-to-add
or unmerged override refuses (`git rm --cached` releases it at
once); no repository is nothing tracking it, and a Git that cannot
answer refuses. It must be a regular file, never a symlink or a
FIFO, opened nonblocking and no-follow. No owner or mode is checked,
deliberately: it is trusted exactly as the broader tracked file
beside it, whose directory a writer already controls, and the guide
says to keep its permissions no wider. Status
and doctor (full and quick, JSON and human) name the file and its
keys only when present, the coherence hash covers both files,
writers rewrite the tracked document raw so nothing is baked in, and
an absent override keeps the tracked hash and every output field
exactly. The image section itself stays tracked; only its host list
may move.

Still open for a migration command that
moves differing host keys out safely. Its shape (dry run, what
"differing" compares against, and tracked-file rewriting under the
config lock) was outside this slice. No live configuration changed.

Tests: the focused Python override suite (33, including the
0.12.6 floor, tracked, staged, intent-to-add, repository-above,
indeterminate-Git, FIFO, directory and environment-machine cases)
and the version and help cases (2) passed; strict mypy on the
touched Python, rustfmt on the touched Rust, and repository
hygiene checks passed. The Rust differential is written but unrun:
this slice ran no Cargo or broad build, so Rust compilation and
parity are unverified.
