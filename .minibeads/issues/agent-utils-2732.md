---
title: 'vibe-talk-summaries-via-agent-harness: summaries run through an agent harness so inference carries agent attributes'
status: open
priority: 1
issue_type: feature
assignee: mu-summharness
labels:
- vibe-talk
- summaries
- security
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

Summaries call the model directly. Under the host's agent-identity rules, inference that agents run should carry agent attributes. Path A: run summaries through an agent harness, `claude -p` or an SDK pointed at the Claude CLI.

# Design

- Write a design note first. Then a cold security review covers:
  - what the harness can read and write;
  - prompt and data handling;
  - a timeout with a CPU backstop.
- No wall-clock tests.

# Acceptance Criteria

- The design note is reviewed and the security review is recorded before any change.
- In a test with a stand-in harness binary, summaries are produced through the harness, with its timeout and CPU backstop in place.
- The tests carry no wall-clock verdicts.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Owner priority. Staffed 2026-12-02 with mu-summharness, after the current owner-UI items.
