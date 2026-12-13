---
title: 'pane-admission-state-failures: pane admission never hangs, panics, loses its pacing or calls an untyped prompt submitted'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T17:11:01+00:00
updated_at: 2026-12-13T17:11:01+00:00
closed_at: 2026-12-13T17:11:01+00:00
---

# Description

[spacecraft-preview] Every prompt typed into a terminal pane goes through
`rs/agentctl/src/pane_admission.rs`, whose contract promises serial
admission per pane, at most one start per pacing interval, an audit line
and a bounded lock hold. Its own state kept none of those promises under
damage. The directory, lock, pace stamp and audit log were plain
`create_dir_all`, `OpenOptions` and `read_to_string` under the usual
umask, the stamp parse ended in `Duration::from_secs_f64`, stamp write
errors were dropped, and failures before typing were `Unavailable`.

A stamp of `NaN`, `inf`, `-1` or `1e100` panicked, and the bad stamp
stayed, so every later admission for that pane panicked again.
`AGENTCTL_PANE_PACE_SECONDS=1e100` panicked the same way. A pipe where
the lock or the stamp belongs blocked the open for ever, and a pipe
where the audit log belongs blocked after delivery, holding the pane
lock behind a prompt that had already been typed.

Pacing was lost silently. At a five-second interval a garbage, empty,
directory, non-UTF-8 or mode-000 stamp admitted at once, and a directory
stamp admitted at once twice, because the stamp write that would have
paced the second start was ignored. A symlinked stamp overwrote its
target. Fresh state was mode 755 for the directory and 644 for the files.
The audit line used Rust debug escaping, so a control character in a
sender, id or error made invalid JSON, and a directory audit lost the
record silently. Empty admission, `XDG_STATE_HOME` or `HOME` values put
the state relative to the working directory, and an empty, `.` or `..`
pane id reused or escaped the base directory.

The classification was the worst of it. A directory or lock failure
before anything was typed returned `Unavailable`, while the delivery
path keeps only `NotStaged` pending: a generic error becomes outcome
unknown and possibly submitted, so state damage on the way to a pane
could quarantine a prompt that never reached it. The unconfirmed direct
caller also stamped typing (`paste_started_at` for a queue runtime)
before admission, so even a `NotStaged` refusal read as a prompt that
may have been typed: a pane that changed or became unreadable meanwhile
quarantined it as possibly submitted, and a crash between the stamp
and the refusal had the same shape in recovery.

# Design

Change `rs/agentctl/src/pane_admission.rs` and the one caller that
stamped typing before it, plus this issue, the changelog and the
version copies. The other callers, signatures, lock name,
stamp and audit shapes, interval and timeout environment, and the
bounded flock loop do not move, and no new flag, config, protocol,
persisted field or transport change grows.

- Refuse an id whose sanitised form is empty, `.` or `..` before
  creating anything, and treat an empty state environment value as no
  value. Create or tighten the pane leaf through the private-directory
  helper, which refuses a symlinked leaf; the parents stay unvalidated.
- Every acquisition failure is `NotStaged`, with "nothing was typed" in
  the message: directory, lock, flock, stamp and stamp write alike. The
  unconfirmed direct caller stamps typing inside the admitted closure,
  immediately before the prompt command, so a refusal leaves no typing
  stamp and an admitted prompt is still stamped before its first input
  effect; the verified, unknown, terminal-form and live-model callers
  never stamped before admission, and the last two only render the
  string, so their
  behaviour stays safe, and contention keeps the answer it already had.
- The lock opens read-write with `O_CLOEXEC|O_NOFOLLOW|O_NONBLOCK`, so a
  pipe is refused by its type, and must be a regular file of this
  account with one link. A legacy mode is tightened to 600 in place
  rather than refused, because admission itself wrote 644 locks under
  the usual umask and the private-lock helper would refuse them.
