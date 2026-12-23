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
hardlinks gh-paced or might wrap it refuses by name — a bare value resolving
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
program still resolves that way, its value isn't split, and a refusal there now
arrives early and cleanly rather than at the first call. Planner refusals reach
the command line as exit 2, apart from per-pull enrichment, which degrades; a
missing `gh` at collection time stops the run all the same. The gh sites share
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
