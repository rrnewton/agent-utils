---
title: 'public-repo-real-slack-ids: main carries a real Slack channel id; replace it with fakes and refuse new ones'
status: open
priority: 2
issue_type: task
assignee: unassigned
labels:
- repository
- hygiene
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

main carries a real Slack channel id in `rs/agentctl/src/chat_links.rs` (18 occurrences), `rs/agentctl/src/chat_runtime.rs` (12) and six issue files. agent-utils is a public repository, and real workspace ids do not belong in it.

# Design

- Replace the real ids in the tree with obvious fakes. History is not rewritten; that is the owner's call, not this issue's.
- Add a hygiene check for Slack id patterns (`C0`, `U0` or `D0` followed by 8 to 10 uppercase letters or digits), with a reviewed allow-list for documented fakes, so a change that adds one refuses.
- The harness's own landing scan should get the same pattern; that lives outside this repository.

# Acceptance Criteria

- No real Slack id remains in the tree, and the new check passes.
- The check fails on a file containing a real-looking id and passes on the allow-listed fakes, with a self-test showing it can fail.
- The existing chat link tests pass with the fake ids.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed.
