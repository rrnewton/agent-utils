---
title: 'token-at-rest-hashing: generation tokens stored raw in agent.json leak through plain file reads'
status: open
priority: 2
issue_type: task
labels:
- agentctl
created_at: 2026-12-09T16:00:00-08:00
updated_at: 2026-12-09T16:00:00-08:00
---

# Description

Generation tokens are stored raw in each agent's `agent.json`
(the record's own `token`, `former_tokens`, and the `token` inside
`created_by`/`managed_by` edges). #2743 redaction keeps tokens out
of agentctl's own printed output (markers `sha256:<12hex>`), but a
same-UID lane reading the file directly — for example `jq` on an
archived agent's `agent.json` — prints the raw value into its tool
output, where it persists in session transcripts. One such read
printed an archived agent's `created_by.token` on another host.

The exposure is bounded (see the lane assessment relayed with this
filing): `created_by` is provenance only and never decides control
(`rs/agentctl/src/subagents/control.rs`), and `--expected-token`
checks compare against the target record's current `token` only
(`token_matches` callers in `rs/agentctl/src/subagents.rs`), so a
leaked creator token passes generation guards for the creator only
while it is still that agent's current token, and the guards are
generation confirmation, not authentication — same-UID processes
can read the 0600 record files regardless. The residual risk is
transcript persistence: a raw token in a session log outlives the
generation it names and any host it was printed on.

# Design

- Store edge tokens (`created_by`/`managed_by`) as markers
  (`sha256:<12hex>` of the generation token). Edge resolution
  already resolves the named agent first and compares per-record,
  so a 48-bit marker distinguishes that record's generations
  without persisting the raw value in every child's record.
- Store the record's own token hashed (full SHA-256 hex).
  Verification accepts a raw presented token (hash it) or its
  marker (prefix match), which is exactly what `token_matches`
  accepts today; no raw generation token then exists at rest.
- Readers accept both stored forms during migration (raw legacy
  vs hashed/marker), writers emit the new form; archived records
  need no scrub pass once writers change, because new archives
  carry no raw value and legacy archives' tokens are former
  generations that pass no current-token guard.

# Acceptance Criteria

- A plain read of a live or archived `agent.json` prints no raw
  generation token (own token hashed; edge tokens markers).
- `--expected-token` accepts raw and marker forms exactly as
  today, in both editions, including revive-journal old-token
  checks.
- Edge resolution (tree, manage, coordinator designation) behaves
  identically for renamed and revived agents.
- Legacy records with raw stored tokens keep working through the
  migration window; differentials cover both stored forms.
