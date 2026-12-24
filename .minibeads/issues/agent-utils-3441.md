---
title: 'backstop-animated-panel: an animated monitor panel below a stuck paste keeps the backstop from ever seeing it sit still'
status: open
priority: 1
issue_type: bug
assignee: mu-pool
labels:
- agentctl
- delivery
created_at: 2026-12-24T11:30:13+00:00
updated_at: 2026-12-24T11:30:13+00:00
---

# Description

[galaxy-preview mu-pool] A tall Muse paste scrolled its marker and head
out of the editor, leaving only its tail above the bottom rule, and the
watcher's backstop matched that exact tail on every pass without ever
pressing Enter. The static-screen fingerprint already stripped braille
and half-circle spinners and collapsed digit runs, but it kept the
◆/◇/◈ markers Muse's terminals panel animates through on old monitor
rows below the editor. Each animation step therefore read as new output
and reset the poll run, while five prompts waited behind a lane whose
transcript already showed its turn complete. The candidate would also
have fallen out of the two-hour lookback, after which no supported
command could rescue the queue at all.

Python missed the same shape earlier. Its region match counted the
panel and footer below the bottom rule as content after the paste, and
its inline flush demanded two byte-identical screens. Rust's inline
stage wait had the second defect as well, because it compared the exact
bottom region while its grace poll runs slower than the panel's clocks.

# Design

The fingerprint removes the monitor markers beside the spinners it
already stripped, in the watcher backstop and in both editions' inline
stage waits. Real output still resets the count, since its text remains
in the fingerprint. A stranded candidate with no proof it arrived no
longer expires with the ordinary lookback either, because nothing
about that window passing takes a paste out of a composer. The proof
is what keeps the exemption narrow. A confirmed delivery keeps its
`possibly_submitted` flag after transcript proof lands — 793 of one
busy lane's 796 processed records carry it, every one confirmed — so
exempting the flag alone would make nearly every proved prompt a
permanent candidate past the newest-20 cap, transcript echoes quoted
near the bottom included, and the watcher would match hundreds of long
prompts on every pass. A numeric `confirmed_at` or a
`draft_recovered_at` therefore keeps the ordinary lookback and cap,
while the live failed record, which has neither, qualifies however old
it gets. The watcher also stamps a record recovered when it pressed
Enter and then saw the prompt leave the region, so even a rightly
exempt record doesn't stay a candidate after its own rescue.

The two callers don't carry the same guards, and the code says so
rather than claiming one set covers both. The watcher adds static
polls and busy and approval guards to the exact tail and position. The
delivery path's region recovery has the position and blocked guards
only, on a screen no composer reader recognises, which is exactly why
the candidate set had to stay narrow. Python's region match takes the same
last-content-row rule the backstop uses, so chrome below the rule isn't
content after a paste.

Kept out of the rescue on purpose: giving the pinned-Muse follow-up
the region-tail flush so a tall paste never quarantines in the first
place, and a truthful `staged` status for a ruled editor holding
markerless text with no progress row. Each wants its own issue.

# Acceptance Criteria

- Both editions' tests build the live shape — tail-only paste, bottom
  rule, animated monitor panel, footer — and the match holds while the
  panel animates, with real new output still changing the fingerprint.
- An unconfirmed stranded or lost-paste record stays a candidate past
  the lookback, while delivered, confirmed and recovered records leave
  it, and a watcher rescue stamps its own record recovered.
- A fresh tail-only paste above an animated panel is submitted in the
  same delivery, not stranded after the stage window.
- The live rescue runs through the fixed watcher rather than a manual
  key, and the failed record's disposition and every pending receipt
  behind it are verified in order. This issue stays open until that
  live check answers.
