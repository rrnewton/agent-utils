---
title: 'turn-state-state-failures: a turn scan counts only input it can prove and sees a tall queue'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T23:05:50+00:00
updated_at: 2026-12-13T23:05:50+00:00
closed_at: 2026-12-13T23:05:50+00:00
---

# Description

[spacecraft-preview] `rs/agentctl/src/turn_state.rs` is the Rust-only turn
scan behind status and list `turn`, the send queued-behind-turn warning,
watcher turn-queued, headless and auto-interrupt findings,
`interrupt_and_deliver`, queued UI entries and the stillness mask. Counting
Muse `├` and wrapped items does not change #694 muse-bridge-watch-queue
queued timing or turn-end semantics. The substance is that module, small
watcher and interrupt callers, tests, guide, the harness support matrix,
changelog and version copies. Harness detection does change, so the matrix
is updated in the same commit, although no supported cell moves. No flag,
configuration or Python turn object. The audit probed every case below on
`dc002501a`; this branch is the local `origin/main` at dispatch,
`f0994672b`, three farmd commits later with no agentctl change, and a static
red probe named each shape again before the fix. Held #3043
shepherd-state-failures, #3044 worker-repair-registry-parity and #3045
headless-control-stale-requests are excluded apart from guide, changelog and
version copies, and `subagents.rs` away from the interrupt, so this lands
after them or is rebased carefully.

Damaged queue items were deliverable. `queue_item` was an unbounded loose
`read_to_string` and JSON read, `waiting` rose before it, and an unreadable
item was not set aside, so `deliverable` rose too. Each alone in `inbox/`
read one waiting and one deliverable: corrupt, an array, no, empty or blank
text, bad delivery attempts, a directory, a dangling link, a sealed file, a
non-UTF-8 `.json` name no drain can see, and a corrupt item with a tombstone.
A linked good item was followed and counted urgent, corrupt `inflight/`
waited, and a good item beside two bad ones had no error anywhere. That was
not cosmetic: the auto-interrupt reason and `interrupt_and_deliver` took
their queued input from `deliverable`, so a corrupt-only queue beside a
still turn supplied the input for an Escape no drain would type, and a
headless idle agent was called undelivered work.

Whole lanes vanished and pipes hung. A `read_dir` error was empty and its
entries were flattened, so a sealed, file or dangling inbox, a file or
sealed queue root and sealed processed read as nothing, while a linked inbox
was read from outside. A sealed `cancel/` holding a tombstone still proved
its item deliverable, because a failed metadata inspection was no evidence.
A pipe in `inbox/` or `processed/` passed an outer two-second timeout in
the watcher observation, the status and list turn view and the
post-delivery send warning.

The 2,000 cap was exact-looking and read-dir-ordered. `take(2000)` ran on
unsorted names before metadata or reads and `Backlog` carried no truncation
or errors, so 2,005 inbox items read exactly 2,000 with the wrong oldest,
2,005 processed read 2,000 sent, and 2,000 old processed names could crowd
out this turn's entirely. One identifier in inbox, inbox.v2, inflight and
processed counted three waiting, two deliverable and one sent. Processed
corrupt, absent-time and text-time items vanished beside a good one, although
waiting items fell back to file time and the queue order documents the legacy
shape. A future time read age zero and `-1e308` an oldest age of `1e308`.

Ordinary tall and wrapped queues needed no damage. Only the bottom 60 rows
were read, heading and running row included: Codex with 18 three-row prompts
lost its running row, 20 such prompts or 70 one-row Codex or Muse prompts
read no queue at all. Muse `├ first`, a wrapped row and `└ second` read one
exact item with no preview, `└` with a wrapped row read one of two, and the
stillness mask left wrapped and later rows in both cases, so queue growth
reset auto-interrupt stillness, the exact thing masking exists to stop. A
Muse heading with no items was one exact item. Status could omit `turn`, a
send give no warning, turn-queued and the auto-interrupt see no input, and a
watched interrupt recheck read a tall running turn as moved or ended. An old
Codex block 80 output rows above the bottom correctly read nothing, so the
window could not simply widen.

