---
title: 'vibe-talk-archive-comes-back: an archived message stays archived when a delayed message or another view's page lands'
status: in_progress
priority: 1
issue_type: bug
created_at: 2026-12-15T18:00:00.000000000+00:00
updated_at: 2026-12-15T18:00:00.000000000+00:00
---

# Description

[pluto vt-rel030] Owner, 2026-12-14 22:25 ET: "I was archiving a message and it glitched and comes back to unread state."

Two mechanisms, both reproduced in the page harness. A message said within five seconds of an archived one but delivered late combined into its row, and a row is archived only when every part is, so the archived message came back to unread; grouping now splits archived from unread, as it splits noise. A replacing page also spoke for archives it did not carry — a thread list carries no messages and Main carries no replies — so it could forget them, and the next save wrote that forgetting over the store; a page now settles only the messages it carries, and the thread-list and plain-older reads record when they were sent like every other timeline read.

The service log shows every dismiss that day answered 200 and no restore, so the server's record was never lost. See #3217 vibe-talk-search-typing-again for the same evening's lag.