- A missing stamp waits nothing and is created new, so a stamp that
  appears in the gap is a refusal to retry. An existing stamp is the
  same checked regular file, opened read-write without following a
  link: a pipe, directory, link, hard link or unreadable stamp is
  refused before typing. Reads are bounded to 64 bytes. An empty, torn,
  garbage, non-UTF-8, over-cap, negative, non-finite, unconvertible or
  changed regular stamp, and one group or others could write, waits one
  full interval and is then repaired, which preserves the pacing
  without letting a crash-torn stamp brick the pane. A valid future
  stamp already waits the full interval and no more.
- The new stamp is written through the checked descriptor and its length
  set after, with failures propagated before typing, so no trailing
  bytes of an older stamp survive. Pace parses through
  `Duration::try_from_secs_f64`, with the default for a value no
  duration can hold and the floor kept.
- The audit log stays best-effort after delivery, because changing a
  typed result could type the prompt twice. It opens nonblocking and
  no-follow, must be the same checked regular file with its legacy mode
  tightened, and its strings are encoded with `serde_json` in the
  written shape, so a pipe or directory loses only the audit line and
  never holds the lock.

# Acceptance Criteria

- Fixed-clock seams for the directory choice, pace parsing, stamp
  classification and repair, and audit encoding, with a sleep that
  advances the clock at once, so no test waits a real interval and none
  mutates the environment. Missing, old, recent, this-instant, future
  and convertible-far-future stamps pace exactly, the cap parses at 64
  bytes and distrusts 65, and every untrusted regular shape waits the
  full interval and is repaired to the new start alone.
- Fresh state is 700 and 600, the 755 and 644 layout admission itself
  wrote is tightened in place with its stamp and audit lines kept, and a
  stamp others could write proves no start. A linked or file leaf, a
  file base, a directory, link, hard-linked or unreadable lock, a
  directory, link, dangling-link, hard-linked, unreadable or
  uncreatable stamp, and a held lock are each `NotStaged` with delivery
  never called and no pacing sleep, and a link target is unchanged.
- A pipe lock and a pipe stamp are the same untyped answer on a thread
  with a receive timeout. A pipe, directory, link or hard-linked audit
  log returns the typed result and changes no target, and control
  characters, quotes and newlines in a sender, id and error outcome are
  one valid JSON record.
- A caller test on a fake Herdr executable pins the unconfirmed direct
  path: a file where the pane directory belongs is `NotStaged` with no
  typing stamp and no prompt command, and an admitted prompt carries
  the stamp before the prompt command runs.
- Empty admission, `XDG_STATE_HOME` and `HOME` values fall through, an
  empty, `.` or `..` id types nothing, and the existing layout, pacing,
  funnel, contention and floor tests do not move.

# Notes

[spacecraft-preview] Resolution: pane admission state is one private
directory and checked regular files, an untrusted stamp waits once and
is repaired, every failure before typing stays pending, and the audit
log can lose only its own valid JSON line; agentctl 0.3.15 in every
copy. No guide or harness-matrix change, because no guide names the
admission files, their modes or a looser failure contract, and no
harness support moves.

Residuals, named rather than hidden. Ids that sanitise alike, such as
`a:b`, `a_b` and `a/b`, still share one lock, a very long id is refused
by the filesystem as untyped rather than shortened, and the parents of
the pane leaf are unvalidated, as is a relative explicit root. Foreign
or planted state is refused, not repaired by hand for the operator. A
non-cooperating swap can still replace the lock while a sender waits
for it, or a file after its descriptor was checked, and the stamp write
is not synced, so a power loss can leave the torn or old stamp the next
admission already judges. A wall-clock step forward can make a recent
stamp read old, an explicit huge pace or lock timeout a duration can
hold is still waited, and a reentrant acquire on the holding thread
still times out instead of counting as held. The audit log grows
without bound and its loss is silent by design, including on a full
disk. An executable under any `/deps/` path still reads as a test
binary and takes a per-process directory, which overlaps #3001
cargo-build-dir-layout and is left to it.

Evidence is recorded in the commit that closes this issue.
