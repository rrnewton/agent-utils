---
title: 'dirsize-cli: a usage error answers --json, and the rows don''t move'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- dirsize
- cli
created_at: 2026-12-23T01:34:48+00:00
updated_at: 2026-12-23T01:34:48+00:00
---

# Description

[galaxy-preview mu-shadow] The CLI cleanup plan for the rest of the suite
gives dirsize an hour: one usage line, `--json`, and a note that
`--children` changes the JSON shape, or better, one shape that nests. A
recount at the pinned base found the better answer already shipped. The
rows nest, clap builds the help from the parser, the embedded guides are
links to the documented files so they can't drift from them, `--version`
names the recorded commit, and `quickstart` and `userguide` are commands
rather than flags. Most of this slice is therefore saying so plainly and
holding it in a test, because a cleanup that rewrites a working surface
to look busy would cost callers more than it bought anyone.

One real gap remained, and it's the unhappy path the shared contract
names. A `--json` caller whose command line was wrong got prose on stderr
and an empty stdout, whether clap refused the line or the scan did, so a
script had to parse words exactly when it needed an answer most. The
help also stopped short of three facts a caller needs: what exits 0, 1
and 2 each mean, that there's no project to discover, and when a guide
name is a command rather than a path. That last one surprised me. The
guide said a directory called `quickstart` needs `./quickstart`, which
is true only standing first, and it never mentioned `help` at all.

The number is surveyed rather than inherited. Issue files that have ever
existed in reachable history run through 3367 apart from a placeholder,
with main itself stopping at 3353 and 3354-3367 in other lanes, which is
easy to miss if you read only main. Commit messages across every ref
don't cite 3368, and no worktree carries an issue file for it. If an
in-flight claim exists that none of those sources holds, the lane takes
the next absent number instead.

# Design

- The rows keep their exact shape. The guide's own audit example reads
  `.[].children[]?` and the rust-only smoke greps the fields, while the
  skills and the harness scripts carry no dirsize caller at all, so the
  bare array is the stable surface and it gains no wrapper and no schema
  field. `--children` already nests rows of the same shape inside it. An
  incomplete scan stays rows at exit 1, because the rows are the report
  and an error envelope would throw away the findings the caller ran it
  for.
- A usage error under `--json` prints one
  `{"schema": "dirsize-error/v1", "command": ..., "error": ...,
  "exit_code": 2}` document on stdout, with the words still on stderr
  for whoever is watching. The shape follows the error documents the
  earlier CLI slices landed. Clap raises half of these errors itself, so
  `try_parse` answers the document for everything clap sends to stderr
  and then prints clap's own message, suggestions included, rather than
  a paraphrase of it. The scan's refusals — no path, a thread or children
  count outside its range — take the same route. Only the exact `--json`
  before `--` earns a document, since after the separator that word is a
  path and `--json=true` shouldn't turn the line it breaks into JSON.
  The prescan reads `OsString`s throughout, because `std::env::args`
  panics on a path that isn't UTF-8 and such a path scans fine today;
  a test scans one so that stays true.
- `command` is null for the scan, which isn't a named command, and names
  a guide only when the broken line began with one. That's clap's rule
  rather than a guess about it: `args_conflicts_with_subcommands` stops
  the parser looking for a subcommand once any argument has parsed, so
  `--json quickstart` scans a path while `quickstart --json` asks the
  guide for a flag it doesn't have. I read that out of the pinned clap
  source rather than running it, since no cargo runs on this host for
  this slice, and the farm's test is what proves it. The help and both
  guides now state the rule, `help` included, along with the dash path
  behind `--`.
- There's no discovery, no `adv` and no sugar verb, and each absence has
  a reason the help can state. The tool has no configuration and no
  project marker, so a walk up from the current directory would invent
  state for a read-only question; relative paths stay relative to where
  you're standing. Three flags and two guides don't hide the daily ones,
  nothing here deletes or spends anything, and so there's no dry run to
  offer either. Exit codes don't move anywhere: help and version stay
  text at 0 beside `--json`, because neither is a report, and a plain
  usage error still leaves stdout empty.

# Acceptance Criteria

The dirsize tests drive the real binary over hand-built trees. They parse
every usage error's stdout once — the scan's three refusals plus no path,
and clap's unknown flag in every position including before `--json`,
malformed value, missing value, a misspelling whose document has to carry
clap's suggestion, and the guides — with exact document keys and a needle
only the real refusal names checked in the document and on stderr, while
the same lines without the flag leave stdout empty. They also pin the
rows' exact keys with and without children, incomplete rows at 1 with
stdout as the document alone, `--json` after a path, guide names and a
dash path as paths, a non-UTF-8 path, and help and version as text. A
last case holds the flags the help names to the parser's five and the
guides to those plus the jq example's one, which is the drift a golden
help file would have caught at far higher cost. Unit tests cover the
prescan directly, including the separator and the first-word rule.

No cargo ran locally, so the Rust rests on rustfmt, a standalone
compile and clippy pass over the extracted prescan and flag extractor,
and reading the pinned clap and serde_json sources for every API and
behaviour the tests assume. The selected validation on the farm is the
real proof, and nothing outside dirsize is touched.
