---
title: 'sealed-validation-disjoint-finish: a seal admitted during an unrelated removal strands both recoveries'
status: closed
priority: 1
issue_type: bug
assignee: mu-coord
labels:
- wrkslots
created_at: 2026-12-28T16:57:00+00:00
updated_at: 2026-12-28T17:10:00+00:00
---

# Description

[galaxy-preview] A validation-batch seal admitted during an unrelated removal's unlocked deletion left a paired private finish beside an ordinary agent finish, and recovery required every outstanding finish to pair with the seal. Creates already got disjoint classification beside a seal, but finishes didn't, so neither journal could clear first and slot creates kept refusing on a live registry. Nobody edited the state by hand.

The fix classifies finishes into paired private ones and disjoint ordinary ones. A journal with a private census identity still has to pair exactly, so mismatched identity, mode or generation keeps refusing. An ordinary finish counts as disjoint only when its verified slot, directory, fence and checkouts or Eden mount overlap no sealed path, its record matches the active row or its archive exactly, and no interrupted create touches either side. That create proof uses every path a create owns, including an Eden mount, daemon state and derived redirections, and it judges resolved spellings beside lexical ones so a symlink alias onto a fence doesn't slip through.

The archive midpoint needed the same treatment. A removal can die after its completion writes the archive and before it removes the active row, and the sealed finish then refused on a slot that was active and archived at once. Finish recovery, seal recovery and both registration lookups now share one finish-aware global reader, where each readable finish journal tolerates only its own exact overlap. That last reach matters for safety as well as progress: the permissive registration lookup used to fall back to the recorded repository alone when its direct global read refused, so it could stop seeing a second repository's locks. Recovery's after-state check uses that reader for every finish rather than only a sealed one, because a grouped agent batch carries no seal and recovering one member beside a sibling's midpoint otherwise failed after the irreversible work was already done.

Limits stay named. Unrelated slot-local actions beside a dead disjoint finish still refuse, because recovery can clear the state first and widening those actions wasn't needed to break the deadlock. Finish recovery stays with the edition that resumes finish journals, while the other edition refuses it explicitly, so there's no second pairing implementation to keep in step. One reader gap remains by name: `classify_journals.rs` treats any outstanding finish as potentially paired in `seal_orphaned`, so that classifier can report a seal with only a disjoint finish as blocking where the recovery edition calls it orphaned. Reproducing the full disjointness proof there isn't a small ride-along on an urgent deadlock, and it needs its own differential case.

Closed by the commit that carries this file. The new test reproduced the exact live refusal before the fix and now covers the fenced and archived agent states beside the mismatched-seal cases; the full gate is still owed before landing.
