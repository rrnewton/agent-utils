---
title: 'chat-context-artifact-parity: Rust chat context reads its state under the bounded private-artifact contract'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T16:12:11+00:00
updated_at: 2026-12-13T16:12:11+00:00
closed_at: 2026-12-13T16:12:11+00:00
---

# Description

[spacecraft-preview] Rust `agentctl chat context` said its validation
follows the existing reader exactly, but `read_context` in
`rs/agentctl/src/chat_context.rs` was the last caller of the unbounded
`read_json_value` that #3021 chat-history-artifact-parity left beside the
bounded history reader: plain `read_to_string` and serde for `bridge.json`
and the saved request. The other edition reads the same two files through
its strict bounded private reader: no symlink followed, `O_NONBLOCK`, a
private regular file of the account with at most one link, the artifact
cap, duplicate keys and constants refused, and an object required. This is
the following slice #3021 chat-history-artifact-parity itself names, now
that #3020 chat-context-socket-parity and #3021
chat-history-artifact-parity have both landed.

A FIFO where either file belongs blocked the command for ever. Context
holds no state lock in either edition, so no bridge writer stalls behind
it, but the reader that hangs is the one the bridge's own prompt hint tells
an agent to run for the prior messages. A symlink to a huge regular file
grew memory without bound, and owner, mode and link count were never
asked. The file being trusted selects an adapter: `transport_command` from
`bridge.json` is executed, so a symlinked or public-writable bridge is not
a display problem. Duplicate keys were last-wins, so a second `config`,
`transport_socket`, `transport_command`, `message`, `id` or `created_at`
silently replaced the first where the other edition refuses the document,
and a non-object bridge or request fell through to a later error instead
of being refused as one. Constants and nesting were serde's defaults.

A present config was never checked to be an object either: that error
covered only a missing `config`. A string or array config yielded no
spaces and no transport, so a request that names its own space was told the
built-in transport is not implemented and to run the other edition, a
corrupt-state answer dressed as a missing feature.

The timestamps were not real dates. `instant` allowed day 31 in every
month, second 60 and year 0000, and days-from-civil then normalised the
result, so 31 February became a March instant and second 60 the next
minute. Both ends were exposed: the saved source's `created_at` is the
strict cutoff and every adapter row's stamp is judged against it. The
offset need not be digits either: the shape check verified the date and
clock digits, but the offset branch checked only the colon and the parsed
ranges, and the integer parser takes a sign, so `++1:00`, `+01:+5` and
`+01:-0` passed.

# Design

Change `rs/agentctl/src/chat_context.rs` and a visibility-and-naming change
in `rs/agentctl/src/chat_history.rs`, plus this issue, the changelog and
the version copies. No new flag, config, protocol, persisted field, schema,
cap, lock or transport change, and no third copy of the reader.

- Reuse the shipped reader. `read_history_json` and
  `decode_history_object` become `read_state_json` and
  `decode_state_object`, the reader and the bridge and request caps become
  `pub(crate)`, and `read_json_value` is deleted. Context reads
  `bridge.json` at 1 MiB and the request at 512 KiB. The bridge cap stays
  the union, not the polling edition's 512 KiB: Rust context also serves
  the current `channel_ids` layout, whose runtime reads and writes a
  1 MiB bridge, and #3021 chat-history-artifact-parity already settled
  this. Everything else comes with the helper unchanged:
  `O_CLOEXEC|O_NOFOLLOW|O_NONBLOCK`, a regular private file of the
  effective uid with at most one link, the cap refused from the opened
  length, at most the cap plus one byte read, a length change refused,
  strict JSON, an object required, and its error words.
- A present config must be an object, in the error text that already
  exists. Nothing else about config validation moves: a non-string
  `space` is still refused by name, malformed `channel_ids` entries are
  still filtered, and the current-layout refusals keep their names.
