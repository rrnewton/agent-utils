---
title: 'system-search-tools: search and agent tools include infrastructure only when asked'
status: open
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
created_at: 2026-12-25T22:08:52.657464119+00:00
updated_at: 2026-12-25T22:08:52.657464119+00:00
---

# Description

[galaxy-preview mu-bigprogram] Slice three of #3453. Search partitions transcripts after the merge cut everything to the limit, so classed hits consume slots, and no agent tool excludes them except by accident.

Include-system plumbing runs through search, the MCP schemas, REST query structs and the cache-only CLI, because the tool CLI builds REST requests rather than calling the executor. Discuss follow-up tools strip the flag, or the model could undo always-excluded through the back door.

# Design

Explicit asks stay explicit: reading a message by id, fetching a document by key and manual read-aloud aren't filtered. The owner-prompts CLI must not be filtered at all, since an owner reply in a definition thread is intent no server has surfaced yet.

# Acceptance Criteria

- Search slots aren't consumed by hidden hits, and the flag returns them.
- Every agent tool is checked, including the three counting paths.
- The prompts CLI still shows an owner reply in a system thread.
