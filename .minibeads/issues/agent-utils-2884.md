---
title: 'vibe-talk-scheduled-send-and-drafts-list: a Send later icon between Cancel and Send that the server holds and sends, and a Drafts list with the scheduled sends'
status: open
priority: 0
issue_type: feature
assignee: lane-2884
labels:
- vibe-talk
- ui
- server
created_at: 2026-12-07T15:22:00-05:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

Owner request (2026-12-07, 2:57 PM ET): "Give me a scheduled send button in vibe-talk itself too. Drafts (when there is more than one) should bring me to a list of the drafts where I can see them and jump to one in-situ to see the context. That list should also include the scheduled sends." Owner additions the same afternoon: the control is "a small clock+send or calendar+send icon similar to other systems and live between cancel and Send"; and "that scheduled draft message should immediately sync to the server (like I think all drafts do). The scheduled event is happening inside the server even if my client is fully offline."

Today's behaviour, named so it is replaced and not drifted from:

- Nothing schedules a send, in the page or on the server. The page's Send queues an outbox entry at once (`queueOutgoingMessage`, `vibe-talk/web/src/core/outbox/dispatch.ts:279`) and posts it through `POST /api/v1/channels/{id}/reply?ack=accepted` (`dispatch.ts:603`; `vibe-talk/src/http/api.rs:6530`, `vibe-talk/src/ops.rs:6396`). The server's send claim is held in memory only (`vibe-talk/src/post_keys.rs:528`); only settled outcomes reach SQLite (`post_keys.rs:600`), so a post in flight when the process stops is forgotten. No table holds an outgoing send, no worker posts on a timer, and no live event reports a send's outcome (`vibe-talk/src/live.rs:1840`).
- Each chat composer row holds Cancel then Send: the channel box (`vibe-talk/web/voice.html:1056`), the right column (`:1337`), the inline reply (`:1117`) and the quick reply (`:4623`).
- The Drafts chip (`voice.html:1518`) counts only the selected channel's drafts whose box is off screen (`draftsOffScreen`, `vibe-talk/web/src/view/channel/replysession.ts:416`; `renderDraftChip`, `:432`). With several, each tap goes to the next one in turn (`pressDraftChip`, `:564`; `createDraftRound`, `vibe-talk/web/src/core/outbox/draftledger.ts:123`). No list of drafts exists, and the ledger can list only one channel (`inChannel`, `draftledger.ts:41`). The jump itself is `#2815`'s link jump (`openDraft`, `replysession.ts:486`), so Back returns to where the reader was.
- Draft storage is narrower than the owner assumes. Composer drafts (main and Discuss boxes) sync to the server (`#1840`, `vibe-talk/web/src/core/outbox/draftsync.ts`; table `composer_drafts`, `vibe-talk/src/store/sqlite.rs:630`). Reply and quick-reply drafts stay on the device.

# Design

Split into two landings under this one issue, by the liaison's gating rule. The server's scheduled-send path posts as the owner later with no owner present, so it is GATE-FIRST: a full `--all` gate, plus a security cold review by a separate reviewer, before it lands. Page parts may land on a focused gate first only if they read drafts and add no server path.

- **Landing 1, page only, the Drafts list.** It reads the device's drafts and needs no server or contract change. It is fast-tracked as an owner UI change on validate's path selection. The Send later control is not drawn in this landing.
- **Landing 2, the scheduled send.** Server, contract and page together: the control, the picker, the rows in place, and the Scheduled section of the list. It is gate-first as above. Its page parts ship with the server because they mean nothing without it.

## The control (landing 2)

- An icon button sits between Cancel and Send in every chat composer row: `#channel-later`, `#side-later`, `#reply-later` and `#quick-reply-later`.
- Its glyph is the send glyph with a small clock at its foot, inline SVG on the page's 24×24 stroke icon pattern (`aria-hidden`).
- It is quiet (`icon-button secondary`), so Send stays the row's one prominent button (R3).
- It carries `title="Send later"`, `aria-label="Send later"`, `aria-haspopup="dialog"`, `aria-expanded` and `aria-controls`.
- Its hit area is at least 48×48 CSS px on a phone, with at least 8 px to Cancel and Send (R9). The desktop regime treats it as it treats the row's other buttons.
- It follows Send's visibility: hidden while the box is empty in compact mode, hidden with the row under the post-confirm card, disabled while the box is empty otherwise.
- The column id map gains `channel-later` → `side-later` (`vibe-talk/web/src/view/channel/columnwork.ts:103`). The keyboard-top Send is unchanged.
- It is not a second Send (R13): pressing it opens the picker and nothing posts from it, and the owner asked for it explicitly (ui-rules, owner-request idiom).

## The picker (landing 2)

