---
title: 'agentctl-revive-old-generation-pane-not-found: a previous-boot herdr entry without a pane blocks revive and retire'
status: open
priority: 1
issue_type: bug
assignee: mu-bootrecovery
created_at: 2026-12-01T08:20:08-05:00
updated_at: 2026-12-01T08:20:08-05:00
---

# Description

[watermelon-full-preview] After the 2026-12-01 reboot, a second registry sharing the host had 35 herdr agent entries restored without panes: `herdr agent list` shows agent_status "unknown", interactive_ready true, revision 0, state_change_seq 0, while `herdr pane process-info` answers `pane_not_found` and `agentctl doctor` reports pane-missing. Every recovery path dead-ends: `revive NAME --startup-timeout 300` fails `pane_not_found` on the old pane (a dry-run restore refuses 15 lanes the same way); `stop --expected-token` cannot prove a supported idle shell generation from the missing pane; `stop --retire-dead-native` refuses with "the recorded Herdr agent still exists" because it checks herdr's entry rather than the pane; `start NEW --resume` correctly refuses (the session is already registered). The tree already contains #1944 agentctl-revive-missing-pane-dead-proof, and records in the terminal-mismatch plus harness-exited class retire fine — this entry-without-a-pane class is the gap. Two of that registry's four review seats are down behind it.

# Design

One shared proof, built on #1944 agentctl-revive-missing-pane-dead-proof and used by both `revive` and `--retire-dead-native`: a recorded herdr agent entry counts as GONE only when all hold — pane process-info answers specifically `pane_not_found`; the record's boot/generation differs from the current boot; the entry's revision is 0; the entry's state_change_seq is 0. GONE is proof of death for revive's old generation and stops blocking `--retire-dead-native`. A same-boot missing pane keeps refusing with the remedy named (#1944's rule). Any other process-info error, a missing boot stamp, or an unparseable entry fails closed. A pane that exists is never signalled, closed or typed into by this proof.

# Acceptance Criteria

- Fake herdr, previous-boot entry (`pane_not_found`, revision 0, state_change_seq 0, old boot): `--retire-dead-native` succeeds and revive accepts the old generation as dead; both red before the fix.
- Same-boot `pane_not_found`: both paths refuse and the refusal names the remedy.
- Pane present (process-info succeeds): never counted gone; retire refuses as today and the pane is untouched.
- Revision or state_change_seq above 0 with `pane_not_found`: not gone, both paths refuse.
- The exact operator command for the affected registry is stated in the landing report; this lane never acts on that registry's records itself.

# Notes

Upstream observation (not ours to fix): after the reboot the terminal multiplexer restored agent entries whose panes do not exist. Workaround until this lands: `stop --retire-dead-native` plus `start --resume` where the record class allows it.
