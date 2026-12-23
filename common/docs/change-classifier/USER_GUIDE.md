# change-classifier user guide

`change-classify` classifies the paths a change touches against a test-footprint policy. Test
selection uses the verdict to decide what to run; a merge queue uses the components and verdict
as features of each change. The library (`change_classifier` in `rs/change-classifier`) and the
command give the same answers.

There's no project to find, because no marker a walk up from the current directory could trust
names the policy file, so `--policy` always spells it out. The tool only reads — a policy, a node
list, standard input and `git diff` — which is why there's no dry run, and three working commands
beside the guides don't need an `adv` tier to hide behind. It advises on test selection and lands
or runs nothing itself. `--json` is global and stands before or after the command; it makes
standard output carry one document and nothing else, while the words stay on standard error.
`--help` and `--version`, which names the recorded commit, stay text beside it.

Exit statuses keep one meaning across the tool. Status 0 is a verdict, a glob that matched or
vectors that passed, and 1 is the other half of a `glob` or `check-vectors` report rather than a
failure. Status 2 means the command line or an input was wrong, and 3, from `classify` alone,
means a matched rule named an unknown node. Each command below says which of them it returns.

## Commands

### `change-classify classify`

Classify one change.

| Option | Default | Meaning |
|---|---|---|
| `--policy FILE` | required | The policy file (below). |
| `--base REV` | none | The change is what `--head` changed since its merge base with `REV` (`git diff --name-status -M BASE...HEAD`). A rename or copy counts at both ends. |
| `--head REV` | `HEAD` | The change's head. With `--base` only. |
| `--repo DIR` | `.` | The repository to diff in. With `--base` only. |
| `--paths PATH...` | none | The changed paths instead of `--base`. `-` reads them from standard input, one per line, and must stand alone; a `git diff --name-status` listing is accepted too. |
| `--known-nodes FILE` | no check | The node names the policy may use: a JSON array of strings, or one name per line (blank lines and lines starting with `#` skipped). When a matched rule names a node outside the list, the classification is refused (below). |
| `--json` | off | Print the whole classification as JSON (below). Global: it stands before or after the command. |

The text form prints the verdict, the components, the selected nodes and the reasons. Exit status
is 0 for any verdict — `full` for an empty list from standard input included, since nothing to go
on is an answer — 2 for a wrong line or input, and 3 for a refusal. A line that says two things
refuses at 2 before any file is read: `--head` or `--repo` without `--base` won't quietly drop
the request beside `--paths`, an explicit `--head HEAD` included, and `-` beside other paths
won't classify a path called `-` in place of the input you meant to pipe in. An unreadable or
malformed policy or node list and a Git failure are 2 as well.

