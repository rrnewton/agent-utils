---
title: 'boot-recovery-agent-and-receipt: one receipt per boot, complete before any judge can run'
status: open
priority: 2
issue_type: feature
assignee: mu-bootrecovery
created_at: 2026-12-01T08:20:08-05:00
updated_at: 2026-12-01T08:20:08-05:00
---

# Description

[watermelon-full-preview] After any reboot there should be (a) a recovery agent per registry reporting what happened, what is running and what was lost, and (b) ONE receipt per boot, from the boot restore plus that agent: every service started, who relaunched each lane, each lane's outcome and the reason for each failure. On 2026-12-01 the watch-only shepherd did come up, but its judge could not start without the user certificate, so the verdict stayed UNKNOWN and its message to the coordinator was quarantined by the crash-loop bug in #2668 headless-wrapper-quarantines-inputs-on-crash-restart. The recovery path must therefore work before the certificate is back: no LLM harness can start without it, but the queue needs no certificate.

# Design

The boot restore writes the receipt itself, deterministically, with no LLM: `<registry>/restore/receipts/<boot_id>.json` plus a rendered `<boot_id>.txt`, in their own subdirectory, mode 0600 like the restore reports; the restore report links to its receipt. It is updated atomically as lanes settle, and an interrupted restore (unit start timeout) leaves it incomplete for the retry to resume — never a second receipt for one boot. Every revive/start path stamps who relaunched the lane (unit restart, boot restore, hand, turnover); where no stamp exists the receipt says "unknown", never a guess. Per lane the receipt also records the runs, units and scopes in flight that died with the outage, by unit name, and that lane's count of inputs quarantined or stranded (including queue items set aside when restarted records were archived — one registry lost 7 that way that morning). Per lead it records the lane unit's restart count and its harness exit count, from unit and wrapper evidence, so "who relaunched it" is never inferred. The receipt carries a certificate-state timeline for the boot: missing from when to when, and which identity the certificate carried (agent vs user cert), from the restore's certificate precheck and the cert-link watch.

The shepherd keeps two phases. Phase 1 (deterministic, no LLM) gathers facts, completes the receipt, posts the one-line verdict and the per-lead messages of #2669 boot-receipt-message-per-revived-lead through `agentctl send --queue-only`, saying "judge pending: no user cert" while the certificate is missing. Phase 2 runs the LLM judge (the recovery agent, one per registry, on that registry's configured launch profile) only once the certificate is present: the watch is event-driven on certificate-link changes (inotify on the x509 directory plus a slow poll fallback) for up to 24 hours, then the receipt notes "judge skipped: no user cert in 24 h" and stays complete without it. The judge appends its verdict to the same receipt; it never rewrites phase 1 facts.

A second registry sharing the host is read-only from this code's point of view: its own restore run (same binary, its own unit) writes its receipts and messages; the recovery agent assigned to it only reads and reports to its designated recipient.

# Acceptance Criteria

- With the user certificate absent, a boot still produces a complete receipt (services, per-lane outcomes and failure reasons, relauncher per lane or "unknown") and the one-line verdict is queued; nothing in phase 1 starts an LLM harness.
- When the certificate appears within 24 hours, the judge appends exactly one verdict to the same receipt file; after 24 hours the receipt records the skip and stays complete.
- An interrupted restore plus its retry produce one receipt per boot id, not two; receipt files are mode 0600 in their own subdirectory and the restore report names its receipt.
- The receipt names, per lane, the units/scopes that died mid-flight by unit name and the quarantined-plus-stranded input count (set-asides from archived records included); per lead it carries unit restart and harness exit counts; and it carries the certificate timeline with identity transitions. All counts come from unit, queue or record evidence, never from inference.
- Against a second registry the recovery agent performs no writes at all (read-only facts in, one report out to the designated recipient).

# Notes

Builds on the restore report and the watch-only shepherd. The per-lead message and the lead definition live in #2669 boot-receipt-message-per-revived-lead; non-lossy queueing for both depends on #2668 headless-wrapper-quarantines-inputs-on-crash-restart landing 1.