- `instant` judges a real date: year 1 to 9999, real month lengths with
  the Gregorian leap rule, second at most 59, and digit checks on all
  four offset digits. Context's offset rule is not history's. The other
  edition's history folds offset minutes, so history accepts `+00:60`
  under a total under 1440; its context checks the hour and minute fields
  before parsing, which is the range Rust context already had, so only
  the calendar is copied. The Rust error wording, the nanosecond handling
  and days-from-civil stay; a non-digit offset is the invalid-offset
  error. Acceptance is the contract, not the other edition's sentences.
- No state lock, because neither edition's context takes one and adding
  it would be a behaviour change with a lock-order question. No
  atomic-write recovery import, no command-transport or socket-decoder
  change, no `request_path` enumeration change, and no tighter adapter
  response: the other edition's socket reader is plain last-wins JSON.

# Acceptance Criteria

- Module tests through `read_context`, because history already pins the
  helper and an unmerged branch touches the external current-layout test.
  A private fixture whose request names its own space and whose config has
  no adapter makes "not implemented yet" the clean accept oracle, with no
  subprocess. Refusals: a FIFO bridge and a FIFO request on a thread with
  a receive timeout, the bridge past 1 MiB and the request past 512 KiB
  with the cap named, a symlink to a valid file, a public mode, a hard
  link, duplicate `config` and `message` keys whose last copy would have
  won, a non-object bridge and request, and a string or array config
  refused as not an object rather than as a missing adapter.
- Accepts: the same state private and well-formed, and a bridge padded in
  an unused field past 512 KiB but inside 1 MiB, so the union cap is
  pinned rather than the polling one.
- Timestamps: a table on `instant` with epochs probed against the other
  edition (the 2000 leap day, year 1, year 9999, `+23:59`, `-05:30`,
  nanoseconds kept) and the refusals (31 February, 29 February 1900 and
  2026, 31 April, second 60, year 0000, day 00, month 00 and 13, `+00:60`,
  `+23:60`, `+24:00`, `++1:00`, `+01:+5`, `+01:-0`). One case through the
  reader: a saved source dated 31 February is refused instead of shifted,
  before the transport is called.
- The existing context tests do not move beyond the one fixture's modes
  and unique directory, and history's tests do not move at all under the
  rename. The Python differential writes both files through the real
  writer and truncates the bridge in place, which keeps its private mode,
  and the current-layout subprocess state is created by the real runtime,
  so neither external test should move; if one does, that is a finding,
  not a reason to drop the mode check.

# Notes

[spacecraft-preview] Resolution: `read_context` reads both files through
`read_state_json`, a present config must be an object, and `instant`
judges a real calendar date with a digit offset; agentctl 0.3.11 in every
copy. No guide or harness-matrix change, because no guide states a looser
file contract for context and no harness support moves.

Residuals, named rather than hidden. A polling file in its atomic writer's
publication window, or left with two links as crash residue, is refused
where the other edition recovers it under the atomic lock, and context
holds no lock, so a run that lands inside a live bridge write can fail
transiently where the old Rust read and the other edition both succeeded;
a retry after the write finishes succeeds, and history carries the same
residual. Bridge and request can still be two generations. A polling
`bridge.json` between 512 KiB and 1 MiB reads in Rust where the other
edition refuses it, deliberately. Directory symlinks are still followed,
`request_path` still lists the whole requests directory, a same-length
in-place rewrite during the read is not detected (the helper checks
length, the other edition also mtime and ctime), serde allows nesting past
the other edition's depth 64 up to its own limit in an unused field, and
the helper judges the effective uid where the other edition judges the
real one. The other edition also folds hour 24 at `24:00:00` into the next
day, with a fraction besides, which Rust still refuses, as history does;
that fails closed on a stamp RFC3339 does not allow. A non-object bridge
or request and a non-object config change their error sentences;
well-formed context is byte-identical.

The command transport is the named following candidate, not this slice:
`call_command` has no timeout, `wait_with_output` buffers stdout and
stderr without bound before the 8 MiB check is ever reached, and the
response is last-wins serde where the other edition decodes it strict, but
its runner is a supervised, contained process group, so honest parity
there is a process-containment design, not a file-local bound.

Evidence is recorded in the commit that closes this issue.
