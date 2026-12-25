---
title: 'land-main-partial-rescue: a partial gate whose unmeasured steps a passing rerun measured can land'
status: open
priority: 1
issue_type: bug
assignee: mu-readerbar
labels:
- gate
created_at: 2026-12-25T14:49:50+00:00
updated_at: 2026-12-25T14:49:50+00:00
---

# Description

[galaxy-preview mu-readerbar] `bin/land-main` has no branch for a gate that ended PARTIAL, so the exact state #2355 describes can't land however complete its evidence is. The check finds the passing rerun without trouble — `exclusive-rerun` rows that started after the gate, passed, and didn't move — and then its acceptance branches cover `verdict == "pass"` and `verdict == "fail"` only. A partial gate falls through both to "newest gate on SOURCE's tree is partial … with no passing rerun after it", which isn't true of the ledger sitting right there.

The case that found it, on 2026-12-25: #3448 reader-bar-view-buttons at `6f9844cc497c` gated 296 passed, 0 failed, 1 no-result, where the missing step was `python.repository-infrastructure.cli-no-optional-deps` OOM-killed at its learned 320 MiB cap. Wrkbox granted one admitted rescue, dagrun raised the installed floor to 503,316,480 bytes on that zero-test OOM, and the step passed whole at 20/20. Its ledger row is `kind: exclusive-rerun`, `verdict: pass`, `passed_steps` naming the step, same head and tree throughout. The dry run refused anyway, so the lane regated the whole 297-step plan rather than record a waiver for a step that had passed.

`require_measured()` already does the right work here. It clears an unmeasured step when a passing rerun after the gate ran it green, read from that rerun's journal, and refuses by name where the journal's pruned or the step wasn't run. Nothing calls it for a partial gate, which is the whole defect.

# Design

A partial gate takes the same road a failed one does, with its own words. Where passing reruns stand after it, `require_measured()` decides whether every unmeasured step was measured green, and `require_covered()` still has nothing to cover where `failed_steps` is empty. Where no rerun stands, the refusal stays, and it should say which steps a rerun owes rather than claim no rerun could exist.

The checks around it don't move. A run whose head or tree moved mid-run is still never evidence and no rerun rescues it (#2311). A pruned journal still clears nothing. A STEP-WAIVER still clears an unmeasured step by name, and the help text grows the partial case beside the failed one, since the help is what a lane reads at this exact moment.

# Acceptance Criteria

- A partial gate plus a passing rerun that ran every unmeasured step lands, with the notice naming the gate, the steps and the rerun.
- A partial gate whose rerun ran only some of them, whose rerun failed, whose journal was pruned, or with no rerun at all still refuses, naming what's owed.
- A moved head or tree refuses exactly as it does today, partial included.
- Tests cover those states through the real evidence check over a ledger, not a reimplementation of it, and the help says the same thing the code does.

# Notes

Filed in custody while #3448 regates, since the UI change shouldn't carry a landing-tool fix in its tree. Whoever takes this should check whether `scripts/validate_receipt.py` or the gate ledger readers make the same pass/fail assumption somewhere else.
