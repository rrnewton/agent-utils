---
title: 'agentctl-peer-detector-harness-gate: the watcher reports a non-Muse pane quoting the Muse peer dialog as waiting at a peer prompt'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-11-27T23:08:07-05:00
updated_at: 2026-12-12T19:42:22-08:00
closed_at: 2026-12-12T19:29:33-08:00
---

# Description

[opus 5.5] Found while landing #2421 agentctl-asks-never-block
(2026-11-27, about 9 PM ET): a running watcher reported a working
Claude Code lane as waiting at a Muse peer-approval prompt. The lane
had printed, in an ordinary tool output, the doc comment of the
detector itself, which names a `Message from <peer>` heading and all
four choices. `peer_approval_prompt_line` (#974
muse-peer-approval-prompt) reads the bottom rows of any screen for
that heading and two of the choices, whatever the harness and whether
or not an editor is drawn, so the quote was enough. The coordinator
got a false blocked notice. No key was sent: the detector only
reports, and since #2421 the deny sweep never refuses the peer dialog
and picks its recognisers by the agent's harness.

# Design

- Gate the detector on the screen's harness: only a Muse pane (or an
  unknown harness, which has no recogniser of its own) can be at the
  peer dialog. The callers that know the harness pass it; the quick
  check reads it from the record as the editor sweep does.
- For a Muse pane, require the dialog to stand where the editor would
  be: no Muse editor rows drawn, and below the choices only Muse's
  hints, its closing rule and its status line, as the #2421 command
  form recogniser already requires.
- Keep the #974 detection of the real dialog, focused or not.

# Acceptance Criteria

- The recorded fixture `claude-quoting-muse-peer.txt` (added by
  #2421) is not reported as a peer prompt for a Claude pane, on the
  full pass or the quick check.
- A Muse pane quoting the dialog above its idle editor is not
  reported either.
- The recorded peer dialogs (focused and unfocused) are still
  reported for a Muse pane.
- Focused Rust suites pass on the gated tree.

# Notes

Reserved by the coordinator during #2421; reporting only, no key
path is involved.

## Resolution

[spacecraft-preview] The reporting-only premise above was no longer
true when this was picked up, so no watcher-only second detector was
added. `approval_prompt_line` also fed the typing gate and its detail,
urgent Escape, transient recovery, the second Enter, auto-interrupt
and the paste backstop, and `MuseTui::peer_approval_form` fed Muse
classification, blocked status, the submitted-steer recheck and the
command-denial veto. A quote could therefore hold a Claude send, and
a Muse send above an idle editor, as well as raise the false notice.
One gated, strict detector fixes the notice and those holds together,
and every key path above inherits it.

Only the peer leg is gated: Muse, the literal unknown harness, and
an unnamed pane (`None` or empty, so a record that cannot be read
stays guarded) may be at the dialog; any other named harness, agy
included, skips it. Typed failures and the union of generic approval
phrases stay ungated. The full pass and auto-interrupt use the
observation, the quick check reads each record once for the blocked
loop and its sweeps, and the other callers pass the harness they
already held. The strict shape needs no editor, the last contiguous
run of at least two exact known choice rows numbered contiguously
with at most one cursor, and the #2421 hint, closing-rule and status
tail, with one peer-only exception: Muse's known terminals panel
(`main · ` header and tree rows, states unread) may stand between the
rule and the status line, where the panel captures draw it. The menu
and tail are located and validated first, and the 24-row budget then
ends at the menu and holds the nearest `Message from ` heading above
it (the message between is free text), so the hints, rule, panel and
status below do not consume it and a panel, whose tree rows the tail
does not cap, cannot hide a dialog that fits; a heading a longer
message pushed beyond those rows still misses. The command form keeps
the strict tail, because no capture shows it over a panel and
recognising it sends Escape. No capture holds the peer dialog and the
panel together either, so the test splices the recorded shell and
sub-agent panel rows into both recorded dialogs, pins the panel's
place and header, and at the budget boundary expands the recorded
focused message and the panel's tree rows. Both recorded dialogs and
a partial two- or three-row screen still read, focused or not.

Risk stated, not solved: a new Muse hint or a status row without
` · ` will miss the dialog for notices and key guards, as #2421
already does for command denial. Other guards still help (Muse
classification is unknown, not a composer, and the recheck Enter
needs an exact composer); urgent Escape is the sharp edge, and no
unrecorded hint was invented. Focused Rust tests passed (27 library
tests and the 36-test TUI prompts target), with agentctl clippy and
formatting clean and the wrappers unset; the broad validation was
not run. The panel fix and its dialog-anchored budget then passed
the 5 peer-dialog and 11 Muse TUI library tests and the same 36-test
target, clippy and formatting clean.
