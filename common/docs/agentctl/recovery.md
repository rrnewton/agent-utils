# Recovering an agent team

Use this guide when an agentctl team has stopped working: the coordinator doesn't answer, lanes
are missing from Herdr, or the chat bridge restart-loops. A **team** is one registry directory
(`<team>/.agentctl`) holding agent records, launch profiles and `restore.json`. Its **lead** is the
designated coordinator. Its **units** are its systemd user services (Herdr server, chat bridge,
watcher): `early_units` in `restore.json` start right after the Herdr wait, before any revive,
and `units` start after the agents. The [`team-restore` skill](../../../skills/team-restore/SKILL.md) holds the same protocol
for an agent to follow.

Recovery lives under `agentctl adv recovery` since 0.45.0, with `kill-pid`, `install-units`
and `shutdown` under `adv ops` and bridge health under `adv chat`; the commands below spell
those forms in full. The old spellings remain hidden aliases, with nothing extra on stdout, so
a script or a runbook that spells `agentctl restore` still works, and the boot unit's own
`ExecStart` keeps the old form on purpose, since a unit outlives the binary it was installed
with. Bare `agentctl adv recovery` lists the group when you want the whole menu.

Every command below takes the registry as `--registry R`. Run them from the host's own PID
namespace (the `team` commands refuse inside a team's namespace), with the Rust edition of
`agentctl` (`common/bin/agentctl` from a checkout runs it by default). The installed `--help` is the
authority for flags and exit codes.

```sh
R=/path/to/team/.agentctl
```

## What kills a team

| Event | What dies | What recovery has to do |
|---|---|---|
| Host reboot | Everything. | The boot unit `agent-restore.service` (from `install-units`) runs `agentctl restore --boot`. Without it, run restore by hand. |
| User-manager restart (`user@UID.service` restarted or killed, or the last login ended without linger) | Every user unit (Herdr server, bridges, watcher), so every agent in Herdr too. The kernel boot id stays the same. | Restore again. Current builds treat a new user manager as a new restore epoch (#1405). Older builds think this boot was already restored and need `--force`. |
| Herdr server dies | Every agent pane. Units keep running. | Restore. Bridges restart-loop on `agent_not_found` until their target agent is back, then recover by themselves. |
| Bridge failure | Only the bridge. | See "Known failures" below. Agents are fine. |

## 0. One restorer per team

Two restorers acting on one team make things worse: they revive the same lane twice, or one
moves state the other is reading. Before you change anything:

- Ask the lead (`agentctl --registry R send <lead> ...`). If it answers, it owns recovery: give it
  what you found and stop.
- Check whether the boot unit is still running (`systemctl --user status agent-restore.service`)
  and whether a team driver is active (its state is in the `team kick` report, below).
- If you help another team, say what you are about to do before you do it.

## 1. Look (read-only)

```sh
agentctl --registry "$R" list                         # what should run, and what is live
agentctl --registry "$R" adv recovery team manifest > manifest.json
systemctl --user list-units 'agent*' --all            # note anything in "activating (auto-restart)"
```

The manifest (schema `agentctl-team-manifest/v1`) is a redacted summary of the recovery facts:
the desired set, each agent's liveness, profile and effort, `record_gaps` (records missing a
profile, bypass flag, declared effort or recorded session), queued prompts, unit state, `lost[]`
work that no restore can bring back, and an embedded `team verify` result. It never contains
record tokens or launch arguments, so it is safe to share.

## 2. Dry run

```sh
agentctl --registry "$R" adv recovery restore --dry-run > restore-dry.json
```

Read it before running anything:

- `desired_state_source` should be `registry-derived` (every record that was running at shutdown).
  `pinned-list` means `restore.json` has an `agents` key, which parks every agent not on it. Back the
  file up, remove the key, and dry-run again. Put agents that should stay down in `exclude` instead.
- `action: already-restored` with `replayed: true` while agents are visibly down means this epoch
  was already restored once. Add `--force` to the real run (the user-manager restart case on older
  builds). `--force` only skips the replay. It never overrides a refusal.
- `complete: false` with `in_progress: true` is a killed attempt's partial report. A rerun resumes
  from it. Don't delete it.
- Read `refused` and each agent's `reason` now.
- A dry run never waits for the restore lock or for Herdr. A busy refusal (`restore already
  running`) means a restore is running now, so look at that unit instead of rerunning; a down
  Herdr in the report is the readiness gate's one sample, with no unit started and its
  headless viewers `unproven` rather than probed again (planning against a live Herdr queries
  it more), and a real run may still repair it by starting its configured unit, so
  `would_complete: false` there is not a prediction.

## 3. Run it

```sh
agentctl --registry "$R" adv recovery restore [--force] > restore.json; echo "exit $?"
```

It can take minutes, so run it under `nohup` or with a long timeout. Exit 0 means done. 74 means
done except the lanes named in `refused_lanes`. 75 means incomplete: rerun it, and it resumes.
The report is also saved as `R/restore/reports/<boot-id>.json`. For several teams on one host, use
`agentctl adv recovery restore-teams --config teams.json` (dry-run it first) instead of one `restore` per team.

Or, instead of steps 2 and 3, let the deterministic team driver run the whole recovery:

```sh
agentctl --registry "$R" adv recovery team kick > kick.json; echo "exit $?"
```

The driver detects what is missing, restores, verifies, hands the remaining checklist to the lead
on a deadline, and escalates through the routes in `escalation.toml` if the lead doesn't answer.
Exit 75 means recovery is pending with a wake armed, not that it failed. It runs one driver per team
under a lock, so firing it twice is safe. Don't also run `restore` by hand while it works.

## 4. Fix what's left with `team act`

`team act` queues one allowlisted action for the team driver, which checks it against a fresh
manifest, runs it, records a receipt, and verifies again. It never rewrites a record or binds a
session. The actions are `facts`, `revive`, `start-unit`, `reset-unit`, `drain`, `kill-pid`,
`declare-done` and `escalate`.

```sh
I=$(jq -r .state.incident kick.json)                  # the incident id (12 hex) from a kick report
agentctl --registry "$R" adv recovery team act --incident "$I" --request-id r1-check --dry-run revive lane1
agentctl --registry "$R" adv recovery team act --incident "$I" --request-id r1 revive lane1
agentctl --registry "$R" adv recovery team act --incident "$I" --request-id r2 reset-unit agent-watch.service  # a restore.json unit
agentctl --registry "$R" adv recovery team act --incident "$I" --request-id r3 declare-done
```

- `--request-id` is an idempotence key: the same id with the same fields returns the recorded
  receipt without running again, and the same id with different fields is refused. Use a new id
  for each new action (`--dry-run` counts as a different field).
- A `stale incident` refusal means the epoch moved on: kick again and use the new incident.
  Repeating a request that already finished still returns its recorded receipt, even after the
  incident moved or under `--enqueue-only`, while work that was only queued or running closes
  with the epoch — queued work refuses as stale, and work that was running closes `unknown`,
  since nobody can prove its effect didn't fire. A user-manager restart in the same boot closes
  stale work the same way a reboot does, although the incident is boot-scoped. A driver
  configuration that won't load doesn't stop the ledger either: `--enqueue-only` still enqueues
  and a finished repeat still answers, while a waiting call reports its kick failed with the
  request pending.
- `revive` needs a recorded native session. A `record_gaps` session entry lists candidate sessions
  for information only. Recovery never picks one. If you know which is right, run
  `agentctl stop NAME`, then `agentctl start NAME --profile P --resume ID`.
- `declare-done` succeeds only when the full verify says YES.
- Exit 0 means done and verified. 75 means queued, running, or done with recovery still pending.
  1 means refused or failed, with the reason printed.

When no agent is up to judge what to do next, `run-agent-prompt` asks one question of the first
harness that answers (Muse, then Claude, then Codex) and prints only the answer. It runs with no
tools, so you still run any action it proposes:

```sh
{ echo "This agent team is recovering from an outage. Given this manifest, which single team act action should run next, and why?"; cat manifest.json; } \
  | run-agent-prompt --timeout 120
```

Give it the manifest, never raw records. Exit 69 means every harness failed.

## 5. Verify: it isn't done until this passes

```sh
agentctl --registry "$R" adv recovery team verify > verify.json; echo "exit $?"
```

`team verify` exits 0 only when no check failed: `desired-live` (every desired agent live with its
declared profile), `units-bridges` (units active, every bridge healthy with its target present),
`queued-not-archived` (no prompt queued before the outage was archived undelivered),
`watcher-dead-agents`, `pane-at-prompt`, and `coordinator-ack` (the lead processed its outage
notice). A check reported as held or skipped is not a pass. Then check the parts no command
proves:

- Each agent that should run at a raised reasoning effort shows it in its status bar.
- `agentctl --registry "$R" adv chat health --bridge NAME` says OK for each bridge.
- The lead answers a message, and has told its lanes to re-check work that was running when the
  outage hit.

## Known failures

| Symptom | Fix |
|---|---|
| Bridge restart-loops on `agent_not_found` | Its target agent isn't in Herdr. Restore that agent. The bridge recovers on its next restart. |
| Pane and owner alarm "the chat provider reported a gap" | Nothing to repair: since #2440 the bridge commits a provider gap at its far side, keeps running, and the rescan admits the gap's messages from the last 24 h of history (`chat status` shows `gap_reconcile`). Read the channel by hand only for the part of the window the alarm says cannot be backfilled. |
| Bridge stops on "unrecoverable stream gap" (a host from before #2440, or a gap mixed with other events) | It was down longer than the event stream keeps events. A current host reconnects past an older host's provider gap by itself. Otherwise stop the unit, move its state directory aside (`bridge.old-gap-<date>`), run `agentctl adv chat init --config OLD/bridge.json --from OLD`, then read the channel by hand for messages the gap swallowed. |
| Revive refuses "record has no native conversation ID" | The session was never recorded. Before the next outage, run `agentctl --registry "$R" doctor --repair-native-sessions` while lanes are live. |
| Revive refuses "death unverifiable" or "pane/cwd changed" | `agentctl stop NAME`, then `agentctl start NAME --profile P --resume SESSION`. |
| A lane came back at a lower effort | `agentctl restart NAME --when-idle` relaunches it from its profile on the same session, at an idle turn boundary. |
| Restart says "unknown agent", revive --archived says rerun that restart, and grants refuse | An exited restart journal outlived its lane (#3492 orphan-restart-journal). `agentctl --registry "$R" doctor` reports `orphan-restart-journal` when the exact generation is archived and proved stopped and nothing live owns the name; `doctor --repair-orphan-restart-journals` (the Rust edition) retires it whole into `.restarts/custody/retired/`. Every pinned journal it can't prove stays standing with its reason, so don't delete a journal by hand to get past it. |

## Killing one stuck process

Use `agentctl --registry "$R" adv ops kill-pid PID --expect-cmdline TEXT --expect-start TICKS`, never a raw
signal, from the host PID namespace. In a descendant namespace it refuses `pid-namespace`, because
the user manager's main PIDs name host processes there; run it on the host or queue the team
driver's `kill-pid` action with `team act`. A thread refuses as `not-a-process`, however owned its
leader's directory is, and a dead process is named as dead. The user manager is the `user@` main
process, proved by its exact program and first argument or its `init.scope` cgroup, and the
configured `herdr_unit` main process refuses however it is renamed or also listed as owned.

State the guard cannot prove is a refusal before any signal, never empty state: a damaged registry
or relevant `restore.json` or `watch.json` fact, an unproved process snapshot, and a unit list that
cannot be run, timed out, failed, ran past a cap or did not parse whole (`units-unproved`). Only the
configuration facts the guard uses are proved, so a typo elsewhere and a future key do not block an
emergency kill, and stray `bridges` or watch unit lists grant nothing. `kill-pid.jsonl` is opened,
proved private and locked before the signal, the full identity is rechecked, through a pinned
pidfd where the kernel has them (a numeric signal only where pidfds do not exist), and one line is
written and synced after it. `log-unproved` sent nothing; `log-failed` says in its detail that the
signal was sent, so do not retry it as a refusal. A unit role can still change after the list is
read: a pidfd proves the same process, not the same role, so the guard is not atomic.

## Don't

- Don't run two restorers on one team: no manual `restore` while a driver or boot unit runs, and
  never restore another team's agents while its lead is alive.
- Don't hand-edit the registry (`agents/<name>/agent.json`, the driver's state, or queue files),
  and don't pin `restore.json` from the live list (`restore --write-agents`) as routine. A pinned
  list goes stale and parks lanes at the next outage.
- Don't delete restore reports (partial ones included), bridge state or archived inboxes. Move
  them aside.
- Don't kill processes with a raw `kill`, `pkill` or `killall`. Use `agentctl adv ops kill-pid PID
  --expect-cmdline TEXT --expect-start TICKS`, and never signal the user manager
  (`systemd --user`): that stops every team on the host.
- Don't raise the boot unit's timeout to fit a big team. Restore resumes from its partial report,
  so an attempt that makes no progress is a hung lane to diagnose.

## When it still fails: what to collect

Send these to whoever maintains your agent-utils install:

- The build: `agentctl capabilities` (its `build` block) and the agent-utils commit you run.
- `restore-dry.json`, `restore.json` (or `R/restore/reports/<boot-id>.json`), `manifest.json`,
  `verify.json`, and `kick.json` or the driver's `state.json` (under
  `~/.local/state/agentctl/team-drivers/<key>/`).
- `journalctl --user -b -u agent-restore.service` (plus `agent-restore-teams.service`,
  `agentctl-team@*` and your bridge units), and `systemctl --user list-units 'agent*' --all`.
- `agentctl --registry "$R" doctor`, `agentctl --registry "$R" list`, `herdr agent list`, and
  `agentctl adv chat health --bridge NAME --json` for each bridge.

The manifest prints no token values at all; `list` and `status` print
token markers (`sha256:<12 hex>`), not token values, and leave out launch
argument values. Don't send raw
`agent.json` records: they hold tokens. `--show-tokens` and
`status --show-argv` output print exact values; don't share them.

## Before the next outage

- Install the boot units: `agentctl --registry "$R" adv ops install-units --dest ~/.config/systemd/user`
  writes `herdr-server.service`, `agent-restore.service` and `agent-watch.service`. For several teams,
  add `--teams-config teams.json`. It never enables anything: run the `systemctl` commands it prints.
- Before a planned reboot, `agentctl --registry "$R" adv ops shutdown` exits every agent at an idle turn
  boundary and records sessions and panes for restore. Run it from a plain shell, not from an
  agent it would exit.
- Keep `restore.json` without an `agents` key, and record missing native sessions with
  `doctor --repair-native-sessions` while lanes are live.
