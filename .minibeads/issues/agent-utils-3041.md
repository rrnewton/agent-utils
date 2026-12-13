---
title: 'headless-turnover-state-failures: a headless turnover acts only on state it can prove'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T20:34:07+00:00
updated_at: 2026-12-13T20:34:07+00:00
closed_at: 2026-12-13T20:34:07+00:00
---

# Description

[spacecraft-preview] `agentctl turnover` (#686 agent-turnover) continues a
headless agent in a fresh harness session that reads one handoff first. It
is Rust-only, in `rs/agentctl/src/subagents/headless/turnover.rs`, with the
fake-headless integration test in `rs/agentctl/tests/headless_turnover.rs`.
The worst defects needed no damage at all: the recovery a timeout promises
did not work, the request could vanish from the journal, an abort left it
live, an alias split the state, concurrent commands raced, and the fence
dropped before the handoff prompt stood. State damage then let an unknown
phase report success and an empty new session stop the wrapper. Every case
below was traced in the code on the base, and a static red probe named each
shape before the fix; the supervisor race at the fence is inferred from the
code, not raced.

Promised recovery did not work. A timeout said to rerun with `--no-ask`,
but an existing `asking` journal ignored both `--no-ask` and
`--handoff-file` and always waited for the agent again. The request could
vanish from the journal too: the journal was written before the randomly
identified request was queued, and its identifier recorded only after
queueing, so a send failure or a crash left `asking` with no request to
repair or cancel. An abort removed only the journal, so a pending request
could later reach the agent, or a reused handoff number receive the old
nonce.

Aliases split state. The journal used the caller's old alias, while
handoffs and lineage used the canonical record name, so a later canonical
command could miss the journal and begin again. Turnovers were not
serialised either: concurrent commands could choose the same handoff,
replace each other's journal, queue two requests, or race the switch, the
feeding and the journal removal.

Unknown phases succeeded. Any phase other than the four tested values fell
through to `starting`: the wrapper was started or accepted, the journal
removed, and `turned_over:true` reported. Journal fields were barely
checked, only schema and token proved, so empty or equal sessions, another
name, an arbitrary handoff path, a bad nonce, digest, prompt identifier or
systemd unit could drive effects; an empty new session stopped the wrapper
and then wrote that empty session. The current session was not proved: a
same-token session change during asking or capture was ignored, and
switching stopped the current wrapper, checked writers of the journal's
old session, and lost current-session work. A pause was checked only at
creation, so a later pause stopped neither capture, switching, feeding nor
restarting, and a damaged non-object headless spec made marker and session
writes silent no-ops.

The fence dropped too early. Switching cleared the turnover mark before
the handoff prompt was queued, so a supervisor could restart the wrapper
and drain waiting messages into the fresh session first. Handoffs were
trusted after capture: empty supplied handoffs and nonce-only agent
handoffs passed, missing, changed or non-UTF-8 handoffs were discovered
only during feeding, after switching, and the recorded SHA-256 was never
checked. Queue states were flattened: any existing prompt identifier
suppressed queueing, cancelled and failed included, and cancelled or
failed requests left plain reruns waiting without a named reason. Wrapper
identity was ignored: status answers include the session, but awaiting and
starting did not check it, so a live old-session wrapper could satisfy
`already_running`.

Files and tools were unbounded. Journal and handoff reads followed links
and could block on pipes or exhaust memory, handoff creation was not
synced, and mechanical Git calls and `systemctl start` had no time or
output bound. Mechanical handoffs could misstate evidence: event errors
became none, queue errors zero, and assistant messages were not filtered
to the old session, so a fresh session could inherit quotes from its
predecessor attributed to itself. Handoff numbering failed open: directory
errors returned one, entry errors were skipped, and `u64::MAX.md`
overflowed.

# Design

Keep the schema, phases, CLI and wrapper protocol. No harness support
moves, so no matrix cell changes. Canonicalise the record name first, then
take a private per-agent turnover try-lock, `locks/NAME.turnover.lock`, for
the whole command, abort included, refusing a concurrent turnover by name.
It has no old layout form, as the viewer lock has none, its guard is
unregistered so threads of one process contend too, and no other path takes
it: a contender refuses at once and a try is not a wait, so the holder's
turnover-to-lifecycle-to-queue order inverts nothing. The queue delivery
lock a feeding takes stands after the lifecycle lock in the one order, a
cancel waits for no lock, and the lineage append keeps its own bounded
lock where it always stood. Under that lock every known old name (the
caller's, the record's name history and the former names it evicted) is
looked at too, because an older build journalled in flight under the
caller's alias: a journal proved another generation's by its token is
left where it stands, one that cannot be read refuses by name, this
record's one old-name journal is proved and moved to the canonical path
with one rename, and two journals of one record are refused by name
instead of guessed between.

Checked file-local reads. The journal is a private owner regular file of
strict JSON, duplicate keys refused, capped at 64 KiB, and a writer refuses
an encoded journal past the cap. Internal handoffs are owner regular files
capped at 4 MiB, with no private-mode rule because agents may create them
under a normal umask inside a private directory. A supplied source may be a
readable link, with no owner rule, but must resolve to a bounded regular
file. `O_NONBLOCK` rejects a pipe by type instead of hanging, and a link
where an internal file belongs, a hard-linked or public journal, an
oversize file and a length changed while reading are refused before
effects. A handoff written here is synced with its directory before a
journal names it, and a removed journal's directory is published.

One journal shape per phase. The canonical name, a token, valid unequal
sessions where the phase has two, a UUID nonce, the handoff kind, a sane
time, the digest, the request and prompt identifiers and a plausible
headless unit or none are proved, a known field of another phase refused
with the rest, an older build's honest shapes included (the timeout flag
its wrapper-exited capture kept through every later phase of an agent
handoff is dropped, not damaged), and the handoff derived under the current
registry from a
validated `.lineage/NAME/handoffs/<positive>.md` suffix, so a registry that
moved keeps its journals and an arbitrary path is never followed. Unknown
keys are preserved. A request identifier is the one the nonce names or the
generated shape an older build queued, and an item under either is proved
to carry this turnover's request before it is waited on or cancelled, so a
damaged journal cannot aim an abort at another message. A future start time
is left alone: nothing is judged by it, and a clock that jumped is not
corrupt. The record is proved at entry and again under every lock that
writes it, and on every poll of the wait: its token, a running wrapper spec
object, no pause, the phase's old session before the switch and its new one
after it, either while switching, and no mark but this turnover's own once
one may stand. An abort keeps its older terms: it is the remedy a replaced
record names, so token, pause and session do not hold it. It is narrower
than that alone: entry still requires the current record to be headless
with a harness this build serves, and the journal's sessions are judged
by the current record's harness, so some replaced records still cannot
abort through the tool and their journal is removed by hand.

