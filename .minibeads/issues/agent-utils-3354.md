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
