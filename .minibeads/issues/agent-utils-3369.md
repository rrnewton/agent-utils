---
title: 'change-classify-cli: every command answers --json, and half a command line no longer classifies'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- change-classifier
- cli
created_at: 2026-12-23T02:33:39+00:00
updated_at: 2026-12-23T02:33:39+00:00
---

# Description

[galaxy-preview mu-shadow] The CLI cleanup plan for the rest of the suite
gives `dirsize` and `change-classify` an hour each, and #3368 dirsize-cli
took the first. This is the second, chosen because it's the smallest slice
left that's disjoint from everything in flight: no recent branch touches
the crate or its guides, and the only library
caller is the merge queue, whose code this doesn't touch at all. farmd
work is frozen, which is why nothing here goes near it.

A recount at the pinned base found the familiar shape. The parser builds
the help, the embedded guides are links to the documented files,
`--version` names the recorded commit, the guides are commands rather
than flags, and `classify` already answers `--json` with a refusal
document at 3. What hadn't shipped was the rest of the shared contract.
`glob` and `check-vectors` had no `--json` at all, so a script read an
exit status or parsed `FAIL` lines, and every exit-status-2 failure left
a `--json` caller with prose on standard error and an empty standard
output, whether the parser refused the line or a policy, a node list or
Git did.

Two lines also did work while dropping half the request, which matters
more here than it would elsewhere, because somebody selects tests from
the verdict. `--head` and `--repo` carried defaults, so naming either
beside `--paths` classified happily and said nothing about the
repository you meant. `-` beside another path quietly classified a path
called `-` instead of reading the listing you'd piped in, which gives
`full` for the unknown path and therefore looks safe while being wrong
about why.

The number is surveyed rather than inherited. Issue files that have ever
existed in reachable history run through 3368 apart from a placeholder,
with main itself stopping at 3353 and 3354-3368 in other lanes, which
is easy to miss if you read only main. Commit messages across every ref
don't cite 3369 as an issue, and no worktree carries a file for it. The
survey is local, since a hold bars GitHub writes and this slice makes no
GitHub call at all, so if an in-flight claim exists that none of those
sources holds, the lane takes the next absent number instead.

# Design

- `--json` is global, and the established shapes don't move. It stands
  before or after the command, which is the template the plan draws and
  what the earlier slices shipped. The classification keeps its exact
  keys with no schema and no wrapper, because consumers already read
  that object and the merge queue shares the library behind it, and the
  unknown-node refusal keeps `{"refused": "unknown-nodes", ...}` at 3.
  The new documents are the ones that carry a version:
  `change-classify-glob/v1` naming the pattern, path and `match`, and
  `change-classify-vectors-check/v1` with `checked`, `failed` and each
  failing case. Both print at the status their report earns, since a
  glob that didn't match is the no you asked for and failing vector
  cases are what you ran the check for. An empty list from standard
  input stays a `full` verdict at 0 for the same reason.
- Every exit-status-2 failure under `--json` prints one
  `{"schema": "change-classify-error/v1", "command": ..., "error": ...,
  "exit_code": 2}` document, with the words still on standard error. The
  shape follows the earlier slices. The parser raises half of these
  itself, so `try_parse` answers the document for everything it sends
  to standard error and then prints its own message, suggestions
  included, rather than a paraphrase. `command` is null when the line
  never named one: `--json` is the only word that can stand before a
  command and leave a line to judge, so leading copies are skipped and
  the next word decides, while an unknown flag standing first blames no
  command instead of guessing at one further down. Only the exact
  `--json` before `--` counts, because after the separator that word is
  a pattern, a path or a file name, and the prescan reads `OsString`s
  throughout, because `std::env::args` panics on a policy path that
  isn't UTF-8.
- A contradictory `classify` line refuses before any file is read.
  `--head` and `--repo` become options whose defaults apply only beside
  `--base`, so their presence is the request and an explicit
  `--head HEAD` refuses too, as does `-` beside other paths in either
  order. That's breaking, named as such and bumped as a minor below
  1.0, because those lines used to succeed. Nobody in this repository
  spells either form — the caller grep found the merge queue on the
  library, the tests, and the guides' own examples — and a consumer
  outside it who does spell one now gets the refusal by name instead of
  a verdict from half a line. The library, the golden vectors, every
  verdict and every exit status are unchanged.
- There's no discovery, no `adv`, no dry run and no launcher, and each
  absence gets its reason in the help. No marker a walk up from the
  current directory could trust names the policy file, so `--policy`
  always spells it out. The tool only reads, and three working commands
  beside the guides don't hide the daily one. Whether experimental
  tools get launchers is the owner's decision in the plan, whose
  default is no new packaging promises. The editions inventory omits the
  crate too, and I wrote that entry first and then took it back out: the
  entry itself passes its checker, but `validation/editions.json` selects
  409 validation steps, browser suites included, where the tool alone
  selects 39. An inventory line shouldn't cost a full contract
  on its own, so it belongs with a change already paying that price, and
  the entry wants the crate's name rather than the binary's, because the
  checker requires a tool with no entrypoints to name a tracked crate
  directory.
- Residue stays where the plan puts it. `merge-queue` and
  `pr-landing-planner` are the rest of this group and neither is small,
  since one lands commits and its guards outrank its help.
  `tick-hub`, `agent-usage` and `run-agent-prompt` still owe the
  conformance the agent-teams group promised them, the editions
  inventory still omits this crate beside the chat plugins and vibe-talk
  for the selection reason above, and repeated
  value flags keep whatever the parser does with them today.

# Acceptance Criteria

The tests drive the real binary. They pin the glob document exactly on
both sides of the command and at both statuses, the vectors document
passing and with one tampered case named at 1, and the classification's
exact keys with the flag in either position. Every exit-status-2 failure
has its document parsed once — the tool's own, contradictory lines
included against a policy that doesn't exist so the needle proves no
file was read, beside the parser's unknown flag in every position
including before `--json`, a misspelling whose needle can only come
from the suggestion, a missing value, a missing required option, a
conflict and missing or extra positionals — with exact keys and a needle
checked in the document and on standard error. The same lines without
the exact flag leave standard output empty, `--json=true` and the word
behind `--` included. A policy path that isn't UTF-8 still classifies,
help and version stay text beside the flag, and a last case holds every
help text and both guides to the parser's flags, git's example flags
named as the only extras. Unit tests cover the prescan and the
contradiction rule directly.

No cargo ran locally, so the Rust rests on rustfmt, a standalone compile
and clippy pass over the extracted prescan, contradiction rule and test
helpers, and reading the pinned clap source for the global argument and
the error behaviour the binary tests assume. The issue, client-name,
confidential-name, documented-defaults, editions and tool-version
checks pass locally, and the editions checker passed on the entry this slice set aside. The farm's selected validation is the real proof,
the gate in position is owed after it, and nothing outside
change-classifier is touched.
