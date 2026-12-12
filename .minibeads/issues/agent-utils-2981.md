---
title: 'bind-archived-session-transfer: explicit bind-session cannot reclaim a session from a same-seat archived generation'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-09T16:45:00-08:00
updated_at: 2026-12-09T16:45:00-08:00
---

# Description

A renamed lane cannot restart: `restart --when-idle` refuses
rc 75 because the lane's native session is "already registered"
to two ARCHIVED generations of its previous name, and
`bind-session` — the documented repair route — refuses with the
same error. The live record, its pane, and the session are all
the same seat; only the archived generations' ownership blocks
recovery.

Code shape today:

- `identity_owner` (`rs/agentctl/src/subagents.rs`) scans live
  records, pending-claim records, and archived generations;
  archived owners bind deliberately (#2124) so a revive cannot
  assert another seat's session under a second name.
- `bind_session_locked` refuses on any other owner before its
  live-pane evidence check, so the explicit operator bind — the
  one path that independently verifies the session is reported
  by exactly the target's live pane — cannot transfer a binding
  from an archived generation.
- Resume discovery in restart/revive hits the same owner and
  refuses, and `guard_duplicate_capture` unbinds the live
  record's captured session naming the archived owner. The only
  current repair is hand-editing archived `agent.json` files to
  clear session fields, which loses provenance and bypasses
  lineage.

# Design

- In `bind_session_locked` only, an archived-only owner does
  not refuse when both same-seat proofs hold: (a) the session
  is reported by exactly the target record's live pane (the
  existing reported-pane check), and (b) the archived record's
  canonical cwd equals the target record's canonical cwd.
- On such a bind, transfer ownership atomically under the
  existing locks: write the target binding as today, clear the
  archived record's session ownership fields
  (`session_value`, `goal_session_id`, `resume`,
  `native_session`), and append a lineage entry recording the
  transfer (from archived name/generation, session id, target).
- Live and pending-claim owners still refuse absolutely, in
  bind and everywhere else. Discovery paths
  (`guard_duplicate_capture`, restart/revive resume discovery)
  keep refusing on archived owners: nothing transfers
  implicitly; only the explicit operator bind transfers.
- Offline binds (dead target record) keep refusing on archived
  owners: without live-pane evidence there is no same-seat
  proof, so #2124 stands.

# Acceptance Criteria

- Renamed-lane case: live record + archived same-cwd generations
  owning its session → `bind-session` succeeds, archived fields
  cleared, lineage entry appended, `restart --when-idle` then
  resumes the bound session.
- Cross-seat case: archived owner with a different canonical
  cwd still refuses bind with the registered-owner error.
- Live-owner and pending-claim-owner binds still refuse.
- Session reported by another or ambiguous live pane still
  refuses (existing reported-pane check unchanged).
- Python edition mirrors the transfer (bind path parity);
  differentials cover transfer and cross-seat refusal.

[spacecraft-preview] Verified on main: transfer landed in b434f501b
plus review fixes in both editions. The adoption differential now
also covers the cross-seat case (different canonical cwd refuses
rc 75 with the registered-owner error, archived, successor, and
lineage bytes intact). Focused adoption shard: 61 paired checks
agree.

This issue stays open. Pending-claim refusal and restart after
transfer have generic coverage, but not dedicated chain tests.
