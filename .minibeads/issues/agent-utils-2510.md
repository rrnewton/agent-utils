---
title: 'watch-hooks-report-stale-snapshot: a watch that reports hooks/agent.json as unreadable runs a services snapshot older than the #2121 fix, because the services were not turned over'
status: open
priority: 2
issue_type: bug
assignee: cl-redlogs
labels:
- agentctl
- watch
- turnover
created_at: 2026-11-28T15:59:00-05:00
updated_at: 2026-11-28T15:59:00-05:00
---

# Description

A consuming project's `agentctl watch` alerts its coordinator about one problem it could not repair:

    hooks_trust hooks: cannot read JSON .agentctl/hooks/agent.json: No such file or directory

That registry uses layout 2. It has a top-level `hooks/` directory holding only a permission hook script, and no agent named `hooks`.

The watch's hooks-trust step lists the registry's agent names and asks the manager to answer the Muse hooks dialog for each one. The build that alerts listed every top-level directory with an agent-shaped name, `hooks` included. It then failed loading `hooks/agent.json`.

**Cause.** main fixed this on 2026-11-23 in 183dbb46 and c0f05e5c (#2121):
- `registry::names` lists only directories holding an `agent.json` in either layout.
- `answer_hooks_trust_if_dialog` treats a missing record as "no agent", quietly.

Tests already cover both levels: `a_missing_hooks_record_is_silent_in_either_layout` and `watch_answers_a_lane_at_the_hooks_dialog_and_never_reads_a_hooks_directory_as_an_agent`.

The alerting watch service runs a services snapshot built on 2026-11-22 from c0ca5ac8, which predates that fix. Several other agent-utils services on the same host also run snapshots from 2026-11-22 to 2026-11-24.

**Reproduction (2026-11-28).** A scratch layout-2 registry with only the layout tripwire and a top-level `hooks/` script directory. One `watch --once` pass, with every mutating duty turned off:
- the 2026-11-22 snapshot build reports `hooks_trust hooks ... cannot read JSON .../hooks/agent.json: No such file or directory`;
- a build of main from 2026-11-28 reports nothing for `hooks`.

**Why the snapshots are old.** The scheduled turnover is meant to refresh every service whose code changed. A dry run with the scheduled turnover's own source (the local mirror's main) decides `refresh` for every watch unit. But the turnover service last ran on 2026-11-24: its timer still fires daily, yet its log has no entry since that morning.

# Design

- No change to the recognizer or the watch: main already treats non-agent directories as no agent and a missing record as quiet, with tests.
- Refresh the stale services onto a current snapshot (`agentctl services turnover`, or `services refresh` per unit). That is an operator action on the host, outside this repository.
- Find out why the scheduled turnover has not run since 2026-11-24 and restore it. The timer, its quiet-gate drop-in and its log are host configuration, outside this repository.

# Acceptance Criteria

- The alerting watch runs a snapshot that contains 183dbb46. A pass over a registry with a top-level `hooks/` script directory then reports no `hooks_trust` problem.
- The scheduled turnover runs again daily (its log shows each run), or the reason it does not is recorded.

# Notes

Filed 2026-11-28 at the lead coordinator's request (number pre-assigned).
Related: #2121 (the fix on main), #2222 (an archived record is silent to the hooks sweep).
