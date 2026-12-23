## Installation and library use

```sh
cargo install pr-landing-planner
```

Rust 1.85 or newer is required. Live collection also requires `git`, and it
runs `gh` by default: this edition resolves no identity, reads no account or
host at all, doesn't use the resolver and doesn't resolve gh-paced, so its `gh`
and `git` get the nonempty-entry resolution below without the resolver's
identity judgment, and a declared wrapper such as
`gh-team` first in a nonempty `PATH` entry is what covers it, unless `--gh-cmd`
names something else. The ambient variables still travel, which is how that
wrapper validates the host itself. The bare programs this edition spawns
resolve to the canonical first executable in a nonempty entry before the
spawn, the gh or git behind a `--net-wrapper` and a bare `bash` included, so an
empty entry can't run the working directory's `./gh` or `./git`; a name no
nonempty entry holds refuses by name instead, an unset `PATH` counting as an
empty one. Local git never meets the network wrapper. `net()` is the one place
that knows a host call carries one, resolving the inner program before it
prepends the wrapper, while the spawn below it resolves only the first word it
was handed and leaves subcommands, wrapper arguments and everything after them
verbatim. That distinction is the fix for a real regression: an earlier round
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
nothing calls gh. Whitespace isn't trimmed or split: `" "` prints quickstart and
refuses a live plan as a bare name no nonempty entry holds. This parser is flat,
so it accepts the flag anywhere, where the other edition's subcommand-shaped parser prints
help for `plan --help --gh-cmd ""` and refuses `quickstart --gh-cmd ""` as an
unrecognized flag whatever its value. A missing `gh`
stops collection at exit 2 and names the program; enrichment alone degrades, holding
the pull request as review-evidence-unavailable, if `gh` stops resolving or vanishes
after the list, which isn't the same claim. Its git spawns drop the four GitHub token
variables all the same, so an ambient token can't reach a credential helper,
while the account and host stay ambient and a wrapper helper keeps working. For library use, declare the dependency and import it as
`pr_landing_planner`:

```toml
[dependencies]
pr-landing-planner = "0.8"
```

The crate exports `FakeHost`, `GitHubHost`, the `VcsHost` trait, collection
options, CI classifiers, graph builders, planning functions, typed models, and
deterministic renderers. The host boundary is a trait so applications can feed
saved snapshots or another repository service into the pure planning core.
