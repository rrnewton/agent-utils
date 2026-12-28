---
title: 'census-exit-wait-budget: the census exit wait counts reading /proc against its two seconds'
status: closed
priority: 1
issue_type: bug
assignee: mu-coord
labels:
- wrkslots
created_at: 2026-12-28T23:43:08+00:00
updated_at: 2026-12-28T23:43:08+00:00
---

# Description

[galaxy-preview] The Eden chain's gate came back 82 of 84, and the refusal that wasn't a declaration gap said the quiet part out loud: "process 471740 is still exiting (PF_EXITING, its memory already released) after a 0 ms wait (this census waits 2000 ms in all for exiting processes)". Nobody had waited two seconds for anything. Both editions took one deadline from the first exiting process a census met, so the scan itself spent the wait, and a snapshot on a loaded host — many listings of a large `/proc`, each generation read whole — routinely takes far longer than two seconds. Any ordinary exit met after that got one more stat read and refused the removal, which makes the wait least available exactly on the hosts that need it.

The refusal's own wording was the design, so this change makes the code match it rather than inventing a new rule. `ExitWait` and `_CensusExitWait` now keep a budget of waiting: each wait deducts what it actually spent, and the reading between two exiting processes deducts nothing. The bound #1174 rust-remove-census-root-maps wanted hasn't moved, since a pass still waits at most two seconds in all and ten processes stuck in `do_exit` still cost one wait and then refuse. A process stuck in `do_exit` also still refuses, because it may hold the descriptors its unreadable entry hid, and a process met once the budget is genuinely spent gets the same one stat read it got before. What changes is only who's charged for the scan.

Two limits stay named. Enough slow exits in one pass can still spend the whole budget on waiting that succeeded, and a later one then refuses with a short wait named in the message; that's the accepted price of bounding the hold, and it now takes two seconds of real waiting to reach rather than two seconds of a busy host. The census also still waits where it meets each process instead of deferring every exiting one to the end of the pass, where they'd finish concurrently while the scan went on; that redesign would touch every caller in both editions, and it wants its own issue if the budget proves tight in practice.

The same commit declares `py/wrkslots/tests/test_handoff_write_rust.py` in `scripts/ci_plan.py`, which was the gate's other red and which the exact base fails identically. #3491 handoff-filesystem-boundary added a case that builds a tmpfs inside an unprivileged mount namespace after #3460 hosted-runner-userns had built the inventory, so nobody said which kind of namespace user the file is. It skips when the probe fails, so it belongs in the allowances with that reason, and it doesn't earn a label: a job that relaxes its runner will simply run the case where it used to skip.

Closed by the commit that carries this file, which stands on top of the Eden chain it was found in. The new cases in both editions meet an exiting process, put a scan longer than the whole wait between it and the next one, and require the second to get its rechecks; both failed on the code before the change. No live census was timed against a deliberately loaded host, since the fake clock and the sleep say the same thing without racing one.
