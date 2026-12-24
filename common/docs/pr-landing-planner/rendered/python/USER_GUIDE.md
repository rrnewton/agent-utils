# pr-landing-planner user guide

`pr-landing-planner` fuses pull-request metadata, exact fetched heads, merge
conflicts, CI evidence, holds, freshness, and semantic overlaps into an
advisory landing plan. Its outputs are deterministic for a fixed snapshot and
it performs no repository-host mutations.

## Installation and library use

```sh
python3 -m pip install pr-landing-planner
```

Python 3.10 or newer is required. Installation provides the console command,
the typed `pr_landing_planner` package, fixtures, and this guide as package
data. Live collection also requires `git`, beside a GitHub command the shared
resolver chooses; `gh` itself doesn't have to be on `PATH`, since gh-paced can
wrap `/usr/bin/gh`. An explicit `$AGENT_UTILS_GH` wins as a choice, although a
bare first word still resolves as below and that route reads no account or host.
Otherwise
gh-paced built in the checkout or installed in a nonempty `PATH` entry proves
the account configured in `$GH_PACED_ACCOUNT`, under one rule for `$GH_HOST`
and `$GH_TEAM_HOST` — each validated and normalized, an invalid host such as
`.` or a disagreement refusing, neither meaning github.com — and with an
account configured but no gh-paced anywhere, `gh` answers only when the first
one in a nonempty entry declares the `# gh-paced-wrapper/v1` contract. A plain
`gh` refuses there rather than quietly running as whichever login is active,
while without an account it still answers, neither paced nor identity-proved.
A trailing colon goes only when it's an empty port, so `x.example:8443:` is
invalid wherever a route reads a host, a configured `$GH_PACED_REAL_GH` that
hardlinks gh-paced or might wrap it refuses by name — a readable file that isn't a
plausible ELF binary and names gh-paced, shebang or not, with a bare value resolving
through a nonempty entry first. Only a header whose class, encoding, type and program-header table
all agree skips the scan, and that skip is a heuristic rather than a proof the
kernel could load the file. A crafted header satisfying every checked field —
for example a foreign machine, a newline in the identification bytes, and one
zeroed in-file program header — in front of a shell script skips the scan too;
the kernel answers `ENOEXEC`, gh-paced's pre-exec spawn retries the file through
`/bin/sh`, and the script runs under whatever account it names. It belongs with
the hostile-configuration limits beside a pacer copy and a symlink alias, not
with the accidental wrappers the scan stops. The bare programs this edition spawns
resolve from a nonempty `PATH` entry before the spawn, so an empty entry can't run
the working directory's `./git`, `./gh`, wrapper or `bash`, and the version stamp
prints `unknown` rather than running a planted `./git`. The generic resolver keeps
the entry's file as spelled, anchoring a relative entry to this process's directory
without resolving symlinks or folding `..` away. As spelled isn't
byte-for-byte, though: pathlib drops a leading `./` (and any `.` component)
and collapses repeated slashes, apart from exactly two at the front of an
absolute entry, and the anchor is `Path.cwd()`, the kernel's physical
directory, so a process that arrived through a symlinked working directory
anchors to its target. A `..` stays in the answer for the kernel to walk, and
neither the file nor its basename moves. The stamp's git, the wrapper and
git the host spawns in `_run`, the git `_net` resolves inside the network wrapper,
and the priority wrapper and its `bash` therefore start a dispatching shim under the
tool's own name in `argv[0]`, on an ordinary `PATH` as readily as an empty, relative
or unset one; the canonical target an earlier release used started all of them under
the shim's name. The gh prefix reaches `_run` and `_net` already slashed, so it
doesn't move at those seats. Only the gh-judgment seats ask for the canonical file
explicitly — a `GhCommand` at construction and at the spawn, a bare `--gh-cmd` and
`$AGENT_UTILS_GH` included, a configured or discovered real gh, gh-paced, and the
wrapper or plain gh — because the spawn there has to run the file that was judged.
The other edition's host resolver still canonicalizes its `gh`, `git`, wrapper and
`bash`, so the shim fix doesn't cover every spawn. Choosing the file before the
spawn leaves a limit beside it: the first executable regular file wins whether or
not the kernel can run it, so a shebangless `git` answers `ENOEXEC` and one whose
interpreter is missing answers `ENOENT`, shadowing a working copy behind it where a
bare `execvp` search moved on, while a directory, a non-executable file, a dangling
symlink, a loop or a fifo still yields. A shipped resolver test pins that
loop and the `..` walk rather than leaving them to a probe, since a loop in
one node, in two or as the entry itself yields to the working copy behind
it, `..` stays in relative and absolute answers, and `linkdir/../tools`,
where `linkdir` points outside the working tree, refuses because the kernel
walks the symlink before the `..`, where folding by hand would have found a
planted copy. Only the first word of an explicit command
is the program, and a name carrying a slash stands as spelled, so a `gh` inside `env
FOO=1 gh`, the priority shell command or a caller's own wrapper still searches
`PATH` on its own terms. A relative entry counts from this process's directory
rather than from `--git-dir`; that break arrived with the empty-entry fix and wasn't
disclosed at the time, which the changelog now says in the entry that made it. `--gh-cmd` bypasses the
resolver's choice and identity, and the flag table says so, although its bare
program still becomes the canonical `GhCommand` file and its value isn't split. An explicitly empty
`--gh-cmd ""` or `--gh-cmd=` stays empty rather than becoming the resolver's
command, and neither edition refuses it earlier than the first call now. That
claim wasn't true of the other edition in the release that first made it, since its parser
filtered the empty value out; this edition already kept it until the first
call. Construction succeeds here because the command resolves lazily. A live plan exits 2 at the
first gh call, which is the open-PR list before any git fetch, while a fixture
plan with an empty flag exits 0 because nothing calls gh. Whitespace isn't
trimmed or split, so `" "` refuses a live plan as a bare name only while no
nonempty entry holds it; an executable literally named a space runs in both
editions, because that's the bare-name reading working as designed rather than a
hole in it. A slash name stands as spelled wherever a caller can supply one,
which this tool's own git isn't: both editions hardcode `"git"` for it.

