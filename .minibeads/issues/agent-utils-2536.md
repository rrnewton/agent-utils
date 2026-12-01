---
title: 'known-red-by-signature: gate rows and landings exempt known-red steps by step name only, so a new failure in a known-red step passes as known'
status: open
priority: 1
issue_type: bug
labels:
- gate
- validation
- known-red
- flake-triage
created_at: 2026-11-28T20:46:00-05:00
updated_at: 2026-11-30T23:40:00-05:00
---

# Description

`validation/known-red.toml` lists steps that fail on unrelated trees and on clean main (#2114). `scripts/gate.py` labels a failed step known-red when its NAME matches an entry (`known_red_split`), and records `known_red_steps` and `only_known_red` in the gate row. The coordinator's landing tool then exempts known-red steps in components the change does not touch.

Matching by name alone exempts any failure of a listed step, including a new one:
- On 2026-11-28, #2507's gate failed `vibe-talk.check.read-pause-reply-browser` with "lit sentence moved while held". That is a different defect, #2534, not the listed one, and it passed as known.
- #2104's gate failed scene 43 of a listed screenshot step, and it passed as known too.

The team's tick already requires each local known-red entry to carry an issue, a main control and an expiry (liaison 1229). The gate and the landing tool have no such rule.

# Design

- **Entries by signature.** Each `[[known-red]]` entry in `validation/known-red.toml` carries:
  - `step` (exact name or glob, as today);
  - `signature`: one regex or a list of them, matched against the step's failure text;
  - `issue`;
  - `main_control`: how the failure was shown on main, for example "A/B head 5/5 = main 5/5";
  - `expires`: at most 14 days ahead.

  The loader refuses an entry missing any of these, or one that expires more than 14 days ahead, and names it in the gate log. An entry without a signature exempts nothing.
- **The row records the match.** For each failed step on the list, gate.py reads its failure text (the step's log under the run's log directory, or the copy kept in the red-step evidence of #2409) and tests the entry's signatures. A new row field maps each such step to one of:
  - `matched`;
  - `new-signature` (it failed, but no signature matches);
  - `no-text` (the failure text could not be read).

  `known_red_steps` lists only `matched` steps, and `only_known_red` is true only when every failed step matched. The gate prints any `new-signature` step by name, with the failure line it read.
- **Landing.** The coordinator's landing tool, outside this repository, exempts a known-red step only when the row says `matched`. A `new-signature` or `no-text` step is treated like any other red step: it needs a rerun or a waiver. Rows from an older gate.py have no match field and are treated as `no-text`.
- **Migration.** Every current entry is re-entered with its signature, main control and an expiry within 14 days in the same commit, so nothing that is truly known-red loses its exemption on the day this lands.

# Acceptance Criteria

- The loader refuses entries with no signature, no issue, no main control, or an expiry more than 14 days ahead, and tests show each refusal.
- With a fixture log, a failed listed step whose text matches a signature is `matched` and exempt. One whose text matches none is `new-signature` and not exempt. With no readable log, it is `no-text` and not exempt.
- The gate row's new field and the narrowed `known_red_steps` and `only_known_red` are covered by tests without a real gate. `gate.py stats` and other readers tolerate rows without the field.
- The landing tool exempts only `matched` steps (checked in its own repository).
- Today's two misses would have been caught: a read-pause failure with "lit sentence moved while held" and a screenshot scene-43 failure each come out `new-signature` against their entries' signatures.

# Notes

Filed 2026-11-28 at the lead coordinator's request (number allocated by the coordinator, unassigned). This issue only files the work; the implementation gets its own lane.

Files:
- `scripts/gate.py` (`known_red_entries`, `known_red_split`, the row written in `_record_ledger`);
- `validation/known-red.toml` (schema and every entry);
- the known-red tests (`py/tests/test_gate_admission.py`, or a new test file classified in `validation/components.json`);
- the coordinator's landing tool and team tick, outside this repository. The tick side is already done.

Related: #2114 (the known-red list), #2409 (red-step evidence, the source of failure text when the log directory is pruned), #2534 and #2535.

2026-11-30 (cl-flaketriage): #2628 duplicated this issue and is closed into it. Decisions relayed by coordb from the liaison: this strict design is the one to implement; main-control evidence for the migration is (a) a main-tip gate row with the step red and the same signature, (b) a recorded solo run on main that reproduced it, with a log path, or (c) a comment naming a main run only when that run is traceable (a ledger row id or a log path that still exists); any other entry is dropped. Before the migration lands, a dry-run list (each entry kept with its evidence and signature, or dropped, with its 7-day red count) goes to the liaison for an OK. Test cases carried over from #2628:
- two entries for one step with different signatures pick the one whose signature matches;
- a malformed signature makes the list malformed, which labels nothing.
