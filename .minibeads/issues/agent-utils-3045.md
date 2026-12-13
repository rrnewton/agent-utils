---
title: 'headless-control-stale-requests: a control timeout is a verdict, never a stale request'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T22:29:30+00:00
updated_at: 2026-12-13T22:29:30+00:00
closed_at: 2026-12-13T22:29:30+00:00
---

# Description

[spacecraft-preview] The headless wrapper's control socket
(`rs/agentctl/src/headless/control.rs`), its wrapper entry, approval and
Muse ingestion, and its console, takeover and headless callers. It is
Rust-only; Python serves no `control.sock`. The substance is those files,
turnover and revive's recorded-stop clears, tests, the guide, changelog
and version copies. No new flag, configuration key, operation or harness
support, and no matrix cell moves: every harness gets the same transport,
and Muse's approval reason is bounded as Claude's already was. The audit
probed every case below on the base with the real transport and marker,
and a static red probe named each shape again before the fix. Held #3014,
#3043 shepherd-state-failures, Discord #360 and #3044
worker-repair-registry-parity are excluded apart from guide, changelog and
version copies; open #2742 is launch-socket waiting only, and #2695 named
exit handling past the answer wait and fixed `stop` alone.

A retryable timeout did not cancel. The channel was unbounded, the
connection answered `ok: false, retryable: true` after fifteen seconds,
and the request stayed queued with no cancellation or deadline check at
the loop. Exit handling can starve that loop past the wait, and a
harness-line backlog is the same FIFO. A takeover whose hold timed out
proceeded unheld and its release was a no-op, so the stale hold could
execute with nobody to release deliveries. The console said not queued
and restored the buffer, then the original queued and re-Enter duplicated
the owner's turn, with no idempotency key. An approval, relaunch or
release likewise applied after a refusal. Short callers were worse: wake
and status probes waited two or ten seconds against the server's fifteen,
and the server never learned them.

Claimed was not pending, under the same retryable lie. An interrupt sends
the harness line, queues the follow-up console turn or sets the thirty
second hold, then defers its reply until the harness answers or exits. A
harness silent past the wait answered retryable, the console printed not
interrupted though the interrupt and message had applied, and a retry
interrupted again or duplicated the message.

A dead peer passed proof. A request kept a bare process and user ID, and
approval and console judged `/proc` at execution: an exited descendant
has no ancestry, environment or control group left, so a harness tool
that connected, wrote and exited before the loop drained was accepted.
Within the stated model — accident and posted instructions, not a hostile
process of the same user — that is the guard failing. A reused ID judged
a different process too.

One 64 KiB cap was reused both ways as a truncation, not a refusal. A
legal 48 KiB console line of backslashes is 98,366 wire bytes, and a
control character escapes six to one; two 36 KiB relaunch arguments are
73,802, against a spec allowing 64 KiB an argument and 256 KiB in all,
so a large-prompt agent's `/model` could never work. Nine approvals at
their own caps are 66,418 bytes and read as an unreadable answer, the
pending count was uncapped, Muse's reviewer reason and display fields
were unbounded, and an interrupt response is raw harness JSON.
Conversely valid JSON padded to the cap plus garbage was taken, garbage
unread; non-UTF-8 got no answer; a duplicate `op` was last-wins; the
client had no preflight.

Timeouts were inactivity and admission unbounded. Per-syscall socket
timeouts at both ends let a 300 ms client take 1.441 seconds at a byte
every 120 ms, the server's five second read the same shape, and a flood
left 32 of 32 abandoned requests queued.

The stop marker's state failures read as ordinary answers. Presence was
`is_ok()`, so a sealed parent read no stop. A directory or read-only
directory marker's clear swallowed its error, so the wrapper said now
consumed at every start and an explicit launch, handback, turnover or
revive cleared silently before the wrapper exited at once. The write's
predictable temp was created and truncated, not exclusive, so a planted
hard link truncated its victim and the marker inherited 0644 despite the
0600 promise; the file was synced and the directory never. A pipe,
dangling link or directory all read present, fail-closed for a launch
but never named damage by a clear or consume.

# Design

