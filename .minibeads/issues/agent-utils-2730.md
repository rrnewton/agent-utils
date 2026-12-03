---
title: 'vibe-talk-navigator-online-not-trusted: the page trusts navigator.onLine and holds sends while the server answers'
status: closed
priority: 0
issue_type: bug
assignee: mu-onlinetrust
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-02T15:05:00-05:00
updated_at: 2026-12-03T06:00:00-05:00
---

# Description

Owner thread 451 via the liaison 1498: the owner sees "Offline. Will send when online." while the server is healthy and the page's own polls succeed. The text comes from the outbox row for a send held by `outgoingCannotGo()` in `vibe-talk/web/src/core/outbox/dispatch.ts`, gated on `navigator.onLine !== false`. On Android after a network or VPN change the browser reports offline, so the page held every send without ever trying the server, while reads kept working. The owner's desktop showed the same after a reload (the server saw the reload, every call 200; the browser flag was wrong), and a persisted held entry could block newer sends queued behind it.

# Design

Never trust `navigator.onLine` alone:

1. One observed-connectivity owner for the whole page: every `online()` wiring (outbox dispatch, take-back, pins, post-facto labels, kept sends and draft sync) reads observed state, never the browser flag. The browser flag is advisory only.
2. When the browser says offline, still try the send; the server call decides. A send that fails for real is held and resent exactly once per attempt under its existing idempotency key (no double post).
3. Any successful API response marks the page online (reads included); only a real network failure (a failed fetch, never an HTTP error answer) marks it offline. The "Offline" notice shows only after a real network failure.
4. No deadlock while observed offline: a held send keeps retrying on its normal backoff (the attempt is the probe), reads keep running, and one success flips the page back — never waiting for an `online` event alone. After a reload, old failed messages stay failed (no auto-send).
5. Zero new tuning constants preferred; any new page constant gets a `TUNING_BANDS` entry. Screenshot matrix (light/dark, phone/desktop) of the notice states plus the advisory design review per `vibe-talk/docs/ui-rules.md`.

# Acceptance Criteria

- Fixture walk, red on main: fake `navigator.onLine=false` with a reachable server — the send goes out and no Offline notice shows.
- A real fetch failure shows Offline and holds; recovery resends once under the same idempotency key (no double post), with no `online` event.
- A successful read flips the page online and releases a held send; an HTTP error answer never marks the page offline.
- All `tests/js` pass; the screenshot matrix and advisory design review are filed as file paths.

# Notes

Owner thread 451 via the liaison 1498; follow-up owner thread 454 (liaison 1502). Filed by mu-onlinetrust for coordb; the number was pre-assigned.

2026-12-02: the hotfix (`d1bcbd043`, replay of gated `279689fd0`: sends attempted whatever `navigator.onLine` says; connection holds keep their own retry timer) is LIVE on the team's vibe-talk instance since 4:56 PM ET 12-02 (release `d1bcbd04`); the issue stays open for the observed-connectivity fix (the design above, approved including pins/labels).

Resolution (2026-12-03): the hotfix `d1bcbd043` went live 12-02 4:56 PM ET; the full fix `582a269c0` went live 12-03 5:17 AM ET (release `582a269c`). What changed: one observed-connectivity owner for the whole page — the page starts online, only a failed fetch marks it offline, and any API answer (reads included, HTTP errors included) marks it online at once; every `online()` wiring (outbox dispatch, take-back, pins, post-facto labels) and the freezewatch gates read it, and `navigator.onLine` is never read for gating. Sends are always attempted and a real failure holds under the same idempotency key; held sends keep their backoff and a successful read releases them; pins attempt the write and let its failure say Offline. Verified by the fixture walks (red on the hotfix base), all `tests/js`, the real-Chromium still matrix, and gate `1796291095196871436-e2df18a6` (pass, 266 steps).
