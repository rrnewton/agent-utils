---
title: 'worker-repair-registry-parity: repair is the canonical runtime and a Herdr tab is proved'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T21:57:28+00:00
updated_at: 2026-12-13T21:57:28+00:00
closed_at: 2026-12-13T21:57:28+00:00
---

# Description

[spacecraft-preview] The residual named by #3038
worker-reset-registry-parity. The substance is the canonical
`window_exists`, tab proof and `recreate_window_at` in
`rs/agentctl/src/foreign/lifecycle.rs`, the backend config loader in
`registry.rs`, the turn-runner branch of top-level `repair`, the two
modules that branch leaves behind, tests, changelog and version
copies. The harness-wrapper viewer branch is unchanged. No Python
behaviour, schema, flag, lock or harness-support change, so no
matrix cell moves, and no guide change: the guide already says
repair recreates a missing presentation for a live runner. Held
work and #3043 shepherd-state-failures are excluded apart from
version and changelog copies.

Rust had two repairs, and neither matched Python. The canonical
`window_exists` returned false for every headless Herdr target
without a Herdr call. Status therefore always called a live Herdr
worker degraded, GC did the same, a startup-grace worker with a
real tab read dead, GC and down never closed a real tab, and
migration restore left the old tab behind. The direct tab helper GC
and down used for a TUI was wrong the other way: an error that was
not not-found read present, so an empty read, an API error and a
timeout all proved existence.

Worse, the Rust turn path heals a missing window before each send,
so each turn could create another transcript tab, repoint the
registry and orphan the tab before it. Canonical repair skipped
the main guards too. A dead or reused runner got a new tab, a TUI
answered a successful no-op, and a present tmux window answered
mode `headless` rather than `already_present`, with an invented
pane lookup Python does not answer. The transcript was a bare
`tail -n 200 -F` with neither notice nor `touch`, no
`presentation_restored` event was written, and success still
answered `window_alive: false`. An invalid tmux target fell back
to the default session, and launch errors kept their raw codes
instead of `presentation_recreate_failed`.

Top-level `worker_repair` was closer to Python, but it used the old
row reader #3038 left it. It could turn a stripped TUI into an
explicit headless row, losing the pane and the historical
permission policy, and it kept the wrong duplicate row, unvalidated
rows, wrong tab inference and a fixed temporary file. It held the
registry lock across unbounded backend calls, passed the caller
name so a rename alias could fail, partly hard-coded the Herdr
workspace label, and appended its event without the event lock.
Both Rust paths also lost a corrupt `backend.json`: they read it
as empty and replaced it with only the workspace id, and
remembering a workspace swallowed its write error. A missing tmux
in an unchecked call read success, because `ExitStatus::default()`
is a zero exit.

The audit compiled the real lifecycle, registry, ownership,
runner, repair and row-reader modules against fake Herdr and tmux
programs. A present live Herdr tab created `w1:t9`, repointed the
registry, wrote no event and answered `window_alive: false`; a
dead runner did the same; a TUI without a pane was a successful
no-op with no backend call; status was degraded with no Herdr
call; GC archived a dead present worker without `tab close`;
startup grace with a present tab was `dead_runner`; the invalid
tmux target `bogus` created `subagents:worker`; a corrupt
`backend.json` was replaced by `{"herdr_workspace_id":"w1"}`; a
duplicate stripped TUI saved headless, no pane and
`codex_bypass_permissions: false`; and a fixed-temporary link
overwrote its outside file and made `registry.json` the link. A
static red probe named each shape again before the fix.

# Design

`herdr_tab_exists` answers a result. Only canonical not-found text
means absent; an empty or invalid JSON read, an API error and a
timeout remain errors, each under the normal Herdr bound.
`window_exists` takes the proc root and answers a result: TUI pane
and tmux answers stay as they were, an empty non-tmux target is
absent without a call, and any other non-tmux target gets the tab
proof, not only a backend spelled `herdr`. GC names a tab-probe
error, preserves that worker and continues, for a headless worker
and a dead TUI pane alike, because GC has a preserve-and-continue
list and an unproved tab is not a death certificate. Status, the
live-agent proof, down, migration restore and repair propagate the
error. Forced down still makes no tab probe.

`recreate_window_at` is rewritten in Python order. A TUI refuses
with `tui_recreate_unsupported` and a dead runner with
`dead_runner`, `None` named for no pid, both before a backend
call. A proved window answers `already_present`, with no pane,
launch, save or event and no second proof. Only tmux then tries a
pane break. Else the exact Python transcript command launches,
with its two notices, `touch` and `tail -n +1 -F`. Only transcript
launch errors wrap as `presentation_recreate_failed`, by message
alone, an invalid recorded tmux target and a damaged backend
config included; break-pane errors stay outside that wrap, as in
Python, so a failed break keeps its own message and an invalid
target with a live pane keeps `invalid_tmux_target`. Under the
registry lock the current row is reread and only its target
changes, the whole current row answering; a row that vanished
during launch keeps the current Rust unknown-agent error. The
locked `presentation_restored` event follows, for a break and a
transcript view alike, and the final window is probed again, so a
false final proof is success with `window_alive: false`, not a
hard-coded true. Only break-pane answers a pane id.

