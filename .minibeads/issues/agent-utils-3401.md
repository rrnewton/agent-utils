---
title: 'bridge-warnings-auto-read: the chat bridge''s own warnings start read, so folding and autoplay skip them'
status: open
priority: 0
issue_type: feature
assignee: mu-bridgewarn
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-23T16:54:43+00:00
updated_at: 2026-12-23T16:54:43+00:00
---

# Description

[galaxy-preview mu-bridgewarn] The owner asked for this at priority 0, in
these words: "Consider these automated warning messages that are sent by
the agent control bridge. They're useful information but I certainly don't
want the autoplay reader to ever read them to me because that's stupid.
It's a little hacky and agent control specific, but I would like the vibe
talk layer to have a library of regular expressions for system messages
that it marks as [read] automatically in the same way it automatically
archives my own sent messages so that they are not polluting our unread
list. Therefore, when I'm folding [read] or when I'm autoplaying, it will
automatically skip over these warnings and read me the substantive
messages instead".

The warnings stay useful because they stay visible in the thread. What
they stop doing is counting as news: no unread row, no thread count, and
no place in an autoplay sweep in either direction.

# Design

`noise.rs` is the right home, and its contract is why. The server already
decides one evaluated, never recorded flag per message (#196
auto-read-noise), and every surface above reads that flag — the page's
`stillToDo` behind Fold read and Hide read, the server's thread unread
counts, and autoplay's sweep, which skips a row only when `rowIsRead`
calls it read. A recorded Done mark, the way the owner's own messages
start read, would be the wrong mechanism here even though it's the
behaviour he pointed at: the bridge rewrites a held-messages alarm in
place as the episode runs, and an evaluated flag follows the current text
while a mark written at first sight never reconsiders. The row stays
drawn and dimmed with its "Not noise" rescue, so a warning the owner
wants back is one press away.

The library enumerates the chat-posted WARNING families from the bridge
producers instead of accepting the bare `[agentctl chat bridge] WARNING:`
prefix. Each pattern is anchored at the start of the message, where the
data helps twice over: bridge posts take no agent label, while every agent
reply opens with `[label] ` — including the two that carry a warning line
above real text, a reply posted from the transcript and a reply read only
from the screen. Those families aren't in the library at all, so even an
unlabeled copy stays unread. The author has to agree as well, by the
channel provider's `coding_agent_user_ids` when the operator named them
and by the provider's own bot flag when nobody did. A warning quoted by a
person, or posted by some other bot, is a substantive message and stays
unread.

Warnings aren't placeholders where a model reads them. The filter says
which kind it caught, so the page spends the two alike while the digest,
catch-up, recap, counts, `read_page` and `find_message` keep a warning
labelled read — including as its thread's root. Classed transcript traces stay out
of the warning half, since they're the agent's own transcript
text with no label, and a push snippet is never judged whole. Converted
Slack read-back joins a paragraph's lines and separates its blocks, so
the patterns and fixtures carry that shape beside Discord's; the vendor
markdown path rebuilds text outside this repository and stays
unverified. A warning too long for one post splits, and only its first
piece carries the tag, so a split cleared draft's lead and/or quoted
chunks may stay unread.

Two limits are choices, recorded as choices. NOTICE and ERROR stay
unread: an approval request wants an answer and a watcher alarm wants a
person, so widening past WARNING isn't this issue's call to make. And a
new warning family stays unread until its pattern joins the library,
which is the failure direction `noise.rs` already chose — showing more
beats hiding a real message on a guess. The owner's own rules stay exact
and editable as they were; the regular expressions are built in, stated
in Settings where the matching rule is stated, and the exemptions rescue
either kind.

# Acceptance Criteria

- Every chat-posted WARNING family in the library reads automatically,
  tested with fixtures taken from the bridge producers and their tests,
  including a held-messages alarm after its resolved line lands under it.
- Substantive lookalikes stay unread: an agent reply under a warning line
  (labeled, late, and in parts), a person or another bot quoting a
  warning verbatim, bridge NOTICE and ERROR posts, a pane-only routing
  warning appearing in chat, and prose that merely mentions the tag.
- Fold read folds a warning into its run, thread unread counts leave it
  out, and autoplay skips it forwards and in reverse, while the thread
  itself still draws it and "Not noise" brings it back.
- An edit that changes the text out of the shape brings the message back
  unread, and a store that can't answer treats nothing as noise.
- Focused tests and the voice_page suite run through the farm route, and
  a cold review reads the finished tree. No deploy or live service is part
  of this issue.
