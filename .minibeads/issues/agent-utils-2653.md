---
title: 'gate-outside-booking-drop-files: gate.py books each gate draw with the neighbour admission via drop files'
status: open
priority: 2
issue_type: feature
labels:
- gate
created_at: 2026-12-01T10:53:00-05:00
updated_at: 2026-12-01T10:53:00-05:00
---

# Description

`gate.py` runs heavy validation that draws on `/data`, but it does not tell the neighbour team's admission about that draw. The neighbour counts booked bytes from drop files (one JSON per START/END event) and the house gate requires `/data >= floor + booking + U`, where `U` is the undrawn booked total. Today an operator hand-writes those files with a shell script before and after each gate, so a forgotten or wrong file either hides the draw from the house accounting or blocks the host on a stale booking.

# Design

- `gate.py` books each admitted gate run itself. On grant and immediately before the contained command starts, it writes a START file; in the admitted run's `finally` path (success, failure, and signal abort alike) it writes the matching END file. A START with no END stays booked, fail-closed.
- Each file is one ASCII JSON object with no extra keys: START carries `schema` (the neighbour's booking schema id, read from the host file as `booking_schema`), `event`, `team`, `gate_id`, `owner_agent`, `unit`, `data_bytes`, `hs_bytes`, `node0_kb`, `start_utc`, `expected_end_utc`; END carries `schema`, `event`, `team`, `gate_id`, `end_utc`, `measured_data_draw_bytes`. Files are written as a temp file in the same directory, moved with `mv -n`, then `chmod 0444`; a name that already exists is never overwritten and refuses the run.
- `gate_id` is unique per gate run (the admission run id, short form), so a rerun of the same work never collides with the first run's files.
- The gate gates itself on free `/data >= floor + data_bytes + U`, where `U` is `U_UNDRAWN_BYTES` read by exact key from the configured U file and the file's `STAMP` age must be within 0..1800 s. Owner-priority gates use a lower floor (`booking_owner_floor_bytes`) than other gates. The check is a pre-grant deferral signal, re-checked immediately before the grant, that holds no slot while waiting and composes with the existing admission hold, blackout, and deferral signals without bypassing any of them. A missing U file, a missing key, or a stale stamp defers fail-closed, naming the problem.
- The drop directory, the U file, both floors, the team, and the booking schema id all come from a per-host file (`~/.local/etc/agent-utils/gate-booking.toml` keys `booking_drop_dir`, `booking_u_file`, `booking_floor_bytes`, `booking_owner_floor_bytes`, `booking_team`, `booking_schema`, with per-key environment overrides), never hard-coded. With no host file, booking is disabled and gates run exactly as before. Nested exclusive phases do not book separately; they are part of the parent gate's draw.
- Tests use a scratch drop directory and a fake U file via the environment overrides; no test writes a real booking.

# Acceptance Criteria

- An admitted gate writes a valid START before its command runs and a valid END after, on success, failure, and abort; a hard-killed gate leaves only the START.
- A gate below its floor (owner and non-owner floors tested separately) waits holding no slot and starts when the predicate passes; a missing U file, missing key, or stale stamp defers fail-closed naming the problem.
- A booking name collision refuses the run and never overwrites an existing file; a rerun uses a different `gate_id` and does not collide.
- With no booking host file, gate admission behaves exactly as before; a nested exclusive phase writes no booking of its own.

# Notes

[watermelon-full-preview] Filed 2026-12-01 for mu-gatebook. The drop-file schema and house rule are defined by the neighbour team's intake document; this change implements the gate side only and never writes outside the configured drop directory.
