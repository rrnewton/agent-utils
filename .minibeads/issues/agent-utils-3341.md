---
title: 'gate-timing-dashboard: the daily report goes dark when a host moves, and it never showed timing'
status: open
priority: 2
issue_type: task
assignee: mu-debloat
labels:
- validate
created_at: 2026-12-20T15:46:00+00:00
updated_at: 2026-12-20T15:46:00+00:00
---

# Description

[galaxy-preview mu-debloat] `scripts/gate_stats.py` still works, but its
daily page stopped meaning anything. The timer that writes it carries a host
condition for the machine the team left, so pages after the move read zero
tickets while the ledger on the new host held hundreds of runs, and then the
series stopped. I confirmed the generator produces real numbers here for
2026-12-18, so the tool isn't broken; the delivery is, and nothing noticed
because a zero page looks like a quiet day.

The report also answers success rates only. Timing lives in the ledger and
the journals — duration by step count, queue wait, preflight refusals, the
slowest steps, concurrency in flight, waivers — and reconstructing it took a
one-off script, which is how the last measurement went stale too.

# Design

Extend the existing tool rather than adding a second one. A range mode
beside `--day`, journal reading for per-step timing, and sections for
duration by size, queue and preflight, slowest and latest-ending steps,
per-component work, flakes with their denominators, and what's missing.
Missing-data honesty is the core of it: farm and other gate hosts keep their
own ledgers, GitHub CI isn't in the state directory, local validate records
only passes, and cache warmth isn't recorded at all, so the report must say
which host it describes and what it can't see.

Record toolchain versions and the workspace or target identity in the ledger
row while we're here, because cold/warm can't be answered from target bytes
and a mypy red can't be attributed without knowing which mypy ran. Delivery
needs a guard as well: a page with no tickets while the ledger has rows that
day is a failure the timer should report, not a page it should publish.

# Acceptance Criteria

- One command renders the timing report for a range, in markdown and JSON,
  from read-only sources.
- The daily series is current again, backfilled where the ledger allows, and
  a host move can't silently zero it.
- Every number carries its denominator and window, and unseen hosts are named.

# Notes

[galaxy-preview mu-debloat] #1246 gate-success-rate delivered the original
tool and timer. Local validate recording its duration and failures is the
largest remaining hole in per-landing cost.
