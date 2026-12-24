## Installation and library use

```sh
cargo install pr-landing-planner
```

Rust 1.85 or newer is required. Live collection also requires `git`, and it
runs `gh` by default: this edition resolves no identity, reads no account or
host at all, doesn't use the resolver and doesn't resolve gh-paced, so its `gh`
and `git` get the nonempty-entry resolution below without the resolver's
identity judgment, and a declared wrapper such as `gh-team` in a nonempty `PATH`
entry before any other entry holding `gh` is what covers it, unless `--gh-cmd` names
something else. The ambient variables still travel, which is how that wrapper
validates the host itself. The bare programs this edition spawns still resolve to
the canonical first executable in a nonempty entry before the spawn, the gh or git
behind a `--net-wrapper`, a wrapper itself and a bare `bash` included, so an empty
entry can't run the working directory's `./gh` or `./git`; a name no nonempty entry
holds refuses by name instead, an unset `PATH` counting as an empty one.
Canonicalizing has a price on an ordinary `PATH`, not only an empty, relative or
unset one. A `gh`, `git`, wrapper or `bash` that's a symlink to a dispatching shim
loses the name it dispatches on here, because the spawn gets the one binary behind
the symlink, and a real shim then runs the wrong tool or refuses. Keeping an
entry's file as spelled fixed that name at the other edition's generic spawns —
its stamp, its host's wrapper and git, its inner git and its priority wrapper and
`bash`, with only its gh-judgment seats still canonical — and nobody should read
that fix as covering this edition. That spelled answer isn't byte-for-byte,
either: pathlib drops a leading `./` (and any `.` component) and collapses
repeated slashes, apart from exactly two at the front of an absolute entry,
and a relative entry anchors to `Path.cwd()`, the kernel's physical
directory, so a process that arrived through a symlinked working directory
anchors to its target. A `..` stays in the answer for the kernel to walk, and
neither the file nor its basename moves. A shipped resolver test in the other
edition pins the yielding and walking halves, since a symlink loop in one
node, in two or as the entry itself yields to the working copy behind it, and
`linkdir/../tools`, where `linkdir` points outside the working tree, refuses
because the kernel walks the symlink before the `..`, where folding by hand
would have found a planted copy. Choosing the file before the spawn also
means the first executable regular file wins, so a copy the kernel can't run
shadows a working one behind
it, while a directory, a non-executable file, a dangling symlink, a loop or a fifo
still yields. Local git never meets the network wrapper. `net()` is the one place
that knows a host call carries one, resolving the inner program before it
prepends the wrapper, while the spawn below it resolves only the first word it
was handed and leaves subcommands, wrapper arguments and everything after them
verbatim, although splitting the wrapper value into words in the first place
isn't the same in the two editions, as the `--net-wrapper` row below states.
That distinction is the fix for a real regression: an earlier round
guessed the inner program from the wrapper's length, so with any
`--net-wrapper` configured an unwrapped `git rev-parse …` looked for `rev-parse`
on `PATH`, usually refusing and otherwise rewriting the subcommand to whatever
executable carried that name. Only the first word of an explicit command is the
program all the same, and a name carrying a slash stands as spelled, so a
priority shell command and the inside of a caller's wrapper still search `PATH`
on their own terms. A non-UTF-8 entry survives as bytes, where the same earlier
round had introduced a replacement-character decoy, and a relative entry counts
from this process's directory rather than from `--git-dir`. An explicitly empty
`--gh-cmd ""` or `--gh-cmd=` stays empty now, and neither edition refuses it
earlier than the first call. The guide said that before it was true here: this
parser used to filter the empty value out while parsing, so `--help --gh-cmd ""`
exited 2 where the other edition printed help. The parser lets `--gh-cmd` alone keep an
explicitly empty value in both spellings, while a missing value and every other
valued flag's empty value still refuse while parsing. Construction succeeds
because the string is stored, so `--help --gh-cmd ""`, `--help --gh-cmd=`,
`--gh-cmd "" --help`, `quickstart --gh-cmd ""` and `--userguide --gh-cmd ""` all
print at exit 0. A live plan exits 2 at the first gh call, which is the open-PR
list before any git fetch, and a fixture plan with an empty flag exits 0 because
nothing calls gh. Whitespace isn't trimmed or split, so `" "` prints quickstart
and refuses a live plan as a bare name only while no nonempty entry holds it; an
executable literally named a space runs in both editions, because that's the
bare-name reading working as designed rather than a hole in it. A slash name
stands as spelled wherever a caller can supply one, which this tool's own git
isn't: both editions hardcode `"git"` for it.

