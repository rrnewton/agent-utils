---
title: 'vibe-talk-far-jump-read-counts: count upstream reads and held rows for a far jump and Newest'
status: open
priority: 2
issue_type: task
labels:
- vibe-talk
- performance
created_at: 2026-11-30T04:00:00-05:00
updated_at: 2026-11-30T04:00:00-05:00
---

# Description

A browser walk on a multi-thousand-row invented fixture (5,000 flat messages, no real content) that counts, as pure event counts, what a far jump costs: the upstream reads to stand a far search hit, the upstream reads on the jump itself, the rows held before and after, and the reads Newest needs afterwards against the owner's constant-time target. It is the standing perf lane's first far-jump measurement for the incremental-loading program, filed from the daily measured block the owner asked for (owner 426).

# Acceptance Criteria

- The walk serves a paged timeline (newest page first, cursor pages) and a server search over 5,000 invented rows, searches a word carried by one far row, clicks its placed hit, and counts upstream requests and mounted rows around the jump and around Newest.
- Every gated assertion is a pure count with a ceiling (search reads, jump reads, rows held, Newest reads); no assertion is a time (owner rule 346).
- The walk is classified in validation/components.json, and the manifest-load proof and the validation-graph contract test pass on the tree that carries it.

# Notes

Advisory for the loading program (to be passed to its owner): after a far jump lands, the hit stands as an island of exactly one row and no neighbours stream in around it; outward fill does not exist yet. Newest measured 0 upstream reads here only because the newest window was never evicted across the jump; a jump that evicts the newest window is not measured yet. Report-only time to first paint (jump, far search hit, scrollback) is a later addition to this walk and never gates.
