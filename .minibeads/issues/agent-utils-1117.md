---
title: 'herdr-empty-stdout-actions: treat a zero-exit empty-stdout herdr action as success in both editions'
status: closed
priority: 2
issue_type: bug
assignee: mu-rsctl
created_at: 2026-11-09T05:53:08.000000000+00:00
updated_at: 2026-12-13T08:49:09.000000000+00:00
closed_at: 2026-12-13T08:49:09.000000000+00:00
---

# Description

Some successful Herdr action calls exit 0 with empty stdout (observed live: `herdr pane send-text <pane> <text>`). Both editions' Herdr wrappers demand a JSON body and report the success as a failure: Python `py/agentctl/foreign/lib.py` `_herdr` runs `json.loads("")`, which raises and becomes `AgentOperationError("herdr_api_invalid", "... returned invalid API JSON: ")`; Rust `rs/agentctl/src/foreign/lifecycle.rs` `herdr_call` produces the same `herdr_api_invalid` shape.

User-visible consequence, confirmed in a live scratch-workspace keeper exercise on 2026-11-08 (both editions): `herdr-subagents keeper ensure` prints "[keeper] created <tab> pane=<pane>, but could NOT start the status loop: herdr pane send-text ... returned invalid API JSON:" followed by "[keeper] the keeper still protects tab-close; the loop is cosmetic" — even though the text WAS delivered and the status loop is running (verified by reading the pane: status output repeats on the interval; one iteration even GC-reaped a dead scratch agent). The keeper deliberately degrades loudly instead of failing, so the visible damage there is a wrong, alarming message on every ensure; any other caller of an empty-stdout action gets a spurious `herdr_api_invalid` for a call that worked.

# Design

- In each edition's Herdr wrapper used for action calls, treat a zero-exit, empty-stdout response as an empty result (`{}`) instead of invalid JSON. Non-empty invalid JSON stays `herdr_api_invalid`; non-zero exits stay errors.
- Python: in `_herdr` (or a dedicated action helper), empty stdout after a zero exit parses as `{}`.
- Rust: in `herdr_call`, empty stdout after a zero exit yields an empty object, or route pure action calls (`pane send-text` and friends) through `herdr_action` semantics.
- Fix both editions together so parity does not drift.

# Acceptance Criteria

- A test in EACH edition: a fake `herdr` that exits 0 printing nothing for an action subcommand is accepted by the wrapper; a fake printing garbage still raises `herdr_api_invalid`.
- `keeper ensure` against a live (or faithfully faked) Herdr no longer prints the "could NOT start the status loop" warning on a successful send.

# Notes

Found during the B3-7 live-Herdr keeper exercise (scratch workspace, since removed). Parity between editions is currently exact, wart included. Callers audited at filing time: keeper `ensure` is the visible one; any action-style call routed through the JSON-demanding wrapper is in scope. First filed as a GitHub issue (since closed as renumbered); the file ledger number here is authoritative.

## Resolution

[spacecraft-preview] Routed by command on the main client's table, which already
settled which Herdr commands answer JSON and which answer only by exit status.
The JSON readers are unchanged: empty stdout was not read as `{}`, because an
empty exit-0 workspace or tab get would then prove existence, an empty
process-info would read as a dead pane, and an empty create would fail later
with a worse message. Empty and garbage stay `herdr_api_invalid` there.
Reads, creates, tab rename and agent wait stay JSON in every wrapper; pane
send-text and every foreign tab close (keeper retire, teardown, and both
launch cleanups, in both editions) take the existing action helper, so an
empty close no longer retries a short id, reports a closed keeper as a
warning, or turns the original launch error into `herdr_cleanup_failed`.

A third wrapper had grown since filing: Rust `worker_repair` demanded JSON for
pane run and its cleanup close, so a turn-runner repair launch ran its command,
read the empty success as invalid API JSON, and closed the tab it had just
launched into. It now splits into a stdout helper, the JSON reader over it,
and an action helper, keeping its own unbounded `run()`, string errors and
looser result-or-value envelope, with the binary threaded through as a test
seam because `HERDR_BIN` is process-wide. Its cleanup close stays best-effort.

The garbage clause above is corrected in one respect: garbage raises
`herdr_api_invalid` only from a JSON call, never from an action. An action's
exit 0 is the whole answer, as the main client's exit-status helpers have it;
validating non-empty action stdout would fork that rule and break on any
plain-text success a Herdr version prints. Non-zero stays an error everywhere.
Rust `herdr_action` is now `herdr_stdout` discarded, as Python `_herdr_action`
already was, which also gives it the other edition's error detail: a non-zero
exit keeps stderr else stdout else the exit code, and a timeout names its
bound.

Coverage is scripted fakes and call logs only, no live Herdr: one Rust
integration binary (keeper ensure without the warning, one full-id close with
no fallback, a TUI launch cleanup returning the rename error, empty and
garbage tab gets invalid, and stdout-only refusal detail kept), a
`worker_repair` unit test through the binary seam (empty pane run launches
without a close, a rename refusal stands, an empty tab get stays an error),
and a Python `subprocess.run` dispatcher (keeper ensure and retire, empty and
garbage reads, and one launch cleanup), with the two Python fakes that captured
through the old routing moved to the action helper. The private headless Rust
launch cleanup close is covered by the same helper plus the TUI case, not a
second binary. No CLI or harness behaviour changes, so no docs, guide, skill
or matrix cell.

Evidence, focused only and no broad gate here: release
`herdr_subagents_empty_actions`, `herdr_subagents_tui_launch` and
`herdr_subagents_tui_read` passed 1 each, and the `agentctl` lib
`worker_repair` filter passed 2, so the Rust legs compiled and ran. Release
clippy for `agentctl` at all targets with warnings denied, workspace rustfmt
check, and strict mypy on the 3 touched Python files were clean, and
`test_backends.py` passed 90. Issue-parse and client-names checks were clean.
