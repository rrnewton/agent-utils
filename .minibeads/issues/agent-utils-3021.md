---
title: 'chat-history-artifact-parity: Rust chat history keeps the bounded private-artifact contract'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T15:09:30+00:00
updated_at: 2026-12-13T15:09:30+00:00
closed_at: 2026-12-13T15:09:30+00:00
---

# Description

[spacecraft-preview] Rust `agentctl chat history` claims it validates the
request summary and every reply artifact the way the existing reader does,
but every state file was an unbounded `read_to_string` in
`rs/agentctl/src/chat_history.rs`. There was no byte cap, symlinks were
followed, and there was no owner, mode or link-count check. Duplicate keys
were last-wins through serde and first-wins through the hand-written ordered
parser, a non-object document was accepted, and that parser recursed with no
depth bound and accepted bad numbers and raw control characters.

The request and the replies are read after the shared state lock is taken,
and bridge writers take that lock exclusively. So a FIFO where a reply
belongs blocked history for ever while it held the shared lock, and the
writers behind it stalled too. A symlink to a huge regular file grew memory
without bound under the same lock. The caps already existed in both writers:
the polling edition reads a 512 KiB bridge and request and a 256 KiB reply
through its bounded private reader, and the current runtime reads a 1 MiB
bridge, a 512 KiB request and a 64 KiB reply through its own.

The same module accepted more. A dangling `.state.lock` symlink made
`exists()` fall back to `.bridge.lock`, the wrong lock, and an existing lock
was opened read and write following symlinks with no private or regular
check. `valid_timestamp` said real calendar ranges but accepted 31 February,
29 February 1900, 31 April, second 60, year 0000 and offsets such as
`+99:99`. A current reply's `reserved_bytes` was any non-negative `i64`
added unchecked, so a small file carrying `i64::MAX` panicked a debug build
and wrapped a release one. The differential covers only well-formed state
and a bad key, so none of this was pinned.

# Design

Change only `rs/agentctl/src/chat_history.rs`, plus this issue, the
changelog and the version copies. The history sibling of #3020
chat-context-socket-parity, in a different file.

- A private bounded reader in this module, copying the runtime's artifact
  reader because that helper is private to its module. No symlink followed,
  `O_NONBLOCK` so a pipe is refused by the type check instead of blocking
  the open, a regular owner-only file of this account with at most one
  link, the cap refused from the opened length before reading, at most the
  cap plus one byte read, and a length change during the read refused.
  Errors name the path and the cap. Sharing one helper is a later dedup.
- Caps are the writers': bridge 1 MiB, the union, because the polling
  512 KiB would refuse current state the runtime wrote; request 512 KiB;
  a `reply_storage` 2 item 256 KiB; a current reply 64 KiB.
- Strict JSON through `decode_strict_json`, then an object is required. A
  storage 2 item is strict-decoded first and only then read by the ordered
  parser for field order, so serde's recursion limit bounds the hand parser
  and duplicates, bad numbers, constants and control characters are refused
  before it runs. No parser rewrite.
- Lock presence by `symlink_metadata`, never `exists()`. An existing
  `.state.lock` is opened without following a link, never created, and must
  be a private regular file of this account with its one link still there;
  read-only is enough for a shared flock, and `O_NONBLOCK` keeps a pipe
  there from blocking the open. Only the `.bridge.lock` fallback may create,
  through the existing private-lock helper.
- `valid_timestamp` reads the year, uses real month lengths with the
  Gregorian leap rule, refuses second 60, and bounds an offset by total
  minutes under 1440. That last rule is exact, not a minute field under 60:
  the other edition's `fromisoformat` folds offset minutes, so it accepts
  `+00:60` and `+22:99` and refuses `+23:60`. The Rust error wording stays.
- A present non-negative `reserved_bytes` over 64 KiB is refused by name
  and totals use checked addition. A missing or otherwise invalid count
  keeps the text-length fallback, because history is deliberately more
  lenient than the runtime validator; this slice does not re-implement it.
- `read_json_value` keeps its contract for its other caller. `chat context`
  imports it, and tightening it in place would break that caller's fixtures
  and errors in a history slice. The bounded reader sits beside it.

# Acceptance Criteria

- Module tests, because an unmerged branch touches the external current
  layout test: a FIFO reply refused through `read_reply_history` without
  blocking, every state file past its cap through the same path, a symlink,
  a public mode and a hard link, a duplicate key in the request and the
  item, a 200-deep item, constants and control characters, a non-object
  bridge, a dangling and a FIFO `.state.lock` refused rather than falling
  back, a reservation past the cap including `i64::MAX`, and a timestamp
  table probed against the other edition.
- Well-formed storage 2 and current histories unchanged, including item
  field order and non-ASCII escaping. Real writers already write private
  files, so the Python differential and the current layout test should not
  move; if one does, that is a finding, not a reason to drop the mode check.

# Notes

[spacecraft-preview] Resolution: `read_private_artifact`,
`decode_history_object`, `read_history_json` and `open_history_lock` in
`rs/agentctl/src/chat_history.rs` are the design above, with the calendar
and reservation checks in place; agentctl 0.3.7 in every copy. No guide or
harness-matrix change, because the guide already calls history an explicit
deep audit over durable bridge state and states no looser file contract,
and no harness support moves.

Residuals, named rather than hidden. The following slice is context's own
state reads through the still unbounded `read_json_value`, and the date
check beside them in `chat_context.rs` that still accepts 31 February and
second 60, once #3020 chat-context-socket-parity lands. Directory symlinks
are still followed, as in both writers, and there is no reply count cap,
because history is an explicit linear deep audit. The bridge is still read
before the lock, as in the other edition; the bounded read removes the hang,
not the ordering. A file the polling atomic writer left with two links, in
its publication window or as crash residue, is refused where that edition
recovers it under its atomic lock, so history fails closed until the writer
finishes or recovers. A polling `bridge.json` between 512 KiB and 1 MiB
still reads in Rust where Python refuses it. Serde allows nesting past the
other edition's depth 64 up to its own limit: a reply item that deep is
still refused by the item validator, in different words, but a bridge or
request that deep in an unused field can read. The Python here also folds
hour 24 at `24:00:00` into the next day, which Rust still refuses. A current
request's recorded `reply_bytes` is still taken as written when it is not
negative, with no arithmetic on it, and an existing private `.bridge.lock`
with a second link is accepted by the shared private-lock helper. The
shared-lock wait itself is unbounded, which is normal flock behaviour.

Evidence is recorded in the commit that closes this issue.
