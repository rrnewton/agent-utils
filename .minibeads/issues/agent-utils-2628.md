---
title: 'gate-known-red-signature-match: known-red entries match by step name only, so any red of a listed step, even a new assertion, is labelled known-red'
status: closed
priority: 2
issue_type: bug
assignee: unassigned
labels:
- gate
- validation
- flake-triage
created_at: 2026-11-30T18:25:00-05:00
updated_at: 2026-11-30T23:40:00-05:00
---

# Description

`scripts/gate.py`'s `known_red_split` (#2114) labels a failed step known-red when an unexpired entry in `validation/known-red.toml` matches the step NAME (exact or fnmatch). It never looks at how the step failed. So once a step is listed for one failure form, every red of that step is labelled known-red, including a new form that is a real regression.

It happened on 2026-11-30. `vibe-talk.check.read-aloud-blocks-browser` is listed under #2077 for CPU timeouts under load ("read-aloud load family (CPU timeouts under load)"). On 7c5aa7d76 it failed with an ASSERTION instead, "the blocks were not each asked for once, in order: [0, 0, 1, 2, 3]" (#2625), and that red was labelled with #2077's CPU-timeout entry. A regression in the read-aloud walk would have been waved through the same way.

Where the label is decided today:
- `known_red_entries()` requires `step`, `issue` and `expires` per entry and keeps any other key unread;
- `known_red_split(failed)` takes only the set of failed step names;
- its callers are the gate's end-of-run message ("ONLY known-red steps failed ...") and the ledger row's `known_red_steps` and `only_known_red` fields, which the coordinator reads to waive a red without a solo rerun.

Pre-fix check: `known_red_split` has not changed since it landed in bdeb1074d (#2114, 2026-11-22). Nothing on main matches by failure form.

Decided by the liaison (1363), relayed by coordb: this is its own issue, to be fixed, not a someday note.

# Design

- Each `[[known-red]]` entry may carry an optional `signature`: a regular expression matched against the failed step's log tail (the step log the gate keeps under its run directory; the last N lines or KB, bounded).
- An entry WITH a signature labels a failed step known-red only if its step pattern matches AND the signature matches that step's log tail. If the signature does not match, or the log is missing or unreadable, that entry does not label the step: an unknown form is never known-red by default.
- An entry WITHOUT a signature keeps today's behaviour (step name only) until each entry gets one. The gate prints which entries matched by name only, so they can be given signatures.
- Several entries may list the same step with different signatures and issues (for example #2077's CPU-timeout form and #2625's assertion form). The row records which issue labelled each step.
- `known_red_entries()` validates `signature` as a compilable regex. A malformed one makes the list malformed, which labels nothing, as today.
- Callers pass the run's log directory, so the ledger row and the end-of-run message use the same per-step decision.

# Acceptance Criteria

- Tests, each with no real gate:
  - a signature that matches the step's log tail labels it known-red;
  - a signature that does not match leaves it unknown;
  - a missing or unreadable step log leaves it unknown when the entry has a signature;
  - an entry without a signature still labels by name only;
  - two entries for one step with different signatures pick the one that matches;
  - a malformed signature makes the list malformed and labels nothing.
- The ledger row names the issue whose entry labelled each known-red step.
- A red whose form matches no signature of its step is never labelled known-red, so the coordinator's waive-without-rerun path cannot wave a new form through.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb; the number is from coordb. coordb added #2625's SIGNATURE line to the team-tick known-red file by hand, for now. Related: #2114 (the known-red list and labels), #2077, #2625.

## Resolution

Closed as a duplicate of #2536 known-red-by-signature (2026-11-30, cl-flaketriage). #2536 was filed on 2026-11-28 for the same defect and was missed when this issue was filed. The liaison chose #2536's strict design: every entry carries a signature, a main control and an expiry at most 14 days ahead, and an entry without traceable main-control evidence is dropped, not kept unsigned. Two test cases from this issue carry over to #2536's Notes: two entries for one step with different signatures pick the one that matches; a malformed signature makes the list malformed, which labels nothing.