`turnover-request-<nonce>` is recorded before queueing. A rerun repairs it
where no item or tombstone names it, re-proving the record under the
lifecycle lock at the request's own lock rank (#2834 agentctl-delivery-lag) and refusing a wrapper
proved to run another session; it waits where the request is pending, in
flight or processed, and names a cancelled, tombstoned or failed one with
the `--no-ask` and `--abort` remedies, at entry and while waiting. For a
legacy journal without an identifier, the pending and in-flight items are
scanned for the exact nonce line and request text before another request is
queued; an unreadable waiting item or two matches are refused instead of
guessed at. An abort and a conversion cancel the known request first.
Every queue item a turnover judges is read with agent-queue's bounded
settled looks, exposed for the purpose beside the document the settled
look read: a wrapper draining the request or the prompt between phases
is waited out, and a duplicated or damaged identifier that still stands
after the bound fails.

`--no-ask` and `--handoff-file` are honoured during `asking`. A supplied
file is proved first, the old request is cancelled, a different handoff
number allocated past both the directory and the old number, the
replacement written and synced, and only then is `captured` published; a
mechanical handoff is assembled after the cancellation and its queue count
excludes that request by identifier, so it does not name the request just
set aside even where a drain's lock left it only tombstoned. Every kind needs a nonempty body
and an agent's its final nonce. UTF-8, content and digest are verified
before a marker, a stop, a feeding or a starting effect, and again after
the stop. A handoff still being written, or unreadable while the agent may
yet replace it, is waited on and named in the timeout; a nonce-only answer
is refused at once.

