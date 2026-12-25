---
title: 'learned-glossary-rotation: rotating the store deletes every definition and tombstone'
status: closed
priority: 1
issue_type: bug
assignee: mu-bigprogram
labels:
- vibe-talk
- glossary
created_at: 2026-12-25T17:15:57.500235837+00:00
updated_at: 2026-12-25T17:54:45+00:00
closed_at: 2026-12-25T17:54:45+00:00
---

# Description

[galaxy-preview mu-bigprogram] Found while mapping #3452 glossary-resolver-calibration. At 1 MiB the learned-glossary store renames its only readable file to a backup, and load never reads that backup, so definitions and tombstones disappear together. The unknown-terms log does read its backup, which makes this look like an oversight rather than a policy.

GET /glossary/terms needs a decision in the same conversation, because omitting the channel currently serves learned rows from every channel.

# Design

Rotation keeps the standing view readable, whether by compacting latest rows and tombstones into the new file or by reading the backup whole. The terms route requires a channel or says plainly why it doesn't.

# Acceptance Criteria

- A fixture rotates a store past the cap and proves definitions and tombstones survive.
- The terms route's channel behaviour is pinned by a test either way.

## Close note

[galaxy-preview mu-bigprogram] Both acceptance lines land with #3452's resolver core, and the cold review's two gaps in them are folded in too. Compaction writes the latest row per channel and term from the backup and the live file together, tombstones included, then syncs the temp file, renames it and syncs the directory, so a power loss can't persist the rename without the data; the fixture compacts a standing view past a tiny cap and recovers a backup older rotation left. The terms route trims the channel and checks that this server holds it, falling back to the reviewed defaults for an absent, empty, spaces-only or unknown value, and the router test pins all four beside a legacy row that an unchecked id used to take.

Two residuals stay named in the code rather than fixed here: another process sharing the state directory still isn't coordinated, and compaction means two processes renaming over the same old store lose one side's row where an append kept both; a standing view past the cap also rewrites the whole store on every append under a lock that's global across paths.
