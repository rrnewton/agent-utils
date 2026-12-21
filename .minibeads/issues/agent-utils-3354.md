---
title: 'vt-old-thread-first-message: the start of a long thread should be one fast server fetch'
status: open
priority: 0
issue_type: bug
assignee: lane-2862
labels:
- vibe-talk
- timeline
created_at: 2026-12-21T19:00:00+00:00
updated_at: 2026-12-21T19:00:00+00:00
---

# Description

[spacecraft-preview] The first message in a long thread won't load, and the
client says the refresh failed. That should be a simple, fast fetch from
the server to the client, so something in the older-read path is making a
single known message cost far more than it should.

What I could prove read-only from the code is the shape of that cost. A step
back from a page answered from the cache walks the provider's own pages,
four at a time (`WALK_PAGES`), and answers empty with a resume cursor where
the walk runs out before finding anything below the served page. Failed
walks back off from fifteen seconds to five minutes per view, and the
server's own budget refusals retry four times inside a walk. A thread long
enough that its start sits many walks below the newest page therefore
depends on repeated steps, each of which can meet a back-off, and the page
reports that as a failed refresh rather than as history still arriving. I
didn't read private thread content or live logs, so the exact length of the
reported thread isn't proved here; the owner lane should measure it and name
the page count at which the start stops arriving.

The fix direction is the owner's: make the thread's start a first-class
server-to-client fetch. The server knows the thread's root from its copy
or can read it directly, so opening a thread shouldn't have to walk down
from the newest page to prove where it began. Keep the walk for the middle
of history, keep provider budgets where they are, and make a pending older
read read as pending rather than failed.

Owner lane: lane-2862, which carried the message-loading series, since no
vibe-talk lane sits in this registry. Acceptance is a long thread whose
first message loads promptly on open, a regression at a length past several
walks, and no extra provider reads on the common path.

Measured threshold from the code: the page asks for fifty messages
(`DISCORD_PAGE_LIMIT`), and one older walk reads at most four provider
pages (`WALK_PAGES`), so a walk reaches at most two hundred messages
below wherever it started. A thread past about 250 messages can't yield
its start in one step back even when everything succeeds, and each
further step is a fresh walk that a fifteen-second to five-minute
per-view back-off can delay after any failure. The walk also runs behind
the request and answers through a stream event, so the client sits in a
pending state that reads as a failed refresh once the copy is two
minutes old.

Repro facts that hold without private content: build a thread view with
more than 250 messages, serve its newest fifty from the cache, and step
back toward the start. The first step answers pending while the walk
runs, the walk spends its four pages without reaching the start, and
reaching message one takes at least two more steps. Failing one walk
adds the back-off between them. Existing older-walk tests cover each
piece; none asks for the start of a thread this long.

What I couldn't measure is the reported thread itself. This host carries
no vibe-talk service, state or logs, only validation logs in scratch, and
the older-walk log line that would name pages and rows lives with the
running service elsewhere. Reading it from here would mean reaching a
live service I wasn't asked to touch, so the exact length stays with the
owner lane, which can read that one line without any message text.
