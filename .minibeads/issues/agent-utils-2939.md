---
title: 'host-config-sync-bin-guard: version-named binaries and version symlinks never enter a shared cross-host sync set'
status: open
priority: 1
issue_type: bug
created_at: 2026-12-08T15:30:00+00:00
updated_at: 2026-12-08T15:30:00+00:00
---

# Description

On 2026-12-08 a shared cross-host configuration sync set included the per-host `bin` directory. Version-named binaries differ per host: on one host a file named for version 0.8.0 reported 0.9.5, and on another the same name was a real 0.8.0. The sync therefore replaced both a version symlink and the contents of a version-named binary file on two hosts. A client then spoke protocol 19 to a server speaking protocol 22, and the terminal tool was broken until repaired by hand.

`bin` has since been excluded and purged from the shared snapshot. That repair is not a guard. Nothing yet stops a later path-list edit from adding it back, or a version-named binary from entering the set under another directory.

The rule: version-named binaries and version symlinks must never enter a shared cross-host sync set. Per-host `bin` stays out. Each host installs its own binaries at its own versions, and a filename that claims a version is only true on the host that installed it.

The sync path list itself does not live in this repository at filing time. The first step is to name its tracked home. The check belongs beside that list, not as a vacuous lint here with nothing to read.

# Acceptance Criteria

- A check, test or lint beside the tracked sync path list, fails if the list re-adds `bin`, a per-host bin directory, a version-named binary, or a version symlink. A control case with a re-added entry proves it can fail.
- Setup documentation states the bootstrap order: git and the GitHub CLI first, then the per-host bin checkout and installation, then the shared configuration sync.
- The documentation states why: a version name is a per-host fact, and syncing it can replace a working binary with another host's build.