- It is a dialog labelled "Send later", on the search Dates panel's shape (quick choices, a custom value, one confirm; `voice.html:487`). It stands in the top layer where the label picker stands: by the control on a desk, full width on a phone.
- **Quick times** are chips that each show the local time they resolve to: "In 1 hour", "Tomorrow 9:00 AM" and "Monday 9:00 AM". Monday is left out when tomorrow is Monday. A quick chip schedules in one tap, as other systems do.
- **Custom** is a `datetime-local` input, with one "Schedule" confirm. It allows any time from 1 minute to 30 days ahead. A preview line names the day, time and zone; an error line has `role="alert"`.
- Times are the device's local zone; the server keeps UTC milliseconds.
- The picker is a Back level (`menu:send-later`). Back, Esc or a tap outside closes it and leaves the words untouched.

## Scheduling and the rows in place (landing 2)

- **Schedule.** The page sends `POST /api/v1/scheduled` with a client id (`sched-…`, also the base of its post keys), the destination (channel, thread, reply-to, post-to-main, raw), the words and the time.
  - Only the server's acceptance clears the box and deletes the draft (on the device and in draft sync, as Send does).
  - On any failure the words stay in the box with the reason. No device copy can ever fire.
  - Retrying with the same id is idempotent; the same id with other words is refused (`key_reused`).
- **The row.** A scheduled send is drawn where it will appear, on the outbox row surface (`vibe-talk/web/src/view/channel/outboxrows.ts`), reading "Scheduled · Tue 9:00 AM" with Edit · Send now · Cancel. Every open page keeps it current from the live event. Once posted, the ordinary message takes its place.
- **Edit.**
  - It puts the words into the destination's box in edit mode: a chip "Scheduled · Tue 9:00 AM" above the box, the primary button reading "Save" (still one primary), and the clock icon reopening the picker preset to the current time.
  - Cancel leaves edit mode and changes nothing; it asks first if the words changed.
  - The send stays scheduled with its old words while the owner edits.
  - Save is a compare-and-set on the row's version. If the send fired, or another device changed it, Save is refused with the reason and the edited words stay in the box as a draft.
- **Send now** fires the row at once through the same worker path.
- **Cancel** stops it and puts the words back in its box as a draft. Discarding that draft is the box's own Cancel. So no words are lost.
- **Outcome words.**
  - "Not sent: <reason>", with Edit · Send now · Dismiss.
  - "Missed 9:00 AM", with Send now · Edit · Cancel.
  - "May have sent — check the thread", with Send now (which says it could post twice) · Dismiss.

## The server (landing 2)

- **Table.**
  - It is created `IF NOT EXISTS` outside the migration ladder, by the `#1825` rollback rule, as `composer_drafts` is (`sqlite.rs:590-642`). It is implemented for sqlite, the fake store and the disabled store; the disabled store refuses, so with no store nothing schedules, and it says so. The shared store conformance checks cover it.
  - Columns: `scheduled_sends(id PK, channel_id, thread_id, reply_to, post_to_main, raw, text, send_at_ms, created_ms, updated_ms, version, state, attempt_ms, outcome JSON, device_label, authorized_by)`.
  - States: pending, sending, sent, partial, failed, uncertain, missed, held, cancelled.
  - Limits: words up to 32 KiB, the raw cap applied at fire time, a time 30 s to 30 days ahead, and at most 500 open rows.
- **Routes.** All take the write scope, reads included, because these are the owner's unsent words, as for drafts (`api.rs:1547`). They are added to the route inventory (`vibe-talk/tests/scope_first.rs`):
  - `GET /api/v1/scheduled`
  - `POST /api/v1/scheduled`
  - `PATCH /api/v1/scheduled/{id}` (version, words, time)
  - `POST /api/v1/scheduled/{id}/send-now`
  - `POST /api/v1/scheduled/{id}/cancel`
  - `POST /api/v1/scheduled/{id}/dismiss`
  - Create checks the destination now (allowlist, writable) and fire time checks it again.
- **Worker.**
  - One task, started after the startup probe is ready, as the live pollers are (`vibe-talk/src/main.rs:1109`).
  - A `Notify` wakes it on every change. It sleeps until the earliest pending time, re-checking at least every 60 s, so a clock jump or a host suspend is caught.
  - Time comes from `store::now_ms()` and tokio time, so tests run on paused time and need no wall-clock wait.
- **Fire, exactly once.**
  - (1) A durable claim is committed before any provider call: `BEGIN IMMEDIATE`, then `UPDATE … SET state='sending', attempt_ms=now, version=version+1 WHERE id=? AND state='pending' AND version=?`. Edit, cancel, send-now and the worker race on that version, and exactly one wins.
  - (2) The post goes through the page's own pipeline (`ready_to_post`, `ops.rs:6628`; `post_settled`/`post_parts`, `ops.rs:7026`), with the row id as its idempotency key. Splitting, mention defusal, per-destination order, per-part keys and the uncertain-part read-back (`ops.rs:7282`) are therefore the same as Send's.
  - (3) The settled outcome (posted ids, unsent rest, refusal, uncertain) is written to the row in one transaction, then published.
