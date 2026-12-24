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
