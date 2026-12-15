---
title: 'headless-muse-honesty: the interrupt targets the queued input, receipts call vanished items delivered, and doctor cannot diagnose a wrapper'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-15T12:00:00+00:00
updated_at: 2026-12-15T12:00:00+00:00
---

# Description

[spacecraft-preview] An audit of headless Muse against the TUI ranked
one gap above every missing feature: the lane exists and misreports,
so nobody can build on it yet. Five defects, all in the code as read
at `7f38006c`.

1. **The interrupt targets the wrong turn and claims success.** The
   wrapper passed `current`, a written-but-unstarted input, as
   `turnId`, and omitted it when there was none, which lets the host
   pick whatever runs at admission. A host JSON-RPC error became a
   null body and `ok: true`, and the queue was held for 30 s with the
   follow-up already queued.
2. **Receipts call vanished items delivered.** `settle` dropped an
   item absent from every queue state and `queue_result` called
   everything that was left delivered. The CLI send exited 0 for
   pending, quarantined and cancelled alike.
3. **Turn failures are untyped.** `turn/completed` read the terminal,
   the duration and the usage, so a standing lane failing every turn
   said `error` and nothing else — no quota, context or provider.
4. **The journal lookup is the wrong depth.** It searched one level
   below `sessions/` for a journal that lives at
   `sessions/YYYY/MM/DD/<id>/session.jsonl`, so it found nothing and
   a fresh wrapper depended on an exact `session_id_conflict` string
   to learn it should resume.
5. **Doctor can't diagnose a wrapper.** It treated the record like a
   pane: `pane-missing` with no viewer, `harness-exited` with a
   console, and `record-unreadable` in the Python edition. The
   harness matrix also said the watcher skips headless lanes, which
   hasn't been true since #589 headless-watch.

The number is free: a scan of origin, every ref tip and every
registered worktree found 3085, 3086 and 3090 taken by other lanes
and 3087 to 3089 taken here, so this is 3091. The lane claimed 0.20.0; next48 assembly renumbered it to 0.21.0 by landing order.

# Notes

## What landed here

