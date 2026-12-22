---
title: 'off-main-toggles: Discuss and the outline decide what a press in Settings means'
status: open
priority: 2
issue_type: bug
assignee: mu-debloat
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-22T15:33:32+00:00
updated_at: 2026-12-22T15:33:32+00:00
---

# Description

[galaxy-preview mu-debloat] The keymap walk in #3359
vibe-talk-mode-popup's last review found two toggles that still act inside
the main screen while Settings or Help covers it. Ctrl+8 opens or closes
Discuss where its earlier state allows it, and Ctrl+g does the same to
the document outline over a document being read, so either press appears
to do nothing and the change is waiting on the return. Neither closes
the covering screen, which is why the review didn't hold that stack for
them, but a key whose whole effect is out of sight isn't a key a reader
can reason about.

The boundary predates #3359 vibe-talk-mode-popup, and it isn't obvious
which answer is right. Refusing both chords off the main screen is the
plain reading, while leaving Settings first would match the search —
except that these are toggles, so closing Discuss by first revealing it
is a stranger act than opening a search that was always going to take
the screen. What sign-out forgets of Discuss belongs in the same
decision, since on a fresh sign-in neither toggle can act (Discuss isn't
available until client-config says so, and no document is being read),
and whatever survives a sign-out is what lets a later press in Settings
reach it.

# Design

Decide the two together, screen by screen: Settings and Help over each
view, sign-in and welcome, and the return in each case. The collapsed-
lines keys are the contrast worth keeping in mind, since their control
stands in Settings itself and the setting's own key working there is
right. Whatever the decision is, the chord's answer to the browser has
to follow it — a refused toggle shouldn't be taken for nothing, and one
that acts shouldn't also go to the browser.

The number wants resurveying at assembly, as #3359
vibe-talk-mode-popup's does: 3361 was absent from every ref's issue
files and commit bodies, and from the scratch beside this lane, when it
was taken, but other lanes claim numbers where this one can't see them.

# Acceptance Criteria

- Ctrl+8 and Ctrl+g in Settings and in Help do what the decision says,
  over a channel, over Documents with a document open, and over sign-in,
  with nothing changing out of sight unless the decision names it.
- Page tests press both chords in both covering screens and compare the
  whole state on the return, the chord's own default included.
