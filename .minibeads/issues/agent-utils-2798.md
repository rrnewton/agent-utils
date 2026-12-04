---
title: 'vibe-talk-search-results-inconsistent: a message one search found was not found again by another search'
status: open
priority: 1
issue_type: bug
labels:
- vibe-talk
- owner-ui
- search
created_at: 2026-12-04T16:53:00-05:00
updated_at: 2026-12-04T16:53:00-05:00
---

# Description

The owner, 2026-11-27 7:09 PM ET (owner message 1576027238824936163): "the results seem inconsistent. I found it but then couldn't find it again on another search".

Three minutes later (7:12 PM ET) the owner reported the case #2422 fixed: a quoted phrase found 4 hits, then a redraw removed them ("4 found (0 loaded, 4 older)"). That fix landed as aace00b3 and was deployed the same evening. #2422 covers one search's results disappearing after a redraw. It does not show whether two searches for the same message give the same answer, which is what the earlier message reports. This ask was not tracked until now.

# Design

- First reproduce on today's page, on local fixtures, never the live page. Search for the same message several ways: the same query twice in a row, the quoted and the unquoted phrase, channel and all-channels scope, and a search after the list has redrawn. Compare the hit sets and the count lines.
- If every difference comes from #2422's vanish, show that with the walk on today's page, and close this issue as covered by #2422, with the evidence.
- Otherwise find where the answers diverge (the server's answer, for example cache versus upstream or index freshness, or the page's fold and placement), and fix it. The same query must give the same results. A narrower query that finds fewer must say why.

# Acceptance Criteria

- A walk on local fixtures: the same query run twice gives the same hits and count. The variants above give results that differ only where the query differs, and the page says why. Event or condition waits only (owner rule 346).
- If the page changes: the owner-UI matrix stills and a design review, as for every owner-UI change.
- All `tests/js` pass, fail counts checked.

# Notes

Found untracked in the liaison's review of open owner asks (2026-12-04). Filed by cl-flaketriage at coordb's request. Related: #2422 (the vanishing results reported three minutes later; landed), #2200 (search tab counts match cards), #1786 (search scope and server hits). Unstaffed.
