---
title: 'closure-no-reply-false-warning: the reply-window closure notice claims "got no reply" for requests the owner was already answered, because it trusts reply_count alone'
status: closed
priority: 1
issue_type: bug
assignee: unassigned
labels:
- agentctl
- chat
created_at: 2026-11-29T06:55:00-05:00
updated_at: 2026-11-29T16:40:00-05:00
closed_at: 2026-11-29T16:40:00-05:00
---

# Description

At 6:39 AM ET on 2026-11-29, on its first start on build fd1ea8dc, a bridge retired 9 old requests (retirement slots 0400-0408, all with reply_count 0, admitted 2026-11-16 to 2026-11-21) and posted to the owner:

    [chat-bridge WARNING] 9 of your messages ... got no reply for 48 h

Checked against the provider cache, every one of the 9 had in fact been answered in its thread within minutes. The answers reached the owner through paths the bridge's reply capture does not count: a `chat publish` or an inline (in-thread, non-capture) reply, or a reply sent before reply capture existed. The request records therefore kept reply_count 0, the reply-window sweep (#2338) classified them unanswered, aged them out at 48 h, and the closure owner notice (owner_alarm::closure_notice) stated as fact that they "got no reply". The warning was false for all 9.

Two aggravating shapes: the retirements happened as a backlog at first startup after a build change, so the false claims arrived as one batch post; and requests admitted before reply capture existed can never gain reply-tracking evidence, so every such request is permanently misclassified as unanswered.

# Design

In the warn-and-deliver spirit: a notice, never a hold. The closure itself (retirement at the window) is unchanged; what changes is what the bridge may claim and where the claim goes.

- Before a closure batch may claim "no reply" about an owner request, check the provider thread for a reply by the bridge's own posting identity after the request message. The bridge already has a provider read path for thread history through its outbound helper; reuse it. A request with such a reply is answered for notice purposes: it does not appear in the "got no reply" notice, whatever reply_count says.
- A request admitted before reply capture existed (its record lacks the reply-tracking fields) is never claimed unanswered from bridge records alone: either check it the provider way like the others, or omit it from the notice. It still retires quietly.
- A startup backlog is never batch-posted to the owner. When a sweep at (or shortly after) startup closes a backlog of old requests, summarise it to the bridge's target agent (the liaison-facing notice through the agent's queue, like the existing closure agent notice) instead of posting the owner WARNING. Owner notices resume for closures that occur in steady state, one batch at a time.

Every path by which the bridge can post to the owner unsolicited was audited for this issue's reporter (2026-11-29): closure notices, the held-request owner alarm including misroute quarantines, the request-store-full capacity alarm, and provider-gap reconcile notices fire under default flags; stale-composer notices and trace-thread posts need opt-in flags; the headless approval relay posts only for headless targets. Only the closure notice makes a factual claim about whether the owner was answered, so only it needs the provider check.

# Acceptance Criteria

- Test: a request whose thread holds a provider reply from the bridge's posting identity, with reply_count 0, retires without appearing in any "got no reply" owner notice.
- Test: a request admitted without reply-tracking fields retires without a "got no reply" claim unless the provider check finds no reply.
- Test: a startup sweep that closes a backlog of old unanswered requests queues one summary to the target agent and posts nothing to the owner channel.
- Test: a steady-state unanswered owner request with no provider reply still produces the closure owner notice, as today.
- The existing reply-window, closure-outbox, and owner-alarm tests keep passing.

# Notes

Reported 2026-11-29 by the liaison, relayed by the lead coordinator. Related: #2338 (reply windows and retirement), #2455 (chat thread / chat sent after a request retires), #2456 (closure notice ids unknown to the bridge). The 48 h unanswered window itself is intended; the defect is the unsupported factual claim in the notice and the startup batch post.

- Update 2026-11-29 (design consequence, recorded before the fix lands): with local evidence alone the bridge can prove "answered" (a captured reply, a reply stored with `chat reply --file`, or a publish into the thread recorded in its publish ledger) but never "unanswered", because an inline provider reply is invisible to it. The owner closure notice will therefore in practice stop posting, and every request the bridge cannot verify goes to the target agent's summary instead, with its thread link or id, admitted time, and why it is unknown, in a bounded list. The provider read that could prove some of those answered is #2568 thread-replies-helper-action. The startup-backlog rule (summarise, never batch-post) is part of the same change.

[watermelon-full-preview] mu-chathist, design consequence note.

## Resolution

Closed 2026-11-29: landed a295d6fd on main (gated 3f2ad749c, full --all gate plus a solo rerun of cross.herdr-run.differential), with the liaison's summary wording (dated sent times, sender on every line, the bridge named by its configured channel, snippets cut at 80 characters) following as 7b3fce2b. The closure drain no longer posts an owner notice: from its own records the bridge can prove a request was answered (a captured reply, a reply stored with `chat reply --file`, or a publish into the thread in its publish ledger) but never that it was not, so closed requests are summarised to the target agent instead — per request its thread link or id, admitted time, and why it is unknown, bounded at 50 named plus a count — with publish-answered requests named as answered and the startup backlog marked. The new `channel_id`/`thread_id` fields on closure batch rows are serde-defaulted both ways (the previous build keeps them through its forward-compatibility map, verified against that build). `chat publish` remains the way to answer a request whose window closed. Live since the 2026-11-30 1:44 PM ET bridge refresh: snapshot f2e390415e8f contains a295d6fd and 7b3fce2b (ancestry checked by the lead coordinator). #2568 thread-replies-helper-action remains open for the provider read.

[watermelon-full-preview] closed by mu-chathist.
