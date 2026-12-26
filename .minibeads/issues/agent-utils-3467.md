---
title: 'system-derived-exclude: Discuss, Daily and documents never ingest infrastructure'
status: open
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
created_at: 2026-12-25T22:08:52.654623675+00:00
updated_at: 2026-12-26T02:53:25.955637000+00:00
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

# Notes

## Cold review fold, 2026-12-25 ET: thread naming landed in #3470 system-raw-surfaces

[galaxy-preview] Thread naming's provider sweep and the naming turn's recheck are no longer this issue's work. They came over with the checkpoint carve in #3470 system-raw-surfaces, and the cold review asked for them back or for this issue to say so plainly, since keeping them silently would leave this slice's author to discover a third of it already done in a form they didn't review. We kept the code, because ripping the sweep's classification out would put the app's own weekly thread back in front of a model, and we fixed the bug the borrowed half carried instead.

What landed there covers naming whole. A route passes the classification it served the page by, `clear_unnamed` takes a carried name and sentence off a thread nobody names, and the renamed delta classes its summaries and then asks the held replies about the ones that classed, so a thread named before anyone classed it can't come back through the one door that extends a page after the route excluded everything. The sweep has no route classification, so `annotate` resolves the same view the raw surfaces ask, taught what its raw provider page proves and recording nothing. The turn classes its snapshot and its own read as one page through that resolver before it spends a model call, which means a name only the snapshot holds classes the thread before surfacing is asked about it.

Surfacing is the part the first version missed, and it's worth saying why the resolver matters here. The sweep and the turn originally loaded the store and derived titles, so a store-less server title-classed a weekly thread the owner had joined on every pass: the route considered it ordinary and queued it, and the turn threw the entry away, for good. Both paths now re-derive surfacing from the held replies, the read itself and this process's landed posts, and tests pin a store-less owner reply and a surfacing only memory holds, each beside a week nobody joined. The title still reaches classification only through `definition_week_of_root` and `definition_week_of_summary`, inside the classification rather than in naming, so a derived summary title can't take a conversation out of naming.

Two neighbouring changes also landed in #3470 system-raw-surfaces without belonging to any slice, and this slice's fixture shouldn't be written against a baseline nobody recorded. A message summary's model context already drops system neighbours while the explicit target stands, and catchup's dismissal marks already change under the classification; #3470's notes describe both, and "Discuss and Daily are unchanged" wasn't true of that commit.

What remains here is everything else in the description and design. The one gate in `catchup_fetch`, beside the placeholder drop and before the cap, still has to clean the summary, citations, answer packet, warm-up and metric denominators together, with coverage counted bounds-aware before the message limit. Reply extraction still has to read the recorded thread explicitly, documents at list and search time and the label counts still join here, and no flag reaches any of it. The acceptance criteria above stand as written; none of them was about naming.
