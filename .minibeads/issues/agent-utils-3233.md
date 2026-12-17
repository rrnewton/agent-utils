---
title: 'vibe-talk-glossary-calibration: the unknown-terms cycle and its cost'
status: open
priority: 1
issue_type: feature
assignee: vt-snippet030
created_at: 2026-12-16T23:21:53.188986791+00:00
updated_at: 2026-12-16T23:21:53.188986791+00:00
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
