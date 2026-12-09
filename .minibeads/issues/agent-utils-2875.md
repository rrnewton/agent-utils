---
title: 'agentctl-misroute-quarantine-busy-target: a busy or scrolled target is quarantined as a probable misroute with no resend decision'
status: open
priority: 0
issue_type: bug
labels:
- agentctl
created_at: 2026-12-06T12:00:00-08:00
updated_at: 2026-12-08T19:30:00-08:00
---

# Description

The delivery read-back quarantines prompts as PROBABLE MISROUTE when the target pane
is busy or scrolled and the prompt cannot be attributed from the screen, and the
quarantine tells the sender only "It may have been delivered: read the target pane
before resending" — so the sender cannot decide whether to resend, and a blind resend
duplicates a delivered prompt while a withheld resend loses an undelivered one.
Reported 2026-12-06 by another team sharing a host: three watcher misroute notices in
one evening, including a message to a working lane quarantined with "target does not
show it, other panes {…absent…, one uncertain…}; quarantined without a note". The
target status in the same report lists that entry first among 31 failures, every one
labelled "may not have reached you".

The verdict is `WorkspaceClient::read_back` (`rs/agentctl/src/subagents.rs`). After the
the fixes for #704 misroute-shared-text and #1427
agentctl-misroute-false-positive, its deciding branch still reads: if any peer pane is not `absent`,
quarantine as a probable misroute ("cannot be attributed"). A peer is `uncertain` when
it merely showed matching text before the send and shows no more now — near-zero
evidence about this paste — yet one uncertain peer among hundreds of absent ones
triggers the quarantine when target evidence is missing. Target evidence is itself
narrow for a busy pane: a receipt counts only if it printed or was queued-and-settled;
screen evidence needs the prompt's head/middle/tail fingerprint to newly show inside a
400-line (or visible-rows-only) scrollback window; a collapsed paste counts only as
exactly one new placeholder with the exact expected line count. The wait for that
evidence ends on caller cancellation as well as on the screen settling, and a busy
pane's screen keeps changing, so watcher drains (30 s deadline) decide busy targets
by cancellation. The harness transcript, which can prove a busy target took the
prompt, is consulted before filing for every failure class except probable misroutes,
where it is explicitly skipped. A peer pane that disappears between the pre-send
snapshot and the verdict also fails the verdict as unproven and quarantines.

The record then decides nothing: the filing stores `probable_misroute: true` and free
text, with no structured field for whether the text reached the target pane, another
pane, or neither. The watcher notice (substring-selected on "cannot be attributed")
goes to the coordinator, the chat alarm tells the owner the same words, and an
agent-to-agent sender receives neither. The failed-entry label is binary by substring
("may have arrived" only for composer-evidence errors), so proven-elsewhere and
delivered-but-unseen cases alike read "may not have reached you". One label covers
three facts — proven in another pane, unproven anywhere, and in fact delivered to the
target — and the resend decision is left to a human eyeballing a pane.

Related: #704 misroute-shared-text and #1427 agentctl-misroute-false-positive (both
closed; their branches are intact on main — this is the residual their acceptance
criteria did not cover: a busy target that never renders the fingerprint in-window).
#1596 readback-composer-raw-clients fixes the opposite verdict error at the same site
(staged composer text counted as delivery; plain clients without read-back) and must
be designed with this change. #2874 agentctl-send-pending-no-recipient covers the
sender-notice and definite-state side.

# Design

- Split the verdict into structured attribution: `reached_target: proven | proven_not
  | unproven`, `reached_other: Option<pane>`, and the evidence list (receipt class,
  fingerprint, placeholder, transcript, fresh peers). `ProbableMisroute` is reserved
  for positive wrong-pane evidence (a peer newly showing the prompt, or the recipient
  changing after the write). Uncertain peers never create a misroute verdict.
  Target-missing with no fresh peer is a distinct `delivery_unproven` filing.
- Decide on events, not on the read-back clock: the in-target wait ends when the
  fingerprint or placeholder appears, a transcript entry for the prompt appears, the
  screen settles, the target turn reaches a boundary at which a queued prompt draws,
  or the caller cancels (cancellation yields unproven, never misroute). The transcript
  proof is consulted for every post-typing failure, probable misroutes included, and
  inside the verdict before any unproven filing.
- Prove busy-target queueing directly: a prompt staged and taken into the running
  turn's queue (receipt plus the harness queue-region evidence) is proven without the
  fingerprint, and a scrolled target is read through scrollback plus transcript.
  Staged composer text alone is never proof (the Gap 1 direction of #1596
  readback-composer-raw-clients): proof requires
  the submission step's evidence.
- Peer verification degrades to evidence: a vanished peer counts `absent` (as at
  snapshot time); an unreadable peer can only downgrade proven to unproven, never
  create a misroute. Countermand stays opt-in and unchanged.
- Every notice and listing (watcher, owner alarm, sender notice per #2874 agentctl-send-pending-no-recipient, status
  failed entries, recipient digest) carries `reached_target` and a `resend` decision
  from the structured record: proven-not → safe to resend (same-id command given);
  other pane → do not resend blind, with the countermand outcome stated; unproven →
  the tool's transcript re-check result and the same-id resend path that re-checks
  before re-queueing. An unproven record later proven delivered by transcript is
  reclassified delivered and its sender told. No notice asks a human to read a pane
  as the decision procedure.

