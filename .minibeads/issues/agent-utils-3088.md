---
title: 'claude-folder-trust-answer: a first Claude launch in a new directory parks on folder trust, and only a caller may answer it'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-15T18:01:09+00:00
updated_at: 2026-12-15T18:01:09+00:00
---

# Description

[spacecraft-preview] A Claude Code lane launched for the first time in
a new working directory shows Claude's folder-trust dialog ("Quick
safety check: Is this a project you created or one you trust?", `1.
Yes, I trust this folder`, `2. No, exit`), and the lane goes no
further. Two ways out were named when this was filed: trust the
directory before the launch, or answer the menu through agentctl.
The audit below finds that only half of the second is agentctl's to
decide on its own. A caller asking for one option is an ordinary
form answer, like the permission prompt #2011
agentctl-claude-permission-answer made answerable. Choosing `Yes`
unasked, or writing Claude's persisted trust before the launch, is
a trust decision, and this repository's precedents put those with
the owner: #1932 agentctl-muse-hooks-trust-auto-decline answers
Muse's hooks dialog only under a profile setting whose built-in
answer declines, with "trust only when a setting explicitly says
so", and #2421 agentctl-asks-never-block refuses permission prompts
because approving needs a person. This commit therefore delivers
the explicit answer and a launch error that names the dialog, and
the issue stays open for the automatic policy, a live capture, and
the launch identity seam that policy would need. 3085, the number
first suggested, already belongs to another lane's branch, so this
takes 3088, past the numbers the lanes beside it were likely to
take; assembly may still need to renumber it.

## What the code already did

Detection existed in both editions, but it stopped work rather than
helping anyone finish it. The loose recogniser (the question and
`Yes, I trust this folder`, plus `No, exit` where a send is
concerned: `trust_prompt` and `trust_prompt_with_refusal` in
`rs/agentctl/src/harness/claude.rs`, `relay_trust_prompt` in
`py/agentctl/client.py` and its copy in `py/agentctl/subagents.py`)
stops a root-relay launch (`start_relay_agent`), a tmux launch
(`tmux_run_program` in `rs/agentctl/src/term.rs`), and any checked
pane Herdr reports idle, each with "workspace trust prompt requires
human attention; no input was submitted". The watcher's approval
phrases include the accepting option, so a running lane is reported
as a blocked episode, while its strict permission refusal
deliberately does not accept the dialog, because refusing it would
quit the harness.

Two gaps made that a stall an operator could not clear through
agentctl:

- The Claude form classifier (`rs/agentctl/src/harness_tui/claude.rs`,
  `py/agentctl/harness_tui/claude.py`) reads any selection whose rows
  mention trust as `menu_or_picker`. `agentctl prompts` therefore
  couldn't name the dialog's options, and `agentctl answer` refused
  it outright, leaving raw keys typed into the pane as the only way.
- A native Herdr launch is the ordinary Claude path, and Herdr owns
  that wait: `start_agent` hands `herdr agent start` the whole
  startup timeout, unlike Codex, whose wait agentctl caps before
  watching the screen itself. When Herdr timed out, the error quoted
  the agent kind, the status, whether the name was applied and the
  last six screen rows, so a routine first launch read as an
  unexplained stall with its remedy nowhere in the message. The
  `launch_failure` hint that names a known cause ran only for
  failures that weren't timeouts.

# Design

## Delivered here

The exact dialog is now a blocking question in both editions, pinned
by shape rather than by its body: its question starts its own row
with the explanation free to follow it there, plain explanation rows
are the only thing between the question and the options, the options
are exactly `1. Yes, I trust this folder` and `2. No, exit` on
neighbouring rows under one cursor, a selection footer comes last,
and the whole form sits at the screen's bottom within twenty rows.
Anything less exact keeps the classification it had. That last part
matters more than it looks: a dialog quoted in a transcript above a
live composer must stay a quote, and an idle lane that merely
discussed folder trust must not turn into a menu. The older "Do you
trust the files in this folder? / Yes, proceed" wording the test
corpus carries isn't accepted either, because no production guard
knows it as a current screen.

`agentctl prompts` can therefore name the dialog, and
`agentctl answer NAME --option N` submits the caller's option once
through the existing guarded flow. That flow is why this half needs
no new policy. It re-reads the pane under every key, refuses a
changed question with nothing further typed, never retries an
uncertain submission, and its recipient checks pin the recorded
pane and working directory before any input, so a caller can't
trust a directory by aiming at a name that now means another pane.
Choosing `No, exit` stays the caller's to choose, though the flow
can't verify a dismissal into a composer that never comes, so that
answer reports its outcome as uncertain rather than pretending.

A native launch Herdr times out on now names the dialog before the
observation, in both editions, using the same loose phrases as the
send guard. The error says agentctl doesn't trust a folder on its
own, fills in the prompts, answer and promote commands for that
agent, offers the pane itself as the fallback, and states plainly
that no brief was delivered. The harness support matrix and the user
guide move with it; the guide's claim that permission dialogs aren't
answered by these commands hadn't been true since #2011, so that
paragraph now says what the commands actually do.

## The decision that remains

Automatic trust isn't decision-free, and the nearest precedents point
in different directions, which is itself worth recording. Agy is the
counterexample: its adapter trusts the resolved launch directory on
every start (#3009 agentctl-agy-slot-trust). What makes that a
smaller decision is that agy's `--settings` takes session-only
settings that are never saved, so the trust dies with the launch and
covers exactly the directory the caller named. Muse's
`--trust-workspace` is an operator's own flag in a profile, and
profiles are owner-controlled launch policy that agentctl never
invents or rewrites. Every Claude profile already carries a
permission-bypass flag (#1822 agentctl-profile-requires-bypass), so
it's fair to argue the owner has decided a launched lane may work
unasked — but permission bypass and folder trust aren't the same
grant, Claude asks them separately, and answering `Yes` records
trust for that directory in Claude's own persisted state, well past
the lane that prompted it.

Pre-trusting is the weaker of the two routes, and I'd recommend
against it outright. Agentctl knows no session-only Claude trust
argument and no supported writer for Claude's persisted trust, in
the sense that `muse plugins approve` writes Muse's hook trust
(#1972); the rule that came with that work is that agentctl never
edits a harness's files. Doing it anyway would mean writing a global
configuration Claude itself rewrites as it runs, so a correct writer
needs its locking and schema, the exact key form for a directory
(canonical or as launched, symlinks, a slot's box view of the same
tree), and the right configuration root under `CLAUDE_CONFIG_DIR` or
a boxed home. Nobody inspected a live configuration file for this
work, and a schema guessed from memory isn't a basis for writing
one. Answering the dialog at least lets Claude record its own
decision through its own writer, for the directory it is actually
showing.

If the owner wants that answer made automatically, the shape #1932
set is the one to follow: a setting in `.agentctl/profiles.json`,
per profile then registry default then a built-in that only reports,
an invalid value refusing at load, the strict recogniser above as
the only form ever answered, one answer per launch with the decision
and its source logged, and the brief delivered only after a composer
proves the dialog left. Three things in that shape are decisions
rather than plumbing. The setting's name and whether it covers any
directory a profile launches in, or only a slot or box agentctl
itself resolved, decides how wide the grant is. Whether the watcher
may also answer a lane it finds parked, as it does for hooks trust,
or only a launch that just started the pane, decides whether a
directory can be trusted long after anyone chose it. And the native
Herdr path needs real work before any setting can act there at all,
because Herdr doesn't return control until its wait ends: agentctl
would cap that wait as it does for Codex, then watch the screen,
answer, and still prove the agent's name, terminal and process
before calling the launch ready, without making slow ordinary
starts fragile. Relay and tmux launches already poll the screen and
would be easy; shipping only those would make the setting mean
different things by isolation, which is worse than not shipping it.

The same identity seam limits today's remedy, and the docs say so. A
record whose recipient proofs don't hold — a native timeout that
left the pane unnamed, or an asserted session the pane doesn't
report because Claude hasn't started one yet — refuses `prompts` and
`answer` before any key. Answering that pane through agentctl needs
a proof the launch itself records, such as the pinned harness
process the relay path already persists, and that's part of the
native-start work above rather than a loosening of the recipient
checks, which shouldn't be traded away for convenience.

# Acceptance Criteria

- The exact folder-trust form is a blocking question in both
  editions, `answer` submits the caller's option once from either
  cursor position, and near misses — a quote above a composer, a
  renamed or third option, options that aren't neighbours, no cursor
  or two, no footer, a second question or rule inside the form — get
  no key.
- A native launch timeout on the dialog names it, its remedy and the
  undelivered brief in both editions, and the same screen under
  another harness kind isn't interpreted.
- The harness support matrix and the user guide state the new
  support and its limits in the same commit.
- Remaining: the owner decides whether a profile setting may answer
  the dialog automatically and on which launches; a live capture
  replaces the reconstructed fixture; the native start learns to
  watch, name and pin a launch Herdr hasn't finished, so both the
  automatic answer and `answer` on an unnamed pane have an identity
  to stand on.

# Notes

[spacecraft-preview] The fixture isn't a live capture, and its
README says so: the question and both options are the exact phrases
the production guards already matched, while the explanation rows
around them are reconstructed in that dialog's shape. That's why the
recogniser pins the question, the options and the form's place at the
bottom rather than the body. A pane narrow enough to wrap the
question itself still won't be recognised, exactly as the send guard
already missed it; a live capture is what would justify widening
either one. No real lane was launched and no live Claude
configuration was read or touched.
