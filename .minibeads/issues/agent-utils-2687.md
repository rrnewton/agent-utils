---
title: 'agentctl-retire-incomplete-revive-record: a dead lane stuck at revive-incomplete cannot be retired without reviving it'
status: open
priority: 2
issue_type: bug
assignee: mu-bootrecovery
created_at: 2026-12-01T12:04:00-05:00
updated_at: 2026-12-02T20:30:00-05:00
---

# Description

[watermelon-full-preview] From a second registry sharing the host (2026-12-01, via its lead): a dead native agent whose record says "revive incomplete" (previous boot) cannot be retired without reviving it. Both `stop --expected-token` and `stop --retire-dead-native` refuse (rc 75, "revive of X is incomplete") and print a ready-to-run revive command WITH its token — while its successor is live, so following that command would run two lanes on one slot/task. The incomplete revive's staged candidate journal blocks retirement even though nothing about the old generation can still run.

# Design

A retire path for an incomplete-revive record, on the retire-dead-native proof: with the usual expected token and record digest, and the same proof of death retire-dead-native already demands, archive the record AND its staged candidate journal (the revive journal, its staged new generation, and the archived old generation it references) without launching or reviving anything. Refusals in this area never print a ready-to-run command carrying a token: name the command and its flags with placeholders, as the retire refusals already do for the record digest. Both editions, on the #2662 agentctl-revive-old-generation-pane-not-found proof base.

# Acceptance Criteria

- An incomplete-revive record with a previous-boot death proof retires through the new path: record and staged candidate journal archived, nothing launched, the live successor untouched; red before the fix in both editions.
- Same-boot or unproven death refuses, and no refusal from stop/retire/revive-incomplete paths prints a token-bearing ready-to-run command (asserted on the refusal text).
- A live or resumable incomplete revive (candidate actually running) still refuses retirement and can still be completed by rerunning revive.

# Notes

Carries the #2662 re-review follow-ups in the same commit: journal_gone_entry_applies also requires journal old_token == record token and journal proof pane_id == record pane_id (both editions); a dead-process same-boot Python revive case (today's forces liveness alive, so the refusal comes from liveness, not the boot rule); skip_serializing_if on Proof.gone_entry=false so pre-#2662 journals stay byte-identical.

Addendum (2026-12-02, from the second registry's lead, via the coordinator): for the motivating lane, also (1) abandon the incomplete revive and archive the record without starting a session — the retire path above is that ask — and (2) `agentctl watch` must not suggest `agentctl revive NAME` for an incomplete-revive record when a successor is live. The successor there serves the same working directory under a second name, so a revive would run two lanes on one slot.

Journal origin for that lane, read-only (2026-12-02): two revive attempts bracket the 2026-12-01 morning restores. An abandoned attempt started 04:34:38 ET (between the two boots) and sits in `.revives/.abandoned/`; the open journal started 08:09:05 ET, its staged candidate was written 08:14 ET and is `launch_failed` on the old pane, and the journal remains in phase `launching`. The boot restores did not start either attempt: the lane was excluded in two restore reports and refused in the 07:45–08:06 ET report that finished minutes before the open journal. Journal schema v1 records no launcher, so who invoked those revives is not recoverable from the journal (the launcher-stamp gap #2667 closes). Nothing about the journal, its operation directory, or the record is dated 2026-12-02; what read as new revive activity that day was the watcher repeating its revive suggestion (with the token, on a binary predating the tokenless messages) on every pass.
