---
title: 'vibe-talk-sends-not-stuck-offline: sends go out on their own instead of sitting held for a connection that works'
status: closed
priority: 0
issue_type: bug
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-06T14:09:04-05:00
updated_at: 2026-12-09T16:20:03Z
closed_at: 2026-12-09T16:20:03Z
---

# Description

Owner, 2026-12-02: vibe-talk sends should work again instead of sitting in a stuck Offline state. A direct owner UI request, so P0.

The first half of this report was delivered as #2730 vibe-talk-navigator-online-not-trusted: the page no longer trusts the browser's own offline word, sends are always attempted, only a real network failure marks the page offline, and any server answer marks it online and releases held sends. That fix is live and is not reopened here.

Two ways a send still stops and waits for a tap remain, and each one also holds every later send to the same thread behind it, because send order is kept per destination:

- A send whose attempt failed on the network, to a chat service that does not honour idempotency keys upstream, is retried on its own only while the page still believes itself offline when the failure is classified. Before classifying, the page asks the server what became of the post. That ask reaching the server marks the page online, even when the server answers that it has no record of the post. The send then stops as "May have posted. Check the thread, then Retry or Dismiss." So the same dropped send retries by itself when the outcome ask also fails to reach the server, and stops for a tap when the ask reaches the server and learns it holds no claim. The server's no-record answer cannot by itself prove the post never arrived: it covers never received, certainly posted nothing, and sent before a server restart, and a post in flight across a restart is forgotten.
- A send the server accepted, whose confirmation is then lost (the outcome asks fail, or the post is still in flight when the asks give up), stops as unconfirmed and is never asked about again on that page. It settles only if the live stream echoes it or the page reloads. Asking what became of it posts nothing, so nothing prevents asking again.

The held row's words add to the stuck reading: an offline hold says "Will send when online" and "Will retry when online", although the retry in fact fires on its own timer and on any server answer. Other holds already show a countdown.

# Design

Three legs. Legs B and C are page-only. Leg A changes what the server's outcome answer proves, so it is separated from B and C.

Leg A — prove "never received" across the outcome answer. Within one server process, a post's key is claimed before anything is posted upstream, a settled post is remembered and filed, and a claim given up without posting leaves either a failure record the outcome route answers with, or no post at all. So a no-record answer from the same process that was already up before the attempt can prove the post never reached it, once two gaps are closed: remembered posts evicted by age, count, or an operator purge must be distinguishable from never claimed (a bounded tombstone of forgotten keys, reusing the existing kept-post cap, with a conservative overflow state that disables the proof), and an outcome ask must not outrun a claim still being made (the outcome handler waits within its existing wait budget for a claim for that key to appear, then looks again). The server process carries a boot identity, named in the client configuration the page already reads at sign-in and in the outcome route's no-record answer, together with a never-received marker that is present only when the key is absent, not tombstoned, and the tombstones have not overflowed. The no-record answer keeps its status and code, so an older page behaves exactly as today, and the new fields are optional, so an older server simply never proves anything. The page records the boot identity observed when an attempt starts. A network failure whose outcome answer carries the same boot identity and the never-received marker is proof the send never left the device, and it retries on the existing backoff. A different boot identity, a missing marker, or no outcome answer at all keeps today's behaviour, including the rule from #2614 vibe-talk-send-auto-retry that an unknown outcome never re-posts on its own. No new tuning constants: the existing retry waits, the existing outcome wait budget, and the existing kept-post cap are reused.

Leg B — keep asking about an accepted send until it settles. When the server accepted a send and the confirmation ask found nothing, the page arms a confirmation hold on the existing backoff. Each firing asks the outcome route again and posts nothing. A settled answer settles the row as sent; a failed answer takes the existing not-posted automatic retry; a no-record answer with leg A's boot proof takes the never-left retry; a no-record answer without that proof stops re-asking and shows today's may-have-posted row; an unreachable ask re-arms the confirmation hold.

Leg C — the offline hold shows its countdown. An offline hold reads "Offline. Retrying in N s.", counted from when it next fires, and a send waiting behind one says it goes again in N seconds, in the same form the other holds already use. A server answer still releases the hold sooner than the countdown; the countdown is the latest it fires, as with the existing holds.

Boundary kept: a reopened page still never replays a send on its own. Holds are not saved, and a restored failed send still waits for Retry, as #2614 and #2730 decided. This issue does not change reload behaviour, and it does not take on the durable server outbox of #2644 vibe-talk-send-backlog-server-drain.

# Acceptance Criteria

- Fixture walk with local fixtures only, counts asserted and no wall-clock waits: on a channel whose service does not honour keys upstream, the send attempt fails on the network and the outcome route answers no-record with the attempt's boot identity and the never-received marker. Exactly 1 post attempt and 1 outcome ask follow the tap; the row shows the offline countdown; after one backoff expiry exactly 2 post attempts stand, both under the same idempotency key, and no outgoing row remains. On the current code this walk leaves 1 attempt and a may-have-posted row.
- Negatives in the same walk: a no-record answer with a different boot identity, and a no-record answer with no marker (the older server shape), each leave exactly 1 post attempt and the may-have-posted row. A second send to the same thread posts exactly once, after the first, in order.
- Accepted-send walk: the server accepts, outcome asks fail twice and then answer posted. Post attempts stay at 1, outcome asks count 3, the row settles sent, and nothing re-posts. Variants: the outcome then answers failed, and exactly 1 re-post goes out under the same key; the outcome answers no-record with boot proof, and exactly 1 re-post goes out; without boot proof, 0 re-posts and the may-have-posted row stands.
- Server checks: a no-record outcome answer for a never-claimed key carries the boot identity and the never-received marker; a key whose remembered post was evicted or purged answers without the marker; a claim made while an outcome ask waits resolves that ask as posting or settled, with 0 no-record answers; the boot identity in the client configuration equals the boot identity in the outcome answer.
- The offline countdown words are covered where the other hold words are covered, with counted seconds for the held row and for the row behind it.
- Stills of the offline countdown row, the confirming row, and the may-have-posted row in light and dark, phone and desktop, keyboard open and closed, with the Discuss view open; a build record naming the page build; and an advisory design review of the stills. The stills cannot prove the countdown moves or that a server answer releases sooner; the fixture walks prove both by counts.
- Focused suites for the touched page and server send code pass. Leg A lands only after a full gate; legs B and C land on focused checks.

# Notes

Number allocated before filing. Step 0 read local sources only; no live page and no live-server request was used, and the fixture evidence uses local fixtures only.

Related: #2730 vibe-talk-navigator-online-not-trusted (the delivered first half; the observed-connectivity owner this builds on), #2614 vibe-talk-send-auto-retry (the proof-gated automatic retry whose unknown rule leg A keeps), #2644 vibe-talk-send-backlog-server-drain (the durable server outbox, not widened here), send-order (one destination in the order written, which is why a stopped head sticks its thread), send-dedupe (idempotency keys and the outcome route), and send-double-check (the two-phase send whose confirmation leg B re-asks for).

Resolution (2026-12-09 close pass): `f3cf118626`, `ddcdad3efb`, `038f3efaad` — sends go out on their own: boot-proof retry, accepted sends re-asked rather than re-posted, and an offline countdown (legs B/C, then leg A server and page). Verified on main 8e458ac34b: the named commit(s) are ancestors of main and are the implementation, or the successor, named here; this issue stayed open after they landed. [spacecraft_v1_preview_int]
