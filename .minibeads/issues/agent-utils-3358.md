---
title: 'agent-teams-cli-slice1: one command table, per-command help, and a JSON answer for every failure, with no renames'
status: open
priority: 1
issue_type: feature
assignee: mu-shadow
labels:
- agent-teams
- cli
created_at: 2026-12-22T10:44:19+00:00
updated_at: 2026-12-22T10:44:19+00:00
---

# Description

[galaxy-preview mu-shadow] Agent-teams' help was one hand-written string
beside its parser, and the two had drifted apart in every way that kind of
arrangement allows. A recount at the starting commit found 32 commands plus
`--version`, where the inventory behind the plan said about 31, and five relay
commands -- `ban`, `unban`, `alarms`, `keygen` and the whole `quarantine`
group -- existed only in a dispatch error and in other commands' output.
`help [CMD]` ignored the topic entirely, `send --help` died with a usage
error although the skill has always taught that spelling, and `topology` was
the one command with help of its own. Three commands advertised `[--json]` and
ignored it (`retract`, `pump`, `relay confirm`), three more honoured it without
saying so, and six were JSON-only while their help implied a text mode. The
exit table omitted 1, several states per code, pump's numeric maximum, and
the fact that an unknown ID is 76 in text `status` and 75 in `status --json`.

Two parser behaviours mattered more than the drift. The global scan walked the
whole line and took `--json`, `--teams`, `--routes`, `--state-dir` and
`--version` out of anything, including an option's value and everything after
init's `--argv`, so `--text --version` printed a version instead of sending a
message and a command deliverer couldn't have a flag of its own spelled like
one of ours. And a script had no JSON form for failure: settles and refusals
answered documents at 65 and 75, then a usage error, a backpressure refusal
at 77, or a same-key retry made the caller parse prose. One service caller in
production already regexes that retry line, which is the clearest evidence the
gap is real rather than theoretical.

This is slice 1 of the CLI cleanup for agent-teams, beside #3350
agentctl-cli-slice1, #3352 farmd-cli-slice1 and #3356 dagrun-cli-slice1, and it
renames nothing. The caller grep shaped the boundaries before code did. The
deliverer generates `drain-one ... --state-dir DIR` with stdout discarded, so
restricting globals to before the command would have broken delivery on
arrival silently; the watcher pumps `--deferred` and throws both streams away;
bridges run `relay-in` with a `--thread-reply` the help never listed; enrolled
authorized_keys lines on other hosts carry `serve --stdio`; and an
acknowledgement template spells `send --kind reply --in-reply-to ID`. Help
isn't the full surface here, which is why this slice documents the hidden live
flags instead of building a checker from the help it replaced.

The number is surveyed rather than assumed, and the first survey was
overtaken the same day, which is exactly the case it anticipated. This
lane took 3357 when 3350 through 3356 were the only issue files in range
across 1,837 refs, and dagrun's slice 2 took 3357 too (`7deec5a608`,
`dagrun-cli-slice2`), neither commit descending from the other. A cold
review caught it, so the lane re-surveyed on 2026-12-22 and moved: across
1,847 refs the only issue files added at 3350 or above are 3350, 3351,
3352, 3353, 3354, 3356 and the two 3357s, with 3355 held by a renumbered
vibe-talk bug, no commit since December cites anything from 3358 up, and
none of the 425 registered worktrees holds such a file. 3358 is the next
absent number, and nothing else here moves.

# Design

- One command table drives everything a reader can see about the surface. A
  row carries the name, which job the command belongs to, its top-level
  summary, its subcommands, how it answers `--json`, and its help text. The
  top-level help renders from it, grouped by job -- messaging, looking,
  setup, the relay, ledger repair, the commands routes and bridges run, and
  learning more -- with every command still at the top level, because
  grouping says which commands are yours without moving any of them. The
  row carries its handler, so the dispatch runs from the table too and a
  row whose arm was never written doesn't compile, and the subcommand
  lists in the `relay`, `ssh`, `link` and `topology` usage errors come from the same rows. Rust is the only
  edition and there's no differential to keep agreeing; `validation/editions.json`
  already says so, and this slice doesn't invent a mirror to have one.
