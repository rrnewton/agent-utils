---
title: 'walk-boot-signin-stall: page boot and sign-in under heavy load stall the walks (rule 346)'
status: closed
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- hot-host
created_at: 2026-11-29T12:30:00-05:00
updated_at: 2026-11-30T01:24:00-05:00
---

# Description

Rule 346: a gating check passes on a host above 75% CPU and waits on events or conditions, not clocks. Two browser walks have stalled at page boot or sign-in under heavy load, before testing anything:

- The sign-in setup times out. `vibe-talk/tests/read_start_follow_browser.py`'s `sign_in` waits for the channel's last row with `page.wait_for_selector(..., timeout=follow.STATE_S * 1000)`. That is a fixed 30 s, under the walks' 120 s hang backstop (`browser_waits.HANG_BACKSTOP_MS`). On 2026-11-29 it timed out before any read in focused runs at CPUQuota 10%: once on main's page (load1 218-225) and once on another tree's (load1 261-247).
- The page boot stalls. In `#2545`'s owner gate (run f9a3f85c, 2026-11-29, 9:09 AM ET, three gates running), vibe-talk.check.desktop-layout-browser's two-column run (ColumnsApi, desk-1920) never showed the sign-in field `#api-token` in 120 s. The step used 17.8 s of CPU in 133 s and started no test: it was waiting, not starved.
- The stall did not reproduce in 21 runs of that two-column walk (10 on each of two trees at CPUQuota 25%, plus one unloaded). In every run the page HTML and script were served, there were no page errors, and the sign-in field showed within 5.1 s. A solo rerun of the step passed.

# Design

