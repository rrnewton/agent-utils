---
title: 'worker-reset-registry-parity: reset is the canonical runtime, sees a claimed turn and marks only a regular transcript'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T19:37:55+00:00
updated_at: 2026-12-13T19:37:55+00:00
closed_at: 2026-12-13T19:37:55+00:00
---

# Description

[spacecraft-preview] No open issue was found covering worker reset or
its registry sidecars. The substance is the Rust top-level `reset` in
`rs/agentctl/src/subagents.rs`, the duplicate it leaves behind in
`rs/agentctl/src/worker_reset.rs`, the canonical reset in
`rs/agentctl/src/foreign/lifecycle.rs` and `py/agentctl/foreign/lib.py`,
plus tests, changelog and version copies. No schema, flag, lock,
transport or harness-support change, so no matrix cell moves, and no
guide change: the foreign guide already says `reset` clears an idle
worker and the inbox marks claimed turns before execution.

Rust top-level `agentctl reset` was a second, stale registry
implementation. `migrate` already runs the in-process canonical
runtime, Python reset always did, and the canonical Rust reset existed
for the foreign CLI and MCP, but the top-level command called
`worker_reset::reset_agent`. Its docstring claimed only `session_id`
changed and every other field was rewritten exactly with the reader's
defaults. That was false on ordinary state, not only corruption:
`normalize_row` knew no sidecars, validation or scalar rules, and its
load and save were duplicated inside the module as well.

A genuinely old row lost its recorded policy in every row. Canonical
loading takes a missing `codex_bypass_permissions` with no sidecar as
the historical true; the duplicate defaulted false and wrote it
explicitly, for the target and an unrelated worker alike. Fail-safe in
direction, but a silent policy change: the next Codex turn lost the
recorded bypass. Backend inference was wrong both ways -- `w` plus a
digit plus a `:t` anywhere, against the canonical `^w[^:]+:t[0-9]+$`,
so `wA:t1` became tmux, `w1:tx`, `w1:t` and `w1:t1:x` became herdr,
and an empty backend or mode stayed empty. The real base duplicate,
probed here, reset an old `wA:t1` row with a claimed turn and saved
tmux and false.

A stripped TUI was destroyed, even an unrelated one. Old writers drop
the backend, mode and pane, and `presentation.json` exists to restore
them, so canonical reset refuses that worker as a TUI. The duplicate
reset it, cleared its session and published tmux, headless and no
pane; resetting a good worker converted an unrelated stripped TUI the
same way. An explicit headless row then wins over the sidecar on later
canonical loads, so the pane and mode were not recovered. Sidecars
were ignored on read and write alike: a corrupt `permissions.json`
reset false and succeeded where canonical refuses, a valid
runner-identity boot id answered `runner_boot_id: null` in the CLI
JSON where Python and migrate answer it, and a stale false permission
sidecar beside an explicit true row, and a matching TUI presentation
beside an explicit headless row, both survived for a later legacy
writer to resurrect.

No row was validated or coerced. The duplicate succeeded and resaved
mode `interactive`, `harness_args` as a string, a null status, an
unrelated `{"name": "other"}` padded with nulls, a string bypass and
a float `next_seq`, and kept an integer `runner_started_at` and string
`next_seq` and `runner_pid` as they were. Canonical Python refuses the
invalid rows and coerces the scalars; Rust canonical refuses a null
required string too. Python's null status reading as `"None"` is a
pre-existing canonical divergence and is not pinned here. An unknown
status such as `running` resets in both editions today and still
does, and unknown extra fields are dropped by the canonical record as
they were by the duplicate, so neither is a finding. Duplicates took
the first row where canonical takes the last: a first idle row and a
last busy one reported success and saved both, so the effective
session was never reset. Inbox evidence failed open: a `read_dir`
error counted zero and per-entry errors were flattened away, so a
mode-000 inbox hiding a turn, and an inbox that was a file, both
reset. An `x.json` directory counted busy in both and still does.

