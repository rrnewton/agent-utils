---
title: 'screenshots-agent-replies-jump-timeout: the screenshot walk sometimes times out walking into state 82-agent-replies-jump'
status: open
priority: 2
assignee: cl-flaketriage
issue_type: bug
labels:
- vibe-talk
- screenshots
- flake-triage
- known-red
created_at: 2026-11-28T20:44:00-05:00
updated_at: 2026-12-01T13:14:00-05:00
---

# Description

The screenshot harness steps (`vibe-talk.shots.screenshots-desks`, and the phones step in the same family) sometimes fail because one state's walk does not complete. The exact failure text is:

    screenshots.py: state '82-agent-replies-jump' was NOT reached: the walk into it did not complete (TimeoutError). Nothing was captured for '82-agent-replies-jump' — an approximate picture under that name would be a false record of what the page does.

- **Seen on:** 2026-11-28 in the full gates of two unrelated heads, df0102ff and 823f73ed, in `vibe-talk.shots.screenshots-desks`. The kept evidence is in gate runs 1795910664364977185-1116be9b and 1795912536338300603-44b6d165.
- **Reruns:** green on both heads.
- **Main control:** #2483's A/B on the same step: head 5 of 5 and main 5 of 5. The failure is not caused by the changes it appeared on.
- **Family:** the same browser-load family as #2175 (screenshots under host contention).

**Signature for the known-red list:** `state '82-agent-replies-jump' was NOT reached: the walk into it did not complete \(TimeoutError\)`. It is matched against the step's failure text, so another failure in the same step is not covered by this entry.

# Design

- Find why the walk into `82-agent-replies-jump` times out under load. The walk waits on something that a busy host delays past the walk's limit, so it should wait on an event or condition with a generous bound, not a fixed time (owner rule 346).
- Until it is fixed, list it as a known-red signature (step plus signature regex, this issue, the main control above, `expires = "2026-12-12"`), so a gate red only on this signature is waived and any other failure in the step is not.

# Acceptance Criteria

- The screenshot walk reaches `82-agent-replies-jump` repeatedly on a host above 75% CPU, in both the desks and the phones profiles that have the state.
- The known-red entry for this signature is removed when the fix lands, or by 2026-12-12 at the latest.

# Notes

Filed 2026-11-28 at the lead coordinator's request (number allocated by the coordinator). It becomes a known-red signature once filed (liaison 1229). Related: #2175 (browser-load family), #2483 (the A/B used as the main control), #2536 (known-red entries by signature).

2026-12-01 (cl-flaketriage): taken under #2655. Kept reds show a 45 s wait_for_function timeout (the harness multiplies a 15 s wait by 3); the red walks ran at normal pace up to this scene. From reading the code (inference): the scene scrolls once to the foot and waits for the jump chip, without the settle and re-scroll that scene 81 does. Next: the instrumented focused walks name the failing wait and the page state, then the wait gets fixed.

2026-12-01 (cl-flaketriage): not reproduced. A probe (two focused desk walks and one full laptop-1280 walk, load1 162 to 168) found the page already at the foot of the list before the walk's one scroll, the channel reads settled, the jump chip shown before and after the scroll and the list unchanged after it; scene 82 was captured each time, and holding the drafts read through the scroll did not hide the chip either. The kept scene-82 reds (2026-11-28 to 11-30) predate the #2655 instrumentation and say only "Timeout 45000ms exceeded", and the scene has three such waits (root present, chip shown, root landed after the chip click), so the failing one is not known. Coordinator's decision: this issue stays open until the first instrumented scene-82 red names the wait and the page state; no defensive change without a named cause. The fix then follows test-first, with the shared channel-read settle from #2540.
