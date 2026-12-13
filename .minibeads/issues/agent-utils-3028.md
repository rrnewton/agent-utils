---
title: 'landing-queue-state-failures: the landing queue refuses state it cannot read back'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T16:58:40+00:00
updated_at: 2026-12-13T16:58:40+00:00
closed_at: 2026-12-13T16:58:40+00:00
---

# Description

[spacecraft-preview] `agentctl hold` is how a coordinator serializing
landings writes down who lands after whom, so `watch-agents` can say
who is next when a child finishes (#509 agentctl-child-done-notice,
batched by #3014 agentctl-notice-digest). This is the file-local half
of the #3024 blank-working-state-failures audit's strongest following
candidate. In `rs/agentctl/src/landing_queue.rs` the queue could write
a file its own reader truncated, a pipe in the queue, its lock or its
temporary could hang the watcher or a hold, a present queue was never
revalidated, and a write returned the queue before its prune.

No corruption was needed for the cap. `load` read `take(1 MiB)` with
no overflow check while `update` wrote a queue of any length, and the
queue accumulates: probed on the base, nine holds with 120,000-byte
notes — each one an ordinary argument — were all written, and the
first megabyte of the result is not JSON. The hold that crossed the
cap printed success, and then `--list`, a new hold, a drop and the
watcher all failed on a file the tool wrote, with a parse error
naming neither the size nor the cap. The watcher at least logs it and
reports the finish without its landing line; the operator could not
drop the offending hold through the tool at all, because every write
loads first. A file only slightly past the cap, whose JSON ends
inside it, read as if the rest were not there.

Pipes hung three different opens. The reader was read-only, so a pipe
where the queue belongs hung the watcher pass that first sees a
finish and hung a writer under the queue lock. The lock was opened
write-only, so a pipe at `landing-queue.lock` hung every hold, drop
and release before any lock was taken. The temporary was the
predictable `.landing-queue.json.<pid>.tmp`, opened create and
truncate: a pipe there hung the write under the lock, a symlink there
had its target truncated and written and the link itself renamed
over the queue, and an existing public temporary kept its mode,
because `mode(0o600)` applies only on creation. The rename never
synced the directory and a failed write left the temporary. A symlink
queue or lock was followed, owner, type, mode and link count were
never asked, and a lock file replaced while a writer waited on it
left that writer holding the old inode, excluding nobody who opens
the new one. The registry is the operator's own private state, so
this is not an attack; what prices it is a hang in the watcher's
finish pass and under the queue lock.

Only the schema was checked on load. Duplicate JSON keys were
last-wins. Two holds for one name both waited, both were named in a
notice and both released, against the guide's one hold per agent. An
invalid name or `after`, and a self-hold, loaded although `hold`
refuses to write them, and an invalid name waiting on a real agent
was repeated into the coordinator's digest. A negative or non-finite
`since` loaded. The released pair need not agree: `released_by`
without `released_at` was never waiting and never pruned, and
`released_at` without `released_by` was still waiting yet pruned by
age on the next write, so a waiting hold silently went. An empty
`released_by` counted as released. `now` was never checked either,
although the production clocks are finite, so a non-finite time would
serialize as `null` and brick the file.

A write also returned the queue before its prune: `hold` and
`drop_hold` cloned it inside the change and `update` pruned released
holds older than a day afterwards, so `agentctl hold` printed a hold
the file no longer holds and a drop of an expired released hold
reported it found. `drop_hold` never validated the name and always
went through `update`, so dropping an invalid or absent name created
the directory, the lock and an empty queue, where `release_after`
already avoided creating a missing queue.

# Design

Only `rs/agentctl/src/landing_queue.rs` moves substantively, with
this issue, the changelog and the version copies. No new flag,
config, protocol, persisted field, schema, lock name or transport
change, and `load`, `update`, `hold`, `drop_hold`, `waiting_on` and
`release_after` keep their signatures and already return `Result`, so
the watcher and CLI callers need no change. The lock and atomic-write
helpers come straight from `agent_queue::fsio`, not through held
`agent.rs`. There is no Python side: `hold` is Rust-only there and
Python reads no queue.

1. One bounded private reader, local to this module. `load` opens
   `O_CLOEXEC|O_NOFOLLOW|O_NONBLOCK`, with absence alone an empty
   queue, and through the descriptor requires a regular file of this
   account, no group or other bits, and at most one link: no links
   left is a complete earlier copy a writer renamed over, as the
   chat history reader has it, and more than one is a hard link to
   the queue. It refuses the existing 1 MiB cap from the opened
   length before reading, naming the size and the cap, reads at most
   the cap plus one, and refuses a length that changed. Private mode
   is the writer's own contract here, unlike the #3026
   chat-latency-state-failures summaries: the temporary has always
   been created `0o600`. Then strict JSON
   (`chat_subscription_plugin::decode_strict_json`, as the other
   state readers use), so a duplicate `holds` or `name` key is
   refused instead of last-wins. Not
   `agent_queue::fsio::read_private_json`: it is unbounded and loose,
   and the cap must be refused before the bytes are read.
2. One shared queue validation. The schema exactly
   `agentctl-landing-queue/v1`, one hold per name, `name` and `after`
   both `valid_name` and different, `since` finite and not negative,
   and the released pair both present or both absent, with a
   non-empty `released_by` and a finite, non-negative `released_at`.
   `load` runs it and `update` runs it again on the changed queue, so
   the public `update` closure cannot write what the reader refuses,
   and a release by nobody is refused on the real path. No order
   between `released_at` and `since`: a clock step backwards between
   a hold and its finish is a queue this tool wrote, and it must
   still load. No cycle refusal: the watcher only announces a
   finish, so a cycle advances one step per finish like a chain and
   deadlocks nothing. No note rule: free text with newlines or
   controls is the coordinator's own text, bounded only by the whole
   file. A missing `note` stays legal, as today.
3. The lock and the write are the queue library's. `update` refuses a
   non-finite or negative `now` before it creates anything, creates
   the directory as today, and opens the lock with
   `agent_queue::fsio::open_private_lock`: read-write, so a pipe is
   refused by its type instead of waited on, no link followed,
   created `0o600`, and a regular private file of this account. The
   flock stays the unranked `fs2` exclusive lock it is today; no lock
   rank or order moves. After the lock is taken, the path must still
   name the locked file, same device and inode with one link, or the
   write is refused by name instead of excluding nobody. The queue
   is then loaded, pruned, changed and validated in that order — the
   prune before the change is what makes a cloned return the queue
   written, and no change in this module can add an expired released
   hold, because a release stamps `now`. The exact value to be
   written is encoded pretty with its newline and refused past
   1 MiB before anything is written, naming the size and the cap and
   leaving the file alone. `agent_queue::fsio::atomic_json` does the
   rest: a unique create-new `0o600` temporary, sync, rename,
   directory sync, and the temporary removed on failure. Same schema
   and fields; the key order is the JSON value's, not the old struct
   encoding's.
4. A drop names a real agent and creates nothing. `drop_hold`
   validates the name as `hold` does, and a queue that is not there
   is `(false, empty)` without a directory, lock or file, as
   `release_after` already behaves; presence is by
   `symlink_metadata`, so a dangling link is a present queue the
   reader refuses. A present queue still goes through `update`, so a
   corrupt one is refused and an expired released hold, pruned
   before the change, is reported not found. `release_after` and
   `waiting_on` keep their shapes and their read-only pre-check.

Do not do these, and this change does not: name the released holds
here, because passing `notice.next` into `release_after` wants held
`agent_watch.rs` and the identity choice is real (below); police the
registry directory, rank the lock, add a migration or repair
command, or cap a note or a hold, because the whole-file cap the
reader already had is the bound and a per-note number would be
invented; grow a second atomic writer or lock opener beside
`agent_queue::fsio`, or import the `agent.rs` wrappers; change the
guide or the `hold` help, which name no size cap, mode or looser file
contract.

# Acceptance Criteria

Module tests only, because both callers are held many times over and
keep their shapes. The foreign-file test's queue is made private so
it still pins the schema; the other existing tests write through
`hold` and should not move, the prune test included, and no test
outside the module names the queue file, the lock or the temporary.

- The cap, through `hold` and `load`, not the reader alone: eight
  120,000-byte notes are written and read back, the ninth is refused
  with the size and the cap named and the file byte-identical, a
  ninth note one byte past the cap is refused by its exact size and
  the note that fills the queue to exactly 1 MiB is written and read
  back, and a queue padded in a note to exactly the cap loads while
  one byte over is refused by name.
- Refusals, each leaving the bytes alone: a pipe queue, read and
  written, and a pipe lock, on a thread with a receive timeout, and
  a symlink, a directory, a public mode and a hard link where the
  queue belongs, and a link, a public mode and a hard link at the
  lock; a duplicate `holds` key and a duplicate `name` key, two
  holds for one name, an invalid name and `after`, a self-hold, a
  negative and a non-finite `since`, each half of the released pair
  alone, an empty `released_by`, and a negative and a non-finite
  `released_at`, each refused on load and on a hold over it. A
  released hold stamped before its `since`, a cycle, a hold with no
  `note` and a note with a newline and a control still load. A
  symlink or pipe at the old predictable temporary name changes
  nothing, because the writer no longer uses it.
- Returns and no-ops: a hold written after a released hold ages past
  a day returns the same queue the file holds, a drop of that expired
  hold is not found, a drop of an invalid name is refused, a drop
  with no queue creates no directory, lock or file, and a corrupt or
  dangling present queue is refused. The public `update` closure
  cannot write a duplicate, an invalid name, a self-hold, a
  non-finite or negative time, half a release or another schema, a
  release by nobody is refused, and a non-finite or negative `now`
  writes nothing. A lock replaced while a writer waits is refused
  rather than locked in its old inode, staged without a sleep: the
  test holds the flock and the writer has opened the old lock exactly
  when a second descriptor names that device and inode. The chain,
  replacement, prune and release tests behave as today.

# Notes

Residuals, named rather than fixed here. The unnamed release stays,
and it is the larger bug. A finish notice names the holds waiting
when it was made, but `release_after` releases every hold waiting
when the digest is queued, up to `--min-notice-interval` (default
600 s) or a failed digest's backoff later. A hold recorded in that
window is marked released by a turn that never named it, against the
guide's "those holds", and no later finish of the same agent names
it, because it already looks released: the coordinator is told nobody
is next when somebody is. Fixing it wants held `agent_watch.rs`, and
the identity choice is real: name alone releases a hold that was
dropped and re-recorded in the window, name and `since` does not, and
`notice.next` today holds rendered `NAME (NOTE)` strings, not holds.
That is its own slice once the watcher frees.

A queue already past 1 MiB, already public, or already corrupt is
refused by name and still cannot be repaired through the tool,
because every write loads first; the operator edits or removes it by
hand, and a hand-written queue at an ordinary mode is refused where
the tool's own were always private. `--list` still shows a released
hold past its day until a write prunes it, because `load` has no
clock. An unknown top-level or per-hold key is still dropped by the
next write rather than kept the `forward_compat` way, a same-length
in-place rewrite during a read is not caught, and the registry
directory itself may be a symlink or public. A rename does not carry
holds to the new name, an unregistered name can still be held or
waited on because only its shape is checked, a note can still carry
newlines into a digest line, and a hold recorded while the watcher is
down is announced only by a finish the watcher sees. The lock is
unranked, so a writer waits on it without the delivery locks'
deference or deadline, a lock replaced after the identity check is
the same-UID race every pathname lock has, and a queue removed by
hand between a drop's presence check and its lock is written back
empty. The written key order is the JSON value's.

agentctl 0.3.14 in every copy, the patch from this base. No guide or
harness-matrix change: no harness support moves, and the guide and
`hold` help name no size cap, mode or looser file contract.
Verification is named in the commit that closes this.
