---
title: 'chat-health-reply-evidence: chat health and latency read the replies actually sent, and no marker or small state file hangs them'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T17:30:26+00:00
updated_at: 2026-12-13T17:30:26+00:00
closed_at: 2026-12-13T17:30:26+00:00
---

# Description

[spacecraft-preview] `rs/agentctl/src/chat_runtime/observe.rs` is the
read-only evidence behind `chat health` and the live `chat latency`
listing, and it also writes the liveness markers and the small alarm and
reply-source documents those reports and the owner loop read. The bridge
service has no Python twin, so there is no second edition to move.

The headline needs no corruption: a permanent failure erased or rewound
the sent replies beside it. `request_times` looked only at ordinal 1 and
at `next_send_ordinal - 1`, and fell back from the second to the first,
although a reply the provider permanently refuses is terminal, its
pointer advances, and later replies send normally. Failed 1 and sent 2
read as no first reply; sent 1, sent 2 and failed 3 read the first time
twice; failures at both ends read as nothing sent. The live latency
stages silently lost that request, and health's last reply time could go
backwards or vanish. The folded summaries in #3026
chat-latency-state-failures territory fold ordinal 1's capture time, a
different metric this slice does not move.

Unreadable reply evidence read as no reply. Those reads were `.ok()`, and
`unsent_replies` skipped every `read_document` error: missing under the
shared snapshot lock, corrupt, duplicate-key, public, linked or over-cap,
although the request record says the ordinal exists and the snapshot
lock excludes writers. Health could call a bridge ok with a stuck reply
it never listed. The raw-JSON unsent reader also never checked that the
document was the request and ordinal its path names, or that it had a
phase at all: a phase-less document was `unknown`, and a `sent` document
for another ordinal was skipped. A fallback still to send was reported
as never to be sent, because a permanently refused threaded send records
`send_permanent_failure` while the reply stays `sending` under its
fallback ID, and the field was copied whatever the phase, against its
own rustdoc; health degraded it as will-not-be-sent and excluded it from
the stuck count.

Pipes hung the workers, not only the report. `note_provider_alive`
opened `provider-alive` write-only and followed links, at most every
five seconds in the provider worker, so a FIFO there blocked that worker
for ever. `owner_loop_alive` was an unbounded read after a metadata call,
and the small documents were plain opens, while the owner loop reads the
alarm silence at every alarm step, so a FIFO silence file hung the loop
the watchdog then restarted into the same pipe. This is the operator's
own private state root, not an attack; what prices it is a hang in the
provider worker, the owner loop and the health command meant to diagnose
them.

The owner-loop bound could be read torn, because it was truncated in
place and then written every five seconds, every failure mapped to no
bound, and age and bound were two path lookups that could name different
copies, so a stalled loop could read ok. Ages followed a symlink and
accepted a directory or pipe's modification time. The reply-source and
small documents renamed through one predictable create-and-truncate
temporary per file: a pipe there hung the write, a link had its target
truncated, a public temporary kept its mode, and two `chat alarm`
writers shared the silence temporary. The small-document writer also
wrote past the 256 KiB its reader takes, with no overflow check on either
side, and a capped `take` truncated a present file.