### Parser shapes

This edition's parser is subcommand-shaped and its help is per-subcommand, with a
top-level help beside five different subcommand helps. The other edition's parser is
flat — every flag stands anywhere on the line, before or after any command,
unrelated subcommand flags included — and every line there that prints help prints
the same general help. Help waits for the whole line in both editions, and that's
the shared part: a flag missing its value at the end of the line, an unknown flag
nobody consumed as a value, an extra word and a value its type or choices refuse all
exit 2 beside `--help` in either order. The examples below are where the shapes part
company, and "help" means different text in the two editions throughout.

`--version` answers before anything behind it is read only where the parser
recognizes it at that position. This edition carries it at the top level alone,
while the other edition's flat parser meets it anywhere, and argparse defers an
unknown word where the other parser refuses it on sight, so the neighbours differ in
both directions:

| Spelling | This edition | The other edition |
|---|---|---|
| `--version`, `--version --bogus`, `--version plan` | version, 0 | version, 0 |
| `--bogus --version` | version, 0 | unknown option, 2 |
| `bogus --version` | invalid choice, 2 | unknown command, 2 |
| `plan --version`, `quickstart --version`, `plan --help --version` | unrecognized, 2 | version, 0 |
| `--version=foo` | 2 | version, 0 |
| `--gh-cmd --version` | version, 0 | help, 0; `--version` is the value and no command stands there |
| `plan --gh-cmd --version --repo o/r` | expected one argument, 2 | 2, because no nonempty `PATH` entry held an executable named `--version` |
| `--help --version`, `--version --help` | version, 0 | version, 0 |
| `--userguide --version`, either order | version, 0 | version, 0 |
| `--help --userguide`, either order | help, 0 | guide, 0 |
| `plan --help --userguide`, `quickstart --userguide`, `--userguide=foo` | 2 | guide, 0 |
| `--userguide --bogus` | unrecognized, 2 | unknown option, 2 |
| `--userguide plan` | guide, 0 | guide, 0 |

