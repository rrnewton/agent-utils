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
through a nonempty entry first — and the bare programs this edition spawns
resolve from a nonempty `PATH` entry before the spawn, so an empty entry can't
run the working directory's `./git`, `./gh`, wrapper or `bash`, and the version
stamp prints `unknown` rather than running a planted `./git`. Only the first
word of an explicit command is the program, and a name carrying a slash stands
as spelled, so a `gh` inside `env FOO=1 gh`, the priority shell command or a
caller's own wrapper still searches `PATH` on its own terms. A relative entry
counts from this process's directory rather than from `--git-dir`; that break
arrived with the empty-entry fix and wasn't disclosed at the time, which the
changelog now says in the entry that made it. `--gh-cmd` bypasses the
resolver's choice and identity, and the flag table says so, although its bare
program still resolves that way and its value isn't split. An explicitly empty
`--gh-cmd ""` stays empty rather than becoming the resolver's command. Construction
succeeds, because the command resolves lazily, and the first call refuses at exit 2;
an earlier version of this guide promised an earlier refusal than the code makes.
Every host spawn also judges the cached command again before gh's own arguments join
the line, since a cleared `argv` list would otherwise make `pr` the program, and a
spawn that can't start is a host command failure like any other. That's what makes
degradation hold when `gh` vanishes after the list: the command resolves once and the
host caches it, so a deleted file, a slash wrapper that goes away mid-run, a
non-executable file, an exec-format error or a working directory that went away all
reach enrichment and retirement permissions as the error type both already catch.
Per-pull enrichment therefore holds that pull request as review-evidence-unavailable
and the plan finishes, while a missing `gh` at collection time still stops the run at
exit 2 and names the program. Those aren't the same claim. The release before this one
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
