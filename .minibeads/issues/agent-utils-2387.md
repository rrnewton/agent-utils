---
title: 'herdr-server-memory: the shared Herdr server holds about 107e9 B (peak 223e9 B) for about 185 panes; tell size from growth, read-only'
status: open
priority: 2
issue_type: task
assignee: unassigned
labels:
- herdr
- memory
- investigation
created_at: 2026-11-27T10:39:00-05:00
updated_at: 2026-11-29T00:15:00-05:00
---

# Description

The Herdr terminal server that holds every agent pane on the host (user unit `herdr-server.service`, Herdr 0.9.5) is the largest single anonymous-memory user on the host. Large-memory work has to be admitted around it.

Readings (all read-only, from `systemctl --user show herdr-server -p MemoryCurrent,MemoryPeak` and the consumer's memory reads):
- 2026-11-27, reported by the consumer's lead: 87.5e9 B, of which 83.9e9 B was anonymous.
- 2026-11-28 10:23 PM ET, reported by the consumer's lead: MemoryCurrent 107.4e9 B, MemoryPeak 223.0e9 B, about 103e9 B anonymous. The unit had been active since 2026-11-24 01:33 AM ET.
- 2026-11-28 10:27 PM ET, the lead coordinator's check: 185 panes (145 in the consumer's workspace, 21 in agent-utils', 19 in other workspaces), so about 580 MB per pane on average. Herdr's `config.toml` has `[experimental] pane_history = true`, which keeps each pane's history.
- A 24-hour read-only watch started 2026-11-28 10:32 PM ET. It records MemoryCurrent, MemoryPeak and the total pane count every 15 minutes. First rows: 107.0e9 B / 186 panes (10:32 PM ET), 107.9e9 B / 187 panes (11:47 PM ET), 107.4e9 B / 186 panes (12:02 AM ET on 11-29).

What isn't known: whether this is the expected per-pane cost (scrollback or pane history held in memory) or unbounded growth. The peak being twice the current value shows that memory was given back as panes closed. That fits per-pane history better than a leak, but doesn't prove it.

Hard constraint: **nobody restarts herdr-server.** It would kill every agent pane on the host, both teams'. Agent-utils service turnover (the daily refresh window) restarts only named agentctl units, never herdr-server.

# Design

All steps are read-only toward the live server:
1. Finish the 24-hour watch. Plot MemoryCurrent against pane count. Flat per-pane cost suggests size; growth at a constant pane count suggests growth (per pane, or a leak).
2. Measure the per-pane cost on a throwaway Herdr server, never the live one. Use a scratch `HOME`/`XDG_CONFIG_HOME` and its own socket. Run N panes that each print a fixed volume of output, with `pane_history` on and off, and record the server's memory as output accumulates. Check whether the history has a cap (Herdr's config and release notes), and whether memory is returned when a pane closes.
3. Targeted reads of the live server are allowed: `systemctl show`, and its own `/proc/PID/status` and `smaps_rollup`. No ptrace, no heap-profiler attach and no signals without the owner's OK.
4. Outcome options, depending on the findings:
   - a history or scrollback cap setting, if Herdr has one, recommended in the setup docs;
   - a pane-retirement practice for finished agents (agentctl tab hygiene; closing a finished agent's tab frees about 0.5 GB on average at today's numbers);
   - a report to Herdr's maintainers. Herdr is an outside tool, so its memory behaviour can't be fixed in this repository, and filing upstream is the owner's call.

# Acceptance Criteria

- A short written answer, size or growth, backed by the 24-hour series and the throwaway-server measurement, with the measured per-pane cost with `pane_history` on and off.
- A concrete recommendation (config, retirement practice, upstream report, or a combination), delivered to the lead coordinator for the consumer's lead.
- herdr-server was never restarted, signalled or attached to during the investigation.

# Notes

Raised by the consumer's lead on 2026-11-27, from a node memory read, as "worth a look for a leak (scrollback?)", and raised again on 2026-11-28 with the larger numbers. On 11-28 the consumer's lead also said they would retire their finished agents' tabs in daylight on 2026-11-29, which will move the pane count during the watch. Account for it when reading the series. Allocation time from the lead coordinator's reply that filed the number (2026-11-27 10:39 AM ET).
