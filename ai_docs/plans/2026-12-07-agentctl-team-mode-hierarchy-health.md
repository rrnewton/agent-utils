# #2923 agentctl team mode (hierarchy health): design

Status: design v2 for lead-coordinator approval, 2026-12-07 (revised after cold review:
four MUSTs and the SHOULDs fixed; the delivery note lists each one). Issue:
[#2923 agentctl-team-mode-hierarchy-health](../../.minibeads/issues/agent-utils-2923.md).
Nothing here is built. The build starts after a design OK.

Team mode is an opinionated org-tree layer in agentctl: a daily report row per direct
report, an hourly hierarchy-health duty in the keeper, a five-direct-report cap, orphan
pings, and record-field roles. It is switched on per registry and needs only agentctl.
tick-hub keeps its job (time reminders, external inbox polling; it prints lines and the
caller delivers).

**Design principle (owner): nothing blocks progress.** Every mechanism is advisory and
fail-open. No mechanism refuses a start, a send, a land, or a stop. Each mechanism writes a
record or sends one bounded notice. Each failure degrades to today's behaviour. Section 7
lists the failure modes; there is no mechanism whose failure can stall work.

## 1. Evidence

Lead case (a neighbouring team's incident, 2026-12-07, paraphrased): a lieutenant died
around 2026-12-02 and
was not replaced. Thirty-three workers died with it. For five days an hourly register check
kept reporting the affected workstreams as OK or held. The check read a register — a list
whose entries said "held" — and reported the entries as health. It read no fact: not a live
process, not progress in 24 hours, not a named owner.

Three defects combine:

1. A manager died and no rule required its seat to be refilled, its workers rehomed, or its
   workstreams closed within a stated time.
2. The workers became orphans and no mechanism named them as such, one by one.
3. "Held" had no holder and no deadline, so it was indistinguishable from abandonment.

A same-day census of one registry (2026-12-07, read-only) shows the general shape: 16
slots, 3 agent records, a watch pass that watched 1 agent, a hand-written roll call last
updated three weeks earlier despite its own two-hour refresh promise. The tree machinery
exists (`managed_by`, `agentctl tree`, send-by-relationship); the cadence and the duties
that would make it a hierarchy do not.

Design response, in one line per defect: a daily row makes each manager state, per report,
what it delivered; an hourly duty cross-checks rows and records against facts, so a
register cannot report a dead subtree as OK; orphans and over-cap managers become named
findings within a day, with a named remedy.

## 2. Team mode switch and configuration

`REGISTRY/team-mode.json`, schema `agentctl-team-mode/v1`. Absent file means team mode
off. Every key is optional; defaults below.

```json
{
  "schema": "agentctl-team-mode/v1",
  "enabled": true,
  "direct_report_cap": 5,
  "idle_hours": 12,
  "report_due_et": "21:00",
  "missing_row_grace_hours": 2,
  "misc_lieutenant": "misc",
  "retention_days": 400,
  "external_managers": []
}
```

Rules:

- **Not the `team` subcommand.** `agentctl team` is the existing recovery family
  (`verify`, `manifest`, `act`, `kick`, `shepherd`). Team mode adds no `team` subcommand:
  its commands are `agentctl report` and `agentctl set --team-role`, its config is
  `team-mode.json`, and its schemas are `agentctl-team-mode/v1` and
  `agentctl-report/v1`. The user guide states the distinction in one line wherever either
  is introduced.
- The keeper reads `team-mode.json` on every pass, like `watch.json`. A malformed file, an
  unknown schema, or an unknown key disables the team duties for that pass and writes one
  named line (`team_health: config unreadable: <reason>`) into `health.json`. It never
  refuses the pass and never repairs the file.
- **The health duty is not a `watch.json` duty.** `watch.json` duty names are a closed
  list that older builds refuse when unknown, so adding `team_health` there would make
  older binaries refuse the whole watch config. The duty is gated only by
  `team-mode.json`'s `enabled`; the `duties` field of `health.json` is unchanged.
- With team mode off, `agentctl report` still works as plain record-keeping (section 3),
  and no duty, warning, or ping fires. All other commands behave exactly as today.
- **Report days and shown times are US Eastern.** agentctl already formats Eastern wall
  time without a timezone database (`format_et`: EDT from the second Sunday of March, EST
  otherwise), and chat exports already fold by ET day. The report day is the ET calendar
  day; a row is due by `report_due_et` (default 21:00 ET) and counts missing after
  `missing_row_grace_hours` (default 2) past due. Notice times print in ET. Stored
  timestamps (`written_at`, `checked_at`) stay UTC ISO values, as elsewhere in agentctl.
- `external_managers` acknowledges managers in other registries (section 6): entries of
  `{"agent": NAME, "registry": PATH}`. An acknowledged external manager silences the
  orphan ping for that edge and is listed in `health.json` as information.
- `retention_days` (default 400) bounds the report archive (section 3.2): date
  directories older than it are listed in `health.json` as prunable and removed only by an
  explicit operator command, never by the duty.

## 3. Mechanism 1: the daily record

### 3.1 The row

One row per direct report per day, written by the report's manager:

```json
{
  "schema": "agentctl-report/v1",
  "date": "2026-12-07",
  "report": "lane-a",
  "manager": "coord",
  "goal": "ship the export fix",
  "issues": ["agent-utils-2923"],
  "state": "productive",
  "blocked_on": null,
  "deliverables": ["landed abc1234 (export fix)", "closed agent-utils-2901"],
  "next_step": "gate the follow-up head, then land",
  "written_at": "2026-12-07T23:05:00Z",
  "written_by": "coord"
}
```

- `state` is one of `productive`, `blocked`, `idle`, `dead`. `blocked` requires
  `blocked_on` naming whom or what (an agent, a gate, the owner, a host) — the holder who
  must act next. The other states require `blocked_on: null`.
- `deliverables` is **hand-filled by the manager** from what it verified: commits landed,
  pull requests, issues closed, reports delivered. It is deliberately not wired to pushes,
  transcripts, or the tracker. An automatic list would measure motion; the manager's list
  is the manager's attestation, and section 4's duty cross-checks it against facts.
  An empty list is allowed and meaningful: `productive` with no deliverables for three
  days is exactly the disagreement the hourly duty surfaces.
- `goal` and `issues` copy the dispatch record's goal verbatim when one exists; the write
  command fills them from the record unless overridden, so the row cannot quietly rename
  the work.

### 3.2 Commands and storage

```
agentctl report write NAME --status productive --deliverable "landed abc1234" --next "gate the follow-up"
agentctl report write NAME --status blocked --blocked-on gate-queue --next "waive or fix at 09:00"
agentctl report list [--date YYYY-MM-DD] [--manager NAME] [--json]
```

- `write` resolves the manager from the caller's proved identity (the same ancestry proof
  as `manage`), else `--manager`. Writing a row for an agent the writer does not manage is
  allowed but recorded (`written_by` differs from `manager`): a coordinator covering for a
  dead lieutenant is the normal case, and the record should show it.
- Storage: `REGISTRY/reports/<date>/<report>.json` — one file per report per ET report
  day, keyed by the report alone. The manager is a field inside the row, not a directory:
  a cover-write by a coordinator for a dead lieutenant, and a mid-day rehome, both land
  on the same file instead of splitting the day across manager directories. The date
  directory is the growing collection's own directory, bounded by team size. Writes are
  atomic (temporary file and rename in the same directory), mode 0600. Rewriting the same
  day replaces the row; the replaced bytes are not kept. The row's `manager` field names
  the manager accountable for the row: the writer's managed report's manager at write time
  (the writer itself when it manages the report; `--manager` otherwise).
- **The report archive** is this directory tree, `REGISTRY/reports/`. It is the only
  archive team mode has: rows accumulate there by date, `report list` and the health duty
  read it, and nothing else writes it. Because `reports` is a legal agent name today, the
  build adds `"reports"` to `RESERVED_NAMES` in `rs/agent-queue/src/registry.rs` (with a
  `REPORTS` constant beside `BRIDGES` and `ALIASES`) before anything writes there: an
  unreserved registry directory was once migrated into `agents/` as if it were an agent
  (#1425), and an agent named `reports` must be refused like every other reserved name.
- Retention: date directories older than `retention_days` (default 400) are listed in
  `health.json` as prunable. Only an explicit `agentctl report prune --before DATE`
  (operator-run, dry-run by default) removes them. The duty never deletes.
- `list` reads one date directory, groups rows by their `manager` field, and with team
  mode on names live direct reports with no row (`missing: lane-b (manager coord)`),
  judging the manager from the current tree, not from any directory. `--manager` filters
  on the same field; after a mid-day rehome, the row files under the manager named in the
  row, and the missing-row check judges by the tree at check time, so a report rehomed
  after its row was written is not reported missing. Exit 0 even when rows are missing:
  missing is information, not an error.
- The row answers the owner's question directly: `report list --manager <lieutenant>`
  shows, per worker, productive or not and what it delivered. Later, wrkviz can ingest
  these rows beside its transcript summaries; v1 does not wire that up.

## 4. Mechanism 2: the hourly health duty

`agentctl watch` (the keeper) gains a `team_health` duty. The watch interval stays as
configured; the duty runs at most once an hour. Each run:

1. Build one snapshot from facts: agent records (lifecycle, `managed_by` edges, pinned
   harness identity), the freshest watch-agents evidence available (transcript last-event
   and screen-change times, read the way watch-agents reads them), the last 7 report days'
   rows from the archive (rows are small files; seven days is what `row-disagrees` needs),
   and the live direct-report count per manager (section 5.2's rule).
2. Compute anomalies (table below). Every anomaly carries its evidence inline.
3. If the list is non-empty, send **one** batched `agentctl send` to the coordinator.
   The recipient is resolved exactly as the keeper resolves it today: `restore.json`'s
   `coordinator` (canonicalised through aliases) wins when set; otherwise the registry's
   designated coordinator. If the list is empty, send nothing.
4. Write the run into `health.json` under `team_health` (checked-at time, anomaly list or
   the reason none could be computed, notice message id when sent), and keep a small state
   file in the watch state directory (`team-health.json`: last run, per-orphan ping dates,
   per-report missing-row dates) so restarts do not re-ping.

**Isolation from the watcher's own verdict (load-bearing).** `health.json`'s top-level
`ok` is the AND of its `findings`, `team verify` fails its `watcher-dead-agents` check
when `ok` is not true, and the keeper sends one notice per failing finding. Team findings
must never enter that machinery, or a missing report row would make the watcher itself
look broken and fail recovery verification. Therefore:

- team findings live **only** under the `team_health` key of `health.json`. They are
  never added to `findings`, never set or clear the top-level `ok`, and never change
  `agentctl watch --once`'s exit code;
- the keeper's per-finding alert path ignores `team_health` entirely; the duty's one
  batched send is its only notice;
- `team verify`'s `watcher-dead-agents` check is unaffected by team findings in either
  direction.

One finding kind is recorded but never sent: `no-liaison` (team mode on, no live agent
records the `liaison` role) appears in `team_health` only. Sending it would fire hourly
in every registry that has not set roles and break silent-when-clean; recording it keeps
the gap visible to anyone who reads `health.json`.

| Anomaly kind | Fact that raises it | Evidence in the notice |
|---|---|---|
| `dead` | Record lifecycle is running or starting, and the pinned harness process is proved gone (identity start-time mismatch or no such process) | record lifecycle, last transcript event time |
| `idle` | No transcript event, screen change, or tool activity for `idle_hours` (default 12) while lifecycle is running | last activity time and its source |
| `missing-row` | A live direct report has no row for a report day whose due time plus grace has passed | report, manager, day |
| `row-disagrees` | The last 3+ report days' rows say `productive` with no deliverables on each, or the newest row says `productive` while the snapshot shows dead or idle past threshold | row dates and the contradicting fact |
| `over-cap` | A manager's live direct-report count (section 5.2) exceeds `direct_report_cap` | manager, count, cap, report names |
| `orphan` | Section 6's rule | agent, why it has no manager, since when |
| `no-liaison` | Team mode on and no live agent records the `liaison` role | recorded in `team_health` only; never sent |

Notice shape (one message, plain language first, evidence after; times in ET):

```text
[agentctl watch: team health] 4 anomalies at 2026-12-08 00:00 ET:
- lane-a is dead (record running; harness process gone; last transcript event 2026-12-06 17:10 ET). Manager: coord.
- lane-b has no report row for 2026-12-07 (manager coord).
- coord has 7 live direct reports; the cap is 5. Move one-offs under misc.
- lane-c has no manager since 2026-12-07 13:00 ET. Rehome it (agentctl manage lane-c --by NAME) or retire it.
```

Delivery rules, chosen so the duty cannot become a flood:

- The notice uses a deterministic message id (hash of report day, hour, and anomaly set),
  a one-hour TTL, and the supersede key `team-health`. A restarted keeper re-derives the
  same id instead of sending a second copy; a newer hour's notice replaces an undelivered
  older one.
- `orphan` lines obey section 6's once-a-day-per-orphan bound inside the batch: an orphan
  already pinged today omits its line (it remains in `health.json`).
- An undeliverable send (the recipient's queue stuck) is recorded in `health.json` with
  the send's own error, retried next hour with the then-current anomaly set, and never
  queued twice. If no recipient resolves (no `restore.json` coordinator and no
  designation), there is nobody to send to: the duty still computes and records findings
  under `team_health`, its `notice` field records `undeliverable: no coordinator
  resolved`, the first recorded line names the missing designation and its remedy
  (`agentctl coordinator set NAME`), and one stderr line per run says the same for
  whoever reads the keeper's log. It does not fall back to any other agent: inventing a
  recipient would re-create the silent-fallback defect this design removes.
- The duty never types into a pane of its own accord; it uses the same durable
  `agentctl send` path as every watcher notice.

`dead` and `idle` deliberately reuse the watch-agents fact rules (proved process identity;
activity from transcript, screen, and tools) rather than inventing second definitions. The
duty's scope difference is the question it asks: watch-agents reports episodes to managers;
the health duty asks the hierarchy questions (rows, cap, orphans, disagreements) and
batches the answer to the coordinator once an hour. Overlap is bounded: episode notices
stay episode notices, and the hourly batch names states, not events. [INFERRED: at today's
volumes the batch adds at most 24 messages a day to one inbox, against the roughly 389 a
day measured in the 2026-11-09 inbox telemetry.]

## 5. Mechanisms 4 and 5: skill guidance, roles, and the cap

### 5.1 Roles as a record field

`team_roles` on the agent record: a list drawn from `liaison`, `coordinator`, `worker`
(default empty). Set with `agentctl set NAME --team-role liaison,coordinator` (additive
record field, following the `model_override` pattern). An older binary reading a record
with `team_roles` warns once per file and key set, reads what it knows, and keeps the key
on rewrite through the record's catch-all (`forward_compat`'s kept-keys rule) — it does
not silently drop the field, and the warning is the visible cost of a mixed-version
fleet. Shown by `list`, `status`, and `tree` (tree marks `[liaison]` / `[coordinator]`
beside the name).

- One agent may hold both liaison and coordinator. The liaison owns the owner channel,
  ETAs, and the daily digest built from report rows. The coordinator owns dispatch,
  supervision, and landing. The field answers who-am-i; **no command enforces it**: a
  worker with `liaison` recorded gains no permission, and a coordinator without it loses
  none. Tab ranking keeps using its existing derivation (designation and profile role);
  `team_roles` does not change it in v1.
- The health duty records one role finding, `no-liaison` (section 4): team mode on and
  no live agent records `liaison`, so the digest has no named owner. It is recorded in
  `health.json` only and never sent, so a registry that has not set roles stays silent.

### 5.2 The five-report cap

Cap default 5 direct reports per manager, configurable as `direct_report_cap`. **The one
counting rule, everywhere the cap is judged: live direct reports only** — records whose
resolved `managed_by` parent is the manager and whose lifecycle is `running` or
`starting` (the `direct_children(..., live_only = true)` set that `--to-children`
delivers to). Stopped, archived, and launch-failed records do not count: a manager whose
reports died is not over the cap, it is under-staffed, and the `dead` and `orphan`
findings already name that problem. This is deliberately **not** `children_count`:
`list` and `status` rows carry `children_count` computed with `live_only = false`, so it
counts stopped records too and stays unchanged. The cap warning, the `tree` mark, and
the `over-cap` anomaly all use the live count, and their text says "live direct reports"
so the two numbers are never confused.

One-off workers belong under a `misc` lieutenant (config `misc_lieutenant`, default
`misc`): a standing report of the top coordinator whose job is one-off work, so the top
manager's five seats stay for workstream lieutenants.

Warnings, never refusals:

- `start`, `adopt`, and `manage`, when the resulting manager's live count would exceed
  the cap, print one warning line (stderr, and a `team_warning` field in JSON where the
  command emits JSON): `warning: coord would have 6 live direct reports (cap 5);
  consider misc`. The command then succeeds exactly as today.
- `agentctl tree` marks over-cap managers (with the live count); `doctor` does **not**
  fail on over-cap (exit codes stay as they are; the warning is in the tree and the
  hourly batch).
- With team mode off, no warning fires.

### 5.3 Coordinator-skill guidance (mechanism 4)

The `agent-utils-coordinator` skill gains a "Team mode" section. Exact fragment proposed
for the build (the build inserts it; wording may be trimmed by the skill's owner rules —
skills are owner-controlled, so this fragment lands only with the design OK):

> ## Team mode: hierarchy health
>
> When the registry runs team mode (`REGISTRY/team-mode.json`), you run a hierarchy, not a
> crowd. The tree is `agentctl tree`; keep it true.
>
> - **At most five direct reports.** One-off workers go under the `misc` lieutenant. When
>   `agentctl` warns that a manager is over the cap, move a report the same day; do not
>   treat the warning as noise.
> - **One daily row per direct report.** Before the day boundary, write each report's row
>   with `agentctl report write`: its state, what it actually delivered (commits landed,
>   pull requests, issues closed — what you verified, not what it claimed), and its next
>   step. Blocked rows name who holds the next action. A report you cannot write a row for
>   is a report you are not managing; say so in the row (`idle`, no deliverables) rather
>   than skipping it.
> - **Plain language, and push back.** Report upward in words the owner can follow: what
>   changed, why it matters, what evidence shows it works, what is unverified. If you
>   cannot restate a subordinate's report that way, send it back once naming the gap. Do
>   not forward jargon you cannot translate, and do not accept "tests pass" without the
>   head, the check names, and the result.
> - **Answer the hourly health batch.** It names dead, idle, missing-row, over-cap, and
>   orphan findings. Each one ends the same day: rehome or retire the orphan, replace or
>   close the dead report's seat, write the missing row, move reports under `misc`. A
>   finding that repeats three days running is escalated in your own daily summary with
>   the reason it is still open.
> - **Roles.** The liaison owns the owner channel and the daily digest; the coordinator
>   owns dispatch and landing. One agent may hold both (`agentctl set --team-role`). When
>   they are different agents, the liaison reports from the daily rows and cites them; it
>   does not re-voice the coordinator's prose.

## 6. Mechanism 6: orphans

An **orphan** is a live agent record (lifecycle running or starting) with no accountable
manager:

- no `managed_by` edge, **and** the agent is not the designated coordinator; or
- its manager's record is stopped or archived; or
- its manager is in another registry (the edge names a registry this record set cannot
  resolve to a live manager) **and** that edge is not acknowledged in `team-mode.json`'s
  `external_managers`.

Cross-registry edges need the acknowledgement because the machinery cannot resolve them:
`resolve()` rejects an edge whose registry differs, and `manage --by` loads only the same
registry, so without an ack a legitimately cross-managed agent would be pinged every day
forever with a remedy that cannot be applied locally. An `external_managers` entry
(`{"agent": NAME, "registry": PATH}`, matching the edge's agent and registry) records
that a named external manager is accountable: the ping stops, and `health.json` lists the
agent under `team_health` as `external-manager` information (agent, external manager,
registry). Removing the entry, or the edge changing, resumes the ping. The remedy line
for an unacknowledged cross-registry orphan names both exits: rehome locally
(`agentctl manage NAME --by MANAGER`) or acknowledge the external manager in
`team-mode.json`.

Today such an agent silently answers to the designated coordinator. Team mode makes the
fallback a decision someone must take:

- The health duty includes the orphan in its hourly batch **at most once per report day
  per orphan** (the bound is on the ping; `health.json` lists the orphan every run until
  resolved). The line asks for one of two recorded outcomes: rehome
  (`agentctl manage NAME --by MANAGER`) or retire (`agentctl stop`, or archive the record).
- **Never closed silently.** No code path in team mode stops, closes, archives, or
  reparents an orphan. Reparenting stays an explicit `manage` by an accountable agent.
- **Incomplete census, no findings.** If the pass cannot build a complete record set (an
  unreadable record, a probe failure, a truncated listing), the duty computes no orphan
  findings and records `orphans: census incomplete (<reason>)` in `health.json`. This is
  the [#2807](agent-utils-2807.md) rule: a truncated census once proposed closing two live
  seats; a ping built on the same truncation would cry wolf at best. Paused, mid-move, and
  agentcloud agents follow watch-agents' existing skip rules and are not orphan findings.
- An agent in another workspace of the same registry is judged by its record, not its tab:
  workspace placement is tab hygiene's question (#2807's own-workspace rule), not the
  tree's.
- The same rule covers the reverse gap: a tab in the registry's own workspace that claims
  an agent identity (the tab hygiene census's unmanaged or outside findings) but has no
  agent record is reported as an `unregistered` orphan line, at most once a day, asking
  for `agentctl adopt` or a human closing the tab. The census-complete rule applies
  unchanged: a partial census reports no unregistered findings. This is how lanes started
  outside agentctl — invisible to the tree today — become named work instead of silent
  exceptions.

The five-day lead case under this design: on day one, the dead lieutenant is a `dead`
anomaly, its 33 workers are 33 `orphan` lines (batched into one message, one ping each
that day), their rows are missing, and the register's "held" contradicts the snapshot.
The seat cannot stay silently empty, because every following day repeats the finding in
`health.json` and the missing rows keep the workstreams named.

## 7. Failure modes: nothing blocks progress

Every row below ends the same way: work continues as it does today.

| Mechanism | Failure | Effect on progress | What happens instead |
|---|---|---|---|
| Team config | `team-mode.json` malformed, unknown schema or key | None | Duties skip for the pass; `health.json` names the config error under `team_health`; all commands behave as today |
| Hourly duty | Team findings could make the watcher itself look broken | None, by construction | Findings live only under `team_health`: never in `findings`, never setting top-level `ok`, never changing `watch --once`'s exit code, never reaching the per-finding alert path or `team verify`'s `watcher-dead-agents` check (section 4) |
| Hourly duty | No coordinator resolves (no `restore.json` coordinator, no designation) | None | Findings recorded under `team_health` with `undeliverable: no coordinator resolved` and the remedy; one stderr line per run; no fallback recipient is invented |
| Daily record | Manager never writes rows | None | `missing-row` anomalies name the reports daily; work, sends, and lands proceed; the gap is visible instead of silent |
| Daily record | Write fails (disk full, permissions) | None | `report write` exits non-zero naming the path; no partial row (atomic rename); the manager retries or records the failure in its next summary |
| Daily record | Row is wrong (manager attests `productive` for a dead report) | None | `row-disagrees` names the contradiction with the contradicting fact; the row stands as the manager's statement, now visibly wrong |
| Hourly duty | Keeper (`agentctl watch`) down | None | No batch; watch-agents and manual work continue; on restart the duty resumes from its state file and the first batch covers the current anomalies, not a backlog |
| Hourly duty | Send undeliverable (coordinator queue stuck, no coordinator designated) | None | Recorded in `health.json` with the send error; retried next hour with fresh anomalies; deterministic message id prevents duplicates; owner alarm path unchanged |
| Hourly duty | Fact source unavailable (transcripts unreadable, probe fails) | None | The affected anomaly kinds report `unable: <reason>`; other kinds still compute; no stale state is reported as current |
| Hourly duty | State file corrupt or lost | None | Rebuilt from the snapshot; at most one extra batched notice; orphan pings may repeat once for that day (bounded by the deterministic id and TTL) |
| Cap warning | Tree is wrong (missing edge, stale record) | None | Count is wrong and the warning may miss or over-fire; `manage` remains the fix; no start is ever refused |
| Cap warning | Manager ignores warnings | None | `over-cap` repeats hourly in the batch and in `tree`; escalation is social (skill rule 5.3), not mechanical |
| Orphans | Census incomplete or truncated | None | No orphan findings; `health.json` says the census was incomplete and why (#2807 rule) |
| Orphans | False orphan (manager alive in another registry, record mid-move) | None | At most one ping that day asking for a decision; rehome, retire, or acknowledge the external manager in `external_managers` (section 6), which silences the ping and lists the edge as information; the agent's work is never interrupted |
| Report archive | Date directories accumulate without bound | None | Past `retention_days` they are listed as prunable in `health.json`; only an explicit `report prune` removes them; the duty never deletes |
| Orphans | Coordinator ignores pings | None | Ping repeats next day; `health.json` keeps the orphan listed; nothing is auto-closed, so the cost of ignoring stays visible and bounded |
| Roles | `team_roles` stale or wrong | None | Display only; no command reads it for a decision; the skill guidance, not code, assigns accountability |
| Skill guidance | Coordinator ignores the fragment | None | The mechanisms still record and report; the failure becomes measurable (missing rows, repeated findings) instead of anecdotal |
| Whole mode | Team mode switched off mid-flight | None | Duties and warnings stop at the next pass; rows in the report archive remain readable; switching back on resumes from the archive's last 7 days |
| Mixed versions | An older binary reads team-mode records or config | None | `team_roles` warns once and is kept on rewrite (kept-keys rule); `team-mode.json` is a new file older builds never read; `team_health` is not a `watch.json` duty, so no older build refuses the watch config over it |

Two cross-cutting rules keep the table true:

- **No new refusal.** Team mode adds no error path to `start`, `adopt`, `manage`, `send`,
  `stop`, or landing. Any code review that finds one is a defect against this design.
- **Advisory output is bounded.** One batched message an hour at most, one orphan ping a
  day per orphan, warnings only on the command that creates the condition. A mechanism
  that cannot stay inside its bound degrades to `health.json` only.

## 8. Build sketch (for the build task, not this one)

Touch points, smallest first; each lands with tests driving the real CLI:

1. Reserve the directory, then config and records: add `"reports"` to `RESERVED_NAMES`
   (with a `REPORTS` constant) in `rs/agent-queue/src/registry.rs` **before** anything
   writes there; `team-mode.json` config (schema `agentctl-team-mode/v1`, ET day/due
   handling reusing `format_et`'s Eastern rules) and `report write`/`report list`/
   `report prune` (new `team_mode` module; storage
   `REGISTRY/reports/<date>/<report>.json`, atomic writes; row schema
   `agentctl-report/v1`). Tests: write/read round trip, same-day replace, missing-row
   listing judged by the current tree, cover-write and mid-day rehome land on one file,
   prune dry-run lists and `--apply` removes only past-retention days, team-mode-off
   behaviour, an agent named `reports` is refused, and layout migration and listing never
   treat `reports/` as an agent.
2. `team_roles` record field plus `set --team-role`, `list`/`status`/`tree` display.
   Tests follow the `model_override` additive-field pattern, plus the kept-keys test: an
   older-schema decode warns and preserves `team_roles` across a rewrite.
3. Cap warnings in `start`/`adopt`/`manage` and the `tree` mark, on the live count only
   (section 5.2). Tests: over-cap start succeeds with the warning; stopped reports do not
   count toward the cap while `children_count` still counts them; cap from config; mode
   off is silent.
4. The `team_health` duty in the keeper: 7-day snapshot, anomaly computation, batched
   send with deterministic id and TTL to the keeper-resolved coordinator, the
   `team_health` section of `health.json`, state file. Tests: fake clock for the hourly
   bound; undeliverable send; no-coordinator records `undeliverable` and sends nothing;
   incomplete census yields no orphans; acknowledged external managers are not pinged;
   restart does not duplicate the notice; silent-when-clean; `no-liaison` recorded and
   never sent; and the isolation tests — team anomalies present leave top-level `ok`,
   `findings`, `watch --once`'s exit code, and `team verify`'s `watcher-dead-agents`
   check exactly as a clean pass would.
5. Skill fragment (5.3) and user-guide section, including the one-line disambiguation
   from the `team` recovery subcommand. The harness-support matrix does not change (no
   per-harness capability is added), so no matrix cell is owed.

Non-goals for v1: message budgets and back-pressure; decision rights in briefs; wrkviz
ingestion of rows; automatic deliverable collection; automatic reparenting; timezone
databases beyond the existing Eastern rules; cross-registry health rollups (each
registry's keeper reports its own tree; cross-host coordination stays with agent-teams).

Open questions for the design OK:

1. `idle_hours` default 12 (proposed): long enough that a lane in a long gate is not
   flagged (gates produce tool activity), short enough that a day of silence is caught the
   same day.
2. Should `row-disagrees` need three empty-deliverable days (proposed), or flag the first
   `productive` row whose snapshot contradicts it, with the three-day rule only for the
   empty-deliverables case?

## Appendix: public comparison (non-blocking)

This appendix informs the design; no v1 mechanism depends on it. Claims read on 2026-12-07
from the public sources named; analogies are marked INFERRED.

| System | Hierarchy and supervision | Cadence and health | What team mode takes |
|---|---|---|---|
| Gas Town ([repo](https://github.com/steveyegge/gastown), [escalation design](https://github.com/steveyegge/gastown/blob/main/docs/design/escalation.md)) | One Mayor (coordinator and human contact combined); per-rig Witness monitors workers and triggers recovery; Deacon patrols all rigs; Dogs do maintenance. Escalations route agent → Deacon → Mayor → Overseer by severity. | Watchdog tiers patrol continuously; escalations are tracked beads with stale detection (default stale threshold 4 hours, at most 2 re-escalations); `scheduler.max_polecats` caps dispatch concurrency. | Bounded re-pinging with a stale threshold (our once-a-day orphan ping plus hourly batch); capacity as a number the system states (our cap 5, warn-only where theirs governs dispatch); a problems view fed by supervision state (our `health.json`). Not taken: AI agents as patrol tiers (ours stays deterministic code), and the combined human-facing Mayor (our liaison role is separable). |
| Gas City ([repo](https://github.com/gastownhall/gascity)) | Gas Town's successor shape: work runs as formulas (tracked multi-step workflows) under a supervisor service, with a dashboard and `gc doctor` for store health. | Supervisor service plus dashboard; formula steps gate on review. | Supervision as an orchestrator concern with a doctor surface, not as extra agent personalities — the same direction as putting the duty in the keeper. [INFERRED from the README's supervisor and doctor surfaces; formula internals were not read for this design.] |
| Orc (sibling team's deployment; measured, no public source) | A coordinator without hands: it launches agents and requires evidence back, and its task graph is dispatch memory. | Its measured failure pair: tasks left open until landed became 33% finished-but-unlanded work with 190 items ownerless; closing on implementation swept 193 tasks whose pull requests had never merged. | The two-clock lesson behind `blocked_on`: a state without a named holder is abandonment. Team mode's rows name the holder, and the duty reports holder-less states instead of trusting a status field. |
| Magentic-One ([AutoGen](https://github.com/microsoft/autogen), [paper](https://arxiv.org/abs/2411.04468)) | One orchestrator manages specialist agents through explicit ledgers. | A task ledger (facts and plan) and a progress ledger; the orchestrator re-plans after a bounded number of stalls. | The daily row as a small ledger the manager must keep current, and stall handling by counter, not by memory (our `idle` and `row-disagrees` thresholds). |
| Anthropic multi-agent research system ([engineering post](https://www.anthropic.com/engineering/multi-agent-research-system)) | A lead agent spawns subagents with explicit objectives, output formats, and effort scaling by task complexity. | Subagents report findings back to the lead, which synthesises. | Briefs that state the goal and the expected output shape up front — the row's `goal` and `next_step` fields assume that discipline. [INFERRED: their setting is one research task, not a standing team; the transfer is the brief shape, not the cadence.] |
| Erlang/OTP supervision trees ([design principles](https://www.erlang.org/doc/design_principles/sup_princ.html)) | Supervisors own children, restart them under stated strategies, and escalate when restart intensity is exceeded. | Restart intensity is a counted bound over a time window. | A named owner for every worker, and escalation by counted bound rather than by someone noticing. Team mode's orphan rule is the report-only version: own or explicitly rehome, never silently drop. |
| Kubernetes probes and controllers ([probes](https://kubernetes.io/docs/tasks/configure-pod-container/configure-liveness-readiness-startup-probes/)) | Controllers reconcile declared state; liveness probes restart what is proved dead. | Probes are periodic, fact-based, and their failure actions are declared in advance. | Health checks that read facts and report themselves unable when their source fails, instead of reporting the last known state — the exact defect in the lead case. |
| Mission command ([overview](https://en.wikipedia.org/wiki/Mission_command_(military))) | Commanders state intent; subordinates act inside it and report by exception on a battle rhythm. | A fixed reporting rhythm (situation reports) keeps the intent current. | The daily row as a situation report on a rhythm, and the liaison/coordinator split as intent-keeper versus executor. [INFERRED analogy; v1 takes the rhythm, not the doctrine.] |

The comparison's one-sentence verdict: public systems that supervise many agents all keep a
ledger, a patrol, and a bounded escalation; team mode adds those three to agentctl in
advisory form, sized to one registry and one keeper.

## Sources

In-repo and same-team evidence:

- [#2923 agentctl-team-mode-hierarchy-health](../../.minibeads/issues/agent-utils-2923.md)
  (this issue), [#1904](../../.minibeads/issues/agent-utils-1904.md),
  [#506](../../.minibeads/issues/agent-utils-506.md),
  [#2807](../../.minibeads/issues/agent-utils-2807.md),
  [#1145 repair-notify-pair](../../.minibeads/issues/agent-utils-1145.md),
  [#1159 inbox-backpressure-design](../../.minibeads/issues/agent-utils-1159.md).
- Lead case: the neighbouring-team incident of 2026-12-07 described in section 1
  (paraphrased; no chat identifiers are recorded in this public repository).
- Census and telemetry cited in section 1: read-only commands run 2026-12-07
  (`wrkslots status`, `wrkslots audit`, `agentctl list`, `agentctl tree`, the watch pass
  report); coordinator inbox telemetry, 2026-11-09 (14 days); coordinator follow-through
  report, 2026-11-22; deterministic dispatch design, 2026-11-02.

Public sources (read 2026-12-07 unless noted):

- Gas Town repository and escalation design (URLs in the appendix table).
- Gas City repository (URL in the appendix table).
- Magentic-One: AutoGen repository and arXiv:2411.04468.
- Anthropic, "How we built our multi-agent research system".
- Erlang/OTP design principles, supervisor behaviour.
- Kubernetes documentation, liveness/readiness/startup probes.
- Mission command overview (Wikipedia), for the cadence analogy only.
