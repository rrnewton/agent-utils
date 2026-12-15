# wrkslots changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.11.3] - 2026-12-14

### Fixed

- Caller Git proxy reaches create and unpushed probes (#1609
  isolated-probe-insteadof); a removal never takes a fenced slot's journal
  (#1598 remove-readonly-trees).

## [0.11.2] - 2026-12-14

### Fixed

- Local Eden bookmarks are not review evidence; trailer drafts stay in salvage.

## [0.11.1] - 2026-12-14

### Fixed

- Recovery refuses a submodule its completed recursive hook initialized
  but that stands empty (#1599 image-fuse-otrunc). Both create-recovery
  branches judge the journal's plainly recognised recursive
  all-submodules intent after the clean walk, honouring registered,
  active and `update=none` exclusions, and refuse an unpopulated
  submodule by name with the journal preserved; no hook, subset,
  non-recursive, compound and unrecognised hooks keep the old behaviour.

## [0.11.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
- wrkslotsd manifest aligned from 0.1.0 to the tool's 0.11.0.