A claimed turn was invisible in the canonical reset too, in both
editions. A runner claims by renaming inbox to inflight, parses the
request, loads the record, and only then marks it busy in each harness
turn, while reset checked the busy row and the inbox only. An idle row
with `inflight/000000000003.json` reset and cleared the session. If
the runner had already loaded the old session, its turn resumed the
old context after the `CONTEXT RESET` marker -- a Codex or agy resume
does not write it back, and Muse ran the old UUID while the row held
the new one; before the load, a queued turn silently ran fresh. Idle
is also set before the claimed request is renamed to processed, and a
crashed claim leaves idle beside inflight.

Durability and the transcript were plain. The Rust top-level reset
wrote the fixed `registry.json.tmp` with no fsync: a temporary link
truncated its outside target to registry JSON and left `registry.json`
itself the link, a temporary pipe waited under the lifecycle and
registry locks, and a temporary directory errored only after the
marker. Canonical Rust writes a random exclusive temporary and syncs
the file and directory; canonical Python still takes the fixed name,
which is a residual below. Every reset path appended the marker
plainly, so a transcript link marked its outside target and a pipe
waited under the lock. The caller also passed its own name where
Python and migrate use the loaded record's, and the paused refusal
quoted the caller's name in double quotes.

# Design

Rust top-level reset is the migrate pattern exactly. Under the same
lifecycle lock, with the same adapter, paused and runtime-home
refusals, it calls `reset_agent_context_at` in process with
`record.name`, answers a runtime refusal's message alone, re-reads the
registry, and answers `{result: {name, previous_session_id,
transcript}, record}` with the sidecar-only `runner_boot_id` added to
the response record and nowhere in `registry.json`, then syncs the
turn-runner record as before. A row gone by the re-read answers a null
record and syncs nothing, as migrate and Python do. Error wording
moves to the canonical single quotes, `unknown agent 'x'` included,
and the paused refusal names the record the same way; only substring
tests were found. The duplicate `reset_agent`, its inbox count, its
UUID and its test are deleted. `worker_reset.rs` is retitled as what
remains, repair's ordered-JSON row reader, and says no new operation
may grow on it.

Canonical reset in both editions checks the busy row, else the inbox,
else inflight, in that order under the registry lock. Checking inbox
first closes the rename claim race, because a claimed file is in one
queue or the other and the reverse order can miss it between the two
listings. Any `.json` entry, a directory included, is the same
`agent_busy` refusal; a missing queue is empty and another listing
error propagates, by name in Rust and as its `OSError` in Python. The
intake lock is deliberately not taken: a runner holds it for the whole
turn, so reset would block for hours instead of refusing busy. Rust
generalises one queue count over the directory and propagates
per-entry errors too, so the status and other `pending_count_at`
callers error instead of undercounting; Python keeps its suffix and
exists shape in one shared count. Names no writer mints, `.json` itself
and a `.json.tmp` included, are no turn. The busy-only status rule
stays: starting, error, quota, auth and an unknown status still reset
when both queues are empty and readable.

The marker append is checked in both editions. The parent is created,
then one descriptor is opened create, append, write-only, no-follow,
nonblocking and close-on-exec, required by `fstat` to be a regular
file, and written. A link is refused at the open, a pipe at the open
or by its type, and a directory by name, all with no save of the
cleared session; Python answers the structured `registry_io` the Rust
edition already used, so its CLI and turn callers report the refusal
instead of a traceback or a hang. No mode, owner or link-count policy
is added, because a runner's transcript carries none, and directory
links are still followed. Marker-before-save and the re-read after
reset stay the established contract in both editions, with the
residuals below.

# Acceptance Criteria

- Rust canonical tests on a temporary base: old `wA:t1` and unrelated
  old rows keep herdr, headless and true with their permission sidecars
  written, the tab shapes that prove nothing stay tmux, an empty
  backend or mode falls back, and stale permission and presentation
  sidecars are rewritten or removed.
- A stripped TUI target is refused unchanged with no marker, and an
  unrelated stripped TUI is published herdr, tui and its pane, its
  session kept.
- Interactive mode, string harness arguments, a missing-keys unrelated
  row, a string bypass, a float `next_seq`, a null Rust status and a
  corrupt permission sidecar are refused with no marker and no save;
  scalars coerce; a last busy duplicate refuses and a last idle one
  leaves one row; an unknown agent answers in single quotes.
