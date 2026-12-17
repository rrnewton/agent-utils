---
title: 'vibe-talk-work-tab: build the logbook, Work tab, reports and summary-availability bar from the October design'
status: open
priority: 2
issue_type: epic
labels:
- vibe-talk
- ui
created_at: 2026-12-17T20:11:12+00:00
updated_at: 2026-12-17T20:11:12+00:00
---

# Description

Owner request, 2026-10-23 08:13 ET: "Wrkviz+vibe-talk … third tab … summary availability." The design half was taken seriously and the implementation half never got an issue. #449 (the wrkviz/vibe-talk synthesis) and #455 (the vibe-talk-next master plan) both closed as designs, and `ai_docs/plans/2026-10-23-vibe-talk-next/README.md` carries logbook, the Work tab, reports, voice briefings, and the summary-availability bar in detail. Current vibe-talk source and web code at `d54e275c88` have no Work tab, no `/work/` route, no logbook, and no summary-availability UI.

This issue exists so the programme has a home and can be staffed or declined out loud. It isn't a claim that all of October's plan should be built as written; Discuss, Documents, and the server cache have all moved since, and parts of the plan may now be redundant.

# Design

Start with a short reconciliation, not code. Walk the master plan against today's tree and say, per piece, whether it shipped under another name, is still wanted, or is dead: logbook's chat and transcript stores, the summary ladder, the wrkviz port, the Work tab itself (`GET /work/<channel>/…` with capability levels for summaries, events, and payloads), reports, and the availability bar. The owner picks from that list, and each surviving piece gets its own issue with its own acceptance.

Capability levels deserve care in any version that survives. A Work tab shows agent transcripts, which carry more than chat does, so what a paired device may see has to be a server decision rather than a hidden button.

# Acceptance Criteria

- The reconciliation is published and linked to the owner, with a recommendation on the smallest useful first slice.
- Every piece the owner keeps has its own filed issue; pieces he drops are recorded here as dropped, with the date.
- This epic closes only when no part of the October design is left in the state it was found in: designed, closed, and invisible.