Small lies stood beside them. `non-urgent:`, `not-urgent:`, `no-urgent:`,
`isn't urgent:` and `never urgent:` were urgent and shortened the
auto-interrupt wait, mismatched `(urgent]` and `[urgent)` counted, `inf
tokens` was `u64::MAX`, `1e3k tokens` a million, and `format_age(inf)`
saturated to a huge hour count.

# Design

`Backlog` carries bounded `errors`, skipped when empty, at most 16 named on
one sanitised line each with `errors_omitted` past them. Every count is of
proved items. A missing queue or lane alone is empty; a root or lane that is
a file, a link or uninspectable, a lane that cannot be listed, a non-UTF-8
`.json` name, per-item damage, unreadable set-aside evidence, a duplicate
that stands and a cap are named, and proved neighbours survive. Directory
privacy stays the drain's and status probe's own judgement, not a read-only
scan's repair or second refusal.

Names are enumerated in the drain's `*.json` selection and sorted first, in
inbox, inbox.v2, inflight and processed. Processed names stand in every scan
so a Muse step timer cannot hide a pending copy; only a turn start stats or
reads them. An identifier in several enumerated phases is looked at again
five times 20 ms apart, the #3041 settled pattern, while a rename can
explain it. What stands is named with its phases and none of its copies
counted. A copy in `cancelled/` is the set-aside rule's, not a duplicate.
No lock is taken, so a watcher never holds up a drain, and an item that
disappears between listing and reading is a move, not damage.

At most 2,000 eligible items a lane are read, the first by name, with the
enumerated or relevant total named in the truncation. Processed items are
inspected and put through the file-time filter before the cap. The drain's
`load_message` and `delivery_attempts` prove an item: a regular file owned
by the caller through no link, never a pipe, a JSON object with a nonempty
string text and valid attempts. A blank text is damage under
`stored_undeliverable` with no size limit, unless a stranded paste is
already in the pane as the interactive drain judges it. Wrong stored
identifiers, duplicate JSON keys and hidden names keep the drain's answers.
No new size cap is invented, because prompts have no bounded writer and the
drain reads the same file.

Set-aside evidence is proved before the queue's rule is asked. `cancel/` and
`cancelled/` must each be a directory or missing once, and both entries for
a pending item must be inspectable, a sealed directory named once however
many items it leaves unproved. An item whose evidence cannot be read is
waiting and never deliverable or urgent. A readable tombstone, a cancelled
copy, a passed deadline and an invalid `not_after` keep the queue's own
answers, with no error invented for them.

A usable numeric `queued_at` places an item, a future one at age zero. An
absent or text one is placed quietly by file time. A negative, uncountable
or other non-numeric one is named and placed the same way, and an item
neither time can place is named with its age unknown, never zero. Processed
items use the same rule after the file-time prefilter.

`turn_document` carries `queue_errors` and `queue_errors_omitted` when they
stand, and `summary` says `queue scan incomplete:` with the first error and
how many more, even when proved counts are zero. A running turn therefore
names its damage; damage beside an idle screen makes no turn. Interactive
turn-queued takes the summary, and headless turn, takeover, idle-queue and
auto-interrupt findings name the incomplete scan when they fire for their
own reasons. No new watcher episode kind is made for errors alone. The
auto-interrupt acts only on proved screen and queue input.
`interrupt_and_deliver` presses nothing for a corrupt-only queue, names the
errors in its report and detail, and keeps proved deliverable as the drain's
typed limit under truncation: the proved part is drained inside the existing
deadline and the unread rest stays for the next delivery.

One block parser serves `read_screen` and `without_queue`. Codex blocks are
their heading and contiguous indented items, wrapped rows, elisions and edit
hint, no item below the hint. Muse items are `├` or `└` rows with indented
wrapped rows and blank rows only between block rows; a heading alone is one
or more, not exact, and a Codex heading drawing no item proves none. Blocks
are parsed over the whole 200-line read and are current when they prove input
and end in the bottom 60 rows, or stand directly above a current block with
only blank rows between, as Codex's two tall queues do. The running row is
searched in the bottom 60 rows current blocks do not take; Claude Code's
footer and queued hint keep their bottom windows. The mask removes every
parsed block, current or old, and the Claude hint, so wrapped or tall growth
changes no quiet row.