One atomic request state: pending, claimed or cancelled. The loop claims
at `Wrapper::control` entry or drops the request unrun. When a wait ends,
or the loop stops holding a request, a pending request is cancelled and
answered `class: "not_run"`, `retryable: true`; a claimed one is
`class: "outcome_unknown"`, `retryable: false`, taken up and may have
applied, and an answer that landed as the wait ended wins. The frame
carries `wait_ms`, additive and removed before the loop sees the body, so
an older wrapper ignores it and a new server waits fifteen seconds at
most, inside a shorter caller's wait by 250 ms or half of it where the
margin would leave less. No named wait keeps fifteen seconds. `stop`
bypass is unchanged, and a stop is idempotent, so its caller asks an
outcome-unknown stop again as it does a retryable one.

Callers say only what was proved. The client itself distinguishes
`NotRunning`, `NotSent` — preflight, connection or an unfinished write,
whose newline is the last byte, so nothing ran — and `Unreachable`, a
complete line sent with no proper answer, which may have applied. The
console keeps an unknown line in the editor and names the duplicate risk
instead of not queued, and an unknown interrupt is never not interrupted.
CLI control, relaunch, approval and wake errors are refused only where a
refusal was proved. A takeover proceeds unheld only on an older wrapper's
unknown op: every other unheld answer refuses, a hold taken up without an
answer is released first, and a release not run is asked again up to three
times, bounded, since it was certainly not run.

The peer is `(pid, starttime_ticks, uid)`, proved at connect from
`SO_PEERCRED` and that process's live generation; a zombie or unreadable
process is no peer. Approval and console proof requires the same live
generation on both sides of the ancestry, control-group and agent checks,
so a process that exits or is reused while `/proc` is read is refused
rather than judged by what is left. The console's own-user check reads the
same proved peer.

One deadline reader and writer serve both ends: the socket timeout is the
time left at every syscall, a complete line within its cap, and too-large,
trailing, incomplete, deadline and I/O failures named. JSON is strict:
UTF-8, no duplicate key at any depth, nothing after the document in the
line. Request and response caps are separate constants, 2 MiB each. The
request cap is derived from the worst spec — 256 KiB of arguments at six
wire bytes a control character, plus renderer additions — and the worst
48 KiB console line beside it; the client refuses larger before
connecting. Approval summary, detail and reason arrive bounded, Muse's
reason now through Claude's masked denial text, and tool, reason type,
blocked path and tool-use ID are bounded at ingestion in the wrapper,
whichever harness asked, while what an answer must echo is never cut. An
approvals backlog lists the oldest rows that fit one response whole, with
`pending` and `omitted` naming the rest through the CLI; any other answer
past the cap becomes `response_too_large`, not retryable, since the
request may have applied. Thirty-two non-stop requests may be queued or
inside the loop at once, a guard decrementing on drop, cancelled requests
still in the channel included; a further one is `busy` unrun and a stop is
never behind the cap. An accept error sleeps rather than spinning.

The marker answers `io::Result<bool>`: only absence is false, a regular
file is the stop whatever its bytes say, and a sealed directory, directory,
link or pipe errors by name. A clear answers a result, absence and a race
already cleared, damage and a removal that did not happen errors, the
directory synced after a removal. It is propagated when a start consumes a
stop, when a completed stop clears its own, and at explicit launch,
handback, turnover and archived revive; status names
`stop_requested_error` in the row instead of no stop. Mid-run, a stop flag
already set needs no marker read, and without one an unproved marker errors
rather than reading absent. The write makes a private temp exclusively,
stepping over planted names, hard links included, renames it into place at
0600 and syncs file and directory.

The guide and changelog name these terms. Agentctl 0.4.2, the patch from
this base, in every copy.

# Acceptance Criteria

- A starved hold and console line are `not_run` and claim neither at the
  transport, and at the real loop held in exit handling no stale hold or
  line applies when it resumes. A claimed deferred request and a real
  interrupt on a silent harness, its message queued, are
  `outcome_unknown`, never retryable. A loop that stops holding a pending
  request answers not run and a claimed one unknown. Caller waits pin
  fifteen seconds, a two second probe and a short wait.
- Console wording pins not queued and not interrupted only where proved,
  unknown with the duplicate risk otherwise. A takeover refuses a hold not
  run with no stop sent, releases an unknown hold and asks a release not
  run again, and still watches an older wrapper's unknown op to its stop.