- **Restart: never double-send, never lose one.**
  - At startup, after the post keys are restored, every `sending` row is reconciled and never re-posted blindly.
  - A settled post-key record gives its outcome.
  - Otherwise the destination is read through the existing uncertain-part check: op-key metadata where the provider reads it back, else words, posting account and a time window around `attempt_ms`. Found means sent.
  - Not found, where the provider reliably reads keys back, means it goes back to pending and fires. Otherwise the row becomes `uncertain`, is shown to the owner, and is re-sent only on the owner's tap.
  - On shutdown the worker claims nothing new. A post already claimed either settles within the shutdown deadline or is reconciled at the next start.
- **Late.**
  - A pending row found up to 15 minutes past its time posts.
  - Beyond that (server down, host suspended) it becomes `missed` and waits for the owner. It is never posted surprise-late as the owner, and never dropped.
- **Failures.**
  - The post path waits out rate limits.
  - A refusal (4xx, channel no longer writable or allowed) is `failed`, with the reason and the words kept.
  - Failed, uncertain, missed and held rows are never pruned until dismissed. Sent and cancelled rows are pruned after 7 days.
- **Identity and security.**
  - A scheduled send posts with the provider's configured token, the same identity as Send: a Slack user token posts as the owner, and Discord posts as the bot on the owner's behalf. The row stores no credential.
  - Each row records a one-way fingerprint of the write token that scheduled it. If that token has been replaced by fire time, the row is `held` for the owner's confirmation. This is a real security boundary (a leaked and rotated token must not keep posting), listed for the owner's decision per `#2420`.
- **Live.**
  - A side-channel event `scheduled` carries the changed row on every state change. It has no id and never moves a cursor, as `labels` does (`publish_labels`, `vibe-talk/src/live.rs:636`).
  - The page refetches `GET /api/v1/scheduled` on every stream connect.
  - The post itself arrives as the ordinary `message` event with `self_posted` and its `client_key`.

## Contract (landing 2)

- New roots in `vibe-talk/src/contract.rs` (`roots()`, `:2406`): `ScheduledSend`, `ScheduledSends`, `ScheduleSendRequest`, `ScheduledSendEdit`, `ScheduledSendAction`, `ScheduledSendOutcome` and `LiveScheduledEvent`.
- Samples go in `vibe-talk/tests/contract.rs`. The generated page contract and validators are regenerated with `make -C vibe-talk contract`.

## The Drafts list (landing 1; its Scheduled section, landing 2)

- **The chip.** It counts every draft on this device whose box is off screen, in any channel, plus (landing 2) every scheduled send that is pending or needs the owner.
  - Exactly one, a draft: the chip jumps to it as today (`#2815`, unchanged).
  - Anything else: the chip opens the list.
  - Label "Drafts (N)"; title "N drafts and scheduled messages. Tap for the list."
- **The list surface.**
  - A top-layer dialog on the label picker's placement (R15: an existing surface), registered as a Back level (`menu:drafts`).
  - Each row is one button, built as the Settings "Recently dismissed" rows are (`vibe-talk/web/src/view/settings/dismissed.ts`), with an accessible name of place, age and start.
  - Line one is the place: channel, then the thread's start where the draft is in a thread. Line two is the words' start. Both are one line with an ellipsis (R6, R7).
  - The trailing value is the age (`briefAge`) or, for a scheduled send, its time or its status word.
  - Section "Scheduled": rows needing the owner first, then the soonest. Section "Drafts": newest first.
- **In situ.**
  - A row tap closes the list and jumps through `#2815`'s path (`openDraft`). For a scheduled send, it jumps to the destination with its row placed by the one landing.
  - The jump's spot carries a `drafts` flag beside `docs` and `call` (`vibe-talk/web/src/core/navigation/jumps.ts:21`; `vibe-talk/web/src/view/shell/navigation.ts:1688`, `:1887`). Back restores the reader's spot and reopens the list with the tapped row focused, and a second Back closes the list.
  - Back during the jump's walk opens nothing.
- **Reaching other channels.**
  - Reply and quick drafts jump by message link with their channel.
  - Thread composer drafts jump by `jumpToThread(channel, thread)`.
  - A main-box draft in another channel needs the place-only jump that `#2819` owns: landing 1 takes `#2819`'s thin entry unless that lands first (coordinator's word).
- **Enumeration.**
  - A new `all(live)` on the draft ledger beside `inChannel`, plus the composer and quick store keys, which carry their channel.
  - A reply draft with no ledger entry outside the channel on screen cannot be placed and is left out; today's chip cannot reach it either.
  - Composer drafts from another device appear once their channel's draft sync pulls them. A cross-channel draft listing from the server is a follow-up, not this change.