The wrapper tracks the exact turn the harness reported started and
has not finished, cleared when the turn ends, and Muse serve refuses
an interrupt it can't name a turn for. A refusal reaches the caller
whole. Delivery waits for the answer, so a refusal cancels the
`/interrupt MSG` follow-up untyped and holds nothing; the follow-up
is queued durably from the start, because a silent harness makes the
outcome unknown (#3045) and the deadline then releases it rather
than losing it. Claude Code's control request and the exec relay name no
turn, as before, and Claude Code's non-success control answers are
refusals now rather than successes.

`processed/` alone earns `delivered`. An absent item keeps the wait
running, because it may be a rename caught mid-flight, and absent at
the deadline is `unknown`; one set aside untyped is `cancelled`. A
headless send exits 75, 76, 65 or 1 as `receipt` does, while
`--queue-only` pending stays the success it asked for.

A failed Muse turn keeps the typed `TurnError` the stable MSP schema
declares. I read that schema from the installed binary rather than
guessing at fields, so quota branches on the presence of `quota`, an
HTTP status comes from `API error NNN` alone, and a host-death
`reason` stays display text. `tail` prints the class under the turn
rule, the watcher raises `api-error` naming it, and doctor reports
`headless-turn-failed`. No transient recovery acts on it, because
that path re-reads a pane.

Doctor probes the wrapper over its control socket and reads its queue
and event log, in both editions, with the evidence under the row's
`headless` object. A registry with nothing for Herdr to prove does not call
it. The Python edition runs no wrapper and sends to none, so its
parity here is doctor plus the shared queue document, which now
carries `unknown`.

## Evidence

[pluto_preview_int] The Rust tests and the live drill have now run.
The twelve new tests passed, and the wider headless, doctor and
watcher run passed 626 with two failures worth naming: a chat
owner-loop test hit its parallel wall guard and passed alone in
1.55 s, and the standing silent-interrupt test caught a real
regression. Acceptance-only follow-ups lost `/interrupt MSG` when
the harness never answered, which #3045
headless-control-stale-requests says is outcome-unknown. The
follow-up is therefore queued durably while delivery waits, a
refusal cancels it untyped, and the caller's deadline releases it
as unknown; all 55 interrupt tests then passed, and clippy over
the crate and its tests is clean.

`scripts/headless-muse-drill.py` also passed end to end against a
built binary, in its own registry with Herdr dead: doctor clean
fresh, the echo delivered, a note queued behind a named busy turn
and cancelled at exit 65, the interrupt accepted for that exact
turn, the idle interrupt refused at exit 75, and doctor clean
again before the lane stopped and the root went away. The drill
now requires `--model`, because a live run found the harness
default dead while an explicit current model echoed at once. This
stays open until the change lands.

[pluto_preview_int] The next48b review found seven blockers, and this
fold fixes them where they live. Compaction no longer fabricates a
turn and a completion naming another turn clears nothing, a refused
console follow-up refuses the interrupt before it is sent, an idle
lane refuses on every adapter, and a harness exit after an interrupt
reached it is outcome-unknown. Doctor in both editions proves the
console viewer tab production actually records, names unreadable
evidence instead of counting it as zero, and Python's event reader
refuses links and pipes at segment names, crosses generation
boundaries and knows a dead takeover holder. An `Unknown` chat
delivery now stays uncertain through reminders, requests and fence
feedback, a queue the settle cannot read is `unknown` with its error,
and the tail bounds the provider's own class, kind and message.

Three things stay bounded or open, honestly. The watcher's episode
taxonomy still files a headless quota, context or host-death failure
under `api-error` with the typed class in the detail, because mapping
it to `Stuck` changes thresholds and recovery notices and wants its
own design; the designated coordinator's failures do reach the
health sweep now. A turn that ends in an execution error after an
interrupt was requested but before its answer arrived still reads
`interrupted`, because the wire order between the answer and the
terminal isn't proved on either harness. Python proves a viewer tab
present where Rust also knows an idle shell from a live console, and
a bare interrupt still has no peer check, as stop and hold never did:
the message form is the one that could launder text, and it now
validates first. The live drill passed before this fold and hasn't
rerun on it.

[galaxy_preview_int] The remaining review fold fixes the uncertain
delivery the next48b fold claimed but leaked. An unreadable reread
after an uncertain outcome is uncertain, not pending or invalid, for
requests and fence feedback alike; the note is taken before a stop
can put a request back; a request found `submitting` with no queue
artifact is uncertain, so a restart no longer needs the in-memory
note; and the chat wake settles in-flight inputs beside the inbox,
while a prompt held at the first look and gone by the reread is
uncertain with no note at all. The unwrapped delivery judges a
headless send's lists too, where `Ok(Unknown)` used to read as
delivered. A request that was never queued, whose first queue read
failed, lands uncertain as well — nothing can tell it from a
vanished one, and uncertain is the safe side.

The bounded mediums are in as well. A refused `/interrupt MSG` keeps
its line in the editor and restores the hold its queuing cleared. A
duplicate or unnamed completion while idle ends nothing, a cancelled
stale completion clears nothing either, and a turn that failed
before it started files its input at once. Takeover asks again once
a written input starts, because Muse serve still can't name a turn
that doesn't exist yet. An unreadable event log proves nothing and
freezes its episode, episode details sanitize provider text, doctor
reuses its one census and names a stale tail, Python validates the
queue root, lane privacy, item names and the stop marker, and the
CLI keeps a refusal's class, turn and harness code while a headless
drain exits by its outcome. Fence feedback still has one crash
window — a death between its submit and recording the result leaves
a pending notice a later pass may send again, because feedback has
no durable submitting phase of its own. The live drill still hasn't
rerun, and `make validate` on an assembled tree is still owed.
