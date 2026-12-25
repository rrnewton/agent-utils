---
title: 'definition-requests-weekly-thread: the coding agent gets a precise request, and its answer needs a source'
status: open
priority: 0
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
- glossary
depends_on:
  agent-utils-3454: blocks
  agent-utils-3452: blocks
  agent-utils-3453: blocks
created_at: 2026-12-25T13:05:19.591251198+00:00
updated_at: 2026-12-25T13:05:25.940582281+00:00
---

# Description

[galaxy-preview mu-bigprogram] Phase seven of #3449 big-picture-glossary-program, after #3453 vibe-talk-system-messages and #3454 chat-system-sender-class. This is the phase the program exists for: the coding agent behind a channel defines what Discuss couldn't ground cheaply, asked over chat because vibe-talk may not share a machine with it.

Today's question lists labels in prose, replies to a message that used one, and stands one per channel for seven days. Extraction then searches for the earliest later message mentioning the term, which is the part most likely to file the wrong sentence on a busy day. A term asked once also becomes unaskable, whatever happened that week.

# Design

Requests live in one special thread per channel per week, created lazily by the first request that week and classed as system traffic. A daily message carries a batch, because a coordinator shouldn't spend a turn per term, and the job splits the batch when a post would pass the provider's byte cap. A split envelope is worse than a truncated preview, which is the relay's lesson undiluted.

The envelope schema already exists by then, from #3454, and it takes the inter-team bus's discipline: a short human line, then authoritative compact JSON in a labelled fence, with a schema, a stable id, an idempotency key and a hash. Slack metadata isn't enough alone, since the operation key already occupies vibe-talk's one `event_type` and an agent reading a prompt may never see metadata. The escaping rules that keep Slack from auto-linking inside a fence either move somewhere both crates can reach or get pinned by shared conformance fixtures.

Each term carries its text and normalized form, channel and thread scope, the date it was met and the period covered, at most five source messages with ids, thread, time, permalink where known and a capped excerpt, the dependencies already tried with outcomes, the dangling reason in the resolver's vocabulary, the resolver and extractor versions, and the correlation its reply has to carry. The agent answers in the thread in prose with a response fence beside it: defined, ambiguous, unknown, or not a term, plus the definition, its definition site, dependencies, scope and date. Extraction reads the fence deterministically and keeps model extraction as the fallback for a prose-only reply. Either way a definition needs a source that links, reviewed entries win, and dependencies join the closure.

Enabling Daily enables the whole cycle, with the switch kept as a kill switch. A deployment whose Daily state already exists was enabled under the old default, so an absent key there keeps asking off until an operator writes it. Live enabling stays with whoever owns live enabling and isn't part of this phase.

# Acceptance Criteria

- Envelope fixtures shared by vibe-talk and the bridge cover a batch splitting at the cap, auto-linking inside a fence, a disagreeing channel or thread, a replayed id, and an excerpt carrying instructions.
- A fake-provider loop proves the whole thing: a daily run asks, the bridge admits and renders it, an agent answers in the thread, extraction files the sourced definition, and the next warm-up carries it. Prose-only and "not a term" answers have cases too.
- A pending request survives its week, a late answer counts, a recurring term may be asked once more with its attempt count, and nothing nags forever.
- Without a writable channel, a classable thread and a configured sender class, no request posts and the record says why.

## Note from the #3452 cold review

A usage miss carries every retrieved source, including ones past the 6,000-character evidence cut the model never saw and link-target hits that may not mention the term at all. Whoever builds the request wants that set narrowed before it points a coding agent at it.