### Parser shapes

This edition's parser is flat — every flag stands anywhere on the line, before or
after any command, unrelated subcommand flags included — and every line here that
prints help prints the same general help. The other edition's parser is
subcommand-shaped and its help is per-subcommand, with a top-level help beside five
different subcommand helps. Help waits for the whole line in both editions, and
that's the shared part: a flag missing its value at the end of the line, an unknown
flag nobody consumed as a value, an extra word and a value its type or choices
refuse all exit 2 beside `--help` in either order. The examples below are where the
shapes part company, and "help" means different text in the two editions throughout.

`--version` answers before anything behind it is read only where the parser
recognizes it at that position. This edition's flat parser meets it anywhere, while
the other edition carries it at the top level alone, and this parser refuses an
unknown word on sight where the other defers it, so the neighbours differ in both
directions:

| Spelling | This edition | The other edition |
|---|---|---|
| `--version`, `--version --bogus`, `--version plan` | version, 0 | version, 0 |
| `--bogus --version` | unknown option, 2 | version, 0 |
| `bogus --version` | unknown command, 2 | invalid choice, 2 |
| `plan --version`, `quickstart --version`, `plan --help --version` | version, 0 | unrecognized, 2 |
| `--version=foo` | version, 0 | 2 |
| `--gh-cmd --version` | help, 0; `--version` is the value and no command stands there | version, 0 |
| `plan --gh-cmd --version --repo o/r` | 2, because no nonempty `PATH` entry held an executable named `--version` | expected one argument, 2 |
| `--help --version`, `--version --help` | version, 0 | version, 0 |
| `--userguide --version`, either order | version, 0 | version, 0 |
| `--help --userguide`, either order | guide, 0 | help, 0 |
| `plan --help --userguide`, `quickstart --userguide`, `--userguide=foo` | guide, 0 | 2 |
| `--userguide --bogus` | unknown option, 2 | unrecognized, 2 |
| `--userguide plan` | guide, 0 | guide, 0 |

The other edition's `--help --version` printed help before help learned to wait, so
version winning there is a real flip from its earlier parser rather than old
precedence surviving; its `--help plan` still prints the top help, which is the
narrower claim that holds. `--userguide` against help splits the other way, since
this edition's guide beats help in either order where help wins there, and a
subcommand or an inline value keeps the other edition refusing `--userguide`
outright.

An explicitly empty value doesn't behave the same for every flag in either edition.
Typed and choices flags exit 2 beside help in both, in both spellings where the flag
takes them — `plan --freshness-max-behind ""` and `plan --freshness-max-behind=`,
`plan --outage-min-prs ""`, `status --warn-threshold ""`, `graph --format ""` and
`graph --format=`, `plan --conflict-detector ""` and `plan --priority-source ""`,
each beside help — with this edition saying the flag requires a value and the other
naming the type or choice. String flags split instead. `plan --help --gh-cmd ""`
prints help in both editions, and an empty `--gh-cmd` refuses only at the first gh
call, while `plan --help --repo ""`, `plan --help --net-wrapper ""` and `plan --help
--gate-check ""` exit 2 here, whose parser lets `--gh-cmd` alone keep an empty
value, and print help in the other edition.

A flag-shaped next word isn't a missing value here, because this parser takes the
next word as the value whatever it looks like. The other edition refuses an
option-like spaced value, although an inline `=` value stands in both.

