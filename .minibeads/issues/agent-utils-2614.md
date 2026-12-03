---
title: 'vibe-talk-send-auto-retry: transient send failures retry on their own and never hold other threads'
status: closed
priority: 1
issue_type: bug
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-30T15:10:00-05:00
updated_at: 2026-11-30T15:10:00-05:00
---

# Description

Owner, 2026-11-30 about 2:58 PM ET: going through reading and making several replies, the first one hit a transient failure and sat waiting for a Retry tap, and the other messages queued up at the local client rather than going out. Wanted: auto retry.

Step 0, from local sources only (the local message cache and the local server log, no live request). In the half hour before the ask the owner sent five replies in one thread between 2:51 and 2:55 PM ET, then three in another thread and one in another channel at 2:57 PM ET. The server log for that window shows every send accepted and then posted; no server-side failure, timeout or rate answer in the window. The page's own freeze reports in the same window show long tasks and freezes of one to two seconds and, just before the ask, a hidden-then-visible cycle with two sends waiting to replay. So what the owner saw was a client-side queue: sends held in the page, mostly behind one another in the same thread.

Why a transient failure stops for a tap today. The page retries a send on its own only where the provider honours the send's idempotency key upstream, so a repeat cannot post twice. That holds for one bridge shape; the chat service the owner was sending to does not honour keys upstream, so any transient failure of the post itself leaves the row waiting for Retry. Order-keeping then holds every later message to that destination behind it. Even where keys are honoured, automatic retries stop after six attempts, and a reopened page never retries on its own.

# Design

Transient and permanent are split by what the failure means, not by where it happened.

Auto-retry, with backoff, for: offline or held-for-connection sends; a network error; a timeout, including an outcome check that times out after the server has positively answered; status 408 and 429; status 5xx, including a gateway's 5xx in front of the server; a server post failure marked retryable; and a transient failure while finding out which thread a reply goes in, which posted nothing. Backoff is 3 s, 6 s, 12 s, then every 20 s, each wait from when the failed attempt started with a 1 s floor, and a Retry-After answer wins when one is given. There is no attempt cap for transient kinds: retry until posted or permanently refused. Retries pause entirely while offline or while the page is hidden, and fire at once when the connection returns or the page becomes visible again. The row says it is retrying, and after two minutes says how long it has been retrying for. Retry stays as an immediate-send button; it is no longer the only way forward.

Only a permanent refusal stops and asks: any other 4xx, a removed reply target, a read-only channel, or a changed sign-in. A remainder that starts with the reply after a partial post stays manual unless the server says the remainder is resumable, as today.

Order stays per destination, as send-order already keeps it: a channel and the thread in it. A failed or retrying head blocks only its own thread. Finding out which thread a reply goes in no longer holds the whole channel: only sends answering the same parent wait for that placing; other threads and other channels go at once. When a head is sent, dismissed, or edited back, its thread drains in the order written.

No double posts on the automatic path. Every attempt carries the same idempotency key, and before any automatic re-post the page asks what became of the earlier attempt. An automatic re-post happens only on a positive not-posted answer: the server still holds the key and says the post was not sent, the server failure record for the key says so, or the send never left the page (held offline, or a placing failure that posted nothing). A posted answer settles the row as sent with no re-post; a partial answer continues with the unsent remainder only. Where the provider honours keys upstream, automatic retry keeps the full at-most-once guarantee.

The unknown case stops automatic retry for that one send only. If the outcome check cannot answer — the check itself is unreachable, or the server no longer knows the key (never received, or forgotten after the keep window, a restart, or the forgotten-first-part case below) — the page does not re-post on its own. That row says it may have posted and to check the thread, then Retry or Discard; only its own thread waits, and every other destination drains. The server already stamps each post with its operation key where the provider can carry one invisibly, and reads can return that key; where a posted message can be found by its key among messages the server already holds in its local cache, with no new upstream read, that resolves unknown to posted. A cache miss proves nothing and stays unknown. No new upstream read is added for this in this change; needing one is a follow-up.

The manual path keeps today's residual, stated plainly: pressing Retry on a may-have-posted row re-posts under the same key. The server answers a repeat of a post it still remembers with that post and posts nothing, so the residual is only a first part that landed upstream while its answer was lost and the server then forgot it (it forgets a first part with nothing confirmed after it so that Retry can send at all). On a service that does not honour keys upstream that one window can still duplicate, exactly as manual Retry can today; the automatic path never takes it, because unknown stops it.

No new page constants: the existing retry waits are reused. Tests drive time with an injectable clock or fake timers and wait on conditions, never on wall-clock budgets.

# Acceptance Criteria

- Fixture walk with local fixtures only: one transient failure injected on the first of three replies in one thread, plus one reply to another thread. With no tap, all go out, in order per thread, each exactly once, and the other thread is not held.
- A permanent-failure leg (a 4xx refusal of the message itself) still stops and asks, with no automatic re-post.
- An offline-then-online leg: sends made offline go out on their own when the connection returns.
- An unknown-outcome leg: the server no longer knows the key, so there is no automatic re-post, the row says it may have posted, and the other thread still drains.
- A long-stall leg shows the retrying-for-minutes state by advancing the injectable clock, with no real waits.
- Negatives on the current page: the same walk leaves a Retry waiting, so it fails there; a walk where order breaks or a message posts twice also fails.
- Stills of the retrying state in light and dark, phone and desktop, keyboard open and closed, with a build record naming the tree and bundle fingerprint and an advisory design review of the stills.
- All JavaScript tests pass.

# Notes

Number allocated before filing. Step 0 read the local message cache and the local server log only; no live page and no live-server request was used, and the fixture evidence uses local fixtures only.

Related: send-resilience (automatic retry only where a repeat cannot post twice, resume on online and visible, never for a 4xx refusal), send-order (one destination in the order written, through retries), the delivered-reply-shown-unconfirmed fix (a post answer must not be validated as a timeline read), and the operation-key marker work (each post carries its key invisibly where the provider can hold one).

## Resolution

Landed 438f13a99; live since 12:43:59 AM ET 12-03 in release 438f13a9 (vibe-talk 438f13a9, watch clean). Transient failures now retry on their own with proof-gated re-posts and per-thread order; an unknown outcome stops only its own thread with "May have posted. Check the thread, then Retry or Dismiss."; the 12 keyboard-open stills for the long, unknown and Discuss states were waived (liaison 1543).