**Known nodes.** A policy can go stale: a footprint keeps naming a node after the node was renamed
or removed. With `--known-nodes`, every rule a changed path matched (a footprint, or a
`backend`-tier rule's `extra_nodes`, groups expanded) is checked against the list, whatever the
verdict. If any names an unknown node, nothing is classified: standard error names each node and
the rule that named it (`footprint N (COMPONENT)` or `backend rule ID`), `--json` prints
`{"refused": "unknown-nodes", "unknown_nodes": [{"node": ..., "rule": ...}]}`, and the exit status
is 3. The selection is never trimmed to the known nodes, since that could run less than the
policy meant. Rules no path matched are not checked. Names are compared exactly: list any alias
your own tooling resolves a policy name to under the name the policy uses. The library equivalent
is `classify_known`.

### `change-classify glob PATTERN PATH`

Whether `PATH` matches `PATTERN`, which matches the whole path and never a suffix. The text form
prints nothing, because the exit status is the report: 0 when it matches, 1 when it doesn't.
With `--json` you'll get `{"schema": "change-classify-glob/v1", "pattern": ..., "path": ...,
"match": true}` at the same status either way, since a glob that didn't match is the no you asked
for rather than an error. Status 2 means the line itself was wrong, and a pattern or path that
begins with `-` goes after `--`.

### `change-classify check-vectors [FILE]`

Check golden vectors against this build: by default the vectors it ships
(`rs/change-classifier/testdata/vectors.json`). Each failing case is printed by name, and the exit
status is 0 when every case passed or 1 when any failed. With `--json` the document is
`{"schema": "change-classify-vectors-check/v1", "checked": N, "failed": M, "failures":
[{"case": ..., "detail": ...}]}`, failures included at 1 because they're what you ran it for.
Status 2 means the file couldn't be read or isn't vectors.

### `change-classify quickstart`, `change-classify userguide`

Print the guides, which are these documented files rather than copies of them. They're text, so
they refuse `--json` at 2 instead of wrapping prose in a document.

## Errors as JSON

Every exit-status-2 failure under `--json` prints one document on standard output, whether the
parser refused the line or an input did, and the words themselves stay on standard error:

```json
{
  "schema": "change-classify-error/v1",
  "command": "classify",
  "error": "--head goes with --base REV",
  "exit_code": 2
}
```

`command` is null when the line never named one, as with an unknown flag standing first or no
command at all. Only the exact `--json` before `--` earns a document, because after the separator
that word is a pattern, a path or a file name, and `--json=true` shouldn't turn the line it breaks
into JSON. A parser refusal keeps the parser's own words, suggestions included, in `error` rather
than a paraphrase of them. Reports that earn 1 or 3 aren't wrapped this way: the failing vector
cases and the unknown nodes are the findings, and an envelope would only hide them behind another
shape to learn.

## The policy

A resolved test-footprint file, `"version": 2` (other versions are refused):

| Key | Meaning |
|---|---|
| `force_full` | Globs whose change forces the full suite: build and CI configuration. |
| `ci_irrelevant` | Globs that are inert when no footprint or backend rule matches them: documentation and the like. |
| `groups` | `{NAME: [node, ...]}`; `@NAME` in a node list expands to the group, recursively (a cycle stops). An unknown group refuses the policy when it loads. |
| `footprints` | `[{paths, nodes, e2e_all, e2e_backends, component}]`: a change to `paths` selects `nodes`. `e2e_all` and `e2e_backends` say which end-to-end cells it may affect. `component` is optional. |
| `backend_rules` | `[{id, tier, paths, NAME_paths, backends, lanes, extra_nodes}]`: `tier` is `backend` (the match selects `extra_nodes` and scopes `backends`, where `*` lists nothing) or `core` (the match forces the full suite). Any key `NAME_paths` other than `paths` holds globs relative to the directory `NAME/`, for a vendored or submodule tree. |

Other keys (`_comment`, `_why`, ...) are ignored; a footprint's own keys stay available to library
callers as `Footprint::raw`.

A footprint's component is its `component` key, else the first directory of its first glob when
that directory is literal (`core/**/*.rs` gives `core`), else `footprint-N` (its position). A
backend rule's component is `backend:ID`.

## Globs

Patterns match whole `/`-separated paths:

- `**` matches any run of characters, `/` included; `dir/**/x` also matches `dir/x`, and
  `**/x` matches `x` at the top.
- `*` matches any run of characters other than `/`, the empty run included.
- `?` matches one character other than `/`.
- Every other character matches itself. A pattern is never a suffix: `Cargo.toml` matches only
  the top-level file.

## The rules

Each path is matched in this order:

1. A `force_full` match: the path is `force-full`, and the verdict will be `full`.
2. Otherwise every footprint and every backend rule that matches contributes (nodes, end-to-end
   scope, lanes, components). Such a path is `matched`, even when `ci_irrelevant` would also
   match it: a Markdown file under a footprint's directory is not inert.
3. A path nothing matched is `inert` when `ci_irrelevant` matches it, and `unknown` otherwise.

The verdict, first rule that applies:

| Condition | Verdict |
|---|---|
| No paths at all | `full` |
| A `core`-tier backend rule matched | `full` |
| A path matched `force_full` | `full` |
| A path is unknown | `full` |
| Every path is inert | `skip` |
| No node was selected (a backend rule with no nodes, say) | `full` |
| Otherwise | `selective`, with the selected nodes |

The classifier never runs fewer tests than these rules allow; a consumer may widen a selective
verdict with its own policy (for example, allow selective runs only for some backends).

## JSON output

```json
{
  "verdict": "selective",
  "nodes": ["test.core"],
  "e2e_all": false,
  "e2e_backends": [],
  "backend_rules": [],
  "backend_lanes": [],
  "components": ["core"],
  "unknown": [],
  "paths": [{"path": "core/src/a.rs", "class": "matched", "footprints": [0]}],
  "reasons": ["1 node(s) selected"]
}
```

`class` is `force-full`, `matched`, `inert` or `unknown`; `footprints` (indexes) and
`backend_rules` (identifiers) are left out when empty. The classification carries no schema field
and no wrapper, deliberately: consumers already read this object, so the new documents are the
ones that carry a version. The unknown-node refusal keeps its shape for the same reason.

## The golden vectors

`rs/change-classifier/testdata/vectors.json` (schema `change-classifier-vectors/v1`) holds glob
cases (`{pattern, path, match}`), `git diff --name-status` parsing cases (`{input, paths}`),
sample policies, and classification cases (`{name, policy, paths, expect}`, where `expect` names
the verdict and any of `nodes`, `e2e_all`, `e2e_backends`, `backend_rules`, `backend_lanes`,
`components`, `unknown` and per-path `classes`). A case with `known_nodes` runs the known-node check; its `expect` is
either a classification as above or `{"refused": [{"node", "rule"}, ...]}`, the sorted refusal. They are the contract between this crate and
every consumer that shares it: a change to glob or rule-order semantics must keep them passing,
or change them together with a replay of each consumer's history, and the consumers are told
before it lands.
