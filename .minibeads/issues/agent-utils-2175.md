---
title: 'vibe-talk-browser-load-known-red'
status: open
priority: 2
issue_type: task
labels:
- vibe-talk
- flaky-test
created_at: 2026-11-24T06:00:00-05:00
updated_at: 2026-12-05T04:33:00-05:00
---

# Description

Several vibe-talk browser steps fail often under host load (browser closed, waits expiring) while passing on quieter runs: the screenshots family, the Discuss family, and the search/read timing family. Each gets a separate entry in validation/known-red.toml under this tracking issue, with a shared 30-day expiry, so gates whose only reds are those steps can be waived at once while the root-cause work proceeds.

Entries (seeded 2026-11-24, all expiring 2026-12-24): vibe-talk.shots.screenshots-desks, vibe-talk.shots.screenshots-phones, vibe-talk.shots.screenshots-wide, vibe-talk.check.discuss-browser, vibe-talk.check.discuss-dock-browser, vibe-talk.check.discuss-strike-live-browser, vibe-talk.check.discuss-readjump-browser, vibe-talk.check.search-unmatched-browser, vibe-talk.check.read-pause-reply-browser, vibe-talk.check.search-typing-fast-browser.

thread-pin-picker is deliberately NOT listed: its frequent red was a real date bug, fixed in #2158, and reds there are real now.

# Acceptance Criteria

- Every interim entry is a separate known-red.toml entry marked #2175 with the shared expiry; an entry drops off when its step is proven fixed or hardened, and the whole set is renewed only under a live tracking issue.

# Notes

Filed by the coordinator from the browser-red plan (mu-clientperf, 2026-11-24); the owning lane refines this file as it works.

## Triage data, 2026-11-26 (cl-flaketriage)

Runs on main (tree = main ecbdb8f1 plus test-only DAG files, the same page and harness), load1 sampled at each run's start and end; a run counts toward a flake/robust verdict only when it stayed under load1 237 (75% of 316 threads), and runs above that are overload data.

- Desk screenshot walk (`run.sh --screenshots --theme dark --profiles desktop,laptop-1280,desk-1000`): 6 of 6 runs under the bar passed with all 126 desk scenes (load1 170-227), scenes 52-elision-word-count and 82-agent-replies-jump included each time. 3 runs at load1 500-629 failed, each at a different early scene (49-failed-send-and-draft, 01-signed-out, 13-jump-to-newest) with the walk's TimeoutError: overload. A run that started at 500 and fell to 271 passed.
- Relayed by the coordinator: on a later #2258 head the desk step run alone died at scene 55-thread-card-header (Page.click 30 s timeout, browser closed) while load1 rose 345 to 457 (another team's builds); the same step passed twice minutes earlier at load1 170-345.
- The early `TargetClosedError ... Future exception` lines appear in passing desk walks too; the failure signature is the `state ... was NOT reached ... (TimeoutError)` line.
- discuss-browser: 5 of 5 runs under the bar passed (load1 178-193, about 22 s each). Its learned-cap OOM NO_RESULTs (18 in lane gate output) are `#2319`. Its other failures in lane gate output: 4 `wait_for_function` timeouts on heads that do not touch the Discuss page (load) and 2 `close/reopen prepared a different key` assertions, not reproduced on main.
- Over the 7 days to 2026-11-26 the screenshots-desks reds fall on 62 heads that change page code (vibe-talk/web, src or the harness) against 34 that do not, and most of those 34 are wholesale browser deaths (9 or more steps red in one gate).

## Scene 82 rate on the #2258 head, 2026-11-26 (cl-signpost3)

Desk screenshot walk on #2258's head (tip) against unmodified main, alternating, a run counted only when load1 stayed under 237 for the whole run (sampled every 5 s):
- Scene 82-agent-replies-jump alone (`run.sh --screenshots --only 82-agent-replies-jump`, desk profiles): tip 5/5, main 5/5 (load1 194-228).
- Full desk walk (the step's own arguments): tip 5/5, main 5/5 (load1 134-214), scene 82 ok in all 10.
- Tip total under the bar: scene 82 passed 13 of 14 walks; the one red (load1 193-233) was the walk's `state '82-agent-replies-jump' was NOT reached ... (TimeoutError)` (a 45 s wait). Main: 10 of 10 here plus cl-flaketriage's 6 of 6 above. The tip's only page change is inside the search's thread-view parking, which scene 82 never reaches (it never opens the search), so this reads as a low-rate scene-82 timeout (about 1 in 14 walks, plus one owner-gate red on the same head), not a regression; which of scene 82's waits expires is not yet known.

## New Discuss failure form, 2026-11-29 (mu-gappress)

A second form of the Discuss cloud-prepare race: `vibe-talk.check.discuss-browser` failing with "the cloud read prepared [], not the Discuss key" — no speech prepare was recorded when the walk counted them. First seen on an owner gate (log kept with that gate's evidence), on a head whose change does not reach Discuss read preparation. A solo rerun of the step on that head passed, and a main control (four runs of the walk against main's page, alternating with the head's page) was green in all four, with the head's page also green in three of four (its one failure the close/reopen prepare-count form above).

Retired with `#2576`'s fix: the known-red signature for this form (vibe-talk.check.discuss-browser, "the cloud read prepared [], not the Discuss key", set to expire 2026-12-13) named the settings sync's stale echo. A recurrence of this form goes red.

## The "cloud read prepared []" form: five occurrences and the cause, 2026-11-29 (cl-flaketriage)

The form occurred 5 times on 2026-11-29, on heads that do not reach Discuss read preparation:
- 12fd3bdd: gate f6b09844, 4:49 AM ET (the first-seen run above).
- 7a130cb2f: owner gate b8b790f8, 2:46 PM ET.
- 4f2225dd: gate f677b232 at 4:50 PM ET, then its solo rerun 7d1fd8fe at 5:04 PM ET.
- Main 5df3fa07: one run of the A/B below, at 5:10 PM ET.

The A/B ran the walk on a local fixture server, alternating 3 runs of each tree, then 1 run of each at CPUQuota 25% (load1 220-247):
- 4f2225dd: 4 of 4 green.
- Main 5df3fa07: 3 of 4 green; its first run failed with this form (load1 238-240).

The cause is `#2576` settings-sync-stale-echo. The walk turns the cloud voice off and on again within one sync pass. When a pass pushes the OFF ("device") in between and its answer is taken after the ON click, the page applies the stale "device" over the newer choice, and the read goes to the device voice with no cloud prepare. It is deterministic on main, failing 3 of 3 with two in-page levers (the pass timer at 100 ms, and the PUT answer held until the local choice moves on). Natural runs failed 0 of 15 (load1 160-182).

The SIGNATURE line above is retired in `#2576`'s change. After that lands, a recurrence of this form must go red: it is then a new bug, not this race.

2026-12-05 sighting (cl-flaketriage, from the frequent-reds triage): head 2641a31f7, gate run 1795890420365766648-a6ba3115 (2026-11-28), step `vibe-talk.shots.screenshots-desks`, exited 31 without reaching state 106-catchup-below-after. Its check "#2230 the row being read kept its top to the pixel" failed: the row being read moved by more than 1 px. The head touched no vibe-talk file and already had c88960418 (#2230's reading-row fix). The log also shows a Playwright TargetClosedError earlier in the walk. It is the only sighting of this state in the 7 days to 2026-12-05; it is recorded here as a single sighting, not a new flake.