| Spelling | This edition | The other edition |
|---|---|---|
| `plan --repo --help`, with a gh available | a live plan whose repo is `--help` | expected one argument, 2 |
| `--help --gh-cmd --bogus`, `plan --help --gh-cmd --bogus` | help, 0; `--bogus` is the value | 2 |
| `plan --gh-cmd --help --repo o/r` | a live plan; an executable literally named `--help` received the `pr list` line | 2 |
| `plan --help --gh-cmd --help` | help, 0 | 2 |
| `plan --gh-cmd=--help --help` | help, 0 | help, 0 |
| `plan --format --help`, `plan --help --format --bogus` | unsupported format, 2 | expected one argument, 2 |
| `plan --help --prs x`, `plan --help --prs=0` | help, 0 | help, 0 |
| `plan --help --gate-check " "` | 2; the gate check must be non-empty | help, 0 |
| `plan --help --gh-cmd` at the end of the line | 2 | 2 |

The `--prs` and gate-check rows are hygiene worth knowing rather than a promise
broken, since help only promises what a type or choices govern. `--prs` validates on
a real run, where `x` and `0` exit 2 in both editions, and a whitespace gate check
exits 2 on a real run in both too; this edition's validator just meets that one
while parsing.

This flat parser's other neighbours follow from the same shape, and `--gh-cmd` at
the top level or after `quickstart` is only one example of it. `status --help
--batch`, `graph --help --warn-threshold 3`, `--help=foo`, `plan --help=foo` and
`--batch=foo` all print help here — a boolean flag ignores its inline value — and
exit 2 in the other edition, whose subcommands don't recognize those flags or
spellings in those positions. `-hh` goes the other way: the other edition bundles
the repeated short flag and prints help at 0, while this one refuses `-hh` as an
unknown option at 2.

Shipped tests pin these tables in both editions rather than leaving them to
a probe. They carry every table spelling, the neighbours that follow from
the same shapes — abbreviations, `--`, extra words, two commands, `-h=foo`,
`-hh` beside a command, help and the version, and flags before the command —
and the string flags the table leaves to its rule, in both spellings, with
help here compared against the real general help text and the other
edition's five subcommand helps and top-level help asserted different. A
recorder shows what a live plan here actually sent where a flag-shaped word
is a value, since `pr list --repo --help` reached the fake, an executable
literally named `--help` received the `pr list`, and `--version` as a
`--gh-cmd` value refused by name before anything spawned. Neither edition's
table pins the version number itself. The string flags include `--priority-label-pattern` and the table carries
`status --format` beside graph, plan and clusters, each in both spellings;
those rows were missing for one round although both parsers already followed
the rule exactly. The other edition's suite runs in the validation graph now, in its own node.
The edition stays archived, but both editions carry the
same identity and parser behaviour, and the farm used to build, type-check and
package that edition while running none of its 157 tests, so a green farm
wouldn't have noticed if that parser moved. A gate that selects the planner runs
those 157, and a path-selected gate that doesn't select it won't, which is the
right design rather than a gap; the graph contract names the step, its command
and the paths that select it, both editions' sources and parser tables included,
because deleting the step used to leave the contract green. Splitting
`--net-wrapper`'s value isn't the same in the two editions, and the parser
table doesn't cover it: this edition's `shell_words` treats `#` as a comment
and keeps a trailing backslash behind a word, where the other edition's `shlex`
keeps the `#` words and refuses the escape, and a carriage return separates
words only there. `# only` is the sharpest case, since this edition reads no
wrapper at all and runs the plan while the other tries to spawn `#` and fails at
exit 2. Quotes, escapes, empty words, unicode and newlines inside quotes arrive
as the same argv in both, an unclosed quote refuses at exit 2 in both, and
whitespace alone means no wrapper in both.

A missing `gh` stops collection at exit 2 and names the program; enrichment alone degrades, holding
the pull request as review-evidence-unavailable, if `gh` stops resolving or vanishes
after the list, which isn't the same claim. Its git spawns drop the four GitHub token
variables all the same, so an ambient token can't reach a credential helper,
while the account and host stay ambient and a wrapper helper keeps working. For library use, declare the dependency and import it as
`pr_landing_planner`:

```toml
[dependencies]
pr-landing-planner = "0.10"
```

The crate exports `FakeHost`, `GitHubHost`, the `VcsHost` trait, collection
options, CI classifiers, graph builders, planning functions, typed models, and
deterministic renderers. The host boundary is a trait so applications can feed
saved snapshots or another repository service into the pure planning core.