This edition's `--help --version` printed help before help learned to wait, so
version winning there is a real flip from the earlier parser rather than old
precedence surviving; `--help plan` still prints the top help, which is the narrower
claim that holds. `--userguide` against help splits the other way, since the other
edition's guide beats help in either order where help wins here, and a subcommand or
an inline value keeps this edition refusing `--userguide` outright.

An explicitly empty value doesn't behave the same for every flag in either edition.
Typed and choices flags exit 2 beside help in both, in both spellings where the flag
takes them — `plan --freshness-max-behind ""` and `plan --freshness-max-behind=`,
`plan --outage-min-prs ""`, `status --warn-threshold ""`, `graph --format ""` and
`graph --format=`, `plan --conflict-detector ""` and `plan --priority-source ""`,
each beside help — with the other edition saying the flag requires a value and this
one naming the type or choice. String flags split instead. `plan --help --gh-cmd ""`
prints help in both editions, and an empty `--gh-cmd` refuses only at the first gh
call, while `plan --help --repo ""`, `plan --help --net-wrapper ""` and `plan --help
--gate-check ""` print help here and exit 2 in the other edition, whose parser lets
`--gh-cmd` alone keep an empty value.

A flag-shaped next word isn't a missing value in the other edition, because its
parser takes the next word as the value whatever it looks like. Argparse refuses an
option-like spaced value here, although an inline `=` value stands in both.

| Spelling | This edition | The other edition |
|---|---|---|
| `plan --repo --help`, with a gh available | expected one argument, 2 | a live plan whose repo is `--help` |
| `--help --gh-cmd --bogus`, `plan --help --gh-cmd --bogus` | 2 | help, 0; `--bogus` is the value |
| `plan --gh-cmd --help --repo o/r` | 2 | a live plan; an executable literally named `--help` received the `pr list` line |
| `plan --help --gh-cmd --help` | 2 | help, 0 |
| `plan --gh-cmd=--help --help` | help, 0 | help, 0 |
| `plan --format --help`, `plan --help --format --bogus` | expected one argument, 2 | unsupported format, 2 |
| `plan --help --prs x`, `plan --help --prs=0` | help, 0 | help, 0 |
| `plan --help --gate-check " "` | help, 0 | 2; the gate check must be non-empty |
| `plan --help --gh-cmd` at the end of the line | 2 | 2 |

The `--prs` and gate-check rows are hygiene worth knowing rather than a promise
broken, since help only promises what a type or choices govern. `--prs` validates on
a real run, where `x` and `0` exit 2 in both editions, and a whitespace gate check
exits 2 on a real run in both too; the other edition's validator just meets that one
while parsing.

The flat parser's other neighbours follow from the same shape, and `--gh-cmd` at the
top level or after `quickstart` is only one example of it. `status --help --batch`,
`graph --help --warn-threshold 3`, `--help=foo`, `plan --help=foo` and `--batch=foo`
all print help in the other edition — a boolean flag ignores its inline value there
— and exit 2 here, whose subcommands don't recognize those flags or spellings in
those positions. `-hh` goes the other way: argparse bundles the repeated short flag
and this edition prints help at 0, while the other refuses `-hh` as an unknown
option at 2.