A second, looser RFC 3339 parser allowed day 31 in every month and any
signed offset parts, although `prompt_time::rfc3339_instant` already
judges real dates and offsets. Stored `created_at` values are strict
before they are saved, so the live exposure was an operator's `chat
latency --since` and `chat jam` times: `2026-02-31T00:00:00Z` was exactly
3 March, and `+99:99`, `+24:00`, `++1:00` and `+01:+5` were all times.

# Design

Only `rs/agentctl/src/chat_runtime/observe.rs` substantively, plus this
issue, the changelog and the version copies. Every signature and
persisted shape stays: the reply readers already return `Result`, and the
marker and document readers keep their `Option` shape because their
callers are held. No new flag, field, schema, lock, cap on replies, or
transport change, no runner-lease change, and no retention decision for
`reply-source.json`.

- Sent times from the terminal prefix, without a population scan. Start
  from the durable pointer, `next_send_ordinal - 1`, and extend it only
  while the next ordinal is itself `sent` or `failed`: a crash between a
  reply's terminal write and the pointer's, and a dropped held reply,
  not a search of the queue. Cache the replies read, scan that prefix
  forward to its first `sent` reply and backward to its last, and report
  those replies' `sent_at_millis`, never the earliest or latest known
  time, so an old first reply with no recorded time stays `None` instead
  of borrowing the second reply's. An ordinary request still costs about
  the two reads it cost today plus the first unsent one; only a prefix
  that opens or closes with many permanent failures reads those failures.
  A non-terminal reply met inside the pointer's own prefix is an error.
  The ordinal past the pointer is probed with the unsent reader's
  plain-JSON identity and phase check, never the typed record, and the
  extension stops on any phase other than `sent` or `failed`: health
  reads the times before the unsent list and latency reads them alone,
  so a typed probe would fail both on exactly the future phase or bare
  record the plain reader was kept to list. Only a `sent` or `failed`
  ordinal being admitted gets the typed read, so a bare terminal phase
  is no record to admit, and ordinals inside the pointer's own prefix
  keep it, so a non-terminal or unknown phase a scan meets there is
  still a named error.
- Reply evidence that cannot be read is an error naming its path, in both
  readers. The unsent reader requires an object whose `request_key` and
  `ordinal` are the path's and whose `phase` is a string, and keeps the
  plain-JSON reader and every optional retry field, so a future phase or
  retry field from another build still lists. `send_permanent_failure` is
  copied only for `phase == "failed"`, the settled case its rustdoc
  promises; a `sending` fallback keeps its attempts, failure code and
  capture time.
- Markers are one checked descriptor, opened
  `O_CLOEXEC|O_NOFOLLOW|O_NONBLOCK` and required through the descriptor
  to be a regular file of the effective uid, with no group or other bits
  and at most one link, no links left being the complete earlier copy an
  atomic rename replaced. It returns the modification time with, when
  asked, at most 64 bytes whose length did not change, so the checkpoint,
  which is longer than a marker's text, keeps its age. The owner bound is
  digits with an optional final newline, nothing else; `0` is no bound,
  and a present marker that is a pipe, link, directory, public,
  hard-linked, oversize or not that text is `None` whole, never an age
  with a silently dropped bound. A future modification time still
  saturates to age zero.
- Marker and document writes cannot hang or tear. The provider touch
  opens no-follow and nonblocking, creates at 0o600, checks the same
  descriptor contract, and only then touches it. One local atomic-bytes
  helper behind the owner marker, reply source and small documents uses
  `agent_queue::fsio::temporary_file`, writes the exact compact bytes the
  writers always wrote, renames, and removes its temporary on failure.
  The two best-effort notes stay unsynced; the small document keeps its
  file sync and gains the directory sync its rename lacked. Pretty
  `atomic_json` is not used, because it would grow `reply-source.json`
  toward its existing cap for no gain. The owner text stays whole
  seconds, rounded up for a nonzero bound. A small document past 256 KiB,
  newline included, is refused before writing, naming the size and cap.
- Small documents and reply source go through the record reader at the
  existing 256 KiB cap, `.ok()` to keep their shape: bounded, private,
  regular, no link followed, strict JSON with duplicate keys refused,
  and a length that changed refused. Absence, corruption and a pipe all
  stay `None`, but none hangs and none is truncated into another document.
- One RFC 3339 judgment: `parse_rfc3339_millis` delegates to
  `crate::prompt_time::rfc3339_instant` and converts seconds and
  nanoseconds in `i128`, `None` before the epoch. A leap second takes
  that reading, the last millisecond of the second before it.

# Acceptance Criteria

- Through a real `BridgeState`, with records put in their terminal
  shapes directly: failed 1 and sent 2, sent 1 and 2 and failed 3,
  failures at both ends, nothing sent, a crash-lag sent reply and a
  dropped failed reply at the pointer, an old sent reply with no time at
  each end, no replies, an ordinary sent pair unmoved, a sent reply after
  the first unsent one not searched for, a corrupt reply neither scan
  meets, and a non-terminal reply met inside the pointer's prefix refused
  by name at either end.
- A missing, corrupt, duplicate-key, over-cap, public, linked and pipe
  reply read by `request_times` and by `unsent_replies` is an error naming
  its path, the pipe on a thread with a receive timeout; a document for
  another key or ordinal, a sent document for another ordinal, no phase,
  a phase that is no string, and no object are refused by both. A future
  phase and retry field, and a bare identity and phase, are pinned across
  both readers on one state, at the pointer and after crash-lag terminal
  ordinals: `request_times` succeeds with the prior sent times intact and
  `unsent_replies` lists the record. A future phase met inside the
  pointer's prefix and a bare `sent` or `failed` past it are named errors.
- A `sending` fallback carrying the threaded refusal lists with no
  `send_permanent_failure` and its attempts, code and times kept; a
  `failed` reply at the pointer keeps its reason.
- A pipe `provider-alive` neither hangs the touch nor gives an age, and a
  link, public, directory and hard-linked marker lends none, with no
  target touched; the checkpoint keeps its age and a link or pipe lends
  it none. A pipe, link, directory, public, hard-linked, oversize and
  torn-text `owner-loop-alive` is `None` whole, exactly the text cap
  reads, `0` is an age with no bound, a fractional and a subsecond bound
  round up, and a pipe or link at either best-effort marker is replaced or
  left without hanging.
- A pipe, link, duplicate key, trailing data, public file and one byte
  over 256 KiB read as none without hanging, exactly at the cap writes
  and reads, a small document over the cap is refused with the file
  byte-identical, reply source over the cap still reads as none, and a
  link or pipe at the old predictable temporary names, or at a
  destination, changes no target.
- Times: the existing cases unmoved, plus 29 February 2024, a leap second
  at the last millisecond before the minute, an offset to 23:59, nothing
  before the epoch, and 31 February, 29 February 2026, 31 April, `+24:00`,
  `+99:99`, `++1:00`, `+01:+5` and `+23:60` refused.

# Notes

[spacecraft-preview] Resolution: chat health and latency read the first
and last replies actually sent, unreadable reply evidence fails by name,
a fallback still to send stays stuck rather than settled, markers are
one checked descriptor written whole, small documents go through the
record reader and never past their cap, and one parser judges RFC 3339;
agentctl 0.3.16 in every copy. No guide or harness-matrix change, because
the CLI already promises an RFC 3339 time and a stalled loop past its
bound, no guide states the loose behaviour, and no harness support moves.

Residuals, named rather than hidden. A corrupt or missing reply now
fails `chat health` and `chat latency` by name instead of letting them
report around it, until an operator repairs the state; that is the
record readers' existing bargain, and a degraded-not-error health field
wants held `health.rs`. Only replies this module reads are judged: a
corrupt sent reply in the middle of a long terminal prefix, a sent reply
after the first unsent one, and a pointer that lies past a reply neither
scan meets stay for startup recovery, which already refuses a sent reply
after an unsent ordinal, and `status()` keeps its own lossy reads. An old
sent reply with no `sent_at_millis` still gives no time for its end of the
prefix. A present but corrupt, public or oversize marker, alarm or
reply-source document still reads as absent through the `Option`
signatures, so health can say a loop's age is unknown or an alarm is
clear where it cannot say why; a hand-written marker or document at an
ordinary mode is refused where the tool's own were always private.
`reply-source.json` past 256 KiB still reads as none and a restart can
warn again: about 1,560 capture misses at its compact shape pass the cap,
and screen-table misses are kept a week with no count bound in held
reply-source code, so raising the number here would be invented and
dropping misses is that module's warn-once decision. `.run.lock` can
still hang or mislead health's lease probe, which is #2635
agentctl-trylock-fork-window-audit, and this slice takes no lock, lock
order or snapshot change. The unique temporary is one startup cleanup
recognises, and recovery runs that cleanup over the state root under the
exclusive state lock while `chat alarm`'s small-document write holds no
state or snapshot lock, so a bridge starting in the instants between an
alarm writer's temporary creation and its rename can delete the temporary
and fail the rename `ENOENT`: visible and retryable for the alarm, a
silently dropped note for a best-effort write caught the same way, and no
lock this slice takes to close it. A future modification time still reads
as age zero and a same-length in-place rewrite during a marker read is
not caught; a linked state directory itself is refused by its private
directory validation, and only ancestor links remain, harmlessly. The
best-effort markers are unsynced, so a power loss can leave the earlier
complete copy. A leap
second moves by under a second, and an operator time that is not a real
date is now refused where it was silently moved.

Evidence is recorded in the commit that closes this issue.
