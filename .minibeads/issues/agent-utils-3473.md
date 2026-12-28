---
title: 'agentctl-stuck-turn-selfheal: a provably stuck headless turn recovers itself, and a denial the host never saw is never logged as one'
status: open
priority: 0
issue_type: bug
assignee: mu-selfheal
labels:
- agentctl
created_at: 2026-12-26T09:56:21+00:00
updated_at: 2026-12-26T09:56:21+00:00
---

# Description

[galaxy-preview mu-selfheal] Owner requests 405 and 406. A headless coordinator sat in one turn for about 32 hours with some ninety messages pending, while the bridge alarmed every five minutes and the watcher knew and couldn't act. Another team eventually interrupted the turn by hand, and the queue drained at once.

The transcript says it wasn't thinking during that time. The turn made eleven model calls in its first 137 seconds, then a policy denial never reached the harness, and for the next 31.6 hours the session journal holds exactly 56 records, every one of them a queued cron item. It parked, so the cost was the owner's day rather than tokens.

The denial itself is the root, and it's exact. The harness offered three approval choices, and the reject one carries the decision `abort` rather than `denied`. `MuseHarness::permission_answer_line` looked only for `denied`, found nothing, and returned an empty string, which the wrapper wrote as empty bytes before logging a normal denial. Nothing was sent, so no recovery could ever have observed a refusal. Approvals also had no acknowledgement at all, the presentation receipt mangled the JSON-RPC id's type, and the fake harness invented a `denied` choice, which is why the tests couldn't catch any of it.

There's deliberately no maximum turn length in the fix, because a gate that runs for hours is legitimate work. What's bounded is progress. A turn whose event log, tool counters and declared progress metric all stand still across rechecks, while owner work waits past its bound, escalates through a notice, an interrupt of that exact turn, a wrapper restart that keeps the session and the queue, and a replacement coordinator only with proof. Coordinators get an hour and workers keep five, and a denied call that never produced a result starts the same ladder in minutes, since that turn can't advance whatever waits behind it.

This slice doesn't deploy anything and doesn't touch a live team. Related work: #2894 self-healing-declarative-plan for the external watchdog, #665 for bridge stuck-agent alerts, #671 for the headless approval surface, and #3091 for headless honesty.

# Acceptance Criteria

- A policy denial picks the reject choice the host actually offered, feedback rides only on a choice that takes it, and an answer that can't be built is never logged as a decision: the prompt stays held, the owner hears the truth, and a refused decide lands in the log as itself.
- A fake stuck headless turn recovers through the ladder, and the queue behind it drains whole in the same session.
- Progress in any form keeps the sweep away, and so does anything the watcher can't know: an unreadable log, an unsampled harness, work in a scope it can't name, an approval waiting for a person, and a sibling call still open.
- Steps are bounded with a cooldown and an audit log, agents can be opted out, and a replacement coordinator is refused by name when any item of its proof is missing.
- The bridge alarm and the ladder's notices name the exact restart command unit discovery found, or say plainly that no unit names it.