Shipped tests pin these tables in both editions rather than leaving them to
a probe. They carry every table spelling, the neighbours that follow from
the same shapes — abbreviations, `--`, extra words, two commands, `-h=foo`,
`-hh` beside a command, help and the version, and flags before the command —
and the string flags the table leaves to its rule, in both spellings, with
the five subcommand helps and the top-level help here asserted different and
help in the other edition compared against its real general help text. A
recorder shows what a live plan in the other edition actually sent where a
flag-shaped word is a value, since `pr list --repo --help` reached the fake,
an executable literally named `--help` received the `pr list`, and
`--version` as a `--gh-cmd` value refused by name before anything spawned.
Neither edition's table pins the version number itself. The string flags include `--priority-label-pattern` and the table carries
`status --format` beside graph, plan and clusters, each in both spellings;
those rows were missing for one round although both parsers already followed
the rule exactly. The planner's Python suite runs in the validation graph now, as
`python.planner.test`. The edition stays archived, but both editions carry the
same identity and parser behaviour, and the farm used to build, type-check and
package the Python planner while running none of its 157 tests, so a green farm
wouldn't have noticed if Python's parser moved. A gate that selects the planner
runs those 157, and a path-selected gate that doesn't select it won't, which is
the right design rather than a gap; the graph contract names the step, its
command and the paths that select it, both editions' sources and parser tables
included, because deleting the step used to leave the contract green. Splitting
`--net-wrapper`'s value isn't the same in the two editions, and the parser
table doesn't cover it: this edition's `shlex` keeps the `#` words and refuses a
trailing escape, where the other edition's `shell_words` treats `#` as a comment
and keeps a trailing backslash behind a word, and a carriage return separates
words only here. `# only` is the sharpest case, since this edition tries to spawn
`#` and fails at exit 2 while the other reads no wrapper at all and runs the
plan. Quotes, escapes, empty words, unicode and newlines inside quotes arrive as
the same argv in both, an unclosed quote refuses at exit 2 in both, and
whitespace alone means no wrapper in both.

Every Python *GitHub* transport that shares this resolver judges its
`GhCommand` again at the spawn seat, this planner's host included, so every host spawn here judges the cached command again before gh's own
arguments join the line, since a cleared `argv` list would otherwise make `pr`
the program. The priority `bash` and wrapper and the version-stamp git carry no
`GhCommand` and resolve their programs as spelled through the same nonempty-entry reading.
A spawn that can't start is a host command failure like any other, carrying
status 2 with the operating system's message kept. An argument list that's too
long gets wrapped the same way, and `_run` passes no timeout at all, so a host
command can wait as long as it lives; the 20-second timeout belongs to the
priority provider and the version stamp has its own two-second one. An empty
command, an empty program and a vanished working directory each answer at 2, a
nonzero exit keeps that exit, and an embedded null byte raises `ValueError`
unwrapped, although no command line can carry one. That's what makes
degradation hold when `gh` vanishes after the list: the command resolves once and the
host caches it, so a deleted file, a slash wrapper that goes away mid-run, a
non-executable file, an exec-format error or a working directory that went away all
reach enrichment and retirement permissions as the error type both already catch.
Per-pull enrichment therefore holds that pull request as review-evidence-unavailable
and the plan finishes, while a missing `gh` at collection time still stops the run at
exit 2 and names the program. Those aren't the same claim. An earlier release
shipped the opposite of the first half, because a bare file-not-found error escaped both
degradations and a plan that should have finished exited 2. The gh sites share
one helper that owns the prefix, the network wrapper and the identity
environment, so the git fetch doesn't inherit gh's merged pairs; it keeps this
process's ambient environment without the four token variables, which leaves the
account and host variables as spelled and lets a credential helper still reach
a wrapper.

```python
from pr_landing_planner import FakeHost, assemble_result, collect_graph, render_json
from pr_landing_planner.fakehost import load_fixture_text

fixture = load_fixture_text('{"repo":"owner/repo","prs":[]}', as_yaml=False)
host, repository, base = FakeHost.from_fixture(fixture)
graph = collect_graph(host, repo=repository, base=base)
print(render_json(assemble_result(graph)))
```

