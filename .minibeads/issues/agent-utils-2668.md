---
title: 'headless-wrapper-quarantines-inputs-on-crash-restart: a harness that never started a turn still consumes its queued inputs'
status: open
priority: 1
issue_type: bug
assignee: mu-bootrecovery
created_at: 2026-12-01T08:20:08-05:00
updated_at: 2026-12-01T08:20:08-05:00
---

# Description

[watermelon-full-preview] After the 2026-12-01 double reboot the user certificate was missing for hours, and both headless coordinators crash-looped: the harness exited 1 before starting any turn. On every restart the headless wrapper's recovery moved each queued input it had written to `failed/` as `possibly_submitted`, never replayed: 98 inputs in one coordinator's queue, 83 in the other's (34 of them real lane, team and watch messages). The harness provably never read them — it never emitted `command_lifecycle queued` and no transcript turn exists for their input ids — yet recovery only proves positive receipt (transcript to `processed/`) and quarantines everything else. Recovery also runs before every harness restart, so a crash loop consumes one more fresh input per attempt. This is lossy transport.

# Design

Two landings. Landing 1 (recovery fix): before quarantining, return an inflight item to its pending lane when it is provably unread — written (`paste_started_at`) but with no `harness_queued_at` and a transcript lookup that proves absent (a new adapter proof, fail-closed by default; per-harness strict scans). Barrier stamps are stripped under the delivery lock, mirroring the interactive never-typed repend. The quarantine sweep runs once per wrapper start; the harness-restart path settles proven and provably-unread items but never quarantines, so a crash loop leaves pending inputs queued. The live acknowledgement-deadline quarantine (harness alive but silent) is unchanged.

Landing 2 (operator surface): `agentctl queue list/show/replay` over one agent's queue. Replay returns a quarantined item to the SAME recipient's pending queue, preserving id and queue order, under the delivery lock; it refuses while a drainer owns the item and refuses by name an item whose harness input id appears in the transcript or `processed/` (never a duplicate delivery). `--dry-run` lists what would replay and changes nothing. Nobody replays a live registry as part of landing this; that stays the coordinator's call.

# Acceptance Criteria

- Fake harness dying before `queued`: the input is repended (never in `failed/`) and delivered exactly once by a healthy generation.
- Input the harness queued, with no transcript turn: quarantined as `possibly_submitted` and visible in the queue listing with its reason (ambiguous proof still fails closed).
- Input with a transcript turn: recovered to `processed/`, never repended or replayed.
- A crash loop of N harness restarts leaves every pending input queued and `failed/` empty for them; a later healthy generation delivers each exactly once.
- `agentctl queue list` shows quarantined items with id, age and reason; `replay --dry-run` is side-effect free; `replay` refuses drainer-owned, transcript-proven and already-processed items by name.
- Tests wait on conditions/events, never on fixed sleeps as synchronization.

# Notes

Landing 1 and landing 2 are separate commits with separate gates. The quarantined-input count feeds the per-lead boot receipt in #2669 boot-receipt-message-per-revived-lead.

Test gap (filed at landing-1 review): no full serve-protocol batch fixture yet. The wrapper test fakes speak the Claude stream-json protocol; a Muse serve batch — combined prompt in the journal, members invisible one by one — is covered indirectly (batch queued/settled guards through an id-blind transcript, plus proof-flag unit tests for serve vs exec) but not end-to-end through a serve fake that writes combined-prompt journal intakes. Add that fixture when the serve fake next changes.

Review follow-ups (not in landing 1): verify in a scratch MUSE_HOME whether a serve journal's record commandId equals the client commandId the wrapper sent; if it does, switch the serve absence proof to the id proof and retire the prompt-only batch restriction. A poison input that crashes its harness after being read is #2682 headless-crash-loop-poison-input-held-lane; the live ack-deadline twin is #2679 headless-ack-deadline-quarantines-never-queued.

Follow-up candidate: in a crash loop, Muse serve batch members are held and then quarantined at the next wrapper start. In the restart settle the wrapper has read the dead harness's stdout to EOF, so 'no Queued or Started for this uuid' is strong proof there; consider accepting that proof for serve in recover(false) and running that settle before the restart-limit exit, so wrapper start never has to judge serve batches. Exposure is small: Muse waits for session open before any input, so a startup crash writes nothing.
