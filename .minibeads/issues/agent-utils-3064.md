---
title: 'semver-enforcement: changed tool code bumps version and changelog'
status: open
priority: 1
issue_type: feature
created_at: 2026-12-14T22:30:00+00:00
updated_at: 2026-12-14T22:30:00+00:00
---

# Description

Hygiene check: changed tool code => higher semver (patch basically every
commit) + changelog entry, editions agree, counted No-Version-Bump trailer.
Short instruction early in root and each product AGENTS.md. Later slices:
commit in --version for every binary, catch-up bumps per stale tool, DAG
wiring if not in slice 1.

Held order assumed above own held: agent-teams 0.3 (>0.2), wrkslots 0.12 (>0.11.1), wrkviz 0.2 (>0.1.1); vibe-talk owner/au030 held, not touched.
Stack bumps all stale tools except agentctl/farmd (current), merge-queue (1 since), vibe-talk (owner/au030 exclusion).

Debt: installed Python unknown; vibe-talk unstamped, owner-held.