- Per-command help exists at last, and it documents the parser that runs
  rather than the one the old help wished for. `help [CMD [SUBCOMMAND]]` and
  `<command> --help`, immediately after the command or a known subcommand in
  the position that command spells it -- `accepts FLEET add-kind --help`,
  `relay quarantine list --help` and `relay --team T status --help` all
  count, while a `--help` after an argument belongs to the command --
  print flags, the JSON form, and the exit codes that command returns, with
  the message-state mapping spelled once so `send`, `status`, `receipt` and
  `pump` can't describe 65, 75 and 76 differently. Hidden live flags are
  named (`send --in-reply-to`, `reply --from-team`, `body --raw`,
  `resolve --team`, `relay-in --thread-reply`), documented-but-ignored ones
  are explained rather than dropped (`serve --stdio`, `accept --team`), and
  the purity claims got honest: `receipt`, `status` and `seen` reconcile
  before answering, `relay alarms` can deliver notices, `resolve` doesn't
  check for a human, and `announce --print` creates a key. An unknown help
  topic exits 2 naming what exists, which is a change worth naming, since it
  used to print the full help under a name that wasn't a command.
- `--help` and `--version` work in command position only, and an option's
  value belongs to the command. This is the breaking part, in the same shape
  farmd's slice took. `--text --json` is a message whose text is `--json`,
  everything after `--argv` is the deliverer command exactly as typed, and a
  `--version` late in a send is an argument the send doesn't know rather than
  a version that swallows it. The handlers' own flag readers skip values
  too, since a handler that re-scanned the raw line would resurrect exactly
  what the global scan shielded -- `--text --queue-anyway` overriding
  backpressure with a message body is the case a cold review found -- and
  init splits the deliverer command off before any other read, through the
  same shielded flag reader, so a `--argv` an option took as its value
  stays that value and the registry beside it survives; join reads the
  same head, and the deliverer's flags can't grant a sender or pick a
  registry, while a registry declaration keeps the command it was given instead of discarding it. Topology keeps its older, wider help rule,
  because it's the precedent callers already have. The globals themselves
  still stand on either side of the command, since production spells them
  both ways and a cleanup isn't a licence to break the deliverer for tidiness.
  There's no `-C` and no discovery: the configuration is this host's, found
  the same way from any directory, so the help names the environment
  variables a user may actually set instead.
- Under `--json`, stdout is one document and nothing else, including where a
  command prints and then fails. A failure is one
  `agent-teams-error/v1` document -- schema, command, code, the whole message,
  exit code -- with the same line still on stderr. It carries no message `id`
  and no `state` on purpose, because a service caller reads those fields from
  any JSON a send prints and a backpressure refusal that queued nothing must
  not read as custody. A bare `--json` is that document rather than a usage
  page. Documents that existed keep their fields, bare arrays included, since
  something is parsing those today. The gaps close where they were:
  `retract`, `pump` (walks, skips and the refused hint in uniform rows --
  every field on every row, a null exit code where nothing was walked --
  plus the held lock)
  and `relay confirm` answer documents, a same-key retry answers JSON with
  `"retry": true` and the retry phrase inside it so the caller that regexes
  that phrase keeps working through its JSON path, and a refused or re-keyed
  `relay trust-key` is one document instead of prose, or prose in front of a
  document. `seen`, `prune`, `resolve`, `init`, `join`, `link status|up|down`
  and the relay mutations gain versioned documents carrying what their text
  carried; `link status` in particular stops embedding JSON in a line, and
  `join` nests init's document so a failure over teams.json can't follow a
  printed success. `--version` under `--json`, in either order, answers `agent-teams-version/v1`.
- Some output isn't ours to reshape, and those commands refuse `--json` by
  name before doing anything, with the refusal itself as the error document.
  The reasons differ and they're worth keeping apart. `body` is byte-exact,
  `hook` output becomes prompt text, `serve` stdout is the wire format,
  `drain-one` prints nothing for a discarded stdout, `ssh enroll` prints a
  line for another system's file beside ssh-keygen's chatter, `link run`
  never returns, `relay setup` is a walkthrough, `relay announce --print`
  prints the post itself, and the guides are documents. A refused enroll
  makes no key and a refused body writes no file, which the tests prove from
  the state directory rather than from the message.
