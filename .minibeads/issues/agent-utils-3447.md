---
title: 'daily-understanding-metric: each Daily run records what Discuss understood, with its denominators'
status: in_progress
priority: 0
issue_type: feature
assignee: mu-daily165
labels:
- vibe-talk
created_at: 2026-12-25T12:40:29.831395835+00:00
updated_at: 2026-12-25T12:43:12.772113626+00:00
claimed_at: 2026-12-25T12:40:32.881087984+00:00
claimed_until: 2026-12-27T12:40:32.880947753+00:00
---

# Description

[galaxy-preview mu-daily165] Daily Discuss summaries (#3233 vibe-talk-glossary-calibration) are on main, and the owner asked on 2026-12-25 for them enabled for both projects' lead and subteams, with the unknown-terms count tracked as a project metric the team improves. Discuss stays a separate pane per channel. A global picture across teams is coordinator behaviour, through inter-team messaging and the coordinator's own subagents, so this issue doesn't build any cumulative or cross-channel summary into the product; an earlier draft of it did, and that scope was withdrawn the same day before any of it landed.

What the product still lacks is the metric. Today there's an off-by-default debug log of unknown terms and a last-run receipt, and neither carries the denominators that would make a count mean anything. Twelve unknown terms on a quiet day is a language problem; twelve on a day with five hundred long messages may be the best result all month.

Enabling itself needs no code — the landed job runs per named channel — but it does need a release that contains Daily, which neither live instance runs yet. That's an operations decision for the lead, recorded outside this repository.

# Design

`vibe-talk/src/understanding.rs` owns the metric whole: the versioned record, denominators, the four views, rates, roll-ups over days and the aggregate export shape. The debug log, the Daily receipt and the lookup log stay inputs, never parallel stores, and a report generator formats the export without recomputing rates. Keeping those in one module is what stops a later Big Picture from inheriting a second metric implementation.

The denominators are period rows the cache held, noise hidden, bodies actually shown with unread/settled/configured-owner split, and comparable plain words, distinct candidates and their occurrences, and the summary's own words and internal terms. Shown words come from the context builder, because only the builder knows what its body cuts removed. The four views are grounded recursively with the reviewed/learned split, dangling by stated reason with capped and ineligible kept exact, recurring after definition, and summary terms with a sourced definition on file. One-click coverage is unmeasured until the Discuss panel draws glossary links. A missing unknown heading is no data, a capped list says so, reports split extractor versions and carry caveats, and a period holding nothing files quiet_unproven, since coverage can't prove silence yet (#3458 cache-quiet-channel-proof). The raw unknown count travels beside its messages and words, never as a headline alone, and roll-ups sum denominators instead of averaging percentages.

Records are private deployment state in their own subdirectory, one line per run, kept whole: a metric that loses its history isn't a metric. A failed run writes no record and quiet_unproven is its own visible state, so a missing day stays no data rather than a zero, and only the aggregate — no channel, term or message text — may leave the deployment for a report.

Honesty limits, carried in the record's extractor version: candidates are the glossary terms that occur in the shown window plus the model's unknown list. Deterministic acronym and deictic extraction, and a retrieval resolver that chases definitions the glossary doesn't hold, are the proposal's larger design and aren't settled. Recursive grounding therefore closes only over definitions the glossary already holds, capped, ineligible, lookup-error and dangling reasons say what wasn't chased, views nobody measures yet are named in the record, and no grounded rate implies closure this slice didn't prove.

No glossary scope changes. Discuss keeps one glossary per channel, with no global or cross-team glossary yet, and intra-thread Discuss shares its channel's glossary as it already does.

# Acceptance Criteria

- Each daily run writes one understanding record for its channel, with denominators, the raw unknown count, the four views and the versions that produced them; a missing or failed run stays no data, and a period holding nothing is quiet_unproven rather than empty success.
- Every candidate ends up grounded, reported-unknown-defined, dangling, capped, ineligible, or unmeasured where no unknown heading arrived, and those counts sum to the candidate denominator.
- A quiet day has no rate rather than a perfect one, and roll-up arithmetic sums denominators.
- The summary the owner reads doesn't change: the job still marks nothing read, offers no mark-read act for its day, and a metric failure never fails a summary.
- The aggregate export names no channel, term or message text.
- Asking a coding agent stays off unless an operator turns it on separately, and nothing here enables a channel by itself.
