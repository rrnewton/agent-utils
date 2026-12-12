---
title: 'wrkslots-slot-created-with-null-owner: status, audit and doctor say an unbound owner is unbound, not evidence of death; liveness_state decides'
status: open
priority: 1
issue_type: task
assignee: cl-census
labels:
- wrkslots
created_at: 2026-12-01T07:45:00-05:00
updated_at: 2026-12-01T08:39:00-05:00
---

# Description

By design, `wrkslots create` without `--owner-pid` leaves the slot's owner unbound: the coordinator creates the slot, and the agent then binds itself with `wrkslots adopt` from its own process. One consumer's launch script skipped the `adopt` step. Its slot row was published with `owner: null`, and the consumer's own sweep read that null owner as a dead owner and emptied an 86.6e9-byte build target.

wrkslots never said that "unbound" is different from "dead". A status row with no owner carried only `owner: null` and `owner_state: "indeterminate"`, and doctor reported nothing however long the slot stayed unbound.

# Design

This change touches outputs only. No existing field changes type or meaning, and no new persisted member is added (older readers still parse every record):

- `status --format json` adds `owner_binding: "unbound"` and `owner_binding_detail` to an agent row with no recorded owner, and to no other row. Validate rows without an owner are left as they are, because their run, not an owner process, is their liveness authority.
- The words, the same in every output: 'unbound: the owner process is unknown (never bound); a null owner is not evidence of death; liveness_state reports "alive", "dead" or "unverifiable"'. liveness_state comes from the registered liveness authority, and `remove` and `recover-unbound-owner` act on its answer. So the text must never tell a consumer to keep a slot that the authority reports dead (cold review), nor to read the null owner as death.
- The status text prints a second line for that row: `owner: unbound: the owner process is unknown (never bound); ...`.
- `audit --format json` adds `owner_binding: "unbound"` to the same rows.
- `owner`, `owner_state` and `owner_detail` keep their old values. A row without `owner_binding` means "not reported unbound", which matches the rows older wrkslots versions print.
- `doctor` (full and `--quick`) reports an `unbound-owner` finding for an agent slot still unbound more than 15 minutes (900 s) after create. The words depend only on the stored row, never on a live age or a liveness probe, so both editions and both forms agree:
  - with no handoff: the exact `wrkslots adopt SLOT --agent AGENT --owner-pid "$PPID" --expected-generation N`, offered only if this slot's liveness_state in `wrkslots status --format json` is "alive" (the text form of `status` does not print `liveness_state`, and "live" is not one of its values). The remedy covers all three values: if it is "dead", never adopt, see `recover-unbound-owner`; if it is "unverifiable", neither adopt nor recover it on this evidence -- see `liveness_detail`, resolve why the liveness authority could not answer, then read it again.
  - with a recorded handoff (`recover-unbound-owner` keeps the owner null): "handoff pending (recorded T): the slot awaits removal", and no adopt at all. Adopting would bind a live owner and block that removal.
  Validate rows without an owner are never flagged.
- The Rust edition (`rs/wrkslotsd`: status, audit and doctor) prints the same keys, line and finding, so the existing parity suites stay at parity. The keys are added outside the shared row builders (`_status_record`, `_audit_record` and their Rust counterparts), and only to unbound agent rows.
- The user guide says that an unbound owner is not evidence of death, that the owner process is unknown, and that liveness_state decides.

# Acceptance Criteria

- Tests in `py/wrkslots/tests/test_unbound_owner.py` check:
  - the status JSON and text, with the exact words;
  - the audit JSON;
  - the 900 s threshold, the exact detail and remedy, and the adopt command;
  - that a recorded handoff yields "handoff pending" and no adopt;
  - that a validate row without an owner is neither marked (status, audit) nor flagged (doctor, full and `--quick`);
  - the doctor finding in both the full and the `--quick` forms.
- `py/wrkslots/tests/test_unbound_owner_rust.py` extends the status parity fixture with three rows: a fresh unbound row (marked, not yet flagged), an old unbound row with a handoff (flagged, no adopt) and an ownerless validate row (never marked or flagged). Both editions must agree in status (JSON and text), audit JSON and doctor (full JSON, `--quick` JSON and text).
- On main before this change these tests fail; with it they pass.
- The existing Python-vs-Rust parity tests for status, audit and doctor pass.

# Notes

[opus 5] Filed 2026-12-01 by cl-census; coordb assigned the number. The evidence is a read-only copy of the consumer's `active-state-recorded` event for the slot (`record.owner` null).

Scope item 4 (bind at create) needs no new flag, so no follow-up is filed. `create --owner-pid PID` already binds a live process generation at create. The owner must be in the invoking command's own ancestry (the proof `adopt` uses), or, when the coordinator invokes create, a descendant of that coordinator. A launcher that starts the agent only after create must still run `adopt` from the agent's shell. Refusing to publish a row that has neither an owner nor an explicit ownerless record stays with #1579.

Follow-up (needs a number): per the cold review, `adopt` does not refuse a record that carries a handoff. A coordinator copying an older adopt suggestion could bind itself as a live owner and block the pending removal. `adopt` (both editions) should refuse a handed-off record by name. This change only stops suggesting adopt in that state.
