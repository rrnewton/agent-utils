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
updated_at: 2026-12-01T10:14:00-05:00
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

Migration, 2026-12-01 (cl-flaketriage). Every one of the seventeen entries was dropped; validation/known-red.toml keeps only its header. Evidence rule: (a) a main-tip gate row with the step red in the entry's form and a kept step log; (b) a solo run on main that reproduced it, with a kept log; (c) a comment only when traceable to either. Step logs are pruned to about the newest 20 runs and red evidence is kept only since about 2026-11-28, so no main-tip red before then has a log. 7-day red counts are to 2026-12-01 00:00 ET, all on non-main heads.
- screenshots-desks (#2175, 35 reds), search-typing-fast (#2175, 11), done-feedback (#2077, 3): no (a); main controls on 66867a771, three solo runs each, all green with no signature match (desks: load1 278 to 237, two hot; search-typing-fast: 237 to 247, two hot; done-feedback: 229 to 247, one hot).
- screenshots-phones (#2175, 22): its only (b) evidence was a run with two copies at once, not a solo run; main controls 3/3 green on 66867a771 (load1 247 to 174) and 3/3 green on c12763721 the evening before (about 175). Dropped by the liaison's decision.
- offline-cache-phone-360's assertion form ("in reading mode the arrow's tap started reading the reply"; e47014fd0's gate on 2026-11-30 at 11:48 PM ET, which today's name-only matching labelled known-red under #2101's load entry, the live example of this issue): main controls 3/3 green on 66867a771 (load1 183 to 217), so it gets no entry; the #2101 load entry (6 reds) is dropped too.
- read-pause-reply (#2175, 11): likely fixed by a179109f (every red head lacks it; no red since 2026-11-29); dropped, to return only with a new main control.
- discuss (#2175, 21): its assertion forms are #2576's settings race on heads without its fix 3edacfd88 (noted on #2576); dropped.
- read-aloud-blocks (#2077, 12): its forms are #2625 and #2347 (sightings before eb2cacde), not CPU timeouts; dropped.
- search-unmatched (#2175, 9): its assertion form is now #2650; dropped.
- pace-availability (#2175, 9): every red head lacks #2216's fix 5703c2e8, no red since 2026-11-25; dropped.
- wrkslots-debug-test (#2065, 19): its later reds are #2474's and an older sandbox_exec oracle form fixed by 75b487274 (noted on #2474); dropped.
- rust.dagrun.test (#2170, closed; 4): its reds since are #2652 and #1595; dropped.
- send-flash, screenshots-wide, discuss-dock, discuss-strike-live, discuss-readjump (0 or 1 reds): dropped.
The screenshots walk-timeout form that fails under concurrent gates but never on solo main runs is #2655. The draft signatures for every entry are in the lane's evidence table, ready if a main control turns up.

2026-12-01 (cl-flaketriage): landed as acf78340b (the signature check and the migration, the list left empty). A follow-up (94f21360f: expressions that match the empty string refused, CPU-timeout forms matched only in the run journal, a signature never covering a step where other tests failed) and a second follow-up (a log naming no failing test is never covered, unrecognised failure markers and summary counts count as other failures, CPU-timeout forms also check the log for other failures and the in-flight tests, too-broad expressions and test globs refused, culprit matched whole) close the fail-open paths the cold checks found. CONDITION (coordb, from those checks): validation/known-red.toml stays EMPTY, and no entry is added by anyone, until the second follow-up has landed. This issue stays open until then.

2026-12-01 (cl-flaketriage): the first two follow-ups landed as aa9847a32 and e8787f569. The third and fourth (case_timings test markers; exact steps and exact failing test ids; the signature matched inside each failing test's own failure block or a walk's final error line; the whole log read; the CPU form's culprit compared as an exact string) are gated as one. CONDITION, unchanged: the list stays EMPTY until that pair has landed and its cold check is READY.

2026-12-01 (cl-flaketriage): the third and fourth follow-ups landed as df9919257 and 5b96ed514. Their gate on the gated pair had two reds in components the pair does not touch (#2680 and #2681); a rerun of exactly those two steps on the same tree was green, and the liaison waived both. The pair's cold check was not READY, so a fifth follow-up comes after #2655's walks: a crashed or leftover test binary (an unbalanced test start, "fatal runtime error", "has overflowed its stack", a test binary still running after the suite) and a pytest session-level failure count as unattributed failures, as does any nonzero exit the named failures do not explain; a signature that matches only boilerplate is refused (boilerplate joins the passing corpus); failure blocks are keyed by the full test id, or a collision is refused; the real pytest -q summary line is recognised; the walk form also refuses unattributed failures. CONDITION (coordb): validation/known-red.toml stays EMPTY, and no entry is added by anyone, until the fifth follow-up has landed and its cold check is READY. This issue stays open until then.