# Acceptance Criteria

- **Landing 1 page tests**, red on the base first, each with a negative control. They go in existing page suite files, plus `all()` in the existing outbox unit file:
  - The chip counts drafts across channels.
  - One draft still jumps as `#2815`.
  - Two or more open the list, with place, start and age, newest first.
  - A row tap jumps in place with its draft focused.
  - Back reopens the list with that row focused, and Back again restores the starting spot.
  - Esc, Back and a tap outside close the list.
  - Back during the walk opens nothing.
- **Landing 1 real-router browser walk** (fixtures only, never the live server), extending the cross-view back walk, at phone 412×915 and desk 1280, light and dark:
  - Chip, list, row, Back to the list, then Back to the spot within 0.5 px on the first frame back, held across the per-frame trace.
  - It is red against the pre-change page build.
- **Landing 2 server tests** (integration, paused time, the fake Discord and the loopback Slack fake):
  - A scheduled send fires once at its time.
  - Edit, cancel and send-now each lose cleanly to a claim that won, and win cleanly before one.
  - A restart with a `sending` row reconciles each way: post-key record, found at the destination, absent with keys readable (fires once), and absent without (`uncertain`, no post).
  - Late beyond the grace becomes `missed`, with no post.
  - A refusal or a destination no longer allowed is `failed`, with the words kept.
  - A disabled store refuses.
  - A rotated write token holds the row.
  - A read token gets 403 on every route; the route inventory and the store conformance checks pass for sqlite and the fake.
  - Contract samples and the browser validators agree.
- **Landing 2 page tests:**
  - The icon sits between Cancel and Send in all four rows, with its title, accessible name and 48 px target.
  - Quick times resolve right, including the Monday rule and a daylight-saving change; custom refuses times outside 1 minute to 30 days.
  - The box clears only on the server's acceptance, and a failure keeps the words.
  - An edit-mode Save refused by the version keeps the words.
  - Row actions, and the live event updating the row and the list, work.
  - No test waits on the wall clock.
- **Evidence:**
  - Stills on phone and desktop, light and dark: the composer at rest with the icon, the picker open, a scheduled row, edit mode, and the Drafts list with both sections. All sit inside the R16 matrix (keyboard open and closed, Discuss open).
  - The R17 cannot-judge set is stated beside them (firing time, restart and race behaviour, covered by the server tests; focus order and Back walks, covered by the trace and tests).
  - The advisory design review is recorded.
- **Gating:**
  - Landing 1 gates on validate's path selection (owner UI fast track).
  - Landing 2 lands only after a full `--all` gate and a separate security cold review (owner identity, cancel and edit races, restart with pending sends), each on the coordinator's word.

# Notes

- Owner request 2026-12-07 2:57 PM ET via the coordinator; the number was pre-assigned. The design and run plan went to the coordinator before code, as the task's DESIGN note.
- **Open questions for the coordinator and owner:**
  - the 15-minute late grace (the alternative is always posting late; owner rule 396 says relays never hold or delay, but this hold stops a post as the owner that would be surprise-late);
  - the token-change hold;
  - the 30-day horizon and 500-row cap;
  - whether landing 1 takes `#2819`'s place jump.
- The owner should hear that only composer drafts sync to the server today; reply and quick-reply drafts stay on the device.
- **Related:**
  - `#2815 vibe-talk-draft-jump-pushes-back` (the jump this builds on; landing 1 stacks on it)
  - `#2819 vibe-talk-draft-main-composer-place-jump`
  - `#846 draft-chip-honest` and `#819 voice-page-quoted-reply-and-draft-chip` (the chip)
  - `#1840 vibe-talk-draft-sync-across-devices`
  - `#1825` (additive tables outside the ladder)
  - `#2420 relay-never-lossy` (no lossy or duplicating transport; security boundaries decided by the owner)
  - `#2617 vibe-talk-jump-target-stays-put` (the one landing)
  - ui-rules R3, R6, R7, R9, R13, R15, R16 and R17

## Residue (2026-12-17 reconciliation)

Landing 1 shipped in `7a2d02d340`: the Draft chip counts every channel's
off-screen drafts, one draft still jumps as #2815 does, and several open
the Drafts list with in-situ jumps and Back returning to the tapped row
(D1-D4 plus the `t2t-draft-list` walk). Landing 2 hasn't started. There's
no Send later control, picker, `scheduled_sends` table, scheduled routes,
worker, contract types, in-place scheduled rows, or Scheduled section in
the list, so the list still can't include scheduled sends. The server
half keeps its gate-first terms — a full `--all` gate and a separate
security cold review before it lands — and the late-grace, token-hold, and
horizon questions still need the owner's answers.