Reader skew: the structured attribution fields ride the queue item's permissive
extra fields and the existing `failed/` phase and sidecar shape, so older builds on
both registries (pinned snapshots, the shared installed agentctl, the Python
edition) parse new filings, list them, and never retype them; no new
`delivery_state` variant is written, and unproven items awaiting a generation
decision sit in the `held/` lane no older enumeration types (see #2874
agentctl-send-pending-no-recipient). A
new-format filing read through an old-shape reader fixture is listed and never
retyped, and an old-format filing is read by new code with its verdict derived
from the recorded error.

Tests use scripted pane screens and transcripts, counted in reads and events, never
wall-clock budgets, and pass under CPU load. Both editions share the verdict; the
cross/differential shard covers it. Agentctl core is touched, so the change gates
with a full validate before landing.

# Acceptance Criteria

- Busy target, prompt queued behind the turn with queue-region evidence but no
  fingerprint in window, one uncertain peer: delivered, no quarantine, no resend
  invited.
- Busy target, no screen evidence but a transcript entry for the prompt: delivered
  (transcript), including when the screen verdict would have been probable misroute.
- No target evidence and no fresh peer (uncertain/absent only): filed
  `delivery_unproven`, never labelled misroute; the sender is told the re-check
  result and the same-id resend decision.
- Exactly one fresh peer and no target evidence: probable misroute naming that pane;
  countermand behaviour unchanged (opt-in). Typed-in-target evidence still outweighs
  any peers (the pin of #704 misroute-shared-text); fingerprint outside tool
  output still outweighs uncertain peers (the pin of #1427
  agentctl-misroute-false-positive); words only in target tool output still do not outweigh a fresh
  peer.
- A peer pane that vanishes after submission counts absent; delivery is decided by
  target evidence alone.
- A target whose screen keeps changing and then shows the fingerprint is attributed
  by the showing event; the test counts reads, not milliseconds, and passes under
  load.
- Staged composer text without submission evidence is never delivered (pins the Gap 1 direction of #1596
  readback-composer-raw-clients) in both editions.
- Watcher, owner-alarm, sender, status, and digest texts state `reached_target` and
  the resend decision; none says "read the target pane before resending" as the
  decision procedure, and no proven-not-delivered case loses its resend guidance.

# Notes

Filed from a read-only diagnosis on main (2026-12-06) of redacted evidence copies
supplied by the reporting team; that team's registry, panes, and configs were not
read, and no agent, host, or person is named here. Sequencing with #1596 readback-composer-raw-clients: build the
composer-exclusion rule into this verdict split (proof never from staged text), and
close Gap 1 of #1596 readback-composer-raw-clients by reference only if a test in this change proves it (the
composer-only staging acceptance test above is that test); Gap 2 of #1596 readback-composer-raw-clients (plain
clients) stays that issue's.
See #2874 agentctl-send-pending-no-recipient for the recipient-recording and sender-notice machinery this issue's
notices ride on.

## Resolution Notes (fix round, 2026-12-08)

- The transcript proof runs inside every post-typing verdict,
  probable-misroute filings included, before any filing is made.
- Peer evidence degrades only downward: a pane-not-found peer
  counts absent; an unreadable peer may downgrade a weak sighting
  to unproven, never create a misroute, and never override receipt
  or typed-in-target proof (typed proof is judged first).
- Misroute filings record `reached_other` (the pane that newly
  showed the prompt) additively beside the three-state
  `reached_target` verdict of #2874
  agentctl-send-pending-no-recipient.
- Legacy verdicts read conservatively (G1): a legacy
  `reached_pane: "yes"` is proven, but a legacy `"no"` without
  `reached_target` reads unproven, because the binary writers
  collapsed unproven into `no`. A recheck on a legacy record may
  prove arrival (transcript proof reclassifies it delivered) but
  never non-arrival from absence; positive wrong-pane evidence
  (a peer newly showing the prompt) still decides.
- Every notice decides the resend from the recorded verdict
  (G3): proven-not resends, proven never does, and unproven or
  pre-verdict filings — the uncertain quarantine and the
  out-of-attempts filing included, whose filings now record
  reach (undeliverable text is proven-not; out of attempts takes
  its stamps' verdict, else unproven) — take the same-id
  recheck. No notice (watcher, sender, owner alarm) instructs
  reading a pane as the decision procedure.
- The Python transcript proof reads the scrollback tail when the
  prompt has scrolled past the visible screen (G4), so a prompt
  taken into a turn with more than a screen of output still
  proves arrival and reclassifies, as the Rust harness-transcript
  proof does.
- Differential parity (2026-12-08): the screen transcript-region
  proof is part of the definite-state proof in both editions,
  baseline-aware. The Rust post-typing verdict reads the screen
  transcript region beside the harness transcript file, so a
  prompt submitted before a transport loss proves taken from the
  screen in both editions; the pre-typing `transcript_baseline`
  counts keep an earlier send's identical text from vouching for
  a cut repeat delivery, and the proven-not verdict requires the
  settled second look in both editions. Copies count only where
  typed input lands, and the pane-level screen proof never
  overrides a probable-misroute or recipient-changed verdict. The differential's
  transport-lost-after-write expectation is delivered (rc 0):
  the fixture did submit the prompt, so delivered is the
  truthful definite state, and its checks pin the delivered
  outcome and the processed artifacts instead of a failed
  filing.
- Gate-round clarification (2026-12-08): the agentctl
  differential's handoff ambiguous case is the same
  transport-lost-after-write shape (the fixture submits, then the
  transport drops; the recipient never changed), so it expects
  delivered in both editions, with the prompt retained in
  `processed/` and never replayed. Screen-proof inadmissibility
  on recipient-changed verdicts stands as implemented in both
  editions: pane-level screen evidence never proves delivery
  once the recipient changed, and only program-level evidence
  (the harness transcript) rescues such a filing.
