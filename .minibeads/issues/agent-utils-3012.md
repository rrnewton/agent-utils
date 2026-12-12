---
title: 'revive-auto-mode-dialog: team verify dismissal always refused; plain revive still has no clearing seam'
status: open
priority: 2
issue_type: bug
labels:
- agentctl
external_ref: gh-344
created_at: 2026-12-12T00:00:00+00:00
updated_at: 2026-12-12T00:00:00+00:00
---

# Description

[spacecraft-preview] Reopened from GitHub #344 revive-auto-mode-dialog
against the #2896 revive-auto-mode-dialog closure, which claimed current
team verify dismisses the "Teach auto mode about your environment?"
dialog. It did not: `team_verify` called
`prompts(name, Some((None, None)), false)`, and the answering flow
refuses a selection with neither an option nor text ("choose exactly one
of --option or --text") before reading the pane. Every dismissal attempt
therefore failed, and verify reported the pane blocked for a hand to
clear. The generic Claude form recogniser could not have answered it
either whenever the dialog body names permissions, which it reads as a
menu.

Delivered here: the dismissal itself, on the paths that already run
verify with dismissal on (standalone `agentctl team verify` unless
check-only, and the team driver's VERIFY state).

Remainder, why this stays open: plain `agentctl revive` (single, `--all`,
archived, fresh) and plain restore/restore-teams never call verify, so a
dialog that appears there still stalls queued prompts until a verify or
a hand clears it. There is no safe existing seam to reuse as-is: revive's
candidate verification answers only the Muse hooks-trust dialog, on a
pane it has pinned, with one read at a point where this Claude dialog may
not have appeared yet, and its failure semantics (fail the revive
transaction) are wrong for a benign dialog. Clearing it there needs its
own design: when after launch to look, how long to wait without slowing
every revive, which locks are held, and what a failed dismissal reports.
That design, plus a live capture, is the remaining work.

# Design

The dialog is recognised strictly in the Claude TUI adapter, both
editions, bounded to one drawn form: the box under the screen's last
solid rule, its exact heading the box's first row, a selection footer
its last, options numbered `1..n` with exactly one cursor and exactly
one `Not now`, no rule, second question, tab, cursor or transcript
marker on any non-option row, and only blanks below the last option. A
heading quoted in the transcript sits above that rule and never titles
a different live form; a heading in the final box that fails a check is
unanswerable, never handed to the generic recogniser. Team verify
offers dismissal only for that Claude-classified dialog (never a
heading substring on any harness) and judges the post-dismiss re-read
by classification, so a quoted heading above an idle or working
composer passes.

Verify answers by pinned question and label, never by a number carried
across screens: `tui_prompts::answer_label` matches the exact question
and the single `Not now` option on the screen the answering flow itself
re-reads (without expanding a collapsed form it has not matched), then
the existing guarded flow revalidates that exact question under every
navigation key, submits once, and requires an idle or working composer
afterwards. Verify then re-reads and reclassifies, as before; a changed,
unrecognised or still-up dialog fails the row by name. Nothing ever
chooses the teaching option, and a dangerous prompt is never confirmed.
Team verify is Rust-only, so the dismissal is too; recognition is
mirrored in Python and the harness support matrix says so.

# Acceptance Criteria

- [x] The strictly recognised dialog is a blocking question in both
  editions, and its near misses (renamed or doubled dismissal, no
  cursor, quoted above a composer) are not.
- [x] The pinned dismissal sends exactly the navigation keys to
  `Not now` wherever it sits, then one Enter, and no text; a pane that
  changed to another question carrying the same label gets no key.
- [ ] Plain revive and plain restore clear the dialog, or report it by
  name, without a separate verify — with the timing, locking and
  failure semantics designed, not bolted onto candidate verification.
- [ ] A live revived Claude pane showing the real dialog is observed
  accepting queued prompts without an owner keystroke.

# Notes

[spacecraft-preview] No live capture of the dialog exists in the tree;
the recogniser's screen in the tests is constructed from the recorded
heading and dismissal label, so the exact live rendering (decorated
heading, option descriptions under the last option, a different footer)
is unverified and any mismatch fails closed to today's reported fail,
never to a guessed key. Evidence: the full Rust `tui_prompts` suite and
the focused Python dialog and permission tests, in a clean environment.
