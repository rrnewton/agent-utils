---
title: 'codex-spinner-drain: a Codex spinner beside faint or foreign composer text reads as empty and idle, and a drain pastes and Enters it'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-15T18:00:00+00:00
updated_at: 2026-12-15T18:00:00+00:00
closed_at: 2026-12-15T18:00:00+00:00
---

# Description

[spacecraft-preview] A drain must never paste over, submit, or Enter Codex
composer text it did not type, and it must never mistake a spinner for a
ready, empty composer. No captured screen in this tree shows the reported
newer Codex spinner shape, so this change doesn't invent one. It makes the
composer detector fail closed on content it doesn't know instead.

The captures the tree does hold establish the known shapes. Codex draws an
idle braille particle animation over a known placeholder (#1500
codex-idle-animation-reads-as-draft), it keeps the faint placeholder in the
composer while a turn works, and it puts queued inputs in a block above that
composer (the v0.159.1 rows in `rs/agentctl/src/submission.rs`, the 0.169
two-row footer of #1553 codex-footer-composer, and
`rs/agentctl/testdata/harness-turns/codex-working-queued.txt`). A probe
against the base code then proved three defects those shapes don't cover:

- The placeholder check judged only the solid rows. Solid rows blank faint
  and reverse-video cells, so a braille spinner beside faint foreign text, a
  faint non-braille spinner such as `◐ Working…`, and a known placeholder
  with faint words beside it all read as empty and idle in both editions.
  The drain pasted over the first two, and when its paste wasn't observed it
  still pressed the second Enter, because the composer still read as empty.
- Solid foreign text beside braille was already safe, and a queued block
  above a known placeholder already read as working rather than idle. Those
  readings are now pinned by shared fixtures so the fix can't trade one
  mistake for the other.
- Staging alone attributed merged text. A draft holding our prompt as a
  substring of longer foreign words typed nothing, yet the second Enter
  pressed Enter on it. A new paste chip also vouched for any words beside it,
  in the human-race guard that Rust had and Python didn't have at all.

Case C of #2876 agentctl-codex-start-brief-not-submitted named the faint
foreign draft as a candidate cause for repeated possibly-submitted filings.
The probe confirms that mechanism for Codex. That issue stays open for its
definite-state work, because this change fixes the composer boundary and
doesn't add the `foreign_draft` filing class, notices, or press budgets it
calls for.

This issue was renumbered from 3086 to 3089 before landing, because a
parallel lane's OSC issue had already taken 3086 in its worktree. A scan of
origin/main, every ref tip, and every registered worktree found 3085 and
3086 taken elsewhere, 3087 and 3088 taken by sibling lanes here, and 3089
free, with 3090 already taken by another lane.

# Design

- Judge a Codex composer by the rows as drawn, in both editions (Rust
  `harness/codex.rs`, Python `agentctl/submission.py`). Only a known
  placeholder or a long in-order fragment of one, braille decoration and
  whitespace read as empty. The reader keeps any other drawn content as
  solid text, faint cells included, so the typing baseline, the empty and
  idle reads, burst pacing, the watcher draft read, and the stale-composer
  sweep all reach the same answer without a Codex case in each caller.
  Claude Code's faint queued hint isn't touched, because its reader never
  made that substitution.
- A key needs the whole composer. One attribution rule says the composer
  holds only our text or a fragment of it, or paste placeholders with
  nothing beside them; braille decoration doesn't count either way. The main
  submission guard, repeat presses, the stranded flush and its repeats, the
  cancel flush, the delayed re-check, and the second Enter all require it,
  and withdrawal doesn't clear merged text. Python gains the pre-key
  human-race guard here, including the consumed-prompt receipt, so the
  editions no longer diverge on words that join a paste.
- Keep the spinner from wedging a legitimate drain. Attribution drops the
  known braille range from both sides, so a spinner that stays up beside
  only our staged, stranded, or chipped prompt still submits or flushes it.
  Every other drawn character still has to belong to the prompt.
- Leave the paths with no composer alone. The lower-region recovery and the
  watcher backstop match an exact run of a recorded prompt on a static
  screen, with busy and approval guards, and they can't see a composer
  boundary to attribute; widening them isn't this bounded fix. A queue block
  above a known empty composer also keeps working as designed, since a busy
  Codex queues follow-ups on Tab and pending inputs above the composer
  aren't composer text.

# Acceptance Criteria

- Shared fixtures agree in both editions: the #1500 idle frames stay empty
  and idle, while a spinner beside faint foreign text, a faint non-braille
  spinner, a placeholder with faint words beside it, unknown faint content,
  and a spinner beside a faint chip are neither empty nor idle. A pending
  queue above a known placeholder is empty but never idle, and the same
  queue over faint foreign text is neither.
- A drain to an unknown, pending-with-foreign, or merged-substring composer
  refuses before typing in both editions, and the second Enter presses
  nothing.
- Faint words joining our pasted text or a new chip defer the delivery with
  no key pressed, in both editions.
- A braille spinner beside only our text still submits a fresh paste, and
  Rust still flushes the stranded form without retyping it.
- The 0.159.1 and 0.169 captured layouts, real drafts, multi-paragraph
  drafts, chip deliveries, withdrawal, and Claude Code's faint hint keep
  passing in the focused submission suites.

# Notes

Fixtures only. No live agent was read, sent to, or drained, and no other
team's session or registry was touched. The exact newer spinner screen
remains unknown, which is the point of the fail-closed rule: a future
placeholder or spinner wording will refuse sends by naming unsubmitted
composer text until someone captures it and teaches the reader, rather than
risking a paste or an Enter over text nobody attributed. Two ambiguities
can't be removed from a screen alone and aren't claimed here. Braille cells
with nothing else look exactly like the known idle animation, so a working
spinner drawn only in braille needs the timer, interrupt, or queue cues above
it to read as working; and text that is a long in-order fragment of a known
placeholder looks like that placeholder with braille over some of its cells.

#2876 agentctl-codex-start-brief-not-submitted stays open for definite
filing states and press budgets. The turn-state draft read also keeps its
placeholder-prefix rule for plain captures whose footer follows the composer
without a blank row; it isn't a drain typing gate, and changing its footer
model belongs with that reader.

## Resolution

[spacecraft-preview] Fixed in both editions as agentctl 0.17.1. The Codex
reader judges drawn content and keeps unknown content solid, every
composer-shaped key path attributes the whole composer, and Python gained
the missing human-race guard. The shared braille fixture file gained the
spinner, foreign, pending, unknown, and reverse-cursor cases, and both
editions gained drain tests that assert the paste and key records stay empty
where they should. The harness support matrix records the Codex composer and
second-Enter cells in the same change.
