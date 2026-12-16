---
title: 'chat-skill-link-check: doctor names a bridged team that does not link the chat skill'
status: closed
priority: 2
issue_type: feature
labels:
- agentctl
created_at: 2026-12-16T21:01:37Z
updated_at: 2026-12-16T21:01:37Z
closed_at: 2026-12-16T21:01:37Z
---

# Description

A team can run with a chat bridge for weeks while no agent in it can
load the `agentctl-chat` skill, because nothing fails in that state.
The bridge types each request into the coordinator's pane as usual;
it's only the agent that lacks the instructions for answering one.

Setup made the gap easy to fall into. Its skills step linked the suite
skills once and never named `agentctl-chat`, and the bridge is a core
tool the owner may defer, so a team that connected chat later had no
step that added the link then either.

# Design

`agentctl doctor` reports the team, and setup stops creating one.

Doctor asks bridge discovery — the same pool a chat command finds a
bridge through, the registry's `bridges/` entries plus the per-user
index — whether a proved bridge serves this registry. When one does,
and the registry is named `.agentctl` as setup names a team's, doctor
checks both paths under the team root beside it:
`.agents/skills/agentctl-chat` and `.claude/skills/agentctl-chat`.
Harnesses don't all read the same directory, so one path alone doesn't
pass, while setup's shape (`.claude/skills` pointing at
`../.agents/skills`) and two real directories holding a link each are
both correct.

A user-level link counts too, because some teams install the skill
once per harness for the account rather than once per harness root.
Doctor resolves those directories the way the skill installer does,
overrides and `XDG_CONFIG_HOME` included: the shared user agents directory or Codex's or Muse's own
covers the shared agents path, since a team that runs only one of them
shouldn't owe the other's, and Claude's covers its own. A valid user
link covers a team path that doesn't exist. It doesn't excuse one
that's present and wrong, though, because a copy or a broken link in
the harness can shadow the user one. When the only attempt at a path
is a bad user link, the row names that link instead of calling the
skill missing.

Each bad path gets one `chat-skill-link` row under `registry`, which
makes the report unclean and the command exit 1. The link itself is
part of the contract, because a copy reads correctly on the day it's
made and goes stale at the next update, so `problem` separates
`missing`, `not-a-link`, `broken-link` (dangling or a loop),
`not-the-chat-skill` (it resolves, but not to a directory whose
`SKILL.md` frontmatter names `agentctl-chat`), and `unreadable`. The
check opens only a regular file and reads only its head, so a doctor
run can't hang on a pipe. It doesn't require any particular target
path, which leaves a submodule, a symlinked checkout, and a checkout
under another name all fine.

Both editions answer this way, with the same codes and wording. The
setup skill links `agentctl-chat` when the owner connects chat, tells
whoever connects a deferred bridge to add the link before its first
run, and verifies both paths in its read-only phase.

# Acceptance Criteria

- [x] Doctor names each missing or wrong chat skill path for a bridged team, in both editions.
- [x] Setup's shape, two real directories, and user-level links are all clean.
- [x] An unbridged team, and a registry that isn't a team's, owe nothing.
- [x] Setup links the skill when chat is connected, deferred chat included.

# Notes

Doctor only knows a bridge discovery has proved. A bridge whose state
isn't under `bridges/` while the per-user index is off, and a bridge
whose first run hasn't registered it yet, aren't covered; setup's own
check is what catches the second of those. A registry under some other
name doesn't claim a harness around it, so nothing can say where its
agents look for skills and doctor doesn't guess.

Existing bridged teams with neither form will read unclean until they
add a link, in the harness or at user level. That's the point of the
change, and the row's `remedy` names both.
