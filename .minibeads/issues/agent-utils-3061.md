---
title: 'agentctl-token-rotation: generation ids do not rotate, and defaults must not print them'
status: open
priority: 2
issue_type: bug
labels:
- agentctl
- documentation
created_at: 2026-12-14T13:47:54-08:00
updated_at: 2026-12-14T13:47:54-08:00
---

# Description

[spacecraft-preview] A lead printed a raw `managed_by.token` in its own tool
output and asked how to rotate it. There is no rotation command. The value is
the manager record's generation id, used so edges survive rename and do not
follow a reused name. It is a compare-and-swap guard, not a credential.
#2743 agentctl-redact-tokens-by-default made CLI output print
`sha256:<12 hex>` markers unless `--show-tokens` is given, and
`--expected-token` accepts the marker.

The gap is that `manage --help` never says this, `bind-profile --help` shows a
raw-looking example, and the exact output route in the report is not yet
proved. A rotate command that kept the old id in `former_tokens` would still
resolve it. True revocation would rewrite or break edges, designation,
queues, chat bindings, lineage, and archives across state directories.

# Design

First prove the route from the command, edition, and version, without the
token value, or audit default JSON, text, error, notice, and legacy paths in
both editions. If a default path prints a raw record token, fix its shared
renderer or the route that avoided it and fold the case into #2743
agentctl-redact-tokens-by-default. If the route was `--show-tokens`, an old
build, or a raw state file, say so and keep this issue to help and guides.

Recheck relay, cloud, foreign, headless, and chat paths for any place where
possession of a record token alone grants a remote or cross-user action. Such
a path needs real authentication and is not fixed by rotating a generation id.

Document beside `managed_by` that the token names the manager's generation,
is not a credential, prints as a marker, and has no rotation command.
Turnover keeps the generation. Revive keeps earlier ids in `former_tokens`.
Neither revokes an id. A fresh life cycle is the only new-generation route,
with loss of continuity, and is not needed for a value seen in own tool
output. Use a marker in the bind-profile example. Warn against selecting
whole raw record objects. No persisted field moves and no schema changes.

# Acceptance Criteria

- The reported route is named with evidence, or every default output path in
  the audit is listed. A fixture raw token appears in no default JSON, text,
  error, notice, or legacy output in either edition.
- `--show-tokens` still shows exact values only where supported, and the
  marker still completes bind-profile and refuses after replacement.
- Rust, Python, legacy help where applicable, user guide, quickstart or skill
  as needed, and changelog agree. Shipped copies stay in step.
- The cross-user and remote possession audit is recorded. Any real auth use
  is fixed as authentication or split into a named issue before close.
- #2950 agentctl-tab-ordering-policy classes, transitive counts, pinned rows,
  and tie-breaks are unchanged if a shared helper is touched. The harness
  matrix is checked and unchanged unless a cell truly moves.
