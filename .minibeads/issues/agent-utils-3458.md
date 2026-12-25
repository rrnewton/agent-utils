---
title: 'cache-quiet-channel-proof: the poller records a newest-end check it can vouch for'
status: open
priority: 1
issue_type: feature
labels:
- vibe-talk
created_at: 2026-12-25T13:22:35.425716385+00:00
updated_at: 2026-12-25T13:22:38.184522772+00:00
---

# Description

[galaxy-preview mu-daily165] Daily can't prove a quiet channel empty, and the reason sits in the cache rather than in Daily. The scheduler asks about a period ending now, a quiet poll writes no head evidence, intervals end at the head, and thread replies aren't in Main. #3447 daily-understanding-metric therefore records quiet-but-unproven as a visible third state; this issue owns making silence provable.

# Design

The poller or cache records a newest-end observation it can vouch for, including an empty walk. That observation carries checked time and where listing began, source, completeness (Slack drops authorless messages), dropped offers since, and clock separation between provider and local time. Thread activity joins the proof, since Main silence says nothing about replies the cache never held, and stale Flat mustn't shadow fresh Main.

Daily then asks about a period that ended long enough ago for such a check to exist. It doesn't get a provider read of its own: an unattended job shouldn't change upstream behaviour to serve a metric.

# Acceptance Criteria

- A production-shaped quiet period files empty: scheduler timing, quiet polls, no timeline opened by hand, and no fixture clock a day in the future.
- A cold cache, a dropped creation, incomplete listing, clock skew, stale Flat beside fresh Main, and thread activity in the period each refuse the proof visibly.
- Daily's quiet_unproven state remains for anything the observation can't vouch for.
