---
title: 'agentctl-test-host-index: agentctl tests write coordinator host-index entries into the real per-user state directory'
status: closed
priority: 2
issue_type: bug
created_at: 2026-11-01T13:06:31.829132121+00:00
updated_at: 2026-12-13T06:40:48.000000000+00:00
closed_at: 2026-12-13T06:40:48.000000000+00:00
---

# Description

[claude-opus-5-5] Found while fixing #721 agent-teams-coordinator-handover. Every agentctl test that calls coordinator set (subagents/tests/control.rs and others) refreshes the per-host coordinator index at host_index_dir(), which defaults to ~/.local/state/agentctl/coordinators because the test Fixture sets neither AGENTCTL_COORDINATOR_INDEX_DIR nor XDG_STATE_HOME. On the development host 769 of 771 index files there name /tmp/agentctl-managed-* fixture registries left by test runs; `agent-teams coordinators` reads that directory. Wanted: tests use a per-fixture index directory (an injectable path on ManagedAgents, not a process-wide env var, which races between tests), and a one-off, dry-run-by-default cleanup of index entries whose registry no longer exists.

[spacecraft-preview] Partial: lib-test fixtures use a per-fixture coordinator-index; remainder is the dry-run cleanup command for stale real entries; integration fixtures clear AGENTCTL_COORDINATOR_INDEX_DIR.

# Notes

## Resolution

[spacecraft-preview] Fixture half (8259af0bd): lib-test fixtures write a per-fixture
`coordinator-index` beside the fixture registry, never the real per-user index. The two
subprocess designation fixtures clear `AGENTCTL_COORDINATOR_INDEX_DIR`, which is safe only
because both also set a fixture `XDG_STATE_HOME`: clearing drops an ambient override and the
default then lands inside the fixture, not in real state.

Cleanup: `agentctl coordinator prune-index` previews and `--apply` deletes, host-wide, with
`--registry` ignored, no Herdr, no registry auto-migration, and one JSON report (schema
`agentctl-coordinator-index-prune/v1`). It deletes only a proved entry whose registry no
longer exists: a regular file this user owns, read without following a link, of exactly
`agentctl-coordinator-index/v1`, naming a nonempty absolute registry under the file name that
registry hashes to, where the registry path itself is not found. `--apply` re-proves each
candidate immediately before deleting it. Everything else is named and kept, deliberately
including a registry whose designation is gone (readers already hide it), malformed and
future-schema entries, a file or broken link at the registry path, and non-entry names; no
entry token is printed. An absent index is an empty report and is never created, and an index
that cannot be listed fails whole (exit 75) before any deletion.

Residual race, accepted: no index lock exists and older writers would not take a new one, so a
registry recreated and designated between the recheck and the unlink can lose its discovery
entry until the next `coordinator set`. The designation file stays the authority and no
registry state is touched.

It was not run against the real index. The operator runs `agentctl coordinator prune-index`,
reads the preview, then `agentctl coordinator prune-index --apply`.