- A dead child and a reused ID are refused by generation, a live peer
  carries its ticks and user, and a child that writes a console line and
  exits behind exit handling is refused at the real loop, its line nowhere
  in the queue.
- 48 KiB of escaped console text, four 64 KiB relaunch arguments and
  twelve approvals at their caps travel whole; a backlog lists what fits
  oldest first and names pending and omitted; an answer past the cap is a
  definite unknown and the client refuses its own oversize before
  connecting. Trailing bytes, garbage in the line, padding past the old
  cap, a duplicate `op`, non-UTF-8, empty, non-object, a bad `wait_ms`, an
  incomplete line and cap plus one are refused by name, nothing queued.
- A trickle meets one deadline in the shared reader and at the client, an
  oversize answer is unreachable by name, thirty-two held requests make
  the next `busy` while a stop is answered, and their places return on
  drop.
- The marker pins absent, private mode, a torn regular file, a read-only
  clear that stands, directory, dangling link and pipe damage, a sealed
  directory, and planted hard links stepped over with the victim whole; a
  damaged marker refuses a real start by name with no harness run. Muse's
  reviewer reason is bounded and masked.

# Notes

[spacecraft-preview] Resolution: a timeout cancels what was not taken up
and names what may have applied, inside the caller's wait and a bounded
queue; frames are whole, strict and capped from their legal writers, with
approvals listing what fits; a peer is one live generation at connect and
execution; and the recorded stop is proved, private and cleared only where
the clear landed. Agentctl 0.4.2 in every copy.

Residuals, named rather than hidden. Compatibility is one build deep in
each direction. An older wrapper ignores `wait_ms`, keeps its fifteen
second retryable timeout and stale queue, and truncates a large frame
generically, so a new client can still be lied to by the wrapper it has
not yet replaced; capability is not probed. An older client names no wait,
so its request keeps fifteen seconds and can execute after a short probe
of that build gave up, though never after the server's own verdict. A
cancelled request sits in the channel until the loop drains it, counting
under the cap, so a loop starved long enough answers `busy` rather than
queueing more memory; deferred interrupts are not queued and their guard
drops when control returns, so a silent harness can accumulate claimed
interrupt replies one loop pass at a time. A release asked three times can
still fail — a full queue at once, a starved loop over three waits — and
deliveries then stand held until a person or a restart ends it.

The transport is bounded, not a boundary against the same user. A thread
still serves each connection while it reads, so same-user connections can
spend threads and five second deadlines beside the thirty-two queued
bodies; a socket squatter, the bind-then-chmod race in an owner-only
directory, and removing a regular file at the socket path under the
headless lock stand as they did. Standard-library connect has no deadline
of its own, so a full backlog can outlast the caller's before the write
deadline begins judging. Bytes sent only after a line was read whole are
not seen. Only approval and console input prove a peer: wake, status,
hold, release, relaunch, a bare interrupt and stop rest on the socket's
mode, and the peer proof itself reads `/proc` in pieces, proved on both
sides but not one atomic snapshot of an ancestry. A wrapper I/O error
inside control still ends the loop; its claimed caller now gets an unknown
rather than no verdict. A standing accept refusal sleeps between attempts
and serves nothing meanwhile.

Bounds have edges. A rendered relaunch past 2 MiB — past the spec's own
256 KiB and every ordinary addition — is refused before connecting and
wants a wrapper restart instead. Omitted approvals cannot be listed until
the oldest settle, though the event log names them and an answer by ID
still works; a refused approval's ID list, an event's uncut request ID,
input, requirement and choices, and a harness line itself remain unbounded
where they are stored, and a response they swell past the cap is a definite
unknown rather than the refusal it was. An interrupt whose follow-up
console line is refused still loses that refusal in its deferred answer,
the refusal event beside it.

The marker's regular file is the stop whatever its bytes, owner or mode
say. A write replaces a pipe or link and refuses a directory at the rename;
a directory sync that fails after the rename reports the stop unrecorded
while it stands. Handback clears after its mark is removed and archived
revive after the record is restored running, so a clear error there leaves
a stopped agent a person must start or revive again, named rather than
launched into a marker. A marker damaged mid-run ends the wrapper on the
error instead of reading no stop, and its supervisor meets the same name
at the next start.