The public API includes typed models, CI classification, graph construction,
priority providers, deterministic renderers, and the `VcsHost` protocol for
custom data sources.

## Start with an offline fixture

```sh
pr-landing-planner quickstart --emit-demo > demo.yaml
pr-landing-planner plan --fixture demo.yaml
pr-landing-planner graph --fixture demo.yaml
pr-landing-planner status --fixture demo.yaml
```

The emitted demo is a complete JSON/YAML fixture with pull requests, checks,
heads, changed files, conflicts, and ancestry. Fixture mode is deterministic,
network-free, and does not archive a plan unless `--archive-dir` is explicit.
Duplicate mapping keys, nonpositive or overflowing identifiers, duplicate PR
identities, negative numeric counters, and relations with self/unknown endpoints
are rejected instead of being silently normalized.
When `review_evidence_unavailable` is present on a fixture PR, its value must be
a boolean; malformed values are rejected.


Use fixture mode for evaluation, tests, saved snapshots, and integrations that
already collect repository-host data.

## Plan a live repository

```sh
pr-landing-planner plan \
  --repo OWNER/NAME \
  --base main \
  --git-dir /path/to/clone
```

`--repo` is required for live runs. The host adapter reads PR metadata with
`gh`, fetches exact base and PR heads into private local refs, and uses `git
merge-tree` to detect real conflicts. It does not check out, rebase, push,
label, refire, or merge anything.
The live PR list must be a complete JSON array. An empty successful response,
a non-object array entry, or a response that reaches the 500-item request limit
is refused because the planner cannot prove that every open pull request was
listed.


Common collection flags include:

| Flag | Meaning |
|---|---|
| `--base BRANCH` | Target branch; default `main`. |
| `--prs N,N,...` | Restrict collection to selected PR numbers. |
| `--git-dir PATH` | Local clone used for fetch and merge analysis. |
| `--remote NAME` | Remote to fetch; default `origin`. |
| `--conflict-detector merge-tree` | Exact merge conflict detection; the default. |
| `--conflict-detector file-overlap` | Faster conservative fallback. |
| `--net-wrapper PREFIX` | Optional command prefix for gh, the git fetch and the priority command. Local git never meets it, and the wrapper's own arguments stay verbatim after the value is split into words. The splitting itself isn't the same in the two editions, and the parser table doesn't cover it; the installation section above states this edition's rule and where the other one differs. |
| `--gh-cmd COMMAND` | Alternate `gh` executable or wrapper, used as the whole prefix. The whole value is one program name and isn't split, a bare one still has to resolve in a nonempty `PATH` entry, and an explicitly empty value refuses at the first gh call rather than selecting another command, so help and a fixture plan still answer where the parser accepts the flag, while help waits for the whole line, so a value missing at the end of the line refuses at exit 2 even beside `--help`, as an unknown flag nobody consumed as a value, an extra word and a value its type or choices refuse do. Whether a flag-shaped next word counts as a value depends on the edition's parser shape, though. Whitespace isn't trimmed or split, so an executable literally named a space runs while a nonempty entry holds it. `--version` is immediate only where a parser recognizes it, and "Parser shapes" in the installation section gives the exact spellings and exits. It bypasses the default GitHub command selection and identity, resolver included where one runs, so it can run a configured account unpaced and unproved, and it carries no added identity environment, although the ambient variables still travel. |

Content-identity checks fail closed if the fetched head differs from host
metadata or caller evidence names a different fetched head. A recorded base
that differs from the fetched base is accepted only with explicit `soft-green`
authority supplied by the consuming workspace.

## What the graph means

The planner distinguishes several relationships:

- **conflict edges** mean two exact PR heads cannot merge cleanly together;
- **ordering edges** encode an explicit stack/dependency direction;
- **file-overlap edges** are informative changed-path intersections;
- **mechanism-overlap edges** flag changes to the same recognized operational
  mechanism even when their files differ; and
