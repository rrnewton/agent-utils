---
title: 'chat-retired-request-message: after a bridge retires a request, chat thread fails with os error 2 and chat sent says it holds nothing; say the request was retired and point at the chat thread instead'
status: closed
priority: 3
issue_type: bug
assignee: unassigned
labels:
- agentctl
- chat
created_at: 2026-11-28T06:07:00-05:00
updated_at: 2026-11-29T22:15:00-05:00
closed_at: 2026-11-29T22:15:00-05:00
---

# Description

The consumer's coordinator reported on 2026-11-28 (bridge on services build 4a26c00c): once the bridge retires a request (here, closed after 48 h with no reply, the #2338 reply-window rule), the request's reply ID no longer works with the chat commands:

- `agentctl chat thread <REPLY_ID>` fails with `No such file or directory (os error 2)`;
- `agentctl chat sent <REPLY_ID>` says it holds no replies.

So a coordinator cannot recover the owner's text of the requests the bridge just closed (58 in that report) through agentctl, and the raw OS error does not say why. The reporter asked, if the retirement itself is intended, for a short message such as "retired; read the Slack thread" instead of os error 2.

Retirement removing the request record and its replies is by design (#2338: a closed request's replies are removed, then the request). What is missing is the explanation at the point of use. Which file `chat thread <REPLY_ID>` fails to open for a retired request was not traced; on main, the thread-history reader already skips reply files that are missing for a closed request, so the error probably comes from the request lookup itself.

# Design

- When a reply ID or request key does not resolve to a held request, look it up in what the bridge keeps about closures (per #2338, `reply-window-closures.json` lists at least the unanswered closes; extend the record to answered ones if it does not, bounded and pruned by age) and print one line: the request was retired on DATE (no cause is claimed — the tombstone does not record whether the reply window, capacity, or a manual close retired it), its first line, and the chat thread link when one builds. Exit with a distinct, documented status, not a raw OS error.
- `chat sent` for a retired request says the same instead of "holds no replies".
- A reply ID the bridge has never seen gets its own message ("unknown to this bridge"), so the two cases can be told apart (see #2456).

# Acceptance Criteria

- Test: after a request retires, `chat thread` and `chat sent` with its reply ID print the retired message (date, first line, link when available) and exit with the documented status; no `os error 2` reaches the user.
- Test: an ID that was never admitted prints the unknown-ID message, distinct from the retired one.
- Any growth of the closure record is bounded and pruned; a test covers the pruning.

# Notes

Reported 2026-11-28 by the consumer's coordinator, relayed through the consumer's lead; acknowledged by the lead coordinator as part of #2454-#2456. Low priority: a message change, not data loss (the text is still in the chat provider's thread).

Related: #2338 (reply windows and retirement, landed 2026-11-27), #2454 (chat history fails on every request), #2456 (closure notice names IDs the bridge does not know).

- Update 2026-11-29: the named refusal landed as d913763b on main. `chat thread` and `chat sent` for a retired request now print "this request was retired on <date>; its record is no longer held by this bridge, so read the thread in the chat provider for its text" and exit 69 (documented in both commands' help). The date comes from the request's tombstone (`tombstones/key-<key>.json`), which retirement already keeps; nonce-form reply IDs (`<nonce>_<ordinal>`, see #2456) also resolve through tombstones so they reach the same refusal instead of being reported unknown. An ID the bridge never gave is still reported as unknown, not retired. What remains open: the fuller closure record from the Design above (the request's first line and thread link in the message, from a bounded closure archive pruned by age). The closure outbox cannot serve as that archive: batches are removed once told. This issue stays open for that remainder.

[watermelon-full-preview] mu-chathist, partial landing note.

- Update 2026-11-29 (archive half, pending landing): the retirement tombstone now also keeps the request's first line and its channel and thread, so the refusal quotes the first line and links the thread when a link builds. Rollback limit, recorded here as asked: an old build decodes the new tombstone and journal (serde ignores the new fields) and its date-only refusal still works; an old build that rewrites a retirement journal mid-retirement writes its own format and can lose the first line — never the refusal, which needs only the retirement time.

## Resolution

Closed 2026-11-29: both halves landed on main (d913763b the named refusal with exit 69; 9d179805 the closure archive), live on the bridge only after the next service turnover that refreshes it. `chat thread` and `chat sent` for a retired request print the retirement date, the request's first line, and the chat thread link when one builds, and exit 69; the tombstone keeps the first line and thread beside the date, bounded by the 4,096-slot retirement ring. Rollback limit: an old build decodes the new tombstone and retirement journal (serde ignores the new fields) and its date-only refusal still works; an old build that rewrites a retirement journal mid-retirement writes its own format and can lose the first line — never the refusal, which needs only the retirement time. An ID the bridge never gave is still reported as unknown, not retired.

[watermelon-full-preview] closed by mu-chathist.