- Exit codes keep their meanings, all of them. 65, 75, 76 and 77 don't move,
  pump keeps its numeric maximum, protocol commands keep answering 0 for
  refusals, and the unknown-ID asymmetry between text and JSON `status` is
  pinned by tests and documented in both commands' help instead of quietly
  aligned, because a caller may already branch on either side of it. Unknown
  flags still aren't refused and extra positionals are still ignored: help
  isn't the full surface, operators copy it, and enrolled lines on other hosts
  carry spellings this host can't rewrite. `--wait`, `--via` and `--jump-to`
  are read by nothing and stay anyway, since dropping them would turn the token
  they eat into a positional that shifts a command's arguments.

# Acceptance Criteria

- A table test holds the surface against itself: 33 rows with unique names,
  top-help rows exactly the table under their group headings, no `adv` promised
  before it exists, every subcommand named in its command's help, the five
  relay commands the old help missed present by name, and every non-document
  help carrying `--json` and an exit section. The top level can't drift,
  since each row carries its handler and `--version` is the one row without
  one; the hand-written verb matches inside relay, link, accepts, ssh,
  topology and quarantine are invoked verb by verb instead, because help
  returns before any of them runs. The new documents are tested with
  something in them -- a walked, skipped and refused pump entry, the held
  lock, a stale and then an up link, confirm unconfirmed and confirmed, a
  posted announce, a re-key, resolve, a joined team, a held quarantine post
  and a possibly-delivered part -- and the state-directory cases name a
  second directory and read the lock and log it left there.
- Help positions have cases for each place the flag can land: alone, through
  `help`, after a command and a subcommand, as an unknown topic, and late in
  the line belonging to the command. `--text --json` and `--text --version`
  send those bodies, and `--argv` keeps a deliverer's own `--json`, `--teams`
  and `--version`, proved from the declaration it wrote.
- `--json` purity is asserted by parsing stdout, not by reading it. A missing
  command, an unknown command, a usage error, a configuration failure and an
  unknown subcommand each produce one error document with the message still on
  stderr and no `id` or `state` in it. A retry, a key conflict at 65, `check`
  at 1 and a refused `trust-key` each stay one document, and the unknown ID
  keeps 76 in text and 75 in JSON. Refusals for documents, protocol, `body`,
  `ssh enroll`, `link run`, `relay setup` and `announce --print` arrive before
  any effect.
- Old spellings keep working in the shapes callers actually generate: globals
  before the command, `--json` leading and last, flags in any order, extra
  positionals, `relay setup --repo-url`, `serve --stdio` with its banner, and
  `probe` without a flag.
- Agent-teams moves to 0.7.0 in every copy -- manifest and lockfile -- because
  help and version positions change behaviour below 1.0, not as a patch. The
  changelog names those changes as breaking, the weekly index gains its line,
  and the embedded guides, their copies under `common/docs/`, and the
  agent-teams skill teach the grouped help, the flag positions and the JSON
  answers in the same commit. The two guide copies had already diverged before
  this slice and it doesn't pretend to reunite them; the new section and the
  exit table are the same text in both.
- The path-selected contract gates the exact final tree. A red that also
  reproduces at the untouched base isn't this change's to waive silently, and
  a run over a predecessor tree classifies reds without standing in for it.

# Notes

[galaxy-preview mu-shadow] What this doesn't do is most of the plan, on
purpose. `adv` tiering with hidden aliases is slice 2, and the plan's own
candidate list is ready for it: routes, ssh links, relay administration and
the group this help now labels "run by routes, bridges and deliverers" are
protocol wearing a CLI's clothes, while sending, reading and checking who
exists are the everyday work. Sugar waits for a repeated sequence that proves
the need, and no alias is removed anywhere. The cross-team companions the plan
groups with this tool -- `tick-hub`, `agent-usage` and `run-agent-prompt`,
each owed conformance and one honest line about cost -- aren't in this commit,
since folding three more binaries' versions and changelogs into a slice whose
risk is a messaging protocol would blur exactly the boundary that makes it
reviewable; they're the next bounded piece rather than a footnote here.

Smaller things also stayed out, each because the caller grep said so. `show
--json` still narrows only `accepts_from` for a named fleet and drops route
warnings, `relay status` text and JSON still carry slightly different facts,
`join` still falls back to a fresh skeleton where teams.json won't load, and
`init --deliver` still accepts any string. Those are behaviours with callers or
with recovery stories, not help drift, and a help slice that quietly fixes them
would be hard to review for the wrong reason. Nothing about state formats, the
exactly-once ledger, the wire, signing, sender proof, or an exit code's
meaning changes anywhere.
