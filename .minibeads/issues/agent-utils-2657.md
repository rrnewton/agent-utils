---
title: 'vibe-talk-startup-probe-crashloop-burns-owner-quota: probe failure must degrade in-process, never exit-loop'
status: open
priority: 1
issue_type: bug
assignee: mu-probebackoff
created_at: 2026-12-01T08:45:00-05:00
updated_at: 2026-12-01T08:45:00-05:00
---

# Description

[watermelon-full-preview] On 2026-12-01, after the reboots, vibe-talk's Slack shim identified as a bot account instead of the configured owner. The startup channel probe failed (channel_not_found, later internal_error) and the app exited; systemd restarted it every ~5.5-6.3 s for ~3.5 h (08:42:55Z-12:12:16Z, NRestarts 1975), each start making Slack reads and spending the owner's quota. The runtime resilience drop-in (Restart=always, RestartSteps=6, RestartMaxDelaySec=5min, StartLimitIntervalSec=0) did not slow it down: scratch-unit repros on this host's systemd 262.1 show stepped backoff working with the live unit's exact effective config (delays 5.1, 9.9, 19.6 s), while the live unit's cadence never rose above RestartSec, so its restart counter never advanced and a counter-based brake cannot be trusted as the only brake. The same failure mode burned quota in October (probe FAILED lines at the same cadence), so this is a recurring shape, not a one-off.

# Design

Three layers, in order of importance. (1) In-app: a failed startup probe no longer stops the server. The probe task keeps the server up in a Degraded phase and re-probes with exponential backoff (jittered, capped; base and cap are named constants with TUNING_BANDS-style documentation), /healthz and /readyz report the degraded state with the current diagnosis headline and remedy, and background work waiting for readiness keeps waiting. The process exits only for configuration errors before bind and for explicit shutdown. (2) Identity: the post path refuses to POST when the provider's identified account is known and is not the configured owner (per-provider owner_user_id); reads continue, and the page/API and /healthz carry the same reason text from one source. An unknown identity or a missing owner configuration keeps the previous behaviour; only a positive mismatch refuses. (3) Unit recipe for the durable drop-in source (applied by the coordinator, never by this lane): RestartSec=30s with RestartSteps=6 and RestartMaxDelaySec=5min kept (liaison 1430: approved; the drop-in source is edited and waits for the coordinator's reload, so the change is not in effect yet). The stronger brake, StartLimitIntervalSec=10min plus StartLimitBurst=6 in [Unit], is NOT approved for now: a unit that enters failed and stays down trades a quota burn for a reading outage. Revisit it only once the in-app Degraded/backoff below has landed, paired with a liaison alert the moment the unit enters failed (the #2658 shepherd-vibe-talk-identity-alert path) and ideally an automatic reset-failed after a long wait. Open question, kept open deliberately: why did the live unit's restart counter never advance while every scratch unit with its exact effective config stepped? The real bug gets named before any systemd-side brake is relied on; a read-only way to pin it down is welcome but has not been found (journal access for that window is not available to this lane).

Tests use fake providers and tokio time control (event/condition waits only, no sleeps for synchronization): a definite probe failure enters Degraded and recovers to Passed on re-probe without the process exiting; backoff grows and caps; a mismatched identity refuses posts while reads still serve; a matched owner posts; the API/health payloads carry the reason.

# Acceptance Criteria

- With a fake provider whose channels fail definitely, the server stays up in Degraded, /healthz and /readyz name the diagnosis and remedy, re-probes back off exponentially to the cap, and a later readable round flips the phase to Passed with no process exit in between.
- The process still exits before bind on configuration errors and exits on explicit shutdown; rate-limit patience behaviour from #718 is unchanged.
- With an identified account that is not the configured owner, every post through the router is refused with a reason naming both accounts, reads are unaffected, and /healthz plus the page/API show that same reason text; with no identified account yet or no configured owner, posting behaves as before.
- The #2657 issue records the approved unit change (RestartSec=30s) and the deferred StartLimit question; host config itself is changed only by the coordinator.

# Notes

Fast-track liaison 1406/1408, 2026-12-01. Scratch systemd evidence lives with the lane (transient and file units only; the live unit was never restarted, reconfigured or probed, and no requests were made to its ports). #2658 shepherd-vibe-talk-identity-alert is the post-boot companion: the same identity mismatch should reach a human at once, not after 4 h.