The turnover mark stands through feeding. Under the lifecycle lock the
handoff and record are proved, a wrapper proved to run another session or
not answering is refused, a pending, in-flight or processed prompt is
proved whole against the prompt this turnover would queue for the
digest-verified handoff (a known old name it was fed under, an older
build's digestless long shape, and the queue's shown-controls transform
included), and a cancelled, tombstoned or failed one is refused with the
journal and any mark as they were found. A journal with no mark is fenced
again only where a prompt must be queued, before an absent prompt is
queued under its fixed identifier (a `starting` prompt that went missing
is repaired the same way, and only that `starting` is held by a refused
sender, #2590 headless-wrapper-starves-normal-sends), so a normal `starting` gains no new mark
from a refusal. The mark is cleared under that lock only after the prompt
stands and `starting` is durable. A running wrapper is accepted only when
its status session is the new session, before and after a start, and
switching judges the old session the same way, the stop itself refusing a
status or stop answer that is not `ok`; in switching, feeding and
starting a refusing or unreachable socket is named, never read as either
a wrapper or none, while the wait polls it and a request repair queues
durably whether or not it answers, refusing only a wrapper proved to run
another session. A long handoff's prompt names its digest beside its path.

Git and systemctl work is bounded through the control commands' own capture:
each mechanical Git call has a time bound, is quoted to a named bound with
its truncation stated, and is judged on its own, and `systemctl --user
start` has a generous finite bound and a bounded error. Unavailable
mechanical evidence is named unavailable, event and queue errors included,
and only exact old-session assistant events are quoted. Handoff numbering
refuses an unreadable directory or entry, a number no `u64` holds and
`u64::MAX` itself.

The guide, the registry layout's lock list, the turnover help and its flags
say the new terms. Nothing else names a journal phase, a cap or a looser
file contract.

# Acceptance Criteria

- Unit cases for one journal shape per phase and every damaged field,
  legacy shapes and unknown keys kept, the handoff derived under the
  current registry; checked reads refusing links, pipes, modes, hard links
  and oversize while a supplied link and a normal-umask handoff stand;
  strict JSON; numbering past a replacement and at `u64::MAX`; empty and
  nonce-only handoffs; a standing prompt proved whole under a known old
  name, in an older long shape and under the shown-controls transform, a
  truncated one refused, and a replaced request not counted; agent-queue's
  settled looks waiting out a move and still refusing a duplicate;
  mechanical session filtering; and bounded Git
  truncation, failure, a wedged call and a missing program.
- The fake-headless integration test keeps its successful mechanical,
  late-handoff and agent-handoff flows, and adds an older build's alias
  journal moved canonically and waited on, two journals refused, a reused
  name's journal left, the timeout flag past `asking`, alias use journalling
  canonically, request repair under the same identifier, a cancelled
  request named and then converted with `--no-ask` to a different handoff
  number, a legacy waiting request found by nonce, concurrent refusal of
  an abort, abort cancellation, an empty supplied file, unknown phase,
  equal and empty sessions, session and digest drift, a socket refusing status in switching and a later pause
  with the journal intact and no mark, a cancelled prompt in a markless
  `starting` gaining no mark, and a cancelled prompt and a wrong-session
  wrapper status under a mark that stands, then the honest
  feeding reading the handoff first.

# Notes

[spacecraft-preview] Filed and closed here: the number assigned at dispatch,
free across every local and remote ref and every worktree head and their
issue trees when checked on `3d142c4c9`, the local `origin/main` at dispatch,
and rechecked before committing. agentctl 0.3.26, the patch from this base,
in every copy.

Residuals, named not hidden. Messages delivered while the agent is still
writing its handoff remain a wrapper-protocol problem; this fix does not
claim to fence them. A rename during an unfenced asking phase (its journal then names the
record and handoff of the name it began under, and is refused by name
rather than begun again), a journal under a name the record no longer
keeps and the caller does not use, two journals of one record or a
damaged journal under a known old name (refused by name, removed by
hand), a long prompt queued before the registry moved, naming the old
handoff path, a same-account replacement between checks, a same-length rewrite during a
checked read, and unvalidated parents of the lineage and queue roots remain.
A request an older build delivered and then lost the identifier of is not
scanned for among the processed items, so it may be asked once more under the
recorded identifier; a request already in flight or processed keeps the turn
it began, which a conversion's switch still stops at a boundary, and an
agent that writes its nonce line before its body is refused as nonce-only. A
legacy feeding with no prompt, whose wrapper already runs the new session,
is fenced again on the record before the prompt is queued, but that wrapper
read the mark only at launch, so messages it drains first are not recovered. Long handoffs can change
after feeding, although the prompt names their digest; a changed handoff in
`starting` is refused even where its inline prompt was already processed,
and the operator restores the file or removes the journal by hand. A journal
already oversize, public, hard-linked or of an unproved shape is unrepairable
through the tool, an abort included. A wrapper too old to name its session in
a status answer is refused rather than accepted, a refusing or unreachable wrapper in
switching, feeding or starting is a retryable refusal where the old code started beside
it, and the bounded subprocess capture is the Linux control one, so
mechanical Git evidence elsewhere reads unavailable by name. A stop during
asking still archives the record away from its journal, lineage appends stay
advisory warnings, and handoff and journal caps refuse loudly rather than
truncating state an operator may still need.
