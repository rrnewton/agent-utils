---
title: 'search-spaces: a space at the edge of a search asks for a word boundary on that side'
status: open
priority: 0
issue_type: feature
assignee: mu-condor
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-22T17:40:39+00:00
updated_at: 2026-12-22T17:40:39+00:00
---

# Description

[galaxy-preview mu-condor] The owner asked for this at priority 0. Search
matches substrings, which is usually what you want — `coord` finds
"coordinator" — but it also means `fused` finds every "refused", and
there's no way to say you meant the start of a word. A space typed at the
edge should say exactly that: ` fused` excludes "refused", and a trailing
space excludes a longer word that merely starts with the term.

# Design

The shared search language (`src/search_query.rs` and its page twin in
`web/src/core/search/language.ts`) keeps the boundary instead of trimming
it away. A quoted phrase preserves the whitespace just inside its quotes
on either side, and whitespace at the very start or end of the whole
search binds the first or last word or phrase. Folding already turns any
run of whitespace into one space, so several spaces ask for the same
thing as one. The matcher checks the neighbour of each occurrence
directly — the edge of the text, or a character that isn't alphanumeric
— with no regular expression anywhere in the language.

Everything else keeps its meaning. Internal spaces still separate terms,
a phrase's internal spaces still hold its words together, and field
values such as `from:" ada "` are still trimmed. Candidate narrowing
(the cache index and upstream plans) uses the clean term text, since a
superset re-matched exactly is correct, while highlighting, the typing
fast pass, link checks and document snippets use the same boundary test
so they don't paint what the matcher rejected.

# Acceptance Criteria

- ` fused` and `" fused"` don't match "refused"; `fused ` doesn't match a
  longer word starting with "fused"; both edges together ask for the
  whole word, and punctuation or the ends of the text count as boundaries.
- Multi-term, negated, grouped and quoted-in-the-middle cases follow the
  stated contract, with internal spaces unchanged.
- The Rust and page editions agree on every case in the shared corpus
  (`tests/fixtures/search_query.json`), tree notation included, so adding
  a space re-asks the server instead of reusing a stale answer.
- The surfaces that share the language honour it: loaded rows, server
  search, full-text Documents search and its highlighting, the search
  CLIs, and search history. Ad-hoc filters with their own matching (the
  documents name filter, transcripts, discuss, directory) don't change.
