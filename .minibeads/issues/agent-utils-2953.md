---
title: 'chat-bind-slack-mention-collision: a bind whose name starts with a workspace username is eaten by Slack mention rendering'
status: closed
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

1. `!@...` is one command token, and the bind parser reconstructs
   it when Slack substitutes inside it. When the bridge receives
   `!<@U...>-example-lane` (or the `!@<@U...>-...` spelling, with the
   labelled `<@U...|label>` form where supplied), the mention token
   is a proper prefix of a longer `!@` token — a hyphenated suffix
   follows immediately, with no whitespace separation — so for bind
   purposes it is a substitution inside that token, not a genuine
   user mention. The bridge reconstructs the full agent name as
   mention-username + suffix: candidates are registered names
   ending in `-suffix` (the labelled form counts as its exact
   `label-suffix` candidate only), each verified by its full prefix
   before the suffix as the hypothesised username, so a hyphenated
   username reconstructs whole. Every candidate is classified from
   the bridge's user directory as verified (its username resolves
   to the mentioned user), excluded (the directory answered
   definitively against it), or unresolved (no usable answer);
   verification is complete only when no candidate is unresolved,
   and a partial verification is undecided, never a mismatch.
   Excluded candidates are removed; an unverified bind is only the
   sole remaining unresolved candidate. A
   mention token that is not part of a longer `!@` token (plain
   mention text, or `!<@U...>` with no hyphen suffix) is a
   standalone genuine user mention and keeps its existing
   behaviour; it is not a bind.
2. The collision is surfaced at bind time instead of falling
   through silently, and agent creation / rename do not warn or
   refuse. A reconstructed bind's ack notes how the name was
   reconstructed: directory-verified binds may name the rendered
   username; an unverified ack says the username is unconfirmed,
   names the sole remaining suffix match, and gives the `!end`
   recovery. A bind that cannot be reconstructed — no candidate,
   every candidate excluded, multiple verified candidates, or a
   partial verification the directory has not decided — gets a
   reply naming the collision, the reconstructed name or pattern,
   the candidates and what the directory did and did not decide,
   plus the rename workaround, and states that nothing was bound
   or delivered; an undecided reply invites a retry. In an
   already-bound thread the reconstruction notice is posted but
   the target changes only after `!end`. Replay accepts a
   pre-fix unstripped boundary/request as mention-equivalent, so
   an upgrade replay neither wedges nor duplicates a binding or
   delivery, and the collision post's operation ID is namespaced
   away from the ordinary bang answer. Bind-time surfacing is where this
   belongs: `agentctl start` and rename have no workspace user
   directory, so they cannot know a name's first token is a
   workspace username; the bridge does, at bind time.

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
  (unknown mention user, unknown reconstructed agent, or genuinely
  ambiguous candidates) replies with the collision explanation —
  naming the reconstructed or unknown name (or the `*-suffix`
  pattern for the bare form), the candidates, and the rename
  workaround, and stating that nothing was bound or delivered —
  instead of silently falling through to the default route.
- The collision is surfaced at bind time (the ack note on a
  reconstructed bind and the collision reply), not at agent
  creation or rename: `agentctl start` and rename have no
  workspace user directory, while the bridge does at bind time.
- A standalone genuine user mention — plain mention text, or
  `!<@U...>` with no hyphen suffix — still behaves as a mention,
  not as a bind.
- The user directory used for resolution is the bridge's existing
  one; no new persisted state beyond what the directory already
  keeps.

# Notes

## Resolution notes

- Replay is a no-op for mention binds at the current cursor. When
  the stored boundary guard matches the offered message under the
  canonical fingerprint admission computes now, or under the legacy
  unstripped fingerprint a pre-fix bridge stored, mention
  re-resolution is skipped entirely. The guard match itself is the
  skip condition, so fingerprint-less bare binds (no message, no
  stored request, nothing stripped) are covered too: a bare replay
  posts nothing, a bare legacy replay creates no binding, and a
  directory answer that changes between commit and replay cannot
  flip a committed collision into a binding on replay.
- The replay no-op covers every `!` command, not only mention
  binds. Re-deriving a command's effects from the post-batch state
  is unsound for any interleaving in the batch: a bind followed by
  `!end` in one batch leaves an ended binding, so a re-run end
  finds no target and posts "not bound" under the original end
  post's deterministic operation ID — a different body under a
  reused ID, which the Slack helper ledger rejects as an operation
  conflict, wedging the bang-post queue. Seeding in-batch
  candidates from guard-matched binds cannot repair the end of a
  binding opened in an earlier batch, and ended records name no
  ending message, so that case cannot be told apart from an end
  of an unbound thread. Skipping every guard-matched command is
  sound because admission writes the bang post files and the
  thread bindings before the checkpoint that stores the guard, so
  the guard match proves the effects are already durable: replay
  posts nothing and changes no binding state for bind-then-end,
  bind-end-bind, plain and mention binds alike, and end-only
  batches.
- Pending bang posts flush independently of the replay admission's
  return value and of active bindings. A guard-matched replay
  returns no posts, so a flush keyed on the admission's posts (the
  provider worker) or gated on an active binding (the owner-loop
  auto-unbind sweep) stranded the post files a crash left pending
  after the checkpoint: bind-then-end, end-only, help-only, and
  who-only batches waited for an unrelated bang batch or binding.
  The provider worker now flushes after every admission in the
  same pass, and the sweep flushes before it examines bindings
  (a notice the sweep queues still flushes in that sweep). The
  flush itself is unchanged: stored bodies send once under their
  original operation IDs in stored order, a file is deleted only
  once the provider accepts its post, and a failed flush is only
  logged, losing no file and holding back no batch notice.
- Cross-version message comparison is one-sided (equal, or equal
  after stripping one side), because stripping is not idempotent
  when the bind message itself starts with a mention-bind token.
- Directory classification excludes only on a definitive answer.
  The Slack helper splits the completed-lookup/no-unique-person
  outcomes (not exactly one person, or no Slack user ID) into the
  non-retryable code `directory_no_unique_person`; unreadable
  directory responses stay `directory_unreadable` and classify as
  unresolved, never excluded. Failure codes travel as free-form
  lowercase slugs copied verbatim by the bridge's wire decoder, so
  the new code needs no allowlist change, and a pinned older
  helper's `directory_unreadable` maps safely to unresolved: it can
  bind unverified as a sole remaining candidate or leave the bind
  undecided, but it cannot exclude a candidate.
- Bound-thread divergence is intended. A plain `!@other <msg>` in a
  bound thread delivers that one message to the explicitly typed
  name, with no binding change and no notice (pre-existing plain
  behaviour, unchanged). A mention reconstruction in a bound thread
  is refused with a notice and delivers to neither agent when it
  names a different agent, because the reconstructed target is
  inferred from a substituted mention token rather than typed in
  full; routing to a guessed agent would be silent. Naming the
  bound agent confirms the unchanged binding and delivers.
- A labelled no-candidate reply names the exact labelled
  reconstruction (`label-suffix`) as the unmatched name instead of
  framing the refusal around the suffix.

Verified on main: mention tests 30 pass.
