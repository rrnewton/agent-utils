---
title: 'vibe-talk-glossary-calibration: the unknown-terms cycle and its cost'
status: open
priority: 0
issue_type: feature
assignee: mu-daily
created_at: 2026-12-16T23:21:53.188986791+00:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] Owner request 083 via au030-coord: massive "Terms I didn't understand" lists. Design only, because every useful version spends model calls unattended and that decision is the owner's.

What exists. Relevant glossary entries are selected per window into the preamble (load_warmup_for_window, per-channel files), unknown terms are split out and logged with a report, and the live instance carries a 3.5KB default glossary plus a 9.1KB project one that does define CPUID, SIGCHLD, KVM, ptrace and XSAVE. #1394 records the simple version that shipped and stays open for the broader design.

What's missing, which is the cycle rather than the preamble. Nothing runs Discuss unattended, so terms only surface when the owner asks. There are no daily or weekly summaries in the timeline. Nothing turns logged unknown terms into definitions. And a channel that doesn't match a project glossary asks cold, because the default file defines none of the systems terms.

Options, cheapest first.

A. Definitions only, no schedule. A command reads the logged unknown terms, asks the model to define the frequent ones in one line each, and writes a draft file for review. Cost is a handful of calls whenever someone runs it, and a wrong gloss can't reach a summary unreviewed. This fixes the lists slowest, because nothing discovers terms between asks.

B. Daily unattended summaries. Each configured channel gets one summary a day over the previous day, filed in the timeline, which both gives the owner something to read and harvests unknown terms continuously. Cost is one Discuss-sized call per channel per day plus chunking on busy days, so roughly eleven calls a day on this instance, each carrying a day of messages. Definitions still need option A on top.

C. Weekly calibration. Option B at weekly cadence, plus an automatic definition draft from the week's unknown terms. Cheaper by seven times and slower to converge, and a weekly summary is a poorer thing to read.

Recommendation: A now, because it's useful alone and it's the reviewed half either schedule needs, then B once the owner accepts the daily spend. The open questions are which channels, what time of day, whether a daily summary may mark anything read (it shouldn't), and where a draft glossary waits for review.

# Notes

The owner's Dec 14 message also had two clauses this issue didn't record. Definitions should come from interviewing the coding agent ("wtf is phase 3b"), not only from asking a model as option A proposes, and plan slugs plus "slug + phase" names need hygiene so terms stop multiplying. Recovered by the December directive audit.

Status, checked at d54e275c88: the design and the recommendation stand as written here, and nothing else has happened. The only commit citing this issue removed a consuming project's name from its text.

Residue, in order:

1. The owner's decision on options A to C, with the open questions answered: which channels, what time of day, whether a daily summary may mark anything read (it shouldn't), and where a draft glossary waits for review. Every useful version spends model calls unattended, so this isn't a lane's call.
2. Whichever option he picks, built. Today nothing runs Discuss unattended, nothing turns logged unknown terms into definitions, and there are no daily or weekly summaries in the timeline. The preamble and the unknown-term logging are still the whole of it, and a channel that doesn't match a project glossary still asks cold.
3. Two clauses from the owner's original message that didn't make it into this issue: interviewing the coding agent for definitions ("wtf is phase 3b"), where option A asks the model instead, and plan-slug plus "slug + phase" hygiene. Neither has a home elsewhere that I found.

#1394 stays open for the broader design beside this.

## Daily summaries, built but not enabled

The owner picked the daily version on 2026-12-23 and widened it in the same request: every summary should separate product changes from ops and infrastructure churn, in freeform prose, because the voice agent had been mixing disk and test stories into the product one. Daily summaries treat the coding agents' own reports as input, cover the prior 24 hours whether the owner read them or not, and populate the Discuss timeline on their own. An unknown term gets a deeper search first, then a question to the coding agent where that switch is on, and a learned definition joins later warm-ups.

The job is bounded in the places that matter. `[summaries] daily_channels` is empty by default, each named channel gets at most four summary chunks plus a merge per 24 hours, and the attempt is filed before the model is asked so a failure can't retry in a storm. The message and glossary caps are validated config, failures stand in `daily-summaries/state.json` beside the store with counts on `/healthz`, and the job moves no read state that stood before it ran. A glossary question it posts is new rather than moved, so the owner's standing mark-own setting decides where it starts, as for every post this server makes (#549 own-read-stored). Asking a coding agent needs `daily_ask_coding_agent` on top of the channel list, since it posts unattended in the bot's name; one batched question per channel stands at a time.

This commit doesn't enable a channel or restart anything. The live channels and their exact config receipt still need the lead's approval. Plan-slug hygiene also remains separate work, and learned definitions are marked unreviewed in the warm-up rather than waiting in a draft file the owner didn't ask this version for.
