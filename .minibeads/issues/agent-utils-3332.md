---
title: 'tick-hub-health-library: common health checks agents activate by name'
status: open
priority: 1
issue_type: feature
assignee: storage030
created_at: 2026-12-20T05:20:00+00:00
updated_at: 2026-12-20T05:20:00+00:00
---

# Description

[galaxy-preview storage030] The owner asked, after the strict disk skill:
"Have we started providing common health checkers as the library of easy
pre-existing things to activate with tick hub? I want tick hub to be
batteries included in that way and make it easy for agents to configure
these existing health checks."

We haven't started. Tick-hub today ships timers, shell gates the caller
writes, and file-freshness probes over a glob. Its model says so plainly:
reminders, gates, and health checks are all caller config, its health
check is a name, a glob, an age threshold, and a detail string, and its
only example pretends disk is fine with `exit 1`. No catalog, preset, or
template exists in either edition or the skill, so every team that wants a
disk or bridge warning writes the same shell again and gets the thresholds
wrong in its own way.

The checkers mostly exist elsewhere. A catalog wraps them rather than
reimplementing them:

| Check | Command today | Honesty |
|---|---|---|
| Strict disk | `skills/strict-disk-usage/scripts/check.py --team NAME=ROOT`, JSON | Always exits 0; gaps live in the JSON, so a wrapper must judge them |
| Agent watch | `agentctl watch --once`, health.json | Exit 0 only when every check passed, could-not-check named separately |
| Agent episodes | `agentctl watch-agents --once --check-only` | Exit 1 for a due episode or an unproven view |
| Bridge health | `agentctl chat health`, JSON | Names down bridges and stale event streams |
| Turnover | Watch rows for the daily pair and source age | Report-only, could-not-check isn't failing |
| Slots | `wrkslots doctor`, `wrkslots audit --gate` | Audit exits 1 for reclaimable state |
| Vibe-talk | `/healthz` and `/readyz` | Healthz is liveness only; readyz is the dependency answer |
| Btrfs and Eden | `btrfs filesystem usage`, Eden config and mount table | No command owns thresholds yet |

## The catalog

One line by name, with parameters only where a host genuinely differs:

```yaml
checks:
  - {use: btrfs-metadata, mount: /data, warn_pct: 75, crit_pct: 88}
  - {use: disk-nested-images, teams: {agent-utils: ~/work/dev-agent-utils}}
  - {use: eden-checkouts, max: 5}
  - {use: bridge-health, registry: ~/work/dev-agent-utils/.agentctl}
```

Names worth shipping first: `btrfs-metadata`, `disk-nested-images`,
`eden-checkouts`, `bridge-health`, `agent-queues`, `services-current`,
`slot-orphans`, `vibe-talk-ready`, and `file-freshness` as the existing
glob check under the same spelling. Each entry declares its command, how to
read the result, sensible thresholds, a cadence, a timeout, and what a
failure means in one sentence a coordinator can act on.

Expansion happens in the config loader, into the reminders and health
checks the engine already runs. That keeps cadence, deadlines, ordering,
no-result handling, and fired-state in one place, and it means a catalog
entry can't quietly get weaker semantics than a hand-written gate. Quiet
hours and deduplication belong to tick-hub rather than each checker:
fired-state already stops a cadence from repeating itself, and incidents
should key on check name plus the thing that's wrong, so a standing warning
speaks once and speaks again only when it changes or clears.

## Limits that stay named

#3330 disk-compliance-watcher keeps its caveats, and a catalog entry
doesn't launder them. The strict disk checker attributes processes to a
team only by working directory, deleted cgroup scopes vanish between
samples unless the watcher keeps last-seen counters, and direct md0 writes
include loop writeback, so that warning is a prompt to look rather than
proof. Its exit code is always zero today, which is the single easiest way
for a wrapper to report green forever.

## First slice

Catalog expansion in both loaders with two checks: `btrfs-metadata`,
which needs no other tool, and `disk-nested-images`, which proves the
JSON-judging path. Tests pin expansion, unknown-name refusal, parameter
validation, and a tick that fires on a fixture over threshold while staying
quiet under it. That's a real config schema change across the Rust and
Python editions, their parity fixtures, and the user guide, so it isn't a
same-night slice. Everything after it is one catalog entry at a time.

Acceptance: an agent activates a named check in one line, `tick-hub list`
shows what it expanded to, an unknown name or bad parameter refuses by
name, and a standing violation alerts once rather than every tick.

First slice built 2026-12-20 on the storage branch, unlanded. Seven checks
expand in both loaders with byte-identical canonical JSON: btrfs-metadata,
eden-checkouts, bridge-health, agent-watch, slot-orphans, vibe-talk-ready,
and disk-nested-images as a reporter. Agent queues and services-current
wait because the watcher already owns those rows, and file freshness waits
because `health_checks:` already says it. A live tick on the storage host fired
metadata at 53.8% against a 50% test threshold, stayed quiet on four Eden
checkouts, and reported two disk gaps as a note.
