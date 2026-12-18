---
title: 'headless-session-writers: converting a Claude lane to headless races the process stop never waited for, and the refusal goes to an unreadable journal'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- headless
created_at: 2026-12-18T00:22:33.759988811+00:00
updated_at: 2026-12-18T00:22:33.759988811+00:00
---

# Description

[galaxy-preview] A lead converted an idle interactive Claude Code lane to headless by stopping it and starting the same session 125 ms later, on 2026-12-17. The wrapper refused a second writer on every restart, exited 75 before it created a queue lane, an event log, a control socket, or any harness, and the unit burned its whole start limit in 28 seconds. The guard did exactly what it's designed to do. Everything around it failed the operator, so the three fixes share this issue.

Closing a pane isn't a death certificate. The launcher sat in the pane's process group while the native Claude Code ran in its own systemd scope, caught the hangup rather than ignoring it, and kept `--session-id` in its command line through graceful cleanup well past twenty seconds. `stop` asked only Muse to exit and waited for it; for Claude it closed the pane and archived at once, on the stated assumption that the close ends whatever is left. Nothing re-checked the pinned harness, and nothing asked who still wrote the session.

The headless start then wrote a record and a unit for a session it could have known was held. There's no interactive-to-headless conversion to inherit handback's discipline from — handback ends the writers and starts the wrapper only once none is left — so a hand-rolled stop-then-start walked straight into the gap.

Which pid tripped the guard still isn't recoverable, and that's the third bug. The wrapper prints the writer list to a journal this host doesn't let the unit's own user read, and `journal_tail` kept journalctl's stdout alone, so the permission error on stderr vanished too. The operator saw "(no journal lines)" for a unit that had refused five times, each time saying why.

## Fix

`stop` waits up to a minute after closing a Claude Code pane for the pinned harness and every writer of the sessions the record names, the census plus the conversation its arguments select, and reports what the kernel proves as `harness_exited`, the way the Muse path already did. Both editions, since interactive stop is mirrored core. A headless start resuming a session preflights the same writers before any record, directory, or unit exists: it waits briefly, then refuses by name with each writer's pid and program. It doesn't signal them, because a session somebody is legitimately using looks exactly like a lingering one, and `stop` is the command that owns ending one. A wrapper whose start guard still refuses records the reason, writers included, in `headless-refusal.json` beside the record, and the failed start falls back to that file while keeping journalctl's stderr.

Writers are judged everywhere by the wrapper's own rule — the session right after `--resume`, `-r`, or `--session-id` in `/proc/PID/cmdline` — because a stop that called a session clear on any other rule would hand the wrapper one it then refuses. The waits take handback's shape without its signals: the first probe runs at once, and the wait ends on the event rather than a sleep budget.

`RestartPreventExitStatus=75` was considered and left alone. EXIT_LOCKED is sometimes genuinely retry-later, and the two waits are the safer first move.

## Editions

The Python edition has no harness-wrapper headless at all; its headless workers are resumable structured turns for other harnesses. Neither the preflight nor the refusal file has a Python counterpart to mirror. Interactive `stop` is mirrored, so the Claude wait and `harness_exited` land there too, with the same writer rule.

# Acceptance Criteria

- [ ] `stop` of an interactive Claude Code lane waits a bounded time for the pinned harness and the session's writers, reports `harness_exited` with what the kernel proved, and signals nothing, in both editions.
- [ ] A headless start resuming a held session refuses by name with the writers' pids and programs, having written no record, directory, or unit, and having signalled nothing; a writer that exits during the brief wait lets the start register.
- [ ] A wrapper guard refusal stands in the agent directory with its writers, a start that passes every guard clears it, and an unreadable journal still shows journalctl's stderr beside the recorded reason.
- [ ] Causal regressions for each, with real writer processes, fail without the fix.

The regressions are written but not yet run: the host was holding other heavy work, so they go to the farm before this closes.
