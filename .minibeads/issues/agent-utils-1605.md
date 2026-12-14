---
title: 'wrkslots-census-collapse: collapse torn-down PID-namespace init lines in every census, not only status'
status: closed
priority: 1
issue_type: bug
external_ref: gh-302
created_at: 2026-11-15T17:47:04.000000000+00:00
updated_at: 2026-11-15T17:47:04.000000000+00:00
---

# Description

Several wrkslots operations (remove, recover-absent-validate-rows, and validate/sweep cleanup) first take a read-only process census. For every PID-namespace init being torn down, the Python census prints a full line, again on each pass, and classifies it again because an ignored init is in no inventory to remember. Status output was already quieted (#908 wrkslots-status-quiet-pidns, closed), but its list counted an init once per table, and a phased-read retry could lose it entirely.

Corrected bound claim: this issue first said the repeated lines made operations fail on the census time and output bounds. They cannot. The lines go directly to this process's stderr, while the output bound charges only helper subprocess output, such as `find` noting a process that exited during its scan. The classifier also runs before the shared exit wait, so a torn-down init triggers no wait. Its cost is the repeated cheap `/proc` probes and the stderr noise. The scaled helper bounds stay, because helper churn independently justifies them, and there can be no honest fixture that previously refused on the output bound for these lines. The real stderr-bound and recovery-completion problems remain open #792 wrkslots-recover-census-refusals.

# Design

Python only. One reentrant command scope in `main()` caches each proven torn-down init by process directory and start ticks, in a locked dictionary, and flushes on success and on a refusal, before `REFUSED` is printed. A cached generation gets no classifier reprobe. The `stat` read that forms the key remains, so literal no-reprobe is impossible. Only a proof is cached, and only if the generation still matches on re-read, so no verdict crosses a reused PID. With no command scope, the classifier runs silently and caches nothing.

Print the landed summary line, `wrkslots: N tearing-down PID namespaces ignored`, with no example PID. `status --verbose` or `WRKSLOTS_CENSUS_DIAGNOSTICS=1` prints each distinct per-PID line once instead. No new verbose flag goes on the other commands. Drop the optional stuck-age report, because start ticks are the process start, not the teardown start. Rust has no such classifier. Porting one could change slot-use verdicts, so it stays a separate decision, not part of this slice.

# Acceptance Criteria

- A census over several torn-down inits prints one summary line per Python command, for remove, recover and validate-cleanup censuses as well as status. The full list appears only under `status --verbose` or `WRKSLOTS_CENSUS_DIAGNOSTICS=1`, once per distinct init.
- Repeated passes in one command do not classify a cached directory and start-ticks verdict again. A new generation at the same PID is probed and judged again.
- The summary flushes on success and on a refusal, before `REFUSED`.
- A fixture with a tiny census stderr limit shows the limit unchanged. That proves these lines never consumed the bound. It does not claim they once refused on it.

# Notes

[watermelon-full-preview] Filed from GitHub #302 wrkslots-census-collapse (https://github.com/rrnewton/agent-utils/issues/302) during Request 098 triage. Related: #908 wrkslots-status-quiet-pidns (status only, closed) and open #792 wrkslots-recover-census-refusals (stderr bound and recovery completion).

[spacecraft-preview] Closed 2026-12-14: Python command-scope collapse landed and re-verified on 742fc3ced (5 torn_down tests pass: collapse across censuses with 1-byte helper limits, cache/generation, verbose/env once each, flush before REFUSED). Rust classifier remains a separate decision per Design, not this issue.