- The sidecar boot id survives, absent from `registry.json`; Muse
  rotates to a fresh version-4 UUID, Codex takes none, the previous id
  is answered and an existing transcript keeps its bytes before the
  marker.
- Inbox and inflight `.json` files and directories are busy; mode-000
  and file queues in either place error by name, with their modes
  restored; missing queues, non-JSON names and every non-busy status
  reset.
- A transcript pipe with a reader, on a thread with a timeout, a link
  and a directory are refused with the outside bytes and registry
  unchanged, and a link or pipe pre-planted at `registry.json.tmp` is
  irrelevant to the canonical random temporary.
- One top-level turn-runner test: an old row answers herdr, true, the
  previous session, the transcript and the sidecar boot id, absent
  from `registry.json`, and syncs the backend; the existing reset
  selector test is unchanged.
- Python: an inflight turn is busy and a transcript pipe or link is
  refused with the session kept, beside the existing two
  context-reset runner tests unchanged. Python's null status is not
  pinned.
- agentctl 0.3.23, the patch from this base, in every copy.

# Notes

Residuals, named and not absorbed:

- `worker_repair.rs` still uses `load_rows`, `normalize_row` and
  `save_rows`, so a repair save keeps the same permission, stripped
  TUI, inference, validation, duplicate and fixed-temporary flaws,
  although the canonical `recreate_window_at` already exists in
  process. It is the obvious following slice; its crude TUI test row
  lacks required fields and will need a real row. This slice does not
  claim repair, and the retitled module says so where the next reader
  lands.
- Canonical foreign registry artifacts are still plain reads:
  `registry.json` and the presentation, permission and runner sidecars
  can hang on a pipe under the lock, follow a link or read without a
  bound, the runner sidecar's `.ok()` applying only after the read
  returns. Python is the same and still saves through the fixed
  `registry.json.tmp` with no fsync. A lock pipe itself locks
  correctly. That is a separate registry-artifact audit.
- Marker-before-save stays: a full or read-only home can leave the
  marker, the old session and an error, with no journal here. The
  response record is re-read after the registry lock is released, as
  in migrate and Python, so a fast send or turn can move it. Enqueue
  allocates its sequence under the registry lock and writes the inbox
  file after it, so a concurrent send can land during a reset and run
  in the new context; that is concurrent-call ambiguity, not the claim
  race this slice closes.
- The other idle and queue readers were not re-audited: status pending
  still counts the inbox alone, migrate and recreate keep their own
  pause and identity handshakes, `next_pending_message_at` and the
  message-sequence listing still flatten per-entry errors, and a
  runner's own transcript appends are still plain in both editions.
- An unknown or starting status, a `.json` directory counting as a
  turn, a dangling queue link reading as missing, directory links,
  transcript mode, owner and link count, and unknown row fields dropped
  by the canonical record all stay as they were. Python's null status
  reading as `"None"` stays a canonical divergence.

Verification, with no cargo or other heavy build here under farm
stress. The red probe of the real base duplicate reset succeeded over a
claimed turn and saved tmux and false for an old `wA:t1` row; the new
canonical Rust tests on the base passed the row cases the canonical
reader already decided and failed only the claimed turn and the
transcript pipe, and the new Python tests failed the same two beside
the existing two context-reset tests. A standalone rustc probe of the
whole real foreign lifecycle, registry, ownership, procstat and runner
with the real worker row and repair modules and the real serde,
serde_json, libc, chrono, fs2 and regex rlibs -- stubbing only the TUI
delivery surface no reset test exercises -- passed all 6 reset tests
and 30 lifecycle, registry and repair tests, and clippy-driver on that
probe was clean. The focused and neighbouring pytest passed 7, and
strict mypy, no-Any, rustfmt `--check`, the agentctl
standalone-rustdoc check, issue-parse, issue-numbers, client-names,
confidential-names, documented-defaults, editions, site,
embedded-userguides and `git diff --check` were clean. The top-level
routing is the migrate pattern copied in shape and pinned by the new
turn-runner test, but that test, focused cargo, the subagents compile,
workspace clippy, the reset differential, build provenance and
`make validate` are still to run.