Lifecycle reuses the registry backend-config loader. A corrupt or
non-object `backend.json` refuses and stays unchanged, in the
configured workspace, the orphan proof and workspace remembering
alike; a non-string or empty id still reads as none, remembering
preserves the other keys, and its write error is reported. The
custom workspace label decides the configured, listed and created
workspace, with no hard-coded copy. A missing tmux in an unchecked
call is exit 127, so a checked launch names `new-session` rather
than choosing a window in a session nothing proved.

Top-level turn-runner repair is routed like reset and migrate. The
cloud and harness-wrapper branches are unchanged and still return
before the lifecycle lock. Under that lock the runtime repair runs
in process with `record.name`, never the caller name, a paused
record takes single quotes, and a runtime refusal answers its
message alone. The row is reread, the sidecar-only boot identity
is added to the response record and nowhere in `registry.json`, a
row gone by the reread answers a null record, and the turn-runner
record syncs as today. `worker_repair.rs`, `worker_reset.rs` and
their module lines are deleted, so no second row reader remains
for a new operation to grow on.

# Acceptance Criteria

- One integration binary, because `HERDR_BIN` and `PATH` are
  process-wide, with fake Herdr, fake tmux and fake proc records
  and one sequential test: a present Herdr tab is
  `already_present` in one call with no pane, save or event, a
  missing one launches the exact transcript command through an
  empty pane-run success, writes the restored event and its
  preview, saves only the target and proves the final tab, and a
  final not-found answers `window_alive: false`.
- A tab API error, wording that merely says no such tab, an empty
  tab read, invalid JSON and a timeout propagate unwrapped with
  the registry unchanged; dead and reused runners, no pid, an
  explicit TUI, a stripped TUI republished whole and an unrelated
  invalid row make no backend call.
- An old row keeps the backend its tab proves and the historical
  permission policy, an unrelated old row too; the last duplicate
  row wins and leaves one row; the sidecar boot identity reads
  back and stays out of `registry.json`; corrupt and non-object
  backend config refuse unchanged inside the transcript wrap; a
  custom workspace label rejects the listed default, creates its
  own and remembers it beside the other keys; a remembering write
  error is reported; a rename failure proves and closes the tab it
  made, with no event or save.
- Tmux present, pane break with the registry bytes unchanged, a
  break failure outside the transcript wrap, an invalid target
  with a pane unwrapped, a transcript view in an existing session
  with the exact command, an invalid target with no pane wrapped,
  and missing tmux naming `new-session`.
- The shared probe: status shows a present tab alive and not
  degraded and propagates a probe error, startup grace accepts a
  present tab, an empty target makes no call and a non-tmux
  backend is proved, GC preserves a probe error and continues to
  close and reap a dead present worker and preserves a dead TUI
  pane after a probe error, down closes a present tab and
  preserves the row after a probe error, and forced down makes no
  Herdr call.
- One top-level test with a stripped TUI: a paused record takes
  single quotes, repair then refuses with the runtime message
  alone, the top record stays interactive with its pane rather
  than syncing to headless, and the runtime row is republished
  whole with no event.
- The existing tmux differential still matches Python calls,
  document and registry exactly.
- agentctl 0.4.1, the patch from this base, in every copy.

# Notes

Residuals, named and not absorbed:

- Plain canonical artifact reads stay plain. The registry,
  sidecars, backend config, previews and events can still follow
  links, read without a bound or hang on a pipe, and Python is the
  same. Tmux calls stay unbounded and a tmux error still reads as
  absent in a window proof, an unchecked spawn error other than a
  missing tmux also reads 127 and no one-time missing-tmux warning
  is printed where Python prints one, and window close stays
  best-effort: a
  Herdr target with no colon gets no close even when its tab proof
  succeeds, and a launch cleanup whose own tab read errors keeps
  the launch error rather than the cleanup one.
- A row replaced during launch keeps its current fields with only
  the target changed, a vanished row leaves the launched tab an
  orphan under the Rust unknown-agent error where Python keeps the
  old row, and an event or final-proof failure can follow a save.
  GC still makes its backend calls under the registry lock and
  top-level repair under the lifecycle lock, as migration does;
  only the registry lock in repair itself is now the save alone.
  Down stops a headless runner before its tab proof, so a probe
  error preserves the row and state with the stop marker written,
  and forced down still looks up the legacy tmux guard.
- Not-found is canonical text, so invalid output containing that
  text reads absent in both editions. GC naming and preserving a
  probe error is the Rust choice here, where Python lets a
  headless tab error abort the scan and re-probes a dead TUI pane;
  status then propagates a headless probe error and loses the GC
  notes, while a dead TUI tab is not probed again in status.
  A status proof makes one bounded tab call per headless Herdr
  worker, and a default status that collects first proves it in
  GC and again in status, as Python does. A null response record
  syncs and saves nothing at the top level, as today.

Verification. The audit probed every case on the base and a static
red probe named each shape before the fix. The new repair
integration binary passed its one sequential test beside the
empty-actions, gate, MCP, TUI launch and read and build-provenance
binaries, nine tests in all, the lifecycle library tests passed
12, the top-level stripped TUI test passed, and the tmux repair
differential passed 3, matching Python calls, document and
registry exactly. Cargo clippy for agentctl all targets with
warnings denied was clean, and rustfmt `--check`, the agentctl
standalone-rustdoc check, issue-parse, issue-numbers,
client-names, confidential-names, documented-defaults, editions,
site, embedded-userguides and `git diff --check` were clean.
Workspace clippy and tests and `make validate` are still to run.