- **unclassified mechanism candidates** stay visible instead of being silently
  forced into the wrong category.

Parallel-safe groups contain PRs that do not conflict under the chosen model.
Clusters retain connected conflict sets so a coordinator can reason about
stacking and avoid needless repeated rebases.

## CI classification

The required gate name is caller-configurable with `--gate-check`. Red or
apparently red states are classified before actions are chosen:

| Class | Interpretation | Typical recommendation |
|---|---|---|
| `real` | A genuine check failure. | `hold-fix` |
| `flaky` | Matches a supplied check/message signature. | `refire-ci` |
| `stale-required-check` | Underlying checks passed but the gate is stale. | `refire-stale-gate` |
| `evaluate-once-race` | The gate evaluated while required work was queued. | `wait` |
| `runner-outage` | The gate job did not actually execute. | `escalate-runner-outage` |

Supply flaky signatures as strict JSON or YAML:

```yaml
- name_regex: '^integration$'
  text_regex: 'temporary connection reset'
```

```sh
pr-landing-planner plan \
  --repo OWNER/NAME \
  --git-dir /path/to/clone \
  --flaky-signatures flaky.yaml
```

`--outage-min-prs` controls how many simultaneous outage signatures establish
a systemic outage.

## Exact-head landing context and validation authority

Some facts belong to the caller rather than the repository host: an assigned
agent, the exact head and base tested by local validation, the consuming
workspace's hard/soft-green decision, exact-head adversarial-review receipts,
and whether a PR changes gate policy.
Provide them with `--landing-context`:

```yaml
prs:
  - pr: 42
    head_sha: 0123456789abcdef0123456789abcdef01234567
    base_sha: fedcba9876543210fedcba9876543210fedcba98
    assigned_agent: release-coordinator
    validation_evidence: clean-validate-record
    validation_authority: soft-green
    review_pass_heads:
      codex: 0123456789abcdef0123456789abcdef01234567
      claude: 0123456789abcdef0123456789abcdef01234567
    review_objections_resolved: true
    review_evidence_digest: 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
    policy_class: ci-hygiene
```

Accepted validation evidence is `none`, `authoritative-ci`,
`locally-validated`, or `clean-validate-record`. Both local evidence values must
come from caller-supplied dereferenced records naming the exact fetched head and
base SHAs. A bare `locally-validated` label is only a cache hint and maps to
`none`; a head-only record is incomplete and is rejected. Every
`clean-validate-record` requires an explicit `validation_authority` of
`hard-green` or `soft-green`, and either authority is refused without that clean
record. The
recorded head must always equal the fetched PR head. When the recorded base no
longer equals the fetched base, only explicit `soft-green` authority permits the
planner to retain that evidence; absent authority and `hard-green` both refuse.
The generic planner does not reconstruct ancestry or landability from mutable
repository state. It accepts the consuming workspace's decision. Accepted policy classes are `unclassified`,
`ci-hygiene`, and `gate-policy`; a gate-policy change is escalated rather than
treated like routine hygiene. Unknown PRs, duplicate entries, and head drift
are errors.

`assigned_agent` and `agent:` labels are optional routing metadata, not
authority. One `agent:` label is displayed as the assignment. Multiple distinct
agent labels leave the assignment empty and do not stop planning.

`review_pass_heads` maps each required review lane (`codex` and `claude`) to the
exact 40-character lowercase head SHA that reviewer passed. Review labels are
cache hints: when the review protocol is active, each lane needs both its
`passed-review-LANE` label and an exact-head receipt. A missing receipt is
`unbound`; a different head is `stale`. Any rebase, including one with an
identical patch-id, therefore requires a bounded delta re-check and a new
exact-head receipt. The JSON node reports `review_binding` and
`review_pass_heads`; stale or incomplete bindings are held.

