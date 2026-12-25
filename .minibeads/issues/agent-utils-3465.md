---
title: 'learned-glossary-rotation: rotating the store deletes every definition and tombstone'
status: open
priority: 1
issue_type: bug
assignee: mu-bigprogram
labels:
- vibe-talk
- glossary
created_at: 2026-12-25T17:15:57.500235837+00:00
updated_at: 2026-12-25T17:15:57.500235837+00:00
---

# Description

[galaxy-preview mu-bigprogram] Found while mapping #3452 glossary-resolver-calibration. At 1 MiB the learned-glossary store renames its only readable file to a backup, and load never reads that backup, so definitions and tombstones disappear together. The unknown-terms log does read its backup, which makes this look like an oversight rather than a policy.

GET /glossary/terms needs a decision in the same conversation, because omitting the channel currently serves learned rows from every channel.

# Design

Rotation keeps the standing view readable, whether by compacting latest rows and tombstones into the new file or by reading the backup whole. The terms route requires a channel or says plainly why it doesn't.

# Acceptance Criteria

- A fixture rotates a store past the cap and proves definitions and tombstones survive.
- The terms route's channel behaviour is pinned by a test either way.
