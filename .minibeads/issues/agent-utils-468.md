---
title: 'send-dedupe: settle a lost answer from the stream echo and on reload, persist post keys, look upstream for an uncertain part'
status: open
priority: 1
issue_type: task
labels:
- vibe-talk
- send
depends_on:
  agent-utils-448: related
created_at: 2026-10-23T17:54:47.538598342+00:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

[opus 5.5] Follow-up to #448 send-dedupe, from the replication model (ai_docs/transient/2026-10-23-replication-model.md §7).
- C2: carry the idempotency key on the self-posted stream event (`client_key`), and have the page settle an entry by it exactly as from a 200, so a lost 200 never leaves a real message beside an unconfirmed row offering Retry.
- C3: after loading the outbox, ask POST .../reply/outcome once for every unconfirmed keyed entry; 200/207 settles it, post_unknown leaves it unconfirmed.
- C5: persist post keys in the store (24 h, bounded), so a restart answers a repeat of a landed post instead of post_unknown. Owned by cl-repl, not this lane (coordinator, 2026-10-23); its stack references #468.
- C6 (owner 2026-10-23: yes; owned by cl-repl, not this lane): after an uncertain send on a provider without upstream keys, look upstream before offering Retry. Owner, answer 4: use an invisible operation-key marker where the provider allows it — Slack message metadata ({event_type, event_payload}, invisible in the client, readable with metadata included), Google Chat client-assigned message ids, Discord nonce with enforce_nonce — and match on it rather than on text.
- Owner, answer 3: Edit of a send that may have posted makes a new message with a new key (append-only) and warns that the old one may already be in the channel; Edit is never refused.

[opus 5.5] C2 and C3 delivered in dbbaea2a (main): the live stream names client_key on each message this server posted for a keyed request, and the page settles an unconfirmed send by it through POST .../reply/outcome, posting nothing; once per load every unconfirmed keyed send is asked about the same way. Left open for C5 and C6, which are cl-repl's, and for the Edit rule (owner answer 3), which has no owner yet.

# Notes

[spacecraft-preview] C2 and C3 shipped in dbbaea2aaa, C5 in 65d4524723, and C6
in 6cb043dcad + 5ae75f62fc (hardened by 2e16e459eb). The note saying this
stays open for C5 and C6 is stale. Two C6 caveats stand: a bridge in front of
Slack can't read message metadata, so that path matches an uncertain part by
its words rather than its key, and a Slack reply into the answered message's
thread isn't looked for at all, because the read cost too much.

The remaining work is owner answer 3, and it needs a decision before code. The
page currently refuses Edit on a send that may have posted, deliberately, under
#193, with a test pinning the refusal. The owner asked here for the opposite: a
new message under a new key, a warning that the old one may already be in the
channel, and Edit never refused.