`review_objections_resolved: true` is caller authority that the consuming
repository checked every recorded objection and found an exact resolution
record for each one. The human or review-authority producer decides that
substance; the digest only binds its decision to the snapshot and is not proof
that an objection was resolved. The assertion requires both the exact
`head_sha` and the 64-character lowercase `review_evidence_digest` emitted as
`nodes[].review_evidence_digest` by an uncontexted exact-head JSON plan. The
producer must copy that field mechanically into its generated context after
assessing that snapshot; nobody should hand-compute it. The follow-up plan
refetches the evidence and refuses if either the head or digest differs.
A canonical `CHANGES-REQUESTED-AT` marker in an issue or inline review comment
also produces the `changes-requested` hold when GitHub supplies no native review
and an empty aggregate `reviewDecision`. The uncontexted plan keeps that hold;
only `review_objections_resolved: true` bound to the matching exact head and
snapshot digest can clear it. Missing or false context cannot make that pull
request landable.

If any promised review source cannot be fetched completely, paginated, parsed,
or assigned a stable event identity, the node reports
`review_evidence_unavailable: true` and remains held with
`review-evidence-unavailable`. This state is distinct from a complete snapshot
containing no events. It always produces `wait`, including when a base conflict
would otherwise recommend `rebase-then-land`. A clean exact validation record or
an aggregate approval cannot clear it; review evidence must be fetched later.

The authority decision does not require a `RETIRES` line. For example, an older
refusal can be discharged by a later valid withdrawal followed by a current-head
approval. The snapshot preserves their timestamps and substantive body text so
the authority can evaluate that chronology.


The digest covers the snapshot head, aggregate review decision, and the sorted
set of explicitly paginated native reviews, issue comments, and inline review
comments.
Each event contributes its source kind, stable event identity, state, available
event head (or the documented empty value for comment sources without one),
creation/submission timestamp, current version timestamp, native-review
last-edit timestamp, and body. The digest removes only a fleet disclosure on the
first nonblank line, an optional `BY` value on an exact review marker, and an
exact standalone `Unverified --who metadata: NAME` prose line. These optional
identity fields use the canonical ASCII-only `[A-Za-z0-9_.-]+` agent-token
grammar and ASCII space or tab separators. Non-ASCII whitespace is substantive,
not syntax. Identity metadata is normalized for native reviews, issue comments,
and inline review comments; it remains in the displayed comment for readers but
does not decide authority.

Review-marker recognition does not depend on the optional `BY` value. A missing,
alternate, or malformed `BY` value therefore cannot hide an underlying refusal
or withdrawal. Only a canonical value is removed from the digest; malformed
text, near-matches to the standalone metadata line, quoted or code examples, and
every other body byte remain digest input. Appending an unresolved objection
therefore changes the digest. Inline location fields are part of state, so an
outdated/retired comment also changes the digest even when GitHub gives the
change the same second-resolution timestamp.

When an exact `RETIRES` record is present, its target comment id, review lane,
reviewed head, all other body text, and repository-permission result remain in
the digest. GitHub's immutable event author is the account whose current
permission is checked; `triage`, `write`, `maintain`, or `admin` is authority. A
verified permission and that immutable author are included in the digest, so a
later permission change invalidates an existing context.

When the event author is unavailable, the permission lookup fails, or the
author has only read access, the event remains in the snapshot with no
retirement authority. It cannot by itself discharge the objection, and it does
not remove unrelated review events or abort the plan. Ordinary event authors
are optional metadata and are excluded from the digest. A missing stable event
identity or another promised source field still makes the entire snapshot
unavailable instead of dropping that event. The field suppresses only the
`changes-requested` hold from the repository host's aggregate decision or a
canonical comment refusal in that exact snapshot. It does not grant an approval,
satisfy `review_pass_heads`, or override `REVIEW_REQUIRED`; absent or false
retains the fail-closed hold.

