---
title: 'documents-search-chord: Ctrl+/ in Documents goes somewhere the reader can see'
status: open
priority: 2
issue_type: bug
assignee: mu-debloat
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-22T15:49:16+00:00
updated_at: 2026-12-22T15:49:16+00:00
---

# Description

[galaxy-preview mu-debloat] #3359 vibe-talk-mode-popup's last review found
that Documents had been getting the channel's hidden search bar all along.
The stylesheet sets `#search-float` to `display: none` in that view, since
the glass is the channel's, but neither search key knew it: Ctrl+/ in the
reader closed the outline and whatever else stood, marked the main screen
as searching, and focused a field that can't take the focus, while a bare
/ opened the same invisible bar. #3359 vibe-talk-mode-popup refuses both
keys there now, in Settings and Help over Documents as well, and that
refusal is only the floor under the real question. Settings > Labels
was the neighbouring opener, and #3359 vibe-talk-mode-popup settled
that one itself — a chosen label jumps to the filtered channel —
so the two keys are all this issue owns.

Documents has a search of its own, so a chord that the page takes and then
does nothing with isn't obviously the finished answer. The obvious
candidate is the view's own field, and it still isn't a plain substitution.
That field belongs to the list rather than the reader, it filters file
names and titles locally until "Search text" turns it into a server search
of fetched bodies, and opening it from an open document would have to say
what happens to the document, the outline and the reader's place. A bare /
wants the same decision separately, since the chord is taken either way
and the bare key isn't.

# Design

Decide the chord and the bare key together, state by state: the Documents
list, the reader with and without its outline open, and Settings and Help
over each. The answers worth weighing are refusing both, as #3359
vibe-talk-mode-popup does now; opening the Documents search bar where the
list already stands; and taking the reader back to the list for it, which
is a navigation a search chord hasn't made in any other view. Whatever
wins, the mode popup keeps the selector's rule for every chord, no other
menu goes down for a press that searches nothing, and Go to message stays
as it is, since its box does show in Documents.

The number wants resurveying at assembly, as #3359 vibe-talk-mode-popup's
does: 3362 had no issue file in any ref, wasn't in a commit body, and
wasn't in the scratch beside this lane when it was taken, but other lanes
claim numbers where this one can't see them.

# Acceptance Criteria

- Ctrl+/ and a bare / in the Documents list, in the reader, and in
  Settings and Help over each do what the decision says, with the outline
  and the reader's place surviving any press that searches nothing.
- Page tests press both keys in those states and compare the whole state,
  each key's own default included; the chord is never left to the browser
  for a search it did make, and a bare / isn't taken for one it didn't.
