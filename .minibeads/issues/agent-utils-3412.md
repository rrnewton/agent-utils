---
title: 'agentctl-muse-settings-notice: a settings notice over the editor rule reads finished Muse lanes as working, and drains hold the locks while they wait'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-23T21:37:00+00:00
updated_at: 2026-12-23T21:37:00+00:00
---

# Description

[galaxy-preview] Muse can print a settings notice to the terminal outside
its own drawing, at the cursor in an empty editor. The notice stands where
the editor text would be and wraps over the bottom rule, so the frame holds
one recognisable rule instead of two. The composer parser then finds no
composer at all, and status falls through to working while the terminal
host says the pane is done. Two finished lanes sat in that state on
2026-12-23, each with queued prompts that couldn't drain, and the same
shape as #3165 agentctl-muse-collapsed-rule had a different cause: that
frame's rule was decorated, while this one's rule is overwritten.

The stall is amplified by the drain. A plain drain of one such lane held
the lifecycle lock in ten of eleven samples five seconds apart, with one
brief release, and it held the queue delivery lock for part of each cycle.
The probe loop asks for no readiness wait inside the locks, but a locked
attempt still resolves the pinned pane several times over, each resolve
spawning several terminal commands, and the loop then releases the locks
for only half a second before repeating. On a hot host that duty cycle
leaves other operations waiting seconds for a lane nobody can type into.
A watcher's single-prompt retry is worse, since it waits for readiness
inside the locks, and the Python edition has no probe loop at all.

The number is surveyed rather than guessed. After a fresh fetch, the survey
covered every ref's issue files, commit citations, uncommitted issue files
in every registered worktree, and in-flight claims on disk; the block below
this number is fully claimed, and this number appeared in none of them.

# Design

- The frame parser sets aside the exact settings notice, and only where the
  live frame proves it: the top rule directly above it, one status footer
  below it, and no other rule in between except a bottom rule the notice
  never reached. A visible read keeps the wrapped rows apart while an
  unwrapped read joins them, so up to three rows may hold the one notice.
  Any other editor text stays a draft, a quoted capture above a real editor
  never qualifies, and a progress row above the same frame still says a
  turn is running. Styling can't judge default-intensity notice text, so
  the styled empty-editor proof hands a repaired frame back to the text.
- Managed drains poll readiness without locks. One locked attempt does the
  housekeeping and types what it can, and while the pane isn't ready the
  caller waits lock-free, retaking the locks only when the pane looks
  possibly ready, when a bounded housekeeping interval elapses, or near
  the budget's end. The lock-free look is only a gate, because the locked
  attempt rechecks the recipient and the screen before it claims anything.
- Queue semantics don't change. Recovery and expiry still run under the
  delivery lock, an item still crosses the inflight barrier under its claim
  before typing, an untyped refusal still returns exactly once, and the
  lock order and ranked-waiter yield keep their current behavior. A wait
  that gives up after typing has begun would report the wrong outcome, so
  claim, typing, proof, and commit keep their current bounds.
- Both editions carry the parser and the managed drain loop, since Python
  is live parity for this code.

# Acceptance Criteria

- The captured 152-column frame, joined and split, reads idle in both
  editions whatever the terminal host reports, and a pane wide enough to
  keep its bottom rule reads idle too.
- Near misses fail closed: a draft in front of the notice, other wording,
  another file, text after the notice, no footer authority, and the notice
  quoted above a real draft, which stays staged.
- While a pane stays unready, another operation can take the lifecycle and
  delivery locks, locked attempts don't repeat at poll frequency, and the
  queued prompt types exactly once after the pane recovers. The tests
  prove this with conditions and call counts rather than wall-clock duty
  percentages, which a hot host would make flaky.
- Paths this change doesn't reroute are named as follow-up with their
  bounds, rather than left for the next stall to find.

# Notes

A redraw of the pane would probably clear the damaged cells at once, since
the notice persists only because an idle editor draws no new frame. That's
an operator recovery for a lane already stuck, not a substitute for reading
the frame correctly, and nothing in this issue deploys a patched build.
The paths this change doesn't reroute still wait inside one lock hold, and
each protects something extra with that lock, so none was a trivially safe
reroute. Goal holds the lifecycle lock for up to the 600-second send
deadline, and transient recovery uses the same shape for two seconds. A
start brief is the worst case at 900 seconds of readiness with no deadline,
so its queue and target waits have no total bound either; it needs a
generation-token recheck on each retake first. Bridge drains default to no
readiness wait but accept up to 30 seconds, while a single-shot reminder
wants clamping to one attempt rather than a loop, since its atomicity is
the point. Direct legacy and foreign delivery default to 900 seconds
holding the target lock, the migration health check to 300, and Python's
start brief and goal match the Rust shapes. Burst pacing deliberately
stays locked: it runs only between confirmed deliveries to a pane that was
ready, it's bounded at ten seconds, and releasing the pane there would let
another drainer type into the composer this drain is pacing against.
