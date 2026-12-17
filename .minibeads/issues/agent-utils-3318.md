---
title: 'bridge-transient-start-limit: a transient chat bridge burns its start limit in a second and vanishes'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- chat
created_at: 2026-12-17T22:24:02.246413714+00:00
updated_at: 2026-12-17T22:24:02.246413714+00:00
---

# Description

[galaxy_preview_int] A standing chat bridge vanished for about seven hours on 2026-12-17, and nothing in `systemctl --user list-units` said it had ever existed. The bridge wasn't stalled and it wasn't pacing owner traffic. It crash-looped inside a second on a fixable configuration refusal, burned its whole systemd start limit, and systemd collected the transient unit, so the fix that followed couldn't bring it back.

## Evidence

All times UTC, from the bridge's own log and checkpoint, since the systemd journal isn't readable on that host.

- 15:23:43: the two-second read of the coordinator's pane failed with `profile config must be a same-user private single-link regular file` for the registry's `profiles.json`, and the bridge retried.
- 15:25:25: last event-stream item. The checkpoint had been written at 15:23:57, cursor saved, with nothing stalled, uncertain, or unsent.
- 15:25:56: the process exited on that same profile error. Five more starts follow inside about a second, each subscribing from the saved cursor and exiting the same way, and then the log stops.
- 15:54: someone fixed `profiles.json`. It's 0600 with one link now, and the other bridges on that registry came back then.
- 22:11:23: the owner's bind message and a `!who` went unanswered, because no process was subscribed. Neither was admitted, paced, dropped, or rate-limited.
- 22:21:05: restoring the unit by hand from its recorded refresh definition brought it back on the same snapshot, registry, state, and log. It replayed the backlog, posted the bang answers, admitted the bind, and recorded the active binding. Chat health read OK with the event stream current.

The unit was a `systemd-run` transient carrying `Restart=on-failure` and no `RestartSec`. The shipped persistent template already does better, with `RestartSec=10` beside a bounded start limit, but `services refresh` preserves transient properties as it finds them, so a bridge created by hand before that template keeps its unpaced restarts through every refresh. Two things then combine badly. A configuration refusal that a person can fix in a minute is fatal rather than degraded, and the restarts it triggers arrive faster than anyone can fix it. A collected transient also leaves no failed unit behind, which turns diagnosis into archaeology through refresh records.

## Fix options

1. Pace transient restarts. When refresh recreates a transient service, give it a `RestartSec` and a start limit in the template's range if it has none, and say in the report that it added them. This is the smallest change that would have kept the bridge alive long enough for the permission fix to matter, and it doesn't move any unit's command or environment.
2. Keep the failed unit visible. A standing bridge that exhausts its start limit should still appear in `list-units` as failed, whether through a persistent unit or through whatever transient property prevents collection. Diagnosis shouldn't depend on knowing a unit name that systemd no longer admits to.
3. Move standing bridges onto persistent units. `install-units --bridge NAME` already writes them, so this is partly an operations sweep. Refresh or doctor could name a transient `chat run` service as a finding, because the code can see the shape even where it shouldn't migrate a unit on its own.
4. Degrade instead of exiting where that's safe. A profile file with the wrong mode or link count is exactly the kind of refusal a bridge could report in health while it keeps its subscription and cursor, retrying the read with backoff. This needs care: the permission rule exists because profiles are private configuration, so the bridge mustn't read the file anyway. Holding the subscription without reading it is the question to settle, and it may not be safe for every startup refusal.

Options 1 and 2 look like the pair to take first, because they help every transient service and they don't wait on the safety argument in option 4. Option 3 is where standing bridges should end up regardless.

## What this isn't

Owner and bang pacing weren't implicated. No process was subscribed when those messages arrived, and the backlog replay answered them within seconds of the restore. Queues, cursor, and bindings all survived, so this is about a bridge staying down and invisible, not about losing work.

# Acceptance Criteria

- [ ] A transient chat bridge that exits at once on a configuration refusal restarts with pacing, so a fix applied minutes later brings it back without anyone recreating the unit.
- [ ] A standing bridge that exhausts its restarts stays visible as a failed unit, or doctor/refresh names the transient shape as a finding before it can vanish.
- [ ] Refresh preserves a unit's command and environment while it adds missing restart pacing, and its report says what it added.
- [ ] A test covers a transient bridge with Restart=on-failure and no RestartSec, and fails before the fix.