A machine-oriented two-pass flow is therefore: run `plan --format json`
without a resolution assertion; select the desired PR's exact `head` and
`review_evidence_digest`; let the review authority assess that same snapshot;
then emit both values with `review_objections_resolved: true` and rerun. A
missing or stale digest reports this remedy and fails closed.

## Freshness, holds, priority, and batching

Being behind the fetched base is NOT by itself a reason to rebase before
landing, so the default applies no freshness reroute. Follow the consuming
workspace's own validation-authority rule, which states it with its reasoning:
"A lagging ancestor is legitimate; requiring the tip made the verdict a property
of WHEN you looked rather than of the tree." `--freshness-max-behind N` remains
available for a caller that genuinely wants a bound. A real conflict is a
separate question, decided by the conflict graph and by mergeability rather than
by this counter. A clean validation record with caller-supplied
soft-green authority survives as validation evidence. When a caller HAS set a
freshness bound and a pull request exceeds it, the planner recommends the rebase
and landing without pre-landing revalidation, while post-facto validation remains
due; with no bound set, such a pull request is simply landable. The consuming workspace remains the sole
authority for that landability decision. Draft state, missing approvals,
conflicts, ordering constraints, CI state, and policy escalation can hold a PR.
Unavailable review evidence still produces `wait` when either local merge-tree
evidence or the repository host also reports a base conflict.


Priority defaults to deterministic size and age ordering. `--priority-source
labels` reads a numeric label matching `--priority-label-pattern`; a configured
`--priority-source command` with `--priority-cmd` can supply an integer priority.
The command runs through `bash -c`, once per pull request behind any network
wrapper, so a `gh` or an HTTP call inside it is whatever its author wrote and
doesn't go through the resolved, identity-proved command above.
The command is required and must print exactly one signed 64-bit ASCII integer;
malformed priority configuration or output stops planning. Ties remain deterministic.

`--batch` additionally proposes one green batch containing only dependency-root
PRs that do not conflict with one another. Ordered children wait for a later
snapshot. The result is still advisory and never arms a queue.

## Output formats and archives

```sh
pr-landing-planner plan --fixture demo.yaml --format human
pr-landing-planner plan --fixture demo.yaml --format json
pr-landing-planner plan --fixture demo.yaml --format actions
```

`human` is for terminals. `json` is the complete stable machine schema.
`actions` emits one line per recommendation for simple automation. Graph,
cluster, and status views support human and JSON formats.

Live plans are archived as canonical JSON in an operating-system state
directory by default. Override it with `--archive-dir DIR` or
`PR_LANDING_PLANNER_ARCHIVE_DIR`; disable it with `--no-archive`. Archive notes
go to standard error so standard output remains pure.

## Command summary

| Command | Purpose |
|---|---|
| `plan` | Build the fused graph and recommended per-PR actions. |
| `graph` | Show only conflict and ordering structure. |
| `clusters` | Group shared conflict sets into stack-landing lanes. |
| `status` | Show per-PR CI and label health. |
| `quickstart` | Print an introduction or emit a demo fixture. |

All commands support `--help`, and help waits for the whole line in both editions: a
flag missing its value at the end of the line, an unknown flag nobody consumed as a
value, an extra word and a value its type or choices refuse all exit 2 beside
`--help` in either order. What help prints, and where `--version` and `--userguide`
stand, depends on the edition's parser shape. `--version` is immediate only where a
parser recognizes it, an explicitly empty value doesn't behave the same for every
flag, and a flag-shaped next word isn't a missing value in every parser, so "Parser
shapes" in the installation section gives the exact spellings and exits for this
edition beside the other one rather than smoothing them into one claim.

## Safety model

Treat every recommendation as a decision aid. The collector's network and Git
operations are read-only with respect to the repository host, but live mode
does update private refs in the supplied clone and may write the local plan
archive. A separate, authorized actor must perform any refire, rebase, label,
landing, or merge.

## License

MIT
