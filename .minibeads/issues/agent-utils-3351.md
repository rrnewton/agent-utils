---
title: 'agentctl-cli-slice2: adv tiering with hidden aliases, so the top level stays the daily commands'
status: open
priority: 1
issue_type: feature
assignee: mu-shadow
labels:
- agentctl
- cli
created_at: 2026-12-21T09:35:24+00:00
updated_at: 2026-12-21T09:35:24+00:00
---

# Description

[galaxy-preview mu-shadow] Slice 1 (#3350 agentctl-cli-slice1) grouped the
help and moved nothing, which left agentctl's top level listing every verb
a coordinator might type in an incident beside the dozen it types all day.
This slice tiers the surface: the daily commands keep the top level, and
the rest move under `agentctl adv` in five groups. Every moved command
keeps its old spelling as a hidden alias, because units, timers, other
programs in the suite and prompts sitting in queues all spell the old
form, and a cleanup that breaks its callers on the day it lands isn't one.

A caller grep corrected the plan before code did, in three places.
`migrate` isn't Python-only, since nothing has been for a long while, so it
needs no such help line. `chat sent` and `chat thread` are everyday verbs —
the reply loop is `reply`, then `sent` to confirm, and the bridge prints
the `sent` command into prompts — so they stay with `reply` rather than
joining chat administration. And the suggested dozen-verb `--help` isn't
this slice's end state: the plan's paragraph names delivery evidence,
naming internals, operations, recovery and chat administration, but not
`adopt`, `revive`, `drain`, `tail`, `inbox` or the rest of the daily
coordination surface, so the Rust top level goes from 87 visible commands
to 51 and no further. `history` stays with `tree` and `tail` too, because
a lineage of sessions isn't evidence that a message landed.

The number is surveyed rather than assumed, and the survey ran again for
3351 instead of inheriting slice 1's. It covered every local and freshly
fetched remote ref and the issue files that have ever existed in reachable
history, commit-message citations across all refs, the contents of every
unique issue blob, uncommitted issue files in every registered worktree,
and the in-flight claims on disk; the hits in range were vendored
changelogs and other projects' numbers, read one by one. If an in-flight
claim exists that none of those sources holds, the lane takes the next
absent number instead, and nothing else here moves.

# Design

- One tier table per edition, read by a prescan that runs after `-C` and
  canonicalises `adv <group> <verb>` to the verb the existing parser
  already owns. The same table drives the `adv` listings, prefix matching
  and the alias notes, and the help renderer filters moved names out of
  the top level and out of `chat`. The alternative was true nested
  subcommands, which would have meant duplicating or splitting enums whose
  irregularities slice 1 had just finished respecting: clap's global
  propagation, `restore-teams`' repeatable local `--registry`, bare `tabs`
  with flags and verbs, `services`' own globals, `chat` with a real `help`
  verb, `alarm`'s positional verbs, and Python's pre-parser scan. A
  prescan keeps one parser per edition, which is also what makes the alias
  guarantee trivially true. Its costs are real and accepted for one cycle:
  subcommand help may still show the old spelling in its usage line, which
  names a working alias, and `help adv ops watch` needs an explicit answer.
- The groups are slice 1's help groups, moved rather than reclassified.
  Rust moves 37 top-level commands and 30 chat verbs: `adv delivery` (8),
  `adv session` (5), `adv ops` (14), `adv recovery` (10) and `adv chat`
  (30), leaving 50 visible commands plus `adv` and a `chat` of ten verbs.
  A family moves with its verbs intact, because tiering a parent while
  scattering its children would be worse than either extreme. Hidden
  protocol doesn't move at all, in either edition — the hooks, the relay
  and runner modes, the `ExecStop` helper, the plugin argv — since
  rendered units and settings outlive a binary upgrade and argv there is a
  wire format.
- Python isn't a mirror, so its table is shorter and nobody should pretend
  otherwise. It moves 18 of its 57 registered top-level commands and five
  chat verbs, leaving 39 plus `adv` and a `chat` of seven, since its chat
  is the polling transport rather than a copy of the Rust bridge and has
  no `sent` or `thread`. `adv` lists only what that edition registers.
  The four names Python refuses by name without registering (`pacing`,
  `tabs`, `services`, `team`; `idle` is the fifth and stays at the top)
  refuse the same way under `adv`, exit 2 with no stdout, rather than
  degrading into an invalid-choice error. The 25 names it doesn't know at
  all gain no stubs here, because inventing descriptions for them inside a
  tiering slice would bury a parity decision in a help change.
- Prefixes work inside `adv` and nowhere else, at each token's own level,
  with an exact name always winning — `watch`, `migrate`, `restore`,
  `grant` and `retire` all prefix siblings, and a rule that made the whole
  word ambiguous would punish the person who typed it. An ambiguous prefix
  lists its candidates and exits 2 rather than guessing, and an unknown
  one names the group it searched. Scripts and skills always spell
  commands in full, and the docs never show a prefix as if it were a name.
- Aliases are invisible and byte-quiet. An old spelling prints nothing
  extra on stdout, ever; the deprecation note goes to stderr and only when
  stderr is a terminal, because callers that capture both streams would
  break on a note they never asked for. `-C` still stands only before the
  command, which now means before `adv`, and the other globals work before
  `adv` or after the full verb; an option in the middle is a usage error,
  since a shape the scan can't place must reach an error rather than run
  from the wrong registry. Nothing about output changes: defaults stay
  byte-identical, `--json` documents keep their schemas, an
  `agentctl-error/v1` document keeps naming the canonical verb, and exit
  codes keep their meanings throughout.
- Rendered units and printed exact commands keep the old spelling for this
  cycle. A unit outlives a binary upgrade and discovery reads its command
  line back, while a prompt persists in a queue and may be read by an
  older binary than the one that wrote it; tick-hub and agent-teams aren't
  edited either, since the aliases carry them and touching them would only
  grow the gate. The internal readers of somebody else's command line are
  the sharp edge, though, and each one learns the `adv` form in the same
  commit: services discovery classifies a hand-written canonical unit
  beside the rendered old ones, a bridge's legacy `--state` included; a
  lock report names the canonical verb for an `adv` holder rather than the
  useless word `adv`; the lean hook allows the exact full-name equivalents
  of what it already allowed and nothing else, since prefixes don't belong
  in a hook; and the cross guard unwraps `adv` before judging `chat`,
  where a miss wouldn't be a missing name but a differential case running
  the Herdr installed on the host.
- The harness verbs don't move. Their top-level help line should name the
  harness or mode they apply to, which only some of them do in the sentence
  the renderer takes, and running one against the wrong harness should
  refuse by name instead of half-working. That's an audit with tests
  pinning what it finds, not a rewrite, and no harness support matrix cell
  moves, because a spelling isn't a capability.

# Acceptance Criteria

- A table test in each edition holds three sets against the parser: the top
  level, the `adv` groups, and the chat split, hidden protocol included.
  A new command fails it until somebody decides which tier it belongs to,
  and a verb listed in two places fails it too.
- Help forms are covered where a person might actually type them — the top
  level, `adv`, each group, `chat`, `adv chat`, `adv ops watch --help`,
  `watch --help`, and in Rust `help adv ops watch` — with `--registry`
  still appearing in subcommand help, as the orientation differential
  requires. Chat administration help states what a verb does to a live
  bridge, since `jam`, `stranded`, `settle` and `held` get typed during an
  incident.
- Prefix and alias behaviour has its own cases: exact-wins for the names
  that prefix siblings, an ambiguous prefix asserting its candidate list
  and exit 2, an unknown group and an unknown verb, a top-level prefix
  still refusing, and alias tests on both a terminal and a pipe, since the
  whole promise is that one warns on stderr and the other says nothing
  anywhere. A `--json` alias invocation still parses as one document.
- Each command-line reader has a case of its own, and the differentials
  carry the shared ones: listings exiting 0 with empty stderr in both
  editions, one moved verb per non-chat group reached both ways with
  identical output, and the four Python refusal names refusing identically
  under `adv`. Chat is the awkward one, since the editions run different
  transports and the hermetic guard rightly treats every verb-shaped token
  under the chat group as chat. A differential therefore can't carry an
  edition refusal for `adv chat` at all, and it doesn't claim one: it
  covers the chat listings, a verb's help page reached both ways, the
  pointer in `chat --help` and the guard itself, while each edition's own
  tests carry the chat refusals and the runs behind them.
- The edges that already bite keep working: bare `tabs` with flags,
  `services` globals after the verb, `restore-teams` with repeatable
  `--registry` and no discovery, `team act` two levels down, `adv chat alarm
  ack` as a positional, `chat help ID` as a real command, and `--` text or
  a value option whose value is the word `adv`.
- Agentctl moves to 0.45.0 in every copy — manifests, runtime constant and
  lockfile — with the changelog entries and the guides, quickstarts and
  skills teaching the `adv` form in the same commit, the alias noted once
  per document and historical mentions left alone.
- The path-selected contract gates the exact final tree. A farm run on a
  predecessor classifies reds; it doesn't stand in for that gate, and a red
  that also reproduces at the untouched base isn't this change's to waive
  silently.

# Notes

[galaxy-preview mu-shadow] What this deliberately doesn't do matters as
much as what it does. No alias is removed and no rendered or printed
command changes spelling, for at least one release cycle past a clean
caller grep that includes timers and units on other hosts, not just this
checkout. The sugar verbs stay in slice 3, where the plan put them, and so
do a human-readable default and the no-project error, because live scripts
still parse the default JSON of `list` and `status`. Python gains no new
stubs and chat stays two transports, the legacy names get no verdict here
since retiring them is an owner's decision, and no other tool gets its
`adv`, because each one needs its own discovery-and-help slice first.
Nothing about state, schemas or exit codes changes anywhere: a CLI cleanup
that moves state isn't one.
