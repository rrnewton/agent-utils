---
title: 'agentctl-native-session-every-harness: every retired lane''s archive keeps its native session id, for every harness'
status: closed
priority: 2
issue_type: feature
assignee: mu-ownerasks
labels:
- agentctl
- harness
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-12T11:46:53-08:00
---

# Description

The owner wants any past agent to be resumable, so every retired lane's archived record should keep its native session id and a short description. Codex lanes were archived with `native_session` null in `agent.json` and in `launch_spec`, while Claude lanes have it.

# Design

- Capture the native session id for every harness at start, or recover it at stop from the harness's session store, and keep it in the archive.
- Add a read-only back-fill report for older Codex records, matched from Codex's session store by working directory and start time.
  - Ambiguous matches are refused.
  - It writes only on the registry owner's word.
- Update the harness support matrix in the same commit.

# Acceptance Criteria

- A Codex start, through a stand-in codex, records `native_session`, and a stop recovers a missing one from the session store.
- The back-fill report lists matches and refuses ambiguous ones, writing nothing in its default mode.
- The harness support matrix is updated. The field already exists, so there is no reader-skew risk.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. An owner request.

Staffed 2026-12-03 with mu-ownerasks.

[spacecraft-preview] Closed 2026-12-12 by the stop-capture and
archived back-fill commit for #2731
agentctl-native-session-every-harness, reworked onto the landed
#1603 agentctl-orphaned-harness census. One field-named census now
counts a real wrapper's valid (hyphenated-UUID) `headless.session`
beside the top field, pair, resume, goal pin, and launch spec, with
the same validity in both editions. Selection stays #1603's: a goal
pin is veto-only, and the named-record interactive revive stops a
wrapper before choosing a conversation, without naming a sole or
dissenting wrapper session. Stop and the explicit back-fill may
fill the uniform field from a sole goal or
wrapper session. `agentctl doctor --archived-native-sessions` is
read-only by default, heads only, fingerprint only; one explicit
apply batch writes appliable exactly-one rows under the identity
lock after a generation recheck. The harness support matrix carries
the full rules.

This is not an archive guarantee, and the exclusions are the closure
terms: unknown TUIs and dead turn runners get no stop capture or
inferred apply; the exact-byte `retire-dead-native`,
`retire-dead-adoption`, `recover-legacy-adoption`, and
`retire-stale-registration` paths capture nothing and change no
byte; stale-registration, turn-runner, and pending-revive old rows
are report-only; agy, cloud, and unknown rows get no store match;
several candidates, a conflicting census, a bound or contested
session, and an unreadable claim are refused or archive null with a
warning, never guessed. Python stop uses the record and pane report
only and drives no wrapper or cloud stop, so it may archive null
where Rust captures a held session. Directory and lifetime matching
is inference, not proof. `purpose` may stay null; no description is
invented. Run apply only when every registry user has the
disagreement-checking revive (#1603 or later). No real registry was
read or written for this work; fixtures only, and a real apply still
needs the registry owner's word.
