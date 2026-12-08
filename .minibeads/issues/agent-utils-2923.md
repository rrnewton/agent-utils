---
title: 'agentctl-team-mode-hierarchy-health: an opinionated team mode in agentctl — daily report rows, an hourly health duty, a five-report cap, and orphan pings, all advisory and fail-open'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-07T17:56:00-05:00
updated_at: 2026-12-07T18:14:31-05:00
---

# Description

Owner request, 2026-12-07 (via the liaison): coordinators let direct reports die and
subagents sit idle. There is no real reporting hierarchy and no clear goal ownership. The
owner wants to know, for each lieutenant: is it productive, and what did it deliver in the
last day?

Lead evidence (a neighbouring team's incident, 2026-12-07, paraphrased): a lieutenant died
around 2026-12-02
and was not replaced. Thirty-three workers died with it. For five days an hourly register
check kept reporting the affected workstreams as OK or held. The check read a register. It
did not read facts: no live process, no progress, no named owner. A held state with no
holder and no deadline is indistinguishable from abandonment.

What exists today, and where it stops:

- The control tree exists in code. Records carry `created_by` and `managed_by`;
  `agentctl tree` prints the hierarchy; watcher notices go to the nearest reachable manager;
  [#1904 agentctl-send-to-manager-and-children](agent-utils-1904.md) added send-by-relationship
  and skip-level marks; [#506 agent-queue](agent-utils-506.md) built the designation and tree.
  But nothing requires the tree to be used, complete, or shallow. A manager can hold any
  number of direct reports, and an agent with no manager simply answers to the designated
  coordinator with no record that anyone decided that.
- Daily reporting does not exist. Roll calls are hand-written files. One team's roll call
  promised a refresh at least every 2 hours and was last updated three weeks before this
  issue. A hand-maintained register with no staleness alarm is the lead case in miniature.
- The keeper (`agentctl watch`) repairs infrastructure and tells the coordinator about
  unrepairable problems at most hourly. `watch-agents` reports per-agent episodes (dead,
  idle, stalled). Neither asks the hierarchy questions: who has no manager, who is over a
  sane span, whose daily row is missing, which workstream's holder died.
- Orphan handling must be careful. [#2807 agentctl-tabs-orphan-closes-live-seats](agent-utils-2807.md)
  showed a truncated census proposing to close live seats. Anything that acts on "orphan"
  must fail open: report, never close, and stay silent on an incomplete census.

This issue adds an opinionated **team mode** to agentctl: org-tree management (tree, cadence,
cap, orphan ping) switched on per registry, explained in the `agent-utils-coordinator` skill.
It needs only agentctl. tick-hub stays for time reminders and external inbox polling, and
only prints lines; the caller delivers.

**Design principle (owner): nothing blocks progress.** Every mechanism is advisory and
fail-open. No mechanism refuses a start, a send, a land, or a stop. Each one writes a record
or sends one bounded notice, and each one's failure mode degrades to today's behaviour, never
to a stall. The design doc lists every mechanism's failure modes and their effect on progress.

The full design is `ai_docs/plans/2026-12-07-agentctl-team-mode-hierarchy-health.md`.

# Design

Team mode is off unless a registry turns it on (`REGISTRY/team-mode.json`, schema
`agentctl-team-mode/v1`: enabled flag, ET report due time, idle threshold, direct-report
cap, external-manager acknowledgements, retention). It is not the `agentctl team`
recovery subcommand family; the design doc states the distinction. With team mode off,
every command behaves exactly as today.

V1 mechanisms, numbered as in the owner's order:

1. **Daily record.** The manager writes one machine-readable row per direct report per day
   with `agentctl report write NAME`: name, goal and issues, state (`productive`,
   `blocked` naming whom, `idle`, `dead`), a hand-filled deliverables list (commits landed,
   pull requests, issues closed — written by the manager from what it verified, never wired
   to pushes), and the next step. Rows live at `REGISTRY/reports/<date>/<report>.json`
   (one file per report per ET report day, keyed by the report alone; the manager is a
   field in the row, so a cover-write or a mid-day rehome lands on the same file). The
   build reserves the directory first: `"reports"` joins `RESERVED_NAMES`, because
   `reports` is a legal agent name today and an unreserved registry directory was once
   migrated into `agents/` as an agent (#1425). `agentctl report list
   [--date] [--manager] [--json]` reads rows back. A row is a statement, not a gate:
   nothing waits for it.
2. **Hourly health duty in the keeper.** `agentctl watch` gains a `team_health` duty,
   gated by `team-mode.json` only (never a `watch.json` duty name, which older builds
   refuse when unknown). Once an hour it checks the tree and the last 7 report days' rows
   and sends the keeper-resolved coordinator (`restore.json`'s coordinator wins, else the
   designated coordinator) **one** batched `agentctl send` listing anomalies: a report
   dead, a report idle past the threshold, a missing daily row past its ET due time plus
   grace, a row that disagrees with the facts, a manager over the cap (item 5), an orphan
   (item 6). When nothing is wrong it sends nothing. Findings land in `health.json`
   **only** under `team_health`: never in `findings`, never setting the top-level `ok`,
   never changing `watch --once`'s exit code, so team findings cannot make the watcher
   look broken to `team verify`.
4. **Coordinator-skill guidance.** The `agent-utils-coordinator` skill gains team-mode
   guidance: write the daily rows; report in plain language; push back on a report you
   cannot explain (if you cannot restate what changed, why it matters, and what evidence
   shows it works, send it back once naming the gap); keep at most five direct reports and
   put one-off workers under a misc lieutenant; answer orphan pings by rehoming or retiring,
   never by ignoring them twice.
5. **Roles and the cap.** Liaison (owner-facing) and coordinator (background) are two roles
   one agent may hold both of. The role is a record field (who-am-i): `team_roles` on the
   agent record, shown by `list`, `status`, and `tree`, set with `agentctl set --team-role`.
   No command enforces it. **Cap: five live direct reports per manager** (lifecycle
   running or starting; stopped records never count — the one counting rule, deliberately
   not `children_count`, which counts stopped records too), especially the top one.
   One-off workers go under a `misc` lieutenant. `agentctl start`, `adopt`, and `manage`
   warn (stderr and JSON) when the resulting manager's live count would exceed the cap.
   They never refuse.
6. **Orphans.** An agent in the workspace with no manager (no `managed_by` edge, a stopped
   manager, or a manager in another registry not acknowledged in `external_managers`)
   makes the keeper ping the coordinator by `agentctl send`, at most once a day per
   orphan, asking to rehome (`agentctl manage`), retire it, or acknowledge the external
   manager. Orphans are never closed, stopped, or reparented silently. An incomplete
   census produces no orphan findings at all (the #2807 rule).

Not in v1: message budgets and back-pressure; decision rights in briefs. Both stay designed
in the research this issue supersedes, for a later issue if the owner asks.

# Acceptance Criteria

- Daily record: `agentctl report write NAME --status productive --deliverable "..." --next "..."`
  writes `REGISTRY/reports/<date>/<report>.json` (schema `agentctl-report/v1`; `<date>` is
  the ET report day); rerunning the same day replaces that row atomically; `--date` writes
  a past day; a manager is resolved from the caller's proved identity or `--manager`;
  `report list` prints the day's rows grouped by the row's `manager` field and names
  missing rows for live direct reports judged by the current tree (a cover-write and a
  mid-day rehome land on the one file). `"reports"` is in `RESERVED_NAMES`: creating an
  agent named `reports` is refused like other reserved names, and layout migration and
  listing never treat `reports/` as an agent. Date directories past `retention_days` are
  listed as prunable; only `report prune` (dry-run by default) removes them. Tests drive
  the real CLI.
- Team mode off (no `team-mode.json`, or `enabled: false`): `report` commands still work
  as plain record-keeping, and no watch duty, warning, or ping fires. Behaviour matches
  today.
- Hourly duty: with team mode on, a watch pass that finds anomalies sends exactly one
  batched notice (times in ET) to the keeper-resolved coordinator (`restore.json`'s
  coordinator wins, else the designation) naming each anomaly (agent, kind, evidence,
  age); a pass with no anomalies sends nothing; the duty runs at most hourly regardless of
  watch interval; `health.json` carries `team_health` with the findings or the reason none
  could be computed. With no coordinator resolvable, findings are recorded under
  `team_health` with `undeliverable: no coordinator resolved` and nothing is sent.
- Watcher isolation: team findings never enter `health.json`'s `findings`, never set or
  clear its top-level `ok`, never change `agentctl watch --once`'s exit code, and never
  affect `team verify`'s `watcher-dead-agents` check. Tests prove a pass with team
  anomalies present leaves all four exactly as a clean pass would. The `no-liaison`
  finding is recorded in `team_health` only and is never sent.
- Dead and idle read facts, not registers: dead means the record says running and the
  harness is unreachable (the watch-agents rule); idle means no screen, transcript, or tool
  progress past the configured threshold. A check whose fact source is unavailable reports
  itself unable, never reports the last known state as current.
- Cap: `start`, `adopt`, and `manage` print a warning naming the manager and its new
  **live** count when the live count (lifecycle running or starting; stopped records
  never count, unlike `children_count`) would exceed the cap (default 5, configurable in
  `team-mode.json`); the command still succeeds. `agentctl tree` marks over-cap managers
  with the live count. Tests: stopped reports do not count toward the cap.
- Orphans: an agent with no manager produces at most one coordinator ping per day naming the
  agent and the rehome-or-retire remedy; rehoming, retiring, or acknowledging its external
  manager in `external_managers` stops future pings (acknowledged edges list in
  `health.json` as information); a tab in the registry's own workspace claiming an agent
  identity with no record is reported the same way as unregistered (adopt or close by
  hand); no code path stops, closes, or reparents an orphan; a truncated or failed census
  yields no orphan findings and says so in `health.json`. Tests cover the #2807 shape (a
  live agent in another workspace is not an orphan finding) and the acknowledged
  cross-registry edge (no ping).
- Roles: `agentctl set NAME --team-role liaison,coordinator` records both roles;
  `list`/`status`/`tree` show them; no command refuses any action based on roles; an
  older-schema decode warns and preserves `team_roles` across a rewrite (kept-keys rule).
  The coordinator skill documents the two roles and that one agent may hold both.
- Fail-open, each mechanism: keeper down, coordinator unreachable or unresolvable, send
  undeliverable, missing rows, a wrong or cyclic tree, an unreadable record, and a
  malformed `team-mode.json` each degrade to a named line in `health.json` or stderr and
  never block a start, send, land, or stop. Tests cover daemon-down and
  undeliverable-send for the hourly duty.
- Docs: the `agent-utils-coordinator` skill and the agentctl user guide describe team mode,
  the daily row, the cap, and the orphan ping with examples. `make validate` passes for the
  touched components.

# Notes

Filed 2026-12-07 on the owner's order by lane-hier, the first worker under the `misc`
area — the arrangement item 5 describes. Design first: this issue and the design doc go
to the lead coordinator for a design OK before the build task starts. Revised the same
day (design v2) after a cold review: chat identifiers removed from this public
repository, the cap counting rule made live-only, `team_health` isolated from the
watcher's own verdict, and `reports` reserved before anything writes there.

Research behind this issue (superseded as a deliverable, kept as evidence): coordinator
follow-through and work-state design (2026-11-22), deterministic dispatch design
(2026-11-02), suite-vs-Gas-Town comparison (2026-11-01), liaison/coordinator split study
(2026-11-02), coordinator inbox telemetry (2026-11-09). The design doc's appendix summarises
the public comparison; it blocks nothing.
