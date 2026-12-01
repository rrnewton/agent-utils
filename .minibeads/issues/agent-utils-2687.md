---
title: 'agentctl-retire-incomplete-revive-record: a dead lane stuck at revive-incomplete cannot be retired without reviving it'
status: open
priority: 2
issue_type: bug
assignee: mu-bootrecovery
created_at: 2026-12-01T12:04:00-05:00
updated_at: 2026-12-01T12:04:00-05:00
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
