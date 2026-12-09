---
title: 'vibe-talk-restart-reprove-serve-stale: after a restart, reads wait on upstream while the copy re-proves itself, though the persisted copy could answer dated at once'
status: open
priority: 1
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-09T02:00:00Z
updated_at: 2026-12-09T02:00:00Z
---

# Description

Measured in the 12e205b8b8 deploy's live verification (2026-12-09): for roughly ten minutes after the restart, write-scope timeline reads went upstream instead of answering from the persisted copy. Threads-view enters took 22-38 s, a main-view enter took 28 s and another answered 502, and polls returned 502 instantly while the Slack rate-limit bucket was empty. The same reads settled to 4-21 ms cache answers once re-proving finished. A person opening the app right after any deploy or restart meets exactly the #2949 symptom (the page gives up at 20 s) during that window, on every channel, though the copy on disk already holds the answers.

The mechanism: cache serving requires the copy to be proven servable since boot (the in-memory listing proof does not survive a restart), so `held_for` answers nothing until sweeps re-prove coverage; reads then await upstream through the shared Slack budget, competing with the live poller and the re-proving walks themselves for a bucket that empties under that combined load. Read-scope reads go upstream by design (`may_serve` is write-scope); the owner's page is write-scope and still waited.

# Design

Serve the persisted copy at once, dated, while re-proving runs behind: when the store holds a listing for the view but its since-boot proof is still outstanding, answer from it with the dated stale state (stale reason, notice, `as_of`) and let the re-proving read continue behind the answer, publishing by live event as cache-first refresh does today. Re-proving keeps its current walks and claims (one reader per view); only the person's wait changes. A copy too old to date honestly (bounded, as the directory stale cap is) still waits upstream, and refusals the copy may not hide keep today's path.

Overlap check owed before implementation: #2846 serve-off-upstream-first reshapes the same serving decision; vt-server is checking the overlap. This issue is the restart-window slice only: proof outstanding since boot, copy present on disk.

# Acceptance Criteria

- Restart with a warm store and a rate-limited fake upstream: the first enter and poll answers for main, flat, and threads views render dated from the copy in under a second, with the stale pill/notice showing the dated state.
- No poll answers 502 for bucket contention while a servable persisted copy exists.
- When re-proving lands, rows publish by live event and the dated state clears without a manual reload.
- A copy older than the stated bound still waits upstream (the bound is named, dated, and tested).
- Browser stills (phone/desktop, light/dark) show the dated state right after restart and the settled state after re-proving.

# Notes

Filed from the 12e205b8b8 deploy verification (vt-030-deploy-de9921bf). Related: #2949 vibe-talk-channel-add-slow-slack-timeout (the 20 s symptom), #2848 cache-miss-at-once (cold copy, landed in the same tip), #2846 serve-off-upstream-first (overlap check), #2963 vibe-talk-directory-cold-search (the directory's version of the same shape).
