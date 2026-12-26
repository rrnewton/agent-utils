---
title: 'system-derived-exclude: Discuss, Daily and documents never ingest infrastructure'
status: open
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
created_at: 2026-12-25T22:08:52.654623675+00:00
updated_at: 2026-12-25T22:08:52.654623675+00:00
---

# Description

[galaxy-preview mu-bigprogram] Slice two of #3453. Transcripts aren't excluded from Discuss or Daily at all: Main brings a transcript root and Flat brings the whole day, so system needs its own gate in the fetch rather than a copied retain.

One gate in catchup_fetch, beside the placeholder drop and before the cap, cleans the summary, citations, answer packet, warm-up and metric denominators together, and no request field can reach it. Coverage counts bounds-aware before the message limit, because copying noise_hidden would let Daily claim system messages from outside its day.

# Design

Reply extraction is the load-bearing counter-case: it reads the recorded thread explicitly, since a term search with system included also returns the envelope that asked. Thread naming's provider sweep, documents at list and search time, and label counts join here.

No flag reaches this slice at all. Discuss and Daily bodies deliberately have no `include_system` field, since their exclusion isn't the caller's to undo, and the follow-up tools keep it that way in #3468. This slice mustn't flip `system_messages_supported` either: #3468 owns that, once search and the tools honour the flag. Thread naming's provider sweep classifies through `definition_week_of_summary` like every other caller, so a derived summary title can't take a conversation out of naming.

# Acceptance Criteria

- A day whose only traffic was a definition exchange lands in the empty path, with coverage naming what it left out.
- Named message ids and a thread scope naming a system thread don't become exceptions.
- Extraction still learns from the recorded weekly thread.
