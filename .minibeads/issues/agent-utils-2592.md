---
title: 'vibe-talk-far-jump-read-counts: count upstream reads and held rows for a far jump and Newest'
status: closed
priority: 2
issue_type: task
labels:
- vibe-talk
- performance
created_at: 2026-11-30T04:00:00-05:00
updated_at: 2026-11-30T11:05:00-05:00
---

# Description

A browser walk on a multi-thousand-row invented fixture (5,000 flat messages, no real content) that counts, as pure event counts, what a far jump costs: the upstream reads to stand a far search hit, the upstream reads on the jump itself, the rows held before and after, and the reads Newest needs afterwards against the owner's constant-time target. It is the standing perf lane's first far-jump measurement for the incremental-loading program, filed from the daily measured block the owner asked for (owner 426).

# Acceptance Criteria

- The walk serves a paged timeline (newest page first, cursor pages) and a server search over 5,000 invented rows, searches a word carried by one far row, clicks its placed hit, and counts upstream requests and mounted rows around the jump and around Newest.
- Every gated assertion is a pure count with a ceiling (search reads, jump reads, rows held, Newest reads); no assertion is a time (owner rule 346).
- The walk is classified for validation (its DAG step registration plus the vibe-talk prefix rule; the manifest has no per-browser-test inventory), and the manifest-load proof and the validation-graph contract test pass on the tree that carries it.

# Notes

## Resolution

Landed on github/main as 5772ab54 (gate pass, exit 0, 252 steps on 9167f7f7e, the new step vibe-talk.check.far-jump-reads-browser among them). The change's files are identical to the gated ones: vibe-talk/tests/far_jump_browser.py is blob e68ebcd5f856c8707061ed4f9342b16be4fe247a and vibe-talk/tests/dag.d/201-far-jump-reads-browser.yaml is blob 42103682902b36bfe6ee177657da0318e8e26ffb in both 9167f7f7e and 5772ab54 (git rev-parse). Classification is the DAG step registration plus the vibe-talk/ prefix rule in scripts/validate.py; validation/components.json holds no per-browser-test inventory (its only vibe-talk entry is vibe-talk/tests/js/), so no entry was added. The manifest-load proof (dagrun list) names the step, and the validation-graph contract test passes on the carrying tree.

Measured numbers for the loading goal line (pure counts, load-invariant; fixture 5,000 invented rows, counts identical across runs at load1 155-224): standing the far hit takes 1 upstream search read; the jump itself takes 0 upstream reads (the placed hit is already a resident); rows held go from 50 before the jump to 52 after (the one-row island plus the resident newest window); Newest afterwards takes 0 upstream reads and rows held stay 52, so Newest is constant-cost on this path and the held set never approaches the 5,000.

Advisory for the loading program (to be passed to its owner): after a far jump lands, the hit stands as an island of exactly one row and no neighbours stream in around it; outward fill does not exist yet. Newest measured 0 upstream reads here only because the newest window was never evicted across the jump; a jump that evicts the newest window is not measured yet. Report-only time to first paint (jump, far search hit, scrollback) is a later addition to this walk and never gates.