Urgent markers need a colon or matching brackets and no negation in their
clause, the last four words before the marker, so `not really urgent:` and
`no longer urgent:` are not urgent and `not stale, urgent:` is. Token
counters are finite plain decimals within a countable range, and a
non-finite or uncountable age is `unknown`.

The guide turn example's terms, the matrix busy and idle row, the changelog
and version copies name this. Agentctl 0.4.3, the patch from this base, in
every copy.

# Acceptance Criteria

- Corrupt, array, no, empty and blank text, bad attempts, directory,
  dangling and linked items, a sealed file, inbox and processed pipes on
  timed threads, a non-UTF-8 name, corrupt inflight and a corrupt item with
  a tombstone count nothing and are named; a good neighbour survives, errors
  are bounded with omitted counted, and a newline in a name stays one line.
- A missing queue is empty. Sealed, file, dangling and linked lanes, sealed
  processed, a file, dangling or sealed root, sealed tombstone evidence and
  a cancelled-evidence file are named, other lanes survive, and unreadable
  evidence proves no deliverable or urgent item.
- Two thousand and five inbox items and 2,000 old plus 2,005 relevant
  processed items read the first 2,000 by name in each lane with both
  truncations named and no unread damage invented. A settled rename is
  waited out under a bound, a four-phase identifier is named with none of
  its copies counted with or without a turn start, and legacy, negative,
  future and invalid-deadline times read as designed.
- Tall Codex and Muse queues, Codex's two tall queues, `├` and `└` wrapped
  Muse items, a heading alone inexact, an old block rejected, fixtures
  unchanged, and `without_queue` and `quiet_rows` unchanged by wrapped or
  tall queue growth.
- Negated and mismatched urgent markers, positive clauses, finite
  plain-decimal tokens and unknown uncountable ages.
- Watcher tests prove headless turn, takeover and idle findings name damage,
  errors alone make no episode, a phantom queue never auto-interrupts and a
  proved one names its damage. A real status and interrupt test proves a
  corrupt-only queue is zero with `queue_errors` and presses no key.

# Notes

[spacecraft-preview] Resolution: a turn scan counts only proved screen and
queue input, names what it cannot prove, sees tall and wrapped queues
through one parser, and lets no phantom prompt press Escape; agentctl
0.4.3 in every copy.

Residuals, named rather than hidden. #694 muse-bridge-watch-queue still owns
Muse queued timing and turn-end semantics. A composer draft whose marker a
60-row continuation pushes out of the window is still unseen: no
trailing-continuation anchor was proved safe against a transcript prompt,
and a visible editor may scroll or collapse such a draft, so a tall draft
can still be merged by an interrupt the other guards allow. A block cut off
by the 200-line read is only what was read, a queue block quoted at column
zero near the bottom can still read as drawn, and a Muse wrapped row is an
indented row under an item, as its verified editor reader accepts. Claude
Code's hint and footer keep their windows.

The drain's remaining filing rules are not a scan's: an untypable raw slash
command, an item out of interactive attempts and a text too large for one
typed prompt can still count deliverable, the last because a headless queue
takes it, while bad attempts are damage although a headless wrapper would
read them as zero. A failed copy beside a pending one is not enumerated, as
a drain still types the pending copy. The processed file-time prefilter can
hide a prompt queued during the turn after a clock step or a restored file,
and corrupt processed items older than the filter are not read. One prompt
file and a lane's name list are unbounded, a duplicate costs up to 100 ms of
settled looks, and a list deadline is still checked before the turn read,
not inside it. Status's own queue validation can error a row before its turn
for some lane damage, named as its probe error. `set_aside_reason` itself
still reads a failed inspection as no evidence in the drain. Errors past 16
are a count, a long path can be cut at 512 characters, and no watcher
episode fires for queue errors alone.
