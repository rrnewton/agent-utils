---
title: 'chat-bind-slack-mention-collision: a bind whose name starts with a workspace username is eaten by Slack mention rendering'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-08T17:05:00-08:00
updated_at: 2026-12-08T17:05:00-08:00
---

# Description

A chat bind `!@orbit-example-lane <message>` (agent and user names redacted) silently failed to
bind: Slack rendered the leading `@orbit` as a mention of a real
workspace user (username `orbit`), so the message text the bridge
received no longer contained the agent name, and the message arrived
as an ordinary coordinator request instead of a bind. Nothing told
the owner why. The workaround in use is renaming the lane so its
first hyphen-separated token is not a workspace username
(`example-lane`).

Two defects combine:

- The bind parser matches the agent name in the raw message text,
  but Slack rewrites `@<username>` into a user-mention token
  (`<@U...>`) inside the text whenever the first token of a
  hyphenated name happens to be a workspace username. The parser
  never sees the name it is looking for.
- Nothing warns when an agent name's first hyphen-separated token
  collides with a workspace username, so the failure is silent and
  the message falls through to the default route.

# Design

1. The bind parser resolves Slack user-mention tokens back to text
   before matching the agent name: `<@U...>` (and the labelled
   `<@U...|label>` form) becomes `@<username>` using the bridge's
   user directory, so `!@<name>-...` matches the agent name the
   owner typed. A mention token whose user cannot be resolved is
   left as-is and simply does not match a name.
2. When an agent name's first hyphen-separated token is a workspace
   username, the collision is surfaced instead of falling through
   silently: a bind attempt that fails this way gets a reply naming
   the collision and the rename workaround, and agent creation /
   rename warns (refuses where the surface can refuse) with the
   same explanation.

Both editions apply the same parsing rule where both parse binds.

# Acceptance Criteria

- A bind message whose text carries the name as a Slack
  user-mention token (`!<@U...>-example-lane ...` after
  rendering, i.e. the leading token replaced by a mention of user
  `orbit`) binds the agent `orbit-example-lane` and routes the
  message text after the name.
- A bind for a name with no username collision keeps working
  unchanged (plain-text form).
- A bind attempt for a colliding name that cannot be resolved
  (unknown mention user) replies with the collision explanation
  instead of silently falling through to the default route.
- Creating or renaming an agent to a name whose first
  hyphen-separated token is a workspace username warns or refuses
  with the collision explanation, naming the token and the
  workaround.
- The user directory used for resolution is the bridge's existing
  one; no new persisted state beyond what the directory already
  keeps.
