---
title: 'agentctl-muse-settings-notice: a settings notice over the editor rule reads finished Muse lanes as working, and drains hold the locks while they wait'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-23T21:37:00+00:00
updated_at: 2026-12-24T07:12:00+00:00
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
  Status may read that repair, but nothing types on it: Muse repaints
  only changed cells, as review simulated from that cell diff, so a paste
  into the damaged frame leaves notice remnants beside the paste and
  quarantines the prompt. Every Muse typing baseline, the live model
  command included, forces a redraw, re-verifies the pin around the
  re-read, and pastes only into a frame that no longer needs repair.
  The signal goes to the pinned generation's whole process group, the
  way a terminal resize reaches a pane's foreground group, because the
  first live drain proved the pinned pid wasn't enough: it names Muse's
  launcher, which doesn't catch SIGWINCH, while the TUI under it in the
  same group does. One coherent observation re-proves the exact
  generation before anything is signalled, and the caller's own group
  refuses. A real draft that happens to be the notice text survives the
  redraw wrapped inside the editor, so the re-read separates it from
  damage; a redraw or re-read that fails leaves the prompt pending.
  The recovery ladder's redraw had the same pid-only defect and takes
  the same group path.
- Managed drains poll readiness without locks. One locked attempt does the
  housekeeping and types what it can, and while the pane isn't ready the
  caller waits lock-free, retaking the locks only when the pane looks
  possibly ready, when the record is replaced, when a bounded
  housekeeping interval elapses, or near the budget's end. Locked
  attempts keep the probe interval between them, except for that one
  final attempt when less than an interval is left, because sleeping
  would spend the budget it exists to use; and every attempt seeds the
  record identity it answered for, so a replacement during the first
  attempt can't become the gate's baseline. The lock-free
  look is only a gate, because the locked attempt rechecks the recipient
  and the screen before it claims anything. The gate can't see every
  change a locked attempt would act on — a staged pane recovering our own
  draft, a Codex draft appearing later, or a prompt arriving in the queue
  — so housekeeping bounds those at 30 seconds rather than the probe
  interval. A probe serving a real budget also keeps the composer-occupied
  ending of #1775 agentctl-drain-composer-wait-labelled-lock-wait where the
  old in-call wait had it, so a foreign draft doesn't hold a serial
  watcher pass as supposed busyness. Every readiness look the probe
  makes carries that ending, a slash with ordinary work behind it and
  the recheck after a yield included: the loop treats probe wording as
  a wait, and only a working pane holds a slash, so the delta review
  could otherwise put `/compact` in front of a prompt and restore the
  whole-budget wait on a draft. A genuine zero budget and a direct call
  keep probe wording.
- Queue semantics don't change. Recovery and expiry still run under the
  delivery lock, an item still crosses the inflight barrier under its claim
  before typing, an untyped refusal still returns exactly once, and the
  lock order and ranked-waiter yield keep their current behavior. A wait
  that gives up after typing has begun would report the wrong outcome, so
  claim, typing, proof, and commit keep their current bounds.
- Both editions carry the parser and the managed drain loop, since Python
  is live parity for this code.
- The hint table catches up with a ghost it never listed, which a
  finished pane exposed while this stack waited for its farm: Muse
  draws "Paste an image file path or URL into the prompt" in an empty
  152-column editor on a Linux host without a desktop clipboard, the
  plain status read held that pane staged, and three prompts queued
  behind text nobody typed while the terminal host said done. It
  isn't a rewording. The installed Muse's embedded hint table is
  exactly the 24 strings both editions now carry, Ctrl+V wording
  included, so one Muse chooses between the two image-paste
  sentences by clipboard availability and neither can retire while
  Muse draws it. The frame was intact — decorated
  top rule, bottom rule, one footer — so the settings-notice repair
  and its redraw don't belong here, and the queue semantics above
  don't move: status and the readiness gate simply stop calling the
  ghost a draft, so a patched drain types the queued prompts in their
  ordinary order. Real text keeps failing closed. Rust's ANSI
  editor read still decides first where it gets styling, so the
  ghost's own words in default intensity stay typed text there;
  Python has no ANSI editor-emptiness path, and the plain status
  read doesn't either, which is why the table has to carry the
  sentence at all.

# Acceptance Criteria

- The captured 152-column frame, joined and split, reads idle in both
  editions whatever the terminal host reports, and a pane wide enough to
  keep its bottom rule reads idle too.
- Near misses fail closed: a draft in front of the notice, other wording,
  another file, text after the notice, no footer authority, and the notice
  quoted above a real draft, which stays staged.
- While a pane stays unready, another operation can take the lifecycle and
  delivery locks in the uncontended case, locked attempts don't repeat at
  poll frequency, and the queued prompt types exactly once after the pane
  recovers. One locked attempt can still wait a long time for a contended
  target or queue lock, since this change doesn't shorten pre-typing lock
  bounds. The tests prove the lock-free wait with conditions and call
  counts rather than wall-clock duty percentages, which a hot host would
  make flaky.
- A baseline that sees a repaired frame doesn't paste until a clean
  re-read, in both editions, and the Python probe merge keeps every result
  fact the Rust merge keeps, a waiting send's superseded list included.
- The redraw itself reaches a process that isn't the pinned one: a real
  process group in each edition shows the catcher seeing SIGWINCH, a
  stale generation signalling nothing, and the caller's own group
  refusing. Fakes that repaint on request can't prove this, which is
  exactly how the pid-only signal passed review.
- Paths this change doesn't reroute are named as follow-up with their
  bounds, rather than left for the next stall to find.
- The captured image-paste frame reads idle in both editions and in
  the cross differential, the Ctrl+V wording still reads idle, and
  words around the ghost, a near-miss plural, its opening words in a
  wide pane, a collapsed paste and an ordinary draft all stay staged;
  a progress row above the ghost is a running turn, and the watcher's
  generic draft read agrees. A live dogfood then overtook the
  original no-drain wording here, so this criterion records what
  actually happened: patched Python read the finished pane idle and
  a bounded patched drain delivered its oldest prompt with screen
  proof, after which the installed older Rust build delivered the
  other three in order with journal proof. That proves the
  classifier and a patched Python drain on the real pane. It doesn't
  prove patched Rust live, since the installed build predates this
  stack, and nothing was deployed; the settings-notice lane's queue
  still moves only under a patched build someone is authorized to
  run.

# Notes

A group redraw does clear the damaged cells, with no resize at all, and
the typing baselines now ask for one themselves. A disposable Muse TUI
in a pty is the evidence rather than an assertion: SIGWINCH to its
launcher alone produced no output, SIGWINCH to the group repainted the
whole frame at the same size, cells an outside writer damaged over the
bottom rule cleared, and the notice's own words pasted as a real draft
stayed in the editor, wrapped inside both rules, after the same signal.
The live lane behind this delta showed the damage shape too — the
152-column unwrapped read was one 304-character line, the notice plus
the rule tail it overwrote, with a completed turn as the transcript's
last event and no notice anywhere in that transcript. Its queue wasn't
touched to learn any of this, and it still needs a patched build run by
someone authorized to drain it; restart and revive aren't the repair,
since neither is needed once the TUI can repaint and both would spend a
live session's background work on a screen defect. The parser is still
what lets
status and the readiness gate see the pane at all. Panes under about 95
columns lose the footer too and can't be repaired, which this issue doesn't
ask for. Nothing here deploys a patched build.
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
