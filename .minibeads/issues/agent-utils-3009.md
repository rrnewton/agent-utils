---
title: 'agentctl-agy-slot-trust: trust the resolved slot on a slot start, not the caller''s directory'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-12T10:05:12+00:00
updated_at: 2026-12-12T10:05:12+00:00
---

# Description

`start_inner` rendered the adapter's session-only folder trust from the
initial cwd -- the CLI's `.` default for `start --slot` without `--cwd`
-- and resolved the slot only later, so agy launched in the slot
carrying `--settings {"trustedWorkspaces":[caller]}` and still parked
on its trust screen.

Agy is the only adapter overriding `workspace_trust_arguments`
(Claude/Codex/Muse take the empty default; Muse's `--trust-workspace`
is an operator flag and its hooks pre-trust already runs in
`record.cwd`), so no other harness was affected today. Relaunch already
rendered from `record.cwd`; a record written by the buggy start keeps
its recorded `--settings`, which cannot be told from an operator's own.

The Python edition has no interactive agy to mirror: the CLI requires a
declared effort and `reasoning_arguments` refuses agy,
`harness_arguments` has no agy preset, and headless agy refuses `--slot`
and preflights the user's own `trustedWorkspaces` for its cwd.

# Design

The fix is in the ordering, not in agy: `start_launch_arguments`
composes one start's vector from the structured arguments plus the
adapter's trust for a named launch directory. The vector is still
composed and validated before any slot work (no directory named), then
built for real once the directory is known -- the canonical
`slot_path`, before a root relay line is built from the arguments, or
the caller's cwd without a slot. Any future trust override therefore
gets the resolved directory, relay included.

Trust joins the structured vector, so an adapter's trailing subcommand
stays last and Claude's assigned `--session-id` stays first; a caller's
own `--settings` still wins.

No harness matrix cell changes: the matrix has no agy column and no
listed harness's support moves. The shared `USER_GUIDE` (already
"Antigravity CLI (agy), Rust edition") now says the trusted directory
is the resolved slot.

# Acceptance Criteria

- A slot start trusts the resolved slot, not the caller's directory, in
  the exact recorded and launched agy vector; a plain start trusts its
  own directory, and a caller's own `--settings` still wins.
- The argument vector is still composed and validated before any slot
  work, and the real vector is built before a root relay line is built
  from the arguments.
- The user guide says the trusted directory is the resolved slot.

# Notes

[spacecraft-preview] Closed by the commit carrying this issue.
`a_slot_start_trusts_the_slot_not_the_callers_directory` was red on base
(`trustedWorkspaces` carried `.../project`, the caller, instead of the
slot root) and green after. Focused `cargo test -p agentctl --lib` (new
test, slot box/failures, root project box, agy trust) 5 passed, no
warnings; a wider focused run including project-box and direct-start
tests 9 passed before the unused-assignment cleanup. `cargo fmt --all
--check` clean. No heavy or broad gate.