- Walks wait on events with generous backstops, not short clocks. The page is ready, the sign-in has rendered, the channel's rows are drawn: each is a condition, under the hang backstop. A setup step uses no fixed timeout shorter than `HANG_BACKSTOP_MS`.
- Find why boot stalls under load: what the page is waiting on when the sign-in never renders (a fetch, the fake server's thread, a font, a worker). On a stall, a walk should report the fake server's request log and the page's events (document and script responses, domcontentloaded, load, page errors), not only a timeout.

# Acceptance Criteria

- No walk's setup (boot, sign-in, first rows) waits on a fixed clock shorter than the hang backstop; each waits on its condition.
- read_start_follow and desktop_layout pass N of N at CPUQuota 10% (load1 at least 237, recorded) with no setup timeout.
- The boot stall is either reproduced with its request log and named, or bounded with that evidence.

# Notes

Filed by cl-flaketriage at coordb's request, 2026-11-29. Owner: cl-flaketriage or mu-typingstays when free; unassigned for now.

A probe that runs a walk unchanged and adds the fake server's request log and the page's events, as they happen, was used for `#2545`'s two-column runs. It is a starting point for the report wanted above.

Related: `#2545`, `#2564`, `#2175` (the browser-load family), rule 346.

The boot, found on 2026-11-29 while chasing the stall. The page script is a classic script at the end of the body, and its boot is synchronous: main.js ends by running every start act in a plain loop. With no token stored, the act that shows the sign-in screen runs during that first run, before the page's load event. A page still blank after load therefore never finished its boot: the script failed to load, or a start act threw and skipped every act after it, the sign-in screen's included. The walks' setup threw away the evidence (page errors collected but checked only after a walk), so the gate could not name it.

The guard, the liaison's review 1284 (an owner fast track, done before the setup helper):
- application.start() runs each start act guarded and hands the failures, once, to the page;
- the page makes sure a screen is up, says once in its existing in-flow error panel "Couldn't start <part>; the rest of the page works.", and logs each failure with its stack to the console.

Follow-up, not in this change: the console is the only client log the failures reach. Reporting them to the server's log would need a new report kind on the freeze report route (a server and contract change), raised again if the owner or the liaison wants it.

Landed, 2026-11-29:
- The start-act guard (the liaison's 1284 and 1286) landed as dbad6fad and is live since 3:24:41 PM ET, with a clean 15-minute watch. It has a boot guard walk and a dag step.
- The setup helper landed as bd0e6869, test only:
  - browser_waits.SetupWatch and sign_in, adopted in read_start_follow and desktop_layout;
  - a setup watch walk and a dag step.
  - A stalled setup now names the failed script request or the page error.
  - Both walks passed 5 of 5 at CPUQuota 10% (load1 173-292) with no setup timeout.
Still open: the short setup clocks in the other 61 test files of the inventory, adopted in their own commits (never mu-typingstays's walk files).


## The remaining setup clocks, 2026-11-29 evening (cl-flaketriage)

The rest of the walks' setup moves to conditions under the hang backstop, setup waits only, in four gates of about 34 files each. The inventory finds setup waits by what they wait for (the sign-in field, the Welcome and main screens, the view switch, FIRST_ROW, the documents list) and by where they are (right after a page load). Matching function names undercounted them.
- The 3 s "is the Welcome shown?" probe, swallowed on a timeout, is replaced by `browser_waits.pass_welcome`. It races the two real outcomes (the Welcome or the main screen) under the backstop, so a load with no Welcome never sits. `sign_in`, `enter_main` (the token already kept) and `sign_in_if_asked` all use it.
- Each batch has a before/after table: rc, wall time and setup time per walk, at CPUQuota 25% and unloaded. Setup time runs from a page's first load to its first scene action.

Excluded, with why:
- Walks other lanes are working on, or that sit in unlanded branches.
- `autoscroll_follow_browser.py`: red on a clean base, at row 509 "resolved to hidden". It is not a gate step (read_start_follow imports it only for its fixture), so it is left for a separate fix.

Listed rather than stretched: the 5 s view-switch probes inside retry loops.

## Resolution

Fixed for every walk outside the exclusions below. Each walk's setup (boot, sign-in, the first rows, the walk's own server start, the fixture it seeds) now waits on its condition under the hang backstop, never on a short clock. Setup waits only: no assertion, in-test wait or scene changed.

Landed, in order:
- the start-act guard dbad6fad (live), the setup helper bd0e6869 (`browser_waits.SetupWatch`, `sign_in`), R10 eeb061fd;
- gate 1: 85b04cf5e (a), 613e52532 (b);
- gate 2: 4ab0643a5 (c), 70ccb4b94 (d);
- gate 3: 6f95fd4c8 (e), 31437769b (f), ec982f480 (the walks' server start), 1b49d6e0f (readerbar_overlap);
- gate 4: 6d78fef6e (g), a84884992 (h), fe518dac3 (i, the last misses);
- gate 5: 22c0bb4bf (the fixture-readiness loops).
Every gate was green: 250 steps, none failed, incomplete or known-red.

What changed:
- `browser_waits.pass_welcome` replaces the copied 3 s "is the Welcome shown?" probe that was swallowed on a timeout. It races the two real outcomes (the Welcome or the main screen) under the backstop, so a load without a Welcome never sits, and a late Welcome is still met. `sign_in`, `enter_main` (the token already kept) and `sign_in_if_asked` all use it. `sign_in_if_asked` replaces two `is_visible()`/offsetParent checks of the sign-in field made right after a load, which a slow boot answers "no" before the field is drawn.
- `browser_waits.wait_for_server` replaces 30 fixed server-start loops, which never looked at the process and sent its output to /dev/null. It fails at once with the exit code and the log's tail (now kept in the walk's temp dir) if the server exits first. Ports: every one of these walks already asked the OS (bind 127.0.0.1:0, read and release). The log now names an "Address already in use" race if one ever happens.
- `browser_waits.wait_for_fixture` replaces the 30 s loops waiting for the server to register seeded documents (documents walks, page_update_reload, github_helper). It fails at once, quoting the log, if the server died.
- readerbar_overlap no longer picks Channel from a cards row that hides 600 ms after the press. A/B at CPUQuota 25%: main's walk 3/5, the fix 5/5.
- Every batch has a before/after table (rc, wall time, and setup time from a page's first goto to its first scene action) at CPUQuota 25% and unloaded. Setup did not grow beyond load differences. Where one phase ran at higher load, an alternating A/B at equal load showed the same setup.

The acceptance criteria:
- No walk's setup waits on a fixed clock shorter than the backstop, outside the exclusions. The final inventory finds setup waits by what they wait for and where, over every walk, and counts 0 such clocks. It still flags 64 waits, each classified:
  - 11 are 5 s view-switch probes inside retry loops (listed, not stretched): cmd_d, discuss, discuss_link, discuss_new_summary, discuss_readjump, discuss_split, discuss_strike_live, discuss_uncovered, documents_read, slack_origin, summary_link.
  - 53 are scene steps or the walk's own assertion: firstrun's and pairing_link's Welcome (their subject), the documents walks' counts after a filter or star and their landing checks, keyboard's view_keys, the reaction strips, linked_expand's opening, and so on.
- read_start_follow and desktop_layout passed 5 of 5 at CPUQuota 10% with no setup timeout. load1 ranged 173-292 across those runs, so not every run was above 237; the quota provided the starvation.
- The boot stall did not reproduce in 21 runs. It is bounded: a stalled setup now names the page's state, a failed script request or a page error (SetupWatch), and the start-act guard names an act that throws.

Excluded, each with the owner that converts it when its work lands:
- search_typing_stays, search_clear_stays, bookmark: mu-typingstays (`#2463`).
- search_hits_islands: cl-loading (`#2548`; still unlanded in two of its worktrees).
- far_jump: the farjump worktree (uncommitted work).
- inline_reply, quote_still, read_pause_reply, reply_continuity: the dockcap worktree (unlanded commits).
- archive_single_row, scroll_layout, thread_reader_resume: mu-clientperf (unlanded commits).
- offline_cache: the optionc worktree (unlanded commits).
- search_typing_fast: the reveal worktree (an unlanded commit).
- colour_themes, theme_editor: the darkbg/darkbg2 worktrees (unlanded).
- short_refs: mu-shortref (`#2579`).
- stale_live_read: mu-stalewords (`#2582`).
- autoscroll_follow: `#2585` (red on a clean base at row 509, and not a gate step).
A follow-up pass under this issue covers any of these whose owner lands without converting it.

Out of scope:
- send_flash, the quarantined disabled-optin step (`#2077`). It is red before and after this work alike.
- server_hits' "fetching pill or Discuss pane not drawn", pre-existing at the same rate on main: `#2587`.
- documents_read's 20 s wait for the server voice to be asked, a scene step.
