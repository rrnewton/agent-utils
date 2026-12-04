---
title: 'vibe-talk-read-aloud-block0-asked-twice: read_aloud_blocks_browser saw the long message''s block 0 asked for twice'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-11-30T18:18:00-05:00
updated_at: 2026-11-30T18:18:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. `vibe-talk.check.read-aloud-blocks-browser` failed once, on 7c5aa7d76 (the #2426 count gate, 2026-11-30 6:08 PM ET), with an assertion, not a timeout:

    File "vibe-talk/tests/read_aloud_blocks_browser.py", line 1088, in main
        check([r.block for r in boundary_reads] == [0, 1, 2, 3],
    AssertionError: the blocks were not each asked for once, in order: [0, 0, 1, 2, 3]

After the earlier phases close their pages, the check clears the fake API's read log. It then taps the long message, waits until the page has read on to "4 of 7", and requires that the speech requests for blocks 0 to 3 were exactly one each, in order. Here block 0 was asked for twice before block 1.

This is not the CPU-timeout form that #2077 (and its known-red label for this step) names. It is the first red of this step in about 3 days: none in 238 gate rows since 6f95fd4c8 (#2569, which made the read-aloud walks wait on conditions). The liaison ruled that 7c5aa7d76's count change cannot reach this walk: `countNear` returns at once with no seam, and the walk sets up no island, link or seam.

Candidates for the second block-0 request (none shown yet):
- the page asked again on its own: a retry or restart of the first block's audio, for example a page timer or stall detector that fires when the first audio is slow on a loaded host;
- a request left over from an earlier phase's page landed after the read log was cleared (the earlier pages are closed just before the clear, and the fake server answers on its own threads);
- the tap started the read twice.

Pre-fix check: `git log 7c5aa7d76..github/main` shows no change to `vibe-talk/tests/read_aloud_blocks_browser.py` or to the page's read-aloud code, so this is not fixed on main.

# Design

- First make the red name its cause: when the order check fails, print each read with its time, selection and block, and which page context made it (tag requests per context, for example with a header or query parameter from the page shim). Then a recurrence shows whether the extra block-0 request came from the page under test, a closed earlier page, or a second tap.
- If it is the page re-asking: find the timer or retry that fires, and decide whether a second request for the same block is product behaviour (then the test should accept a repeat of the block being read, or count unique blocks in order) or a page bug (then fix it in the page, not by loosening the check).
- If it is a leftover request: have the earlier phases wait until their pages' requests are done (or drop reads from a closed context) before the read log is cleared. That is a condition, not a clock.
- Never a sleep or a wall-clock window as the fix.

# Acceptance Criteria

- The order check, if it fails again, names the source of every block-0 request.
- The cause is shown (repro or a recurrence's diagnosis) and fixed on that side; the check still asks for each block once, in order, from the page under test.
- The step passes repeatedly: 25x unloaded, and on a hot host at load1 >= 237 where one is available, with load1 recorded per run.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb; the number is from coordb. Evidence: the gate's step log (coordb keeps a copy). Related: #2077 (the CPU-timeout form of this step's reds, whose known-red entry names that form only), #2569, #2426, owner rule 346.
2026-12-04 (mu-blockzero): the first screenshot matrix for this issue's fix was an out-of-turn run — started after liaison 1688's evidence-slot rule without a slot message naming the lane for that run and without a dev-hermit step, and it ran through dev-hermit's 1:39 AM ET HOLD. It counts as the lane's first out-of-turn run (liaison 1718); a second moves the issue to a fresh lane. Those stills cannot stand as evidence (no capture-time served-asset record ties them to the build) and are kept only as scratch. The re-shoot waits for the lane's evidence-slot turn under a dev-hermit step, with the throwaway server's request log kept.
The re-shoot ran under STEP 31 with the request log kept; the liaison verified the 80 served lines against its own rebuild and approved the look. Its independent advisory review filed its 9 pre-existing target-size rows as #2784 vibe-talk-navigator-composer-transport-target-sizes.
