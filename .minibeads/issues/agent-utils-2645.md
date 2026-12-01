---
title: 'wrkslots-slot-created-with-null-owner: status, audit and doctor say an unbound owner is unbound (not dead), and sweeps treat it as unknown'
status: open
priority: 1
issue_type: task
assignee: cl-census
labels:
- wrkslots
created_at: 2026-12-01T07:45:00-05:00
updated_at: 2026-12-01T07:45:00-05:00
---

# Description

By design, `wrkslots create` without `--owner-pid` leaves the slot's owner unbound: the coordinator creates the slot, and the agent then binds itself with `wrkslots adopt` from its own process. One consumer's launch script skipped the `adopt` step. Its slot row was published with `owner: null`, and the consumer's own sweep read that null owner as a dead owner and emptied an 86.6e9-byte build target.

wrkslots never said that "unbound" is different from "dead". A status row with no owner carried only `owner: null` and `owner_state: "indeterminate"`, and doctor reported nothing however long the slot stayed unbound.

# Design

This change touches outputs only. No existing field changes type or meaning, and no new persisted member is added (older readers still parse every record):

- `status --format json` adds `owner_binding: "unbound"` and `owner_binding_detail` to an agent row with no recorded owner, and to no other row. Validate rows without an owner are left as they are, because their run, not an owner process, is their liveness authority.
- The status text prints a second line for that row: `owner: unbound (not dead): ...`.
- `audit --format json` adds `owner_binding: "unbound"` to the same rows.
- `owner`, `owner_state` and `owner_detail` keep their old values. A row without `owner_binding` means "not reported unbound", which matches the rows older wrkslots versions print.
- `doctor` (full and `--quick`) reports an `unbound-owner` finding for an agent slot still unbound more than 15 minutes (900 s) after create. The finding gives the exact command, `wrkslots adopt SLOT --agent AGENT --owner-pid "$PPID" --expected-generation N`, and its remedy points to `recover-unbound-owner` for an agent that has exited. Its detail carries no live age, so it reads the same at any later time. Validate rows without an owner are never flagged.
- The Rust edition (`rs/wrkslotsd`: status, audit and doctor) prints the same keys, line and finding, so the existing parity suites stay at parity. The keys are added outside the shared row builders (`_status_record`, `_audit_record` and their Rust counterparts), and only to unbound agent rows.
- The user guide says that an unbound owner is not a dead owner, and that sweeps must treat the slot as unknown.

# Acceptance Criteria

- Tests in `py/wrkslots/tests/test_unbound_owner.py` check:
  - the status JSON and text;
  - the audit JSON;
  - the 900 s threshold, the exact message and the adopt command;
  - that a validate row without an owner is neither marked nor flagged;
  - the doctor finding in both the full and the `--quick` forms.
- `py/wrkslots/tests/test_unbound_owner_rust.py` checks that both editions mark only the unbound agent row, in status (JSON and text), audit JSON and doctor (full JSON, `--quick` JSON and text), in the same words.
- On main before this change these tests fail; with it they pass.
- The existing Python-vs-Rust parity tests for status, audit and doctor pass.

# Notes

[opus 5] Filed 2026-12-01 by cl-census; coordb assigned the number. The evidence is a read-only copy of the consumer's `active-state-recorded` event for the slot (`record.owner` null).

Scope item 4 (bind at create) needs no new flag, so no follow-up is filed. `create --owner-pid PID` already binds a live process generation at create. The owner must be in the invoking command's own ancestry (the proof `adopt` uses), or, when the coordinator invokes create, a descendant of that coordinator. A launcher that starts the agent only after create must still run `adopt` from the agent's shell. Refusing to publish a row that has neither an owner nor an explicit ownerless record stays with #1579.
