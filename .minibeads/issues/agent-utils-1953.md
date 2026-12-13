---
title: 'agentctl-cleanup-unproven-unlisted: harness-tree cleanup must list every pin it could not prove'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
- robustness
created_at: 2026-11-20T08:08:18-05:00
updated_at: 2026-11-20T08:08:18-05:00
---

# Description

[watermelon-full-preview] Harness-tree cleanup drops pins it could not prove without naming them. In `py/agentctl/foreign/ownership.py` the census (about line 900) and `_pin_member` (about line 1204) return or skip unproven members silently; `rs/agentctl/src/foreign/ownership.rs` does the same (about lines 2063 and 1684). A `CleanupReport` can therefore read complete while members were left alone for lack of proof, and an operator cannot see which processes were never examined. Found by the cold review of #1938 agentctl-pidfd-open-einval on 2026-11-20.

# Design

- Every member the census cannot pin (unproven verdict, pidfd refusal such as EINVAL, vanished mid-check) is named in `report.unproven` with its reason, in both editions.
- Signalling behaviour is unchanged: unproven members are still never signalled.
- No persisted field changes (report any before gating if that changes).

# Acceptance Criteria

- Tests drive an unprovable member in both editions and assert it appears in `report.unproven` with a reason and is never signalled.
- Existing harness-tree cleanup suites stay green in both editions; a fully proven cleanup still reports no unproven members.

# Notes

Number reserved by coordb 2026-11-20 under the ask-first rule. Lane mu-agentctlfix. Related: #1938 agentctl-pidfd-open-einval (landed 776f69ff), #1952 agentctl-cgroup-events-read-error-fails-open.

[spacecraft-preview] Closed. In both editions, every candidate a session, child, or generation proof reached and the pin could not prove is named once in `report.unproven` with its proof and reason, through the one `pin` verdict table and a proof re-check (a changed session or parent, a generation no longer shown, a lost anchor, and a raised pin or procfs error included). An unproven recorded leader is listed the same way, and the exited leader's session remnant keeps its words. Entries are pending by (pid, starttime) across rounds: the first entry per key wins, pinning a member removes its exact key so a transient refusal a later round pins and kills is never reported, the recorded-leader entry drops when the census pinned any process under that number, and the report is flushed in key order with no final re-probe.

Two corrections to the issue text. A vanished process with positive death evidence (no such process, a dead state, a readable pidfd, or a reused starttime) is gone, exactly as the pin verdict has it, and is not listed: listing it would make a fully proven cleanup racy for every short-lived child that exits between scan and pin. Vanished mid-check is listed only where death is not proved, namely procfs absent while the pidfd is live and unreadable or malformed evidence. And "never examined" was wrong for a process with no proof at all (a double-fork without the generation is indistinguishable from the rest of a host scan) and for a child whose stat is already unreadable in the walk or scan, which has no starttime or proof to name; neither is listed.

`complete()` stays remaining-only and signalling is unchanged. That is forced by the recycled-session case, where an unrelated live session leader is unproven and the cleanup is complete: unproven as incomplete would block restart and record removal forever on a recycled number, and this issue asks for naming. Cgroup members a pidfd refuses and peel-children leftovers were already remaining. The runner transcript now logs the existing cleanup line for a complete-but-unproven cleanup, at finish and before removing a previous tree's record; external terminate and staged-runner paths have no transcript and still discard a complete report, while their errors already carry the description. No persisted field, CLI, or signalling change.
