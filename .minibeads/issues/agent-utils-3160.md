---
title: 'delivered-transcript-proof: a delivered receipt says what proved it, and never claims the harness transcript'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
assignee: mu-receipt
created_at: 2026-12-17T15:32:08+00:00
updated_at: 2026-12-17T15:32:08+00:00
---

# Description

[galaxy mu-receipt] Three sends to a Claude Code lane reported `delivered` with exit 0, an empty pending list and no failures, and the recipient then said it had never seen any of them. The recipient was wrong. Its own transcript holds all three prompts exactly, as ordinary typed user turns, each one followed within a second by an API request and then by assistant thinking and tool calls in the same parent chain. Nothing was lost, nothing was queued, and no compaction had anything to do with it. The real defect is that agentctl couldn't say any of that. The receipt for each send answered `delivered` with `"evidence": null` and `"resend": "no: it was delivered"`, because the screen path that confirmed them short-circuits past the harness transcript and then throws its own evidence away. A sender handed a claim like that has nothing to check it against, and the only way to settle this one was to read the recipient's transcript by hand.

What `delivered` proved before this change, in the code at the time:

- A verified submission is screen proof that the prompt left a checked composer. Sometimes the pane printed something that names the prompt, such as the prompt or its numbered paste placeholder above the composer, a queued-message area holding it, or a marker no earlier read showed. Sometimes nothing printed at all, and the receipt rests on the weaker half: a working marker that was already showing, plus a full two-second grace wait whose last read showed a recognisable composer without the prompt (`SubmissionReceipt::printed` and `settled` in `rs/agentctl/src/submission.rs`). Several shortcuts claim the strong half for less, including a tail-region match that stayed gone, a stranded draft whose composer emptied, and a second Enter after which the composer held no draft.
- An unconfirmed submission confirmed by the working wait is weaker still. For a Muse editor that wait reads the screen, so it names the prompt; for everything else it's the pane's lifecycle state alone, which names no prompt at all, and the record still lands in `processed/`.
- The harness transcript was consulted only on the way to a failure (#1882 agentctl-false-failed-deliveries, #2875 agentctl-misroute-quarantine-busy-target). Claude Code, Codex and Muse adapters can all read it, but a successful screen delivery never asked. Worse, the one field a receipt did quote, `transcript_proof`, also carries the screen-region rescue ("pane X shows the prompt above its composer, taken"), so even a non-null evidence string didn't reliably mean the harness recorded anything.

The case study, from the screened send records, the queue's processed records and the recipient's transcript metadata. No prompt bodies were read into the report; the transcript was matched by exact whitespace-collapsed text, the same rule `transcript_took_prompt` uses, and only types and timestamps came out.

| Send | Message id | Queued (ET) | Transcript user turn | Confirmed | Turn after it |
|---|---|---|---|---|---|
| deliver-while-working, supersede key ending 5 | 01797519062117754452-2867096 | 09:51:02.118 | 09:51:03.075 | 09:51:06.377 | 20.2 s, tool use |
| deliver-while-working, supersede key ending 6 | 01797519163218925613-2992789 | 09:52:43.219 | 09:52:44.174 | 09:52:47.482 | 17.5 s, tool use |
| plain send | 01797520094067147701-120073 | 10:08:14.067 | 10:08:15.013 | 10:08:18.341 | 30.4 s, tool use |

Each processed record says `delivery_state: processed`, `verified_submission: true`, `possibly_submitted: true`, `transcript_baseline: {visible: 0, scrollback: 0}` and a paste label (`[Pastedtext#746+8lines]`, `[Pastedtext#749+4lines]`, `[Pastedtext#757+2lines]`), with no `transcript_proof` and no evidence of any kind. `processed` rather than `queued`, and a transcript user turn rather than a queue operation, say the pane wasn't mid-turn for any of them; the previous turn had ended before each paste. The confirmation times are the tell about the screen proof: 4.259 s, 4.263 s and 4.274 s after queueing, which is what a full print grace plus the delayed re-check plus the second Enter costs. That's consistent with the weaker settled evidence, though the record doesn't prove it, since the record kept nothing. Either way the harness had named each prompt about three seconds before agentctl closed the record, and one look would have found it.

Compaction drops nothing here either. The day's only automatic compaction near the episode ended at 09:13:54.125 ET after 58.5 s, about 37 minutes before the first send. That window happens to hold the experiment the report asked for: a prompt was enqueued at 09:13:41.541 ET, while the compaction was still running, and after the boundary it was dequeued at 09:13:59.924 ET and recorded as a user turn with `promptSource: queued` at 09:13:59.942 ET, byte-identical in length and whitespace-collapsed hash to the enqueue. One sample isn't a guarantee about every harness version, so the fix doesn't rely on it. It does remove the reason to design around a drop that nobody has seen.

# Design

- A confirmed record takes one positive look at the harness's own transcript before it closes, in the Rust edition, for a single prompt and once for a combined batch. A hit records `transcript_proof` as before. A miss changes no verdict, files nothing and types nothing again, because a prompt queued behind a running turn, a harness with no transcript adapter, a transcript that hasn't flushed yet and a genuinely lost prompt are indistinguishable at that moment. Raw slash commands keep their exemption (#2838): only the harness's answer proves one, so they're never looked up.
- Every path that files a prompt processed records `delivery_proof` and `delivery_evidence`, in both editions. The kinds are `harness_transcript`, `screen` and `lifecycle`, and the evidence is the words the drain actually saw. The screen-region rescue is graded `screen` even though it still rides in `transcript_proof` for older readers. The Python edition has no harness-transcript adapter, so its own drains record the last two kinds and a record another drainer proved keeps its kind.
- `agentctl receipt` (Python: `status NAME --message ID`) prints `proof`, `evidence` and `transcript: proved|unproven` for a delivered prompt, and its `resend` line follows them. Only `harness_transcript` earns a plain "no". Screen and lifecycle deliveries say "no blind retype", name transcript presence as unproven rather than disproved, and send the reader to the agent's transcript before a new id. Exit statuses and states don't move.
- Older records are graded by the stamps they still carry: a transcript note by its wording, `verified_submission` or a paste label as screen proof, a confirmed pane alone as lifecycle, and a record from before the stamp existed as no proof at all rather than a guess. A same-id requeue clears the new fields with the old ones, and the queue schema gains both fields.
- Pending and quarantine were considered for a transcript miss and rejected. Downgrading would have been false for all three case-study sends had the look happened a second earlier, it would put legitimately queued Muse and Codex follow-ups into a failed filing their senders then get told about, and a pending prompt that a later drain flushes or retypes is exactly the duplicate the at-most-once barrier exists to prevent. The honest state for a miss is "delivered on this proof, transcript unproven", which is what the receipt now says.

# Acceptance Criteria

- A screen delivery whose harness transcript names the prompt closes with `delivery_proof: harness_transcript`, and its receipt says `transcript: proved` with the transcript's own words as evidence.
- The same delivery with no transcript entry stays delivered, keeps its screen evidence, reads `transcript: unproven` with a "no blind retype" resend line, and is typed exactly once. Nothing goes pending and nothing is quarantined on a miss.
- A lifecycle working wait records `lifecycle` and says no proof names the prompt.
- Older processed records grade correctly in both editions, including the case-study shape, the screen-region rescue in `transcript_proof`, and a record with no stamps at all.
- The Claude Code transcript adapter still proves a prompt enqueued before a compaction boundary and dequeued after it.
- The harness support matrix stops claiming a send reports delivered only on printed or recorded evidence, and says which harnesses get the delivery-time transcript look.

# Notes

[galaxy mu-receipt] Two things this doesn't do, on purpose. The receipt doesn't recheck the transcript when it's read, because the adapters read a bounded tail and an old prompt falls out of it, so a late miss would read as fresh doubt about a delivery that was fine; the look belongs at delivery time, when the entry is seconds old. And the evidence string doesn't yet distinguish printed screen proof from the settled kind, since `Delivered::Confirmed` drops that flag before the drain sees it. The words themselves usually give it away, and splitting the kind is a clean follow-up if a sender ever needs to act on the difference. Related: #2874 agentctl-send-pending-no-recipient, whose design promised that delivered would name its evidence class, and #2615 chat-receipt-reaction-missing, which added the `verified_submission` stamp this builds on.
