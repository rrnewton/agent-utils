---
title: 'agent-teams-unparseable-possibly-submitted-requarantined: an unparseable post that may already be typed must never be quarantined for a replay'
status: closed
priority: 1
issue_type: bug
labels:
- agent-teams
- transport
created_at: 2026-12-03T23:41:33-05:00
updated_at: 2026-12-04T10:28:38-05:00
closed_at: 2026-12-04T10:28:38-05:00
---

# Description

In `rs/agent-teams/src/relay.rs`, `deliver_unparseable_confirmed` hands an unparseable post from a confirmed sender to the receiving team as received, with a warning. It treats every hand-over outcome other than `Handover::Accepted` alike: it returns `None`, and its caller then quarantines the post and opens an alarm whose text invites a replay (`dismiss with: agent-teams relay quarantine dismiss ...`, after a manual retry). That includes `Handover::PossiblySubmitted`, the outcome that means the hand-over may already have typed the post into the receiving agent. A quarantined post can be replayed, so a post that may already have been typed can be typed a second time.

This is the same defect class that #2566 fixed on the raw unverified-post path (`deliver_raw_unverified`): there, a possibly-submitted hand-over is recorded once under its key, logged, and never quarantined or re-handed. The confirmed unparseable path was left with the old behaviour. The governing rule is that transport never loses or duplicates a message: once a hand-over may have happened, the post is handed on, not held for a retry.

# Design

- On the confirmed unparseable path, `Handover::PossiblySubmitted` (and any outcome after the hand-over) counts as handed on: record the post's key in the same delivered-record the raw unverified path uses, with the same `possibly_submitted: true` marker, log the outcome, and answer `possibly-delivered`. No quarantine entry, no alarm, no retry, and a later re-offer of the same post answers `known` without a second hand-over.
- A record write that fails after such a hand-over is logged, never returned as an error a caller would retry or quarantine, exactly as on the raw unverified path.
- A true refusal (`Handover::Refused`, nothing handed over) keeps the present behaviour: the caller quarantines the post so nothing is lost.
- The `possibly-delivered` answer is the truthful notice for this path: it tells the caller the post may or may not have reached the receiving agent, so nothing is silently dropped and nothing invites a blind replay.
- Audit every other caller of a `Handover` result in `rs/agent-teams` for the same pattern (an accepted or possibly-submitted outcome treated as a refusal, or a post-hand-over error leading to quarantine or retry). Fix each one found, or record in the change why it is already safe.

# Acceptance Criteria

- An unparseable post from a confirmed sender whose hand-over answers possibly-submitted is not quarantined, opens no alarm, and is recorded once with `possibly_submitted: true`; re-offering the same post never hands it over a second time. A test for this path fails on the change's base and passes with the change.
- An unparseable post from a confirmed sender whose hand-over is refused is still quarantined as before, so nothing is lost.
- Every other `Handover` caller in `rs/agent-teams` is either fixed the same way or named in the change with the reason its present handling cannot retype a post.
- No test uses a wall-clock wait.

# Notes

Found by the #2566 round-17 delta review (code reading); the defect is also present on the base this issue was filed from. agent-teams is Rust-only, so there is no Python edition of this change. The delivered-record already carries a `possibly_submitted` marker on the raw unverified path; reusing that same optional field needs no schema change, and older builds reading the record ignore fields they do not know, so a mixed-version pair stays safe. Priority 1 under the no-lossy-or-duplicating-transport rule.

## Resolution

[watermelon-full-preview, mu-unparsedup] Landed on main as 50c0fc2c2 (gated as 5efeb8b0c, path-selected gate pass with 36 steps including the agent-teams tests, 2026-12-04). Three behaviours changed. First, on the confirmed unparseable path a possibly-submitted hand-over counts as handed on: the post is recorded once with `possibly_submitted: true`, logged, and answered `possibly-delivered`, never quarantined and never re-handed; only a true refusal still quarantines. Second, a quarantine retry that reaches a possibly-submitted hand-over, or that answers `known` from the delivered record, now settles the entry and closes its alarm instead of leaving a replay invitation behind (`relay trust` counts `possibly-delivered` as released too). Third, a possibly-submitted alarm raise is stamped like an accepted one, so the alarm text is not retyped at the next relay activity and repeats only on its interval. The audit found the ledger and late-parts callers already safe. Four new end-to-end tests cover these paths, each red on the base and green with the fix, with no wall-clock waits.

Follow-ups, not part of this issue: #2775, #2776 and #2777 (parallel-only test flakes in the health and parts suites), and #2783 (the raw unverified path records an `unverified-` key but quarantines under an `unparseable-` key, so a `known` retry of such an entry can leave a false alarm).
