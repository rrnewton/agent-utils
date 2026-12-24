# gh-paced user guide

`gh-paced` is a client-side rate limiter for the GitHub CLI. It sits between the
caller (a person, a script, an agent, or an account wrapper script) and the real
`gh` binary. Each call is classified, charged against a budget, and delayed with
a loud stderr warning when that budget is spent. Otherwise the call passes
through unchanged.

## Why it exists

`gh` itself does no pacing. Its only related feature is the response cache, `gh
api --cache <duration>`. A loop that calls `gh` runs as fast as GitHub answers.
GitHub limits this in two ways (see
[Budgets](#budgets-and-the-github-limits-behind-them)):

- **Primary limits** are counters you can read: 5,000 REST requests per hour,
  5,000 GraphQL points per hour, and 30 search requests per minute, per user.
- **Secondary limits** cannot be read in advance. They cover concurrency,
  requests per minute, CPU time, and how much content is created. GitHub states:
  "Continuing to make requests while you are rate limited may result in the
  banning of your integration."

When several hosts use the same account, their calls add up against the same
limits. gh-paced keeps each host's share small enough that four hosts together
stay well below the documented numbers. It also reacts to GitHub's own signals
when the total gets close anyway.

The account in question matters as much as the rate. This tool exists because
a publishing burst got a shared bot account suspended, and the work now runs
under the repository owner's own account — `rrnewton`, the public name of this
repository — which nobody can afford to lose. That's why the identity isn't a
budget label here. A paced call proves its configured login from gh's local
credential store before it makes any API call, and it refuses rather than
falling back to whichever login happens to be active.

## Installing and wiring it in

Build it in the agent-utils checkout, and copy `rs/target/release/gh-paced`
into a directory on your `PATH` if you want to call it by name elsewhere:

```bash
python3 scripts/build_stamped.py gh-paced
```

The agent-utils tools that resolve their GitHub command through the shared
resolver — dagrun's and the planner's Python editions, and wrkviz in both
editions — find this build without an install step. Their order is:
`$AGENT_UTILS_GH` if set; else gh-paced built in their checkout, then a
`gh-paced` in a nonempty `PATH` entry, wrapping `$GH_PACED_REAL_GH` or the
first `gh` in a nonempty entry that might not itself wrap gh-paced, with the
account configured outright in `$GH_PACED_ACCOUNT`; else `gh` in a nonempty
entry, on terms that depend on whether an account is configured. Empty
`PATH` entries are skipped rather than treated as the current directory the
way `execvp` treats them, so this isn't plain `PATH` order, and a gh candidate
comes back as the canonical absolute file the resolver judged. That's a claim
about the gh seats, where the file that was judged is the file that has to run;
Python's generic spawns keep the name as spelled instead, as the inventory
below states beside the Rust seats that still canonicalize. An explicit
command gets the same treatment for its first word, since naming a program
outright isn't a reason to let a spawn search for it again: a bare
`$AGENT_UTILS_GH=gh`, a bare `--gh-cmd`, Python wrkviz's
`GhApiTransport(gh=...)` and a bare `$GH_PACED_REAL_GH` in either resolver
all name the canonical first executable in a nonempty entry, or refuse by
name when no such entry holds one. A bare name
won't do in any of those places, because `PATH=:/team/bin` would let the
resolver approve the team wrapper while the child ran `./gh`, and the
quickstart's own `AGENT_UTILS_GH=gh` spelling did exactly that under
`PATH=:/nope` until explicit programs were resolved too. A relative entry canonicalizes where
it was resolved for the same reason, and a canonical target changes
`argv[0]` from `gh` to, say, `gh-team`, which is why the wrapper contract
says a wrapper mustn't dispatch on its own name; that cost now reaches an
explicit symlink or multicall name too. Only the first word is the program,
though, and a name carrying a slash stands exactly as spelled. Everything
after the first word stays verbatim, so `env FOO=1 gh`, a `bash -c` command
and the inside of a caller's own wrapper still search `PATH` on their own
terms, empty entry included. That limit is real, and no resolver can close
it without rewriting somebody else's command. A file swapped between the
read and the exec remains possible, since nothing pins the bytes.

One host rule covers every configured resolver route, and `gh-team` follows
the same rule for direct `PATH` callers who never meet a resolver. Each
nonempty value of `$GH_HOST` and `$GH_TEAM_HOST` first has to be a hostname
gh-paced would accept — dot-separated labels with an optional port in range,
and no scheme, path, userinfo or empty name — and it's then normalized the
way gh-paced normalizes a host: lower case, no trailing dot, a default `:443`
dropped, any other port kept. An invalid host a route actually reads refuses there, naming
its variable without echoing it, because normalization on its own laundered
`.` and `:443` into an empty host that wrappers read as github.com, and it
turned `github.com:443:443` and `tenant:443.` into spellings gh-paced accepts.
A trailing colon goes only when it's an empty port, so `github.com:` names
github.com while `x.example:8443:` keeps its second colon and is invalid in
gh-paced, both resolvers, `gh-team` and the printed wrappers alike.
Trimming and case folding are ASCII in both resolvers and in the shell
wrappers, so a non-breaking space doesn't trim away in one edition and refuse
in another. Two different normalized hosts refuse too, naming both variables,
one host wins, and neither variable means github.com. Silently preferring
either variable would run the same login name on a host nobody chose, which is
exactly what a wrapper branch that read only the account used to do. The host
checks don't run everywhere a GitHub command does, and the scope is worth
stating plainly because an earlier version of this guide called
`x.example:8443:` invalid everywhere. It's invalid wherever a route reads a
host: the configured resolver routes (the three Python tools and Rust
wrkviz), gh-paced itself, `gh-team` and the printed wrappers. The Rust
planner and Rust dagrun read no account or host at all. An explicit
`$AGENT_UTILS_GH` returns before the account or host are interpreted, the
no-account route promises nothing and checks nothing, and Python's
`--gh-cmd`, Python wrkviz's explicit transport and the planners' git
fetches don't interpret a host either. Both wrkviz editions pin
`--hostname github.com` in the api line they build, although only Python
can be handed a command; a Rust caller's own transport builds its own line
and gets no pin from wrkviz. The ambient variables still travel in every
one of those cases, which is the part that keeps the scope honest: a
`gh-team` the Rust planner finds validates `$GH_HOST` itself, a git
credential helper sees the account and host as spelled, and an explicit
transport's wrapper can refuse an invalid ambient host before the api pin
matters. Two narrower cases sit beside them. A `--hostname` flag settles
gh-paced's host outright, so the ambient values are read for UTF-8 but not
validated there, and a custom declared wrapper only has to declare the
marker and match the shape; the resolver can't prove the script applies
this rule, any more than it can prove the rest of the contract.
Every configured route also carries its environment beside its argv —
`GH_PACED_ACCOUNT`, `GH_HOST` and `GH_TEAM_HOST`, trimmed and normalized — and
the tool merges those pairs over its own environment for the gh child only.
Setting all three matters, since a network wrapper that strips one host
variable still leaves the other, while one that strips everything loses the
account and gets the wrapper's refusal rather than a guess. The planner's git
fetch doesn't get those merged pairs, because it shares the network wrapper
without sharing gh's identity; it keeps the process's ambient environment
without the four token variables, so the account and host variables stay as
spelled there and a credential helper can still reach the wrapper.

With gh-paced available and no account configured, the tool refuses, since
the active login on a shared machine isn't a configuration. With an account
configured and no gh-paced anywhere, it refuses a plain `gh` for the same
reason: `gh` answers only when the first one in a nonempty `PATH` entry
declares the gh-paced wrapper contract. That check wants a shell shebang,
the exact marker line `# gh-paced-wrapper/v1`, gh-paced named in code, and a
non-comment `exec` line carrying `--account`, `--hostname`, a standalone
`--` and `"$@"`. The marker covers what a shape can't show: read the account
and the host from the environment rather than hard-coding them, apply the
host rule above, drop the ambient token variables, pin `GH_PATH` to itself,
exec gh-paced, and don't dispatch on `argv[0]`. An unreadable file isn't a
wrapper, since execute-only is how a real binary can stand, and neither is a
stub or a script whose whole body is a comment naming gh-paced — the old
check accepted that last one. Choosing the real gh asks the broader question
on purpose, because any readable file that isn't a plausible ELF binary and
names gh-paced anywhere in it, marker or shebang or not, is too wrapper-shaped
to wrap again, and a hardlink to gh-paced goes with it, since path equality
doesn't establish file identity: the outer gh-paced would prove one account
while the inner wrapper dropped those tokens and proved whatever it hard-codes.
The real-gh bullet below says exactly what earns the ELF skip, why it's a
heuristic rather than a proof, and the crafted polyglot the scan still can't see. A configured `$GH_PACED_REAL_GH` meets that same judgment
rather than skipping it, and a hardlink to gh-paced or a file that might wrap it
refuses by name there, because somebody named that file outright and quietly
choosing another one would hide the mistake. A bare
value resolves through a nonempty entry first, so `GH_PACED_REAL_GH=gh`
works through a resolver route now where the word used to travel on and meet
gh-paced's absolute-path refusal; a slash-carrying relative name such as
`tools/gh` still stands as spelled and still refuses there, and a direct
gh-paced call or `gh-team` still wants an absolute path outright. Any script can copy a marker, though, and a dead exec after
`exit 0` still passes, so the resolver accepts a script that declares the
v1 contract and is shaped like one rather than proving the wrapper paces
anything. It isn't a defence against whoever controls `PATH`, because that
person already chooses the code the tool runs. Requiring the marker does
break a custom wrapper that doesn't have one. Its owner either adds the
marker and means it, or names the wrapper in `$AGENT_UTILS_GH`.

The refusal names the account and asks you to build or install gh-paced, put
a wrapper like `gh-team` first as `gh`, add the marker to a custom wrapper
that really meets the contract, or set `$AGENT_UTILS_GH` outright, and that
variable wins in every case because naming a command is already the explicit
choice. Winning as a choice isn't the same as naming a file, though, so a
bare first word still has to resolve in a nonempty entry, and an empty
command refuses rather than spawning whatever word stood second. Without an account, the first plain `gh` in a nonempty `PATH` entry
still answers as the absolute file the resolver judged, because gh-paced stays
optional for a tool somebody installed alone with their own login. When no
entry yields one — `PATH` empty, nothing but empty entries, or unset — the
resolver refuses rather than returning a bare `gh`, since a spawn would read
an empty entry as the current directory and run `./gh`. A non-UTF-8 account,
host or override refuses too, rather than dropping the identity and running
plain gh, while a non-UTF-8 `PATH` entry or file name survives as the judged
path. That route is neither paced nor identity-proved, and nothing asks gh or
GitHub who the caller might be in any of these cases.

The rest of the suite doesn't resolve, and a `PATH` wrapper reaches only
some of it. This is the inventory of the routes in this repository that reach
GitHub without the resolver, so you can see what putting `gh-team` first on
the agents' `PATH` does and doesn't buy. A route counts here when the tree's
own code runs `gh`, talks to GitHub itself, runs networked git, or hands a
caller- or config-supplied command a shell; fixed internal tools don't, and
neither does choosing the interpreter or `PATH` a tool starts under, since
whoever does that already chooses the code that runs.

| Route | What it runs | A `PATH` wrapper covers it? |
|---|---|---|
| Rust dagrun sync backends | `gh api` to list and download artifacts, `unzip` when a download needs it, and `git` for the `git:` backend; each bare name resolves to the canonical first executable in a nonempty `PATH` entry or refuses by name, and the backend degrades without moving the run exit | Yes, where a wrapper's directory comes before any other nonempty entry holding one |
| Rust pr-landing-planner | `gh` by default, for live collection, resolved to the canonical first executable in a nonempty `PATH` entry on each call, so a shim's name is lost there; it reads no account or host of its own | Yes, unless `--gh-cmd` names something else |
| Python planner `--gh-cmd` | That command as the whole gh prefix, its bare program still resolving from a nonempty entry and its value never split | Only if you name the wrapper; the flag bypasses the resolver's choice and identity alike |
| Planner `--net-wrapper`, both editions | A command prefix in front of every live `gh`, `git fetch` and priority command, never in front of local git | It wraps whatever those resolve to, and it can substitute anything; empty by default |
| Python wrkviz `GhApiTransport(gh=...)` | That command instead of the resolver's choice, a bare first word resolving at construction and an empty command raising there, then judged again at the spawn, with the github.com pin still in the line | Only if you name the wrapper |
| herdr-run's default allowlist | `git` and `gh` in a Herdr pane, with aliases, extensions and codespaces denied | Only where the pane's own `PATH` puts the wrapper first as `gh` |
| Python local-ci-hub remote provider | `gh run list`, and `gh workflow run` to dispatch | Yes; note the dispatch, so this one writes |
| minibeads submodule | `gh` for issue reads and writes, and a repository view | Yes, but `--token` loses its meaning there (below) |
| Merge queue, gh | An explicit `github.gh`, else `$FLEET_REAL_GH`, else `gh` | No when `$FLEET_REAL_GH` is set; an explicit command still wins |
| wrkslots credential helper | `$FLEET_REAL_GH`, else the `gh` on `PATH` resolved to an absolute path | No when `$FLEET_REAL_GH` is set, and there's no override beyond the variable |
| Networked git | `fetch`, `push`, `clone` and `ls-remote` in the merge queue, the planner, dagrun's git backend, local-ci-hub's publish, tick-hub and anything like them | Only when git's credential helper happens to be `!gh auth git-credential` with `gh` resolving to the wrapper |
| Configurable commands | Whatever a supplied shell command, argv or transport chooses to run; the seams are listed below | Only if that command names the wrapper, or finds it first on `PATH` |
| GitHub Actions in this repository | The workflow token GitHub mints for each run, with the permissions each workflow declares | No; it isn't this host's `gh` at all |
| vibe-talk documents and pull-request names | Its own bearer-authenticated HTTP client, with one token file, per-owner token files, or a token command | No |

Networked git is a class rather than a row per tool, because anything that
fetches, pushes, clones or runs `ls-remote` authenticates however git's
configuration says — a credential helper, an SSH key, a stored token — and
arranging `PATH` reaches it only through that one helper spelling. The merge
queue is the sharpest example. It lands by pushing, beside its fetches and
`ls-remote` reads, while its git command sets only the committer identity;
its one credential setting disables helpers for anonymous fetches, and a
push gets no such setting. Whatever account git's configuration names is
therefore the account that lands, paced only if the helper is the wrapper.
Wrkslots is the exception that sets a helper explicitly for fetch, push and
`ls-remote`, which the row above already covers, and an SSH remote makes
even that helper irrelevant.

Configurable commands are a class of their own for the same reason, and the
class is wide, because most of this suite exists to run other people's work.
A `gh`, a `curl` or a push inside any of these is whatever its author wrote,
paced only if the command names the wrapper or happens to find it first on
`PATH`, so no inventory of the tools' own calls can cover them. The seams,
by tool:

- **dagrun** runs every step's `cmd` through `bash -c` in both editions, and
  the repository's own validation graph is steps like any other.
- **tick-hub** runs a reminder's gate command and its status checks'
  `exempt_cmd`, both through `bash -c`.
- **wrkslots** runs `post_provision_hooks` and `pre_remove_hooks` as shell
  commands, plus the configured liveness programs and an SSH remote's
  `proxy_command`. Its network git also picks up a `with-proxy` found on
  `PATH`, which is a prefix in the `--net-wrapper` mould.
- **local-ci-hub** runs the project's validate command, its receipt
  `digest_command`, its health probes, the host's quiet command, and the
  command a caller hands its landing lock.
- **agentctl** launches whatever a profile's argv names, which is the agents
  themselves, and it also runs a progress metric's `--command` through
  `sh -c`, user-installed process plugins, and a bridge's outbound helper.
- **The merge queue** has the most of them: the validator's `list`, `select`
  and `run` shell commands with an admission prefix in front of them (or a
  configured dagrun executable and DAG), `tool_identity` and `tool_refresh`,
  a donor's `pre_claim_check`, the peripheral classifier, the precheck and
  its background command, the submit approval command, regeneration and its
  build command, `land.command`, every `hooks.on_*` event command, the
  notify command, and a `net_wrapper` prefix on its network git.
- **The planner** runs `--priority-cmd` through `bash -c` once per pull
  request. **farmd** runs a worker profile's argv for each job, the gate
  script runs the command it admits beside its quiet and preflight commands,
  the experiment runner runs its spec's argv, and run-agent-prompt launches
  its profile's command. Vibe-talk's token, paste, bearer-token and tail
  commands and its harness programs belong here too, beside the token source
  below.

Wrkviz's pull metadata has the library version of the same seam:
`enrich_with_transport` in Rust and an explicit `transport=` in Python fetch
through whatever `HttpTransport` the caller supplied, which is how the tests
use a fake, while the default transport is the resolved `gh api` line with
its github.com pin. A caller that hands wrkviz its own HTTP client has chosen
its own credential, and the resolver never sees it.

Herdr-run belongs in the table rather than that list, because its default
isn't neutral. Out of the box it allows `git` and `gh` and nothing else,
with `with-proxy` as a prefix, and it denies gh's aliases, extensions and
codespaces while leaving ordinary reads and writes alone. The command runs
in a pane, so the pane's `PATH` decides what `gh` is; a host that puts the
wrapper first there gets paced calls, and a host that doesn't gets the real
CLI with the allowlist's blessing.

An empty `PATH` entry deserves a paragraph of its own, because the claim
isn't tree-wide and an earlier version of this guide scoped it too
generously. The resolvers, both planners, dagrun's sync backends in both
editions, every Python spawn wrkviz makes itself and the wrappers resolve
the bare programs in that area from a nonempty entry or refuse by name,
readlink and `unzip` included, so none of those seats runs the working
directory's `./gh`, `./git` or `./readlink`. The seats matter, because
dagrun outside sync and Rust wrkviz still spawn some bare names, as this
paragraph states plainly below rather than letting "in this area" cover
them. An unset `PATH`
behaves like an empty one there, executability is judged for this user
rather than by any execute bit, and a non-UTF-8 entry survives as bytes in
the Rust planner and Rust dagrun rather than becoming a
replacement-character decoy. The Python planner's version stamp resolves
its `git` the same way and prints `unknown` when there's nothing to find.
A relative entry counts from the resolving process's directory, never from
the directory the child runs in, so both planners read one from where they
were started rather than from `--git-dir`, and dagrun's git backend in
either edition reads one from its process rather than from the fresh
checkout. Python's backend resolves git in the parent process to the first
executable in a nonempty entry, as spelled, and refuses by name when no such
entry holds one, so the old bare-git limit is retired rather than merely
disclosed: a `./git` the fetched checkout planted can't answer behind an
empty entry. As spelled needs its own care, because a relative entry is anchored to the
parent's directory without resolving symlinks or folding `..`; returning
`tools/git` raw would have let the child's directory choose again. It isn't
byte-for-byte either, and pathlib's small print is worth knowing before anyone
reads it that way. A leading `./` (and any `.` component) drops out, repeated
slashes collapse apart from exactly two at the front of an absolute entry, and a
relative entry anchors to `Path.cwd()`, which is the kernel's physical
directory, so a process that arrived through a symlinked working directory
anchors to its target. A `..` stays in the answer for the kernel to walk,
though, and neither the file nor its basename moves. Keeping the spelled name is
what lets a dispatching shim keep working in Python's generic seats, since
`codex`, `git`, `hg` and `zstd` symlinked to one binary in an ordinary absolute
entry run under their own names rather than the shim's, and an earlier version
of this guide scoped that break to an empty, relative or unset `PATH`, which
such an entry isn't. The fix doesn't cover every spawn, though. The seats inside
the gh resolver ask for the canonical file explicitly — a `GhCommand` at
construction and at spawn, the override, a configured or discovered real gh,
gh-paced, and the wrapper or plain gh — because only the gh judgment needs the
target it judged. Rust dagrun's sync resolver and the Rust planner's host
resolver still canonicalize beside them, and their lists aren't the same list,
which a shared sentence here used to flatten. Dagrun's sync `git`, `gh` and
`unzip` lose a shim's name, with `unzip` belonging to dagrun alone, while the
Rust planner's `gh`, `git`, wrapper and `bash` do, its priority wrapper and its
shell included; a reader choosing a `--net-wrapper` shim is exactly who needs
that second half. A first candidate also wins in the Python resolver whether the
kernel can run it or not: a shebangless first executable gives `ENOEXEC` and a
missing interpreter gives `ENOENT`, where bare `execvp` moved on to the working
copy behind it, although a directory, a non-executable file, a dangling symlink,
a loop or a fifo still yields. A shipped resolver test pins the yielding and
walking halves now, rather than leaving them to a probe: a symlink loop yields
in one node, in two and as the entry itself, and `..` stays in the answer for
the kernel to walk, which `linkdir/../tools`, where `linkdir` points outside the
working tree, proves by refusing where folding by hand would have found a
planted copy. Reading a header wouldn't vouch for an execute-only binary, so the
shebangless candidate is a named limit rather than a promise the resolver finds
a runnable copy. A slash name stands as spelled
wherever a caller can supply one, which the git backend isn't: both editions
hardcode `"git"` there, so no caller can name `./git` or `/opt/tools/git` for
a publish, and choosing that file means putting its directory before any
other nonempty `PATH` entry holding an executable `git`. The URL, branch and
subdirectory stay the caller's explicit configuration. Every Python spawn
wrkviz makes itself now resolves its first word through the same
nonempty-entry reading — the version stamp, the workspace initializers,
the zstd decoder and the model backends, whose defaults are bare `codex`,
`claude` and `muse` — and only the browser opener isn't wrkviz's to
resolve, since the standard library's `webbrowser` picks that program from
`$BROWSER` or its own search. Rust wrkviz didn't move with it: its stamp is
compiled in, but it still spawns bare `zstd`, `xdg-open` and `kill`, runs
its backends and `git init` as spelled, and finds hg or sl with a `which`
that reads an empty entry as the working directory. Nothing else about Rust
wrkviz moved, apart from the version string and the embedded guide it prints:
`--version` prints the new number and `--userguide` carries the rewritten
guide, so saying the behaviour didn't change at all would except both lines
a caller can see. Rust dagrun and the Rust planner's production behaviour didn't move apart
from their version strings and embedded guides either, which is why their
canonicalizing resolvers above are still the ones they run. Python dagrun's git
stamps resolve the
same way its git backend does, its perf-row `_git_sha` included, while Rust
dagrun's version stamps are compiled in and its perf-row `git_sha()` still
spawns bare `"git"` in the caller's directory to label a row.
Dagrun outside sync and those stamps still spawns some bare names in either
edition, and the lists aren't quite the same list, so neither edition should be
read off the other. Python spawns `systemctl`, `systemd-run` and `ps` for its
scopes and `bash` for an unboxed step; Rust spawns `systemctl`, `systemd-run`
and `bash` beside a bare `getconf` its sibling hasn't got, and it doesn't spawn
`ps`. The profile programs split by edition rather than standing bare in the
same spirit, which is what an earlier version of this guide claimed for both. In
Rust, `b3sum` really is bare, while `perf` and `wprof` go through a resolver
that canonicalizes both the slash form and the `PATH` form before their
preflights, so a shimmed `perf` loses its name there too, and `sudo` is a bare
prefix in front of the resolved program. Python splits the other way: its
resolver returns `shutil.which` as spelled for a bare `perf` or `wprof` and
`Path.resolve()` for a slash one, with `b3sum` found through `shutil.which` and
`sudo` a bare prefix beside them. Either edition's pid-namespace wrapper is
stricter than the resolver and searches absolute entries only. Other tools keep bare-`git` version stamps
alogether: agent-scratch, tick-hub, herdr-run, local-ci-hub,
run-agent-prompt, parallel-experiment-runner and wrkslots. Python
local-ci-hub's bare `gh` stands beside those stamps. Only the first word
of an explicit command is anyone's to resolve, though: the `gh` inside
`env FOO=1 gh`, a `bash -c` command, a dagrun step or a caller's own
wrapper still searches `PATH` on its own terms. A spawn reads an
empty entry as the current directory in all of those places, so a `PATH`
with one in it is a host setup to fix rather than a shape the whole tree
defends against. Construction alone isn't the guard on the Python side, either,
because a command's `argv` is a list a caller can clear or rewrite afterwards —
a cleared transport command ran a planted `./api` that way, since `api` became
the program behind the empty entry. Every Python *GitHub* transport
therefore judges its `GhCommand` again at the spawn seat, before its own
arguments join the line: dagrun's artifacts backend, the planner's host and
wrkviz's metadata transport, as the Rust transport's spawn seat already
did. An empty command refuses there, and a bare rewrite resolves from a
nonempty entry or refuses by name. The other Python spawns that resolve
don't carry a `GhCommand` at all — dagrun's git backend and stamps, the
planner's host, priority `bash` and wrapper and stamp, and wrkviz's stamp,
initializers, zstd decoder and backends each resolve their program through
the same nonempty-entry reading, as spelled, while `webbrowser.open` and dagrun
outside sync and its stamps stay the bare seats named above.
Rust dagrun and the Rust planner don't use the resolver, so dagrun's sync `git`,
`gh` and `unzip` and the planner's live `gh`, `git`, wrapper and `bash` get that
canonical resolution without the identity judgment, which isn't a claim about
Rust dagrun's perf-row `git`, its scopes or its profile programs, where the
paragraph above states each seat.

GitHub Actions doesn't run this host's `gh` at all, and it still writes, so it
belongs here rather than in a reader's assumptions. Each run gets the workflow
token GitHub mints for it, scoped by the `permissions:` the workflow declares,
and this repository's workflows spend it in three places. The nightly notifier
(`.github/workflows/nightly-all.yml`, `issues: write` beside `contents: read`
and `actions: read`) runs `actions/github-script` to list the run's jobs, then
create the failure issue or comment on the one already open. Artifact uploads
run in the nightly, the cross-dagrun and both farmd workflows. The Pages
workflow (`contents: read`, `pages: write`, `id-token: write`, the last for the
OIDC token `deploy-pages` uses) configures Pages, uploads the staged site and
deploys it. Checkouts read with the same token. None of that draws on the
configured account's budget, and none of it is paced or proved here; a workflow
that later grows a `gh` step or a stored secret would be a new route, which is
worth checking in the workflow file rather than assuming from this list.

Two explicit choices deserve the same plainness. The Python planner's
`--gh-cmd` is the whole prefix, so `--gh-cmd /usr/bin/gh` runs a configured
account unpaced and unproved without any identity refusal; that's defensible
as an explicit choice like `$AGENT_UTILS_GH`, and the Rust planner's flag is
a smaller version of the same thing. Neither flag splits its value, so
`--gh-cmd "gh --x"` names one program with a space in it, and a bare name
still has to resolve in a nonempty entry before either edition spawns it. An
explicitly empty `--gh-cmd ""` (or `--gh-cmd=`) now stays empty in both
editions and refuses at the first call, at exit 2, rather than silently
becoming the resolver's command in one of them; Rust's parser used to
refuse it while parsing, so `--help --gh-cmd ""` exited 2 there where
Python printed help, and that timing claim wasn't true until now. Help,
quickstart and userguide print at exit 0 in Rust, a live plan exits 2 in
both editions and spellings at the first gh call — the open-PR list, before
any git fetch — and a fixture plan exits 0 in both, because nothing calls
gh. Whitespace isn't trimmed or split, so `" "` refuses a live plan as a
bare name only while no nonempty entry holds it; an executable literally
named a space runs in both editions, because that's the bare-name reading
working as designed rather than a hole in it. Help waits for the whole line in
both editions now, so `plan --help --gh-cmd`
refuses the missing value at the end of the line at exit 2 instead of printing
help, and an unknown flag, an extra word and a value its type or choices
refuse answer the same way in either order. The shapes still differ where
they always did, and they differ in both directions, which is why one example
can't stand for a shape. An explicitly empty typed flag exits 2 beside help
in both editions, in both spellings — `--freshness-max-behind ""`,
`--outage-min-prs ""`, `status --warn-threshold ""`, `graph --format ""`,
`status --format ""` beside graph, plan and clusters,
`--conflict-detector ""` and `--priority-source ""`, with Rust saying it
requires a value and Python naming the type or choice. String flags split
instead: `--gh-cmd ""` prints help in both, while `--repo ""`,
`--net-wrapper ""`, `--gate-check ""` and `--priority-label-pattern ""`
print help in Python and exit 2 in
Rust, so `plan --help --net-wrapper ""` still tells the editions apart.
Rust's flat parser takes every flag anywhere rather than `--gh-cmd` alone, so
`status --help --batch`, `graph --help --warn-threshold 3`, `--help=foo`,
`plan --help=foo` and `--batch=foo` print help there and exit 2 in Python,
while `-hh` goes the other way; Python's subcommands don't recognise
`--gh-cmd` at the top level or after `quickstart` at all. A flag-shaped value
isn't a missing one in Rust either, since its parser takes the next word
whatever it looks like. `plan --help --gh-cmd --bogus` prints help because
`--bogus` is the value, `plan --repo --help` runs a live plan with repo
`--help` where gh resolves, and `plan --gh-cmd --help --repo o/r` can run an
executable literally named `--help`, while Python refuses an option-like value in each
case and a choice still judges what it was handed, so `plan --format --help`
exits 2 in both. Values no type or choices govern still wait beside that:
`plan --help --prs x` prints help in both, because `--prs` is validated only
on a real run, and `plan --help --gate-check " "` prints help in Python where
Rust's validator refuses it, although a real run exits 2 in both.
`--version` is immediate only where a parser recognizes it. `--version`,
`--version --bogus` and `--version plan` print the version in both, and
`bogus --version` exits 2 in both, but `plan --version`,
`quickstart --version`, `plan --help --version` and `--version=foo` exit 2 in
Python, whose subcommands don't carry the flag, while Rust's flat parser
prints the version. The neighbours go the other way too: `--bogus --version`
prints the version in Python, where argparse defers the unknown word, and
exits 2 in Rust, while `--gh-cmd --version` prints the version in Python and
becomes the flag's value in Rust, which then prints help for want of a
command. Help beside it settles the same way in both, since `--help --version`
and `--version --help` print the version in either edition — Python's spelling
flipped from help when help learned to wait — and `--userguide` beside
`--version` prints the version in either order. `--userguide` against help
doesn't settle alike: Python's help wins in either order, Rust's guide wins,
`plan --help --userguide`, `quickstart --userguide` and `--userguide=foo`
exit 2 in Python and print the guide in Rust, while `--userguide --bogus`
exits 2 in both and `--userguide plan` prints the guide in both. Help itself
isn't the same text, either. Rust always prints the same general help,
subcommands included, while Python's is per-subcommand, and the version line
means ordinary help isn't byte-stable across a release. In the comparison that
caught this, at a fixed terminal width, Python's top-level help differed in
exactly that one line — 1,603 bytes from `COLUMNS=92` onwards, 1,620 between
86 and 91 and 1,635 at the default 80, because argparse wraps to the
terminal — and its five subcommand
helps were byte-identical, while every Rust help carried the same one-line
difference and Rust's embedded guide grew from 20,903 to 22,136 bytes with the
rewrite, which an earlier correction gave as character counts. Shipped tests pin
the parser table in both editions now, the flags the table leaves to its rule
included — `--priority-label-pattern` and `status --format` in both editions
and both spellings among them, with no other value flag standing outside the
lists — with a recorder showing what a live plan actually sent where a
flag-shaped word is a value, so none of this rests on a probe any more. The
planner's Python suite runs in the graph now, as `python.planner.test` beside
tick-hub's node. The edition stays archived, but both editions carry the same
identity and parser behaviour, and validation used to build, type-check and
package the Python planner while running none of its 157 tests, so a green farm
wouldn't have noticed if Python's parser moved; all ten files sit in the planner
component now, and a plan that selects the planner gains that step, which isn't
a promise that every gate runs it, since a path-selected gate that doesn't
select the planner won't. A shipped graph-contract test names the step, its
command and the paths that select it, tick-hub's pin in the planner's shape,
because deleting the node used to leave the contract green while
`component-planner` still matched the Rust and package steps. Neither
edition's table pins the version number itself. The Rust planner's own
production behaviour didn't move apart from that version string and embedded
guide. Minibeads' `--token` is worse than
unpaced under a wrapper, because the wrapper drops it. The flag documents
itself for bot-attributed calls and sets `GH_TOKEN` for the `gh` it runs from
`PATH`, while `gh-team` unsets that variable, so a call meant for the bot
goes out as the configured account instead, with nothing warning anybody.
One-off attribution therefore needs an explicit unpaced route, or a
configured login of its own. That reading comes from the submodule at the
commit this repository pins, and it can't be checked from this tree alone:
`ext/minibeads` is a gitlink, so an archive or a checkout without submodules
holds an empty directory there, and a reviewer working from one has to take
the `--token` claim on trust or fetch the pinned commit.

`$FLEET_REAL_GH` points at the real CLI by design on a fleet host, because
`gh` there may be a stub, so the merge queue and wrkslots' credential helper
can't be covered by arranging `PATH`; the merge queue needs an explicit
wrapper command in its own configuration, and wrkslots needs a decision
about what that variable should hold. Vibe-talk is further out again, and it
holds several tokens rather than one. Its `[documents]` configuration accepts
exactly one of a single token file, per-owner token files, or a token
command; the per-owner files load together, a request picks its token by the
lowercase repository owner, and pull-request names reuse the same fetcher as
documents, so the credentials and the callers are both wider than one file
and one index. It only runs `gh` at all when `github_token_command` is
configured, its fallback list then tries a user-local install under the home
directory before `PATH`, and the requests themselves are its own HTTP
client's. Its token source belongs to its owners. The quickstart (`gh-paced
quickstart`) lists the resolver's order step by step.

gh-paced needs to know three things: which identity the call runs as, and
where the real `gh` is.

- **Account.** `--account NAME`, or `$GH_PACED_ACCOUNT`. This is required,
  with no active-login fallback. Budgets are kept separately for each account.
- **Host.** `--hostname HOST`, else `$GH_HOST` and `$GH_TEAM_HOST` under the
  one rule above, else `github.com`. It's the GitHub host that login is stored
  for, written as a hostname with an optional port and nothing else — a scheme,
  a path or userinfo refuses, and so does an empty flag or a host that
  normalizes to nothing, such as `.` or `:443`. The flag settles it outright,
  and every child then sees that host in both variables beside the settled
  `GH_PACED_ACCOUNT`, so an extension calling back through `GH_PATH` can't meet
  an ambient account or a disagreeing host. Without a flag, an empty variable
  counts as unset, one host wins, and a disagreement refuses at exit 78 rather
  than silently preferring a side; a direct call in a team environment that
  carries only `$GH_TEAM_HOST` therefore runs on that tenant, where reading
  `$GH_HOST` alone used to send it to github.com. Budgets stay keyed by account name alone, so two hosts where somebody
  holds the same login share one budget. The buckets and cooldowns err toward
  calling less that way, but the rate-limit snapshot doesn't: a fresh snapshot
  from one host showing plenty remaining can suppress the refresh on another
  and skip the halving its real pressure earned. Renaming the account can't
  fix that when the same login stands on two hosts, because the login is what
  the proof reads, so give each host its own state directory instead:
  `GH_PACED_STATE_DIR` per host keeps the buckets, cooldowns and snapshots
  apart.
- **Real gh.** `--real-gh PATH`, or `$GH_PACED_REAL_GH`, each an absolute
  path here. Otherwise gh-paced uses `/usr/bin/gh`, then
  `/usr/local/bin/gh`. It never searches `PATH` itself, although a resolver
  may hand it a canonical file the resolver found there. Every candidate
  meets one judgment in gh-paced, because that's the choke point every
  route passes through: a direct caller names a file or takes a fixed
  location, while `gh-team` and the wrappers this guide prints exec gh-paced
  with `--real-gh`, so the scripts needed no second copy of the check and
  don't carry one. The file can't be gh-paced itself by device and inode,
  which is what makes a hardlink count where canonical-path equality didn't.
  Beside that, a readable file that isn't a plausible ELF binary and names
  gh-paced anywhere in it, comments included, is too wrapper-shaped to wrap
  again. Only a header whose class, encoding, type and program-header table
  all agree skips the scan, with the table inside the file, and that skip is a
  heuristic rather than a proof the kernel could load the file. Magic alone
  doesn't earn it, because a file opening with the four ELF bytes and a
  newline is still a shell script to the fallback below, but a crafted header
  satisfying every checked field — for example a foreign machine, a newline
  in the identification bytes, and one zeroed in-file program header — in
  front of a shell script skips the scan too. The kernel answers `ENOEXEC`,
  gh-paced's pre-exec spawn retries the file through `/bin/sh`, and the script
  runs under whatever account it names. It belongs with the
  hostile-configuration limits beside a pacer copy and a symlink alias, not
  with the accidental wrappers the scan stops; the 32-bit and `e_phoff=1`
  spellings and the same craft carrying this host's machine in the wrong
  encoding behaved the same way in a probe, while breaking one checked field
  brought the file back into the scan. Everything else gets scanned whole,
  with enough overlap that a mention straddling a chunk boundary counts. The
  kernel isn't the only reader here, since gh-paced's pre-exec Rust spawn
  retries an `ENOEXEC` file through `/bin/sh` (a plain `Command` returned the
  exec-format error in the probe), so deleting
  the shebang — or opening with a byte order mark, a blank line, a space, bare
  ELF magic or another format's magic — still leaves a script the shell runs.
  A read that fails counts as wrapper-shaped too, the first read included,
  because the unread rest could name anything; an interrupted read simply
  retries. A file nobody can open proves neither thing, though. Execute-only
  is how a real binary can stand, while a script in that state can't be read
  by its interpreter or by the shell fallback.
  A configured file that fails refuses by name at exit 78. A direct call with
  no choice made skips a fixed location that fails for the next one, and a
  fixed location also has to be an executable file this user can run, so a
  clean file nobody can execute doesn't block the real gh behind it; the call
  answers 78 only when executable files stand there and none of them is the
  real CLI, and 127 when nothing executable does. A configured file keeps its
  older answers instead, since somebody named it outright: missing or not a
  file stays at 127, and a non-executable one fails at the spawn. The wrappers
  name the first fixed regular executable file they find outright, so on those
  routes a wrapper-shaped file refuses by name instead of being skipped. The
  costs are plain, and one lands on tests first: a fake or a shim that merely
  mentions gh-paced in a comment refuses as the real gh, so the fakes in this
  tree don't mention it. Scanning a non-ELF binary can also refuse one that
  merely carries the word, which is the safe direction on a Linux host, where
  such a file reaches a shell or a `binfmt_misc` handler rather than loading
  as the real gh. What the scan can't see stays a stated limit rather than a
  claim. A copy of the pacer binary is a plausible ELF, the crafted polyglot
  above skips the scan on every route — `--real-gh`, the environment and
  gh-team included, since that's the route the reviewer's craft ran through —
  a script exec'ing a symlink alias under another name doesn't name gh-paced,
  and neither does one that builds the name from separate strings. Anyone who can configure the real
  gh can configure anything, so this judgment stops an accidental or
  plainly-spelled second wrapper, not a hostile configuration.

### The identity is proved locally, before any API call

Before a non-local call is admitted, gh-paced asks the real gh for the stored
token of exactly that account on exactly that host:

```bash
gh auth token --no-refresh --hostname HOST --user NAME
```

Admission is the deadline that matters, because admission itself may refresh
`GET /rate_limit`. A proof placed after it would already have made an API call
as whoever the ambient environment named, and the refresh would have written
that account's numbers into the configured account's state. No budget has been
charged when the proof runs, so a refusal costs the account nothing, and a
line the classifier already refuses needs no identity at all.

The read can't contact GitHub. `--no-refresh` stops gh refreshing an expired
or near-expiry token over the network, the update notifiers are off, and every
ambient token variable is removed first, so `--user` can only answer from the
credential store. A locked keyring gets the proof's own 10 s, and then the
call refuses rather than waiting behind a prompt nobody can see. A
git-credential call's wait bound doesn't cut that 10 s, because the read is
the call's own work rather than a wait, and the waiting section says the same
thing from the other side: a call that waited for nothing is admitted however
long its own work took. So `GH_PACED_GIT_MAX_WAIT=0` doesn't make a slow
keyring fail, although it still bounds every wait for a budget or the lock.
That bound covers the read's descendants too, not just the process gh-paced
started, so a helper that
keeps the output pipe open after its parent dies can't hold the call past it,
and it's a hard bound rather than a bound plus a grace period: whatever
gentle killing it tries happens inside the same deadline, for the proof and
for a rate-limit refresh alike. Ctrl-C during either one doesn't orphan that
child group, either. Gh-paced kills the group and then dies by the signal
itself, so your shell sees the interruption you actually sent instead of a
wrapper that outlived it.

What gh then receives is that credential and no other real one:

- `GH_TOKEN`, `GITHUB_TOKEN`, `GH_ENTERPRISE_TOKEN` and
  `GITHUB_ENTERPRISE_TOKEN` are removed from the child's environment, the
  rate-limit refresh included. Removal matters, because an empty variable
  counts as unset to gh and sends it back to a stored login.
- `GH_HOST` names the configured host, and the stored token goes in the
  variable that host uses, read the way gh reads it rather than the way the
  help summarises it. A configured host is normalized before gh sees it —
  lower case, no trailing dot, a default `:443` dropped — so the table
  answers for that normalized spelling, and `GitHub.COM.:0443` is simply
  github.com by the time it gets here:

  | Normalized configured host | Variable |
  |---|---|
  | Any host still carrying a port, `tenant.ghe.com:8443` and `github.localhost:8080` included | `GH_ENTERPRISE_TOKEN` |
  | `github.com`, any `*.github.com`, `github.localhost`, any `*.github.localhost`, any `*.ghe.com` | `GH_TOKEN` |
  | Everything else | `GH_ENTERPRISE_TOKEN` |

  A non-default port comes first, which is the part that's easy to get wrong:
  gh judges the host string it was given, so a port still standing after
  normalization moves even a `ghe.com` tenant into the Enterprise family. A
  target in a positional or a repository value gets no such rewrite, though,
  and the limitations say what a port or a trailing dot costs there.
- The other family's variable holds a plainly fake placeholder,
  `gh-paced-no-credential-for-another-host`, so a target in that family can't
  fall back to a stored login. The placeholder covers nothing in the
  configured family, because one variable serves the whole family and it
  holds the real token, which is why the targets below are refused by name
  instead of left to it.
- The token rides only in that environment. No message, audit record or state
  file holds it, and a refusal doesn't quote gh's own words, since they can
  name other logins.

A missing, empty or misshapen stored token refuses at exit 78, naming the
account and host to repair with the real gh directly. There's no fallback to
the active account and no identity probe: gh-paced doesn't run `api user` or
`auth status` to learn who the caller is, because a measured guess is still a
guess, and it would spend the account's budget to make it. This proves which
stored credential gh receives. It doesn't prove GitHub still accepts it, since
only the paced call can learn that, and a suspended or revoked login fails
there rather than quietly becoming somebody else. The login also has to be a
non-expiring one. The proof reads with `--no-refresh` and hands the result
over in the environment, where gh refreshes nothing, so a login made with
`--expiring` starts failing at expiry and keeps failing until somebody
repairs it with the real gh.

Targets the wrapper can read are judged before the identity read, and another
host refuses at exit 64. That covers `$GH_REPO` and every `--repo` value in
every spelling gh accepts — `[HOST/]OWNER/REPO`, a full `https://`, `ssh://`
or `git://` URL, and the scp-like `git@HOST:OWNER/REPO.git` — a `gh api`
`--hostname` or full URL in any scheme case (the api and uploads names of
github.com and of a `ghe.com` tenant map back to the host a login is stored
for), a `--hostname` or an attestation signer wherever one stands on a
modelled command, a standalone URL or repository gh takes as a positional,
the named URL and repository flags (`--url`, `--parent`, `--duplicate-of`,
the sub-issue and blocking flags, `--repos`, a template, source or branch
repository), `--host` beside `--hostname`, config's `-h` included, and the
host in a git credential request. Config's flag matters although the call is
local, since `config set git_protocol ssh --host tenant.example` would
otherwise write another host's configuration; only the settled host answers
there.

A credential request is read whole, for `get`, `store` and `erase` alike,
inside a `get` call's wait bound. Knowing four exact keys and stopping at the
blank line was the hole, because git really sends `password=`, `credential=`
beside `authtype=`, `wwwauth[]=` and helper state, a `path=` can carry a token
parameter, and cased duplicates or content behind the blank line went to gh
unread. What runs is narrow on purpose: UTF-8 lines ending in LF or CRLF, one
blank line or EOF terminating the request with nothing behind it, each exact
lower-case key git documents standing as it should, and no credential or
helper-state key, unknown or cased key, malformed line, padded value or
contradiction between `url=` and the lines beside it. Only a clean request is
replayed, and then byte for byte, `auth git-credential -- get` included. The
price is that storing a password through git can't run through the pacer at
all, however ordinary git makes that line, because the pacer only answers with
the login it proved; a clean `store` or `erase` naming the configured host
still runs exactly as spelled, and a request with no host stays gh's to
reject. Relationship flags that take a list
are read as the comma-separated value pflag parses, quotes included, so
`--add-sub-issue='"https://tenant/o/r/issues/1"'` doesn't hide a tenant
behind a quote character. An empty value in gh's own flags or environment
counts as absent rather than as a target nobody can judge. A target doesn't stop
naming a host because it dropped part of its scheme, so `ssh://`, `git://`,
`https:tenant/...`, `https:/tenant/...`, `https:///tenant/...`,
`//tenant/...`, `\\tenant\o\r`, `\/tenant/o/r`, `scheme:\\tenant\o\r`, a bare
`tenant/o/r/pull/1` and `intranet/o//r` answer as the full URL does, while
`:443`, a trailing dot and a trailing slash are the same target spelled out.
Separators count in any mix and empty parts collapse, because a repository
position holding either spelling names a host outright or it's a line nobody
meant. An unknown scheme refuses as a transport gh-paced can't judge, however few
separators stand behind its colon: `custom:tenant.ghe.com`,
`custom:tenant/o/r`, `custom:/tenant/o/r/pull/1` on a URL-shaped positional
and `custom:/repos/o/r/hooks` or `custom:tenant.ghe.com/repos/o/r/hooks` on an
api endpoint all refuse, exactly as `file://` does. An endpoint isn't a bare
repository, so the exemptions below don't belong there, while a search
qualifier behind a slash or a query mark keeps its colon. Three bare shapes keep their colons, since each is already
judged as what it is: `other.example.invalid:o/r`, which gh reads as an owner
on the configured host, a port in `tenant.ghe.com:8443/o/r`, and userinfo
before a host. A port with no path gets no such exemption, because
`tenant.ghe.com:8443` alone names no repository anyone could run. Nobody here
has confirmed how real gh treats the backslash or unknown-scheme spellings,
and that uncertainty is the reason to judge them rather than a reason to let
them through. One repository and authority parser answers for every place a
target can stand, rather than a loose parser taking the scheme while a
strict one takes the host, because that split is what let
`--repo https:/tenant.ghe.com/o/r` and `GH_REPO=//tenant.ghe.com/o/r` run.
Userinfo doesn't hide an authority either: `user:secret@tenant/...` is
judged by the tenant after the `@`, and the secret doesn't reach a refusal,
an audit record or the recorded command, however many commas, semicolons,
parentheses, quotes or slashes the password itself holds, since the redactor
takes userinfo out before it splits a token on delimiters. Naming the
configured host doesn't make a target safe, though, because a target can
carry another real credential beside the proved one. A password in userinfo
always refuses, as does empty userinfo, a credential in a query, fragment or
matrix path parameter such as `api user?access_token=…`, and a user name alone
that could be a token
standing where a name belongs; `git@github.com:o/r.git`,
`ssh://git@github.com/o/r`, the configured account itself, and a bare
`x-access-token` with nothing after it still run. That check covers clones,
gists, checkouts, extensions, api URLs and plain endpoints, `$GH_REPO` and the
named flags alike, because whether real gh retains the other credential on
every route is exactly the habit this wrapper won't lean on.

A key answers by what its components mean, and the grammar spells out only the
benign side. That's a narrower and more honest claim than saying no unenumerated
variant can get through. Separators and camel case split a key first, while the
alphanumeric runs stand beside those pieces so `2FA` and `SAMLResponse` still get
read joined. A known credential stem then counts wherever it stands and whatever
follows it, except a tail that plainly makes another English word, so
`access_token`, `accessToken`, `tokenbase64`, `secretblob`, `authn`,
`authenticator`, `passkey`, `keytab`, `truststore` and `private_pem` need no
entries of their own, while `tokenizer`, `secretary`, `author` and
`authenticated` stay the words they are. A `key`, a `code`, a `phrase` or a
`seed` counts with any modifier that isn't known-benign, joined or separated,
and unknown material after it now fails closed in both directions, invented
tails included. `rsa_key`, `ed25519_key`, `license_key`, `security_code`,
`one_time_code`, `recoverycode`, `seed_phrase` and the next algorithm or owner
nobody thought of all answer the same way, as do `key_string`, `key_raw`,
`key_hex`, `key_payload`, `phrase_value`, `seed_data`, `code_hash`, `key_code`
and an unlisted compound such as `key_thing` or `phrase_frobnicator`; a
material list was only ever the spellings somebody thought of, so the benign
lists are the only escape. Unknown glued tails count too — `rsakeyfoo`,
`recoverycodexyz`, `pincodefoo` and `userpinfoo` refuse, where what followed
used to have to be known glue. Exact tails matter in both directions, so
`key_value_store` runs while `key_value_store_data` doesn't, and `keycode` is
the keyboard word while `key_code` names material. A benign word can't be
borrowed by a suffix or a negation either, glued or separated:
`nonpublic_key`, `notpublic_key`, `privatepublic_key`, `insecurepublic_key`,
`vaultsort_key`, `non_public_key` and `private_public_key` refuse, because a
benign modifier is the whole component or a known ordinary prefix in front of
one (`mypublic_key`, `httpstatus_code`, `user_public_key`), never any
unlisted prefix. The short words — `pin`, `otp`, `pat`, `cred`, `pass`, `sig`,
`sid`, `salt`, `mfa`, `2fa` and their kin — no longer need known glue after
them, bar exact plain English (`spindle`, `patch`, `design`, `signal`, `sidebar`,
`compass`, `sacred`, and the ordinary words built on them, so `Designer`,
`signage` and `designated`, `keyframe` and
`keyframe_rate` run again), while `sid`, `phpsessid` and `mysid` refuse
beside `pincode`. The owners fail closed the same way the compounds already
did, which is the part an earlier version of this guide oversold when it
said invented tails were included. A known owner — signing, vault,
identity, crypto, cert, cipher, encrypted, recovery, private, sensitive,
capability, access, refresh, master, root, ssh, login, wallet, api,
client and their listed kin, the short algorithms beside them — counts
with an invented tail joined or separated, behind a glued, separated,
camel-cased or indexed prefix, and only the benign side is spelled out, as
whole ordinary words rather than a familiar first word. `signing_hex`,
`signingzqx`, `vault_hex`, `recovery_words`, `capability_url`, `share_link`,
`magiclinkfoo`, `brokerurlfoo`, `encrypted_public_key` and
`hash_key_material` therefore refuse in a field, a config line, a GraphQL
argument and a header alike, since links count with a tail behind them and
`magiclinkfoo` answers like `rsakeyfoo`. A company prefix gets the same
answer the tested separated spelling always did, so `acmesigning_hex`,
`frobvaultzqx`, `acmeCertHex` and `acmesigning2_hex` refuse inline, as config
and in the audit, while `concert_hall`, `capital`, `rapid`, `uprooted` and
`grasshopper` stay English. An index or a fragment on its own names an
instance of the material beside that, so `signing2`, `signing_12`,
`vault_on`, `signing_ing` and `api2` refuse where `identity_provider2`,
`encryption_at_rest`, `accessibility` and `vaulting` keep running.
The price is plain: `code_signing2` and its kin refuse with the rest, although
`code_signing` itself runs. A benign tail has to read whole, so
`identity_provider_url`, `access_control_list`, `private_repo`,
`root_cause_analysis`, `vault_name`, `certificate_status` and `code_signing`
run, while a benign first word can't shelter the data behind it. An index in
front of a benign tail names an instance rather than material, which is the
neighbour that rule used to miss in the safe direction: `vault2_name`,
`api2_url`, `code_signing_name`, `signing2_name`, `signing_department2`,
`session2_count`, `secret2_name`, `auth2_status` and
`acmevault2_name` run on every route tried, as `signing_department`,
`signingDepartment` and `identity_team` do, while `vault2_hex`, `api2`,
`tokenvault2_name` and
`code_signing_hex` still refuse, since only the component the index stands in is
excused and a token in front of it still answers for itself.
Ordinary names outside the
old stems count where the reader knows the shape beside those owners:
`id_rsa` and its kin (not `id_rsa.pub`, `ssh-ed25519` or another public
algorithm identifier), `magic_link`, `reset_link`, `presigned_url`,
`signed_download_url`, `broker_url`, `webhook_url`, a connection string or
a database URL, since the password rides inside one. `homepage_url`,
`download_url`, `callback_url`, `permalink` and `symlink` name no such
owner and run.
Only the known-benign meanings get spelled out, and they're the lists that have
to stay complete enough to keep ordinary calls running. A cache list takes a bare
`key`, and `sort_key`, `public_key`, `cache_key`, `primary_key`,
`idempotency_key`, `hash_key`, `config_key`, `file_key`, `document_key`,
`feature_key`, `monkey`, `keyboard`, `keycode`, `key_points`, `keypath`,
`key_value`, `key_value_store`, `public_key_data`, `status_code`,
`calling_code: 44` beside `country_code`, `job_code`, `tax_code`, `error_code`,
`zip_code`, `xcode`, `code_review`, `codegen`, `seed_value` (the random seed a
test records, on that bargain), `random_seed`, `catchphrase` and
`search_phrase` all mean something else, as `pinned`, `private`, `client_id`
and a search qualifier do. A benign modifier names its word rather than
the material behind it, so the sentence an earlier version of this guide
wrote here — that a known-benign modifier keeps its word benign even with
material behind it — is now false except for `public_key_data` and its kin
(`public_key_material`, its text, string and bytes spellings, since a
public half is the stated bargain) and a plain `status_code_value`.
`hash_key_material`, `sort_key_data`, `file_key_data`, `config_key_data`,
`qr_code_data`, `status_code_hash` and `key_data` refuse beside them, and
`encrypted_public_key` doesn't borrow the public bargain, because every
owner whose material is a credential denies the benign modifier behind it.
Exact metadata is wider than three examples, and wider than it was.
Fourteen stems — token, secret, session, cookie, password, credential,
apikey, auth, authorization, authentication, passkey, oauth, jwt and
signature, plurals included — against thirty-eight metadata words (name,
count, total, status, enabled, disabled, required, expired, valid,
invalid, present, missing, configured, revoked, active, format, length,
version, owner, expiry, expires, method, policy, fingerprint, algorithm,
scope, audience, provider, rate, limit, quota, mode and their plurals),
plus a few exact ids and types (`credential_id`, `apikey_id`, `auth_type`,
`key_fingerprint`) and a rate with its unit, name, count or report on a
credential rather than holding one. Providers and rates are the new width
worth knowing about: `oauth_provider`, `identity_provider`,
`sessions_per_day`, `tokens_per_minute` and `session_rate` run beside
`secret_name`, `secret_names`, `session_count`, `token_total`,
`apikey_name`, `tokens_count`, `token_expiry`, `auth_status`,
`auth_method`, `password_required` and `credential_id`. Only
that shape does: anything beside it answers through the shapes above, so
`secret_name_value`, `my_secret_name`, `auth_status_value`,
`credential_id_value` and `secret_names_value` refuse. Everything else pays a stated
price. `token_type` and `tokentype` refuse beside the token they describe,
`tokens=1` refuses and redacts although it's a count, and a `deploy_key` or
`ssh_key` field refuses although GitHub's own deploy keys are public halves,
because the key can't tell the public half from the private one. An unlisted
benign compound such as `promo_code` or `ratelimit_key` refuses until somebody
can say why it's benign, rather than running until somebody notices it isn't.
The stems and owners are still a vocabulary, and an unlisted benign compound
beside one — `login_redirect_url`, `key_text` — refuses until somebody can
say why it's benign. That price is real, since `login_redirect_url` is an
ordinary name in plenty of configuration and the login owner can't tell a
redirect from a link that is itself the credential.
Whole ordinary words means the reader's list rather than English generally, too:
`certificate_renewal` is an ordinary name nobody listed, and it refuses until
somebody can say why it's benign, where `signing_department`,
`signingDepartment`, `identity_team` and the indexed metadata beside them
(`session2_count`, `secret2_name`, `auth2_status`) are listed now and run.
The limit sits on the other side and shouldn't be smoothed over: the stems,
short words, URL owners and identity owners are still a vocabulary, so a
wholly new word for a credential that shares none of them, and carries no
`key`, `code`, `phrase` or `seed` either, isn't caught by its name. What the
construction closes is the unknown modifier, the unknown material tail, the
unknown glued tail and the glued prefix or index around a word it does know,
which were the neighbours every longer list kept missing. Raw fullwidth keys and a
literal
`\u0074oken=` in plain text still run beside that limit, although JSON and
GraphQL string escapes decode.

One shared reader finds the key standing before a separator, and the credential
scan, the method-override scan and the record scrubber all ask it. That matters
more than it sounds, because the readers used to disagree in exactly the place
canonical spellings stand: the quote right before a JSON colon counted as a
separator, so `"token": "…"` read back empty, and the space in TOML's
`token = "…"` did the same work, while the scrubber already knew better. The
shared reader takes trailing spacing of every kind, quotes and Markdown
emphasis off first, and then reads back over the characters a key is made of,
brackets and quotes inside the run included, so `a[token] = …`,
`"a[secret]" : …`, `**token:**` and `os.environ["TOKEN"] = …` keep their
nesting. Every `=`, `:` or arrow answers through it after percent escapes come
off to a fixed point, which makes a query, a matrix parameter, JSON, TOML and
a header one question rather than five lists; commas, pipes, slashes and
nesting don't need lists of their own either, and nesting past 32 decoding
rounds refuses rather than being read half-decoded. A value still has to hold
something, so `token=`, `token=""` and `token=&x=1` stay absent, but the
material reader looks past everything that holds nothing in any
concatenation, order or repetition first — blank quoted runs, `[]`, `{}`,
`[null, ""]`, anchors and tags. A container holding nothing material is empty
in the spellings strict JSON wouldn't read too — `[null,]`, `{x:false}`,
`{x=null}`, `['expired',]`, a trailing comma, single quotes or an unquoted
mapping key — and at any depth, since a material token settles it where it
stands. A mapping key counts only inside braces and only with its separator, so
`{x}` and `[x: null]` stay material, and a number, a mismatched close or any
other token makes the container material wherever it stands; a container whose
empty reading didn't excuse it is material beside them, so `token=(null]`
refuses on an api route and `[null /*x*/,null]` refuses everywhere, while a
reference is asked first and `{{ env.TOKEN }}` runs. Shell concatenation makes
`token=""FAKE-…`
canonical rather than contrived, and it refuses beside `token=[] FAKE-…` and
`_method=""DELETE` in an endpoint, an input, a field file, a header and the
audit scrubber alike, where stopping at the first quote used to land the
value in the record in full. A colon doing ordinary work — `https:`, a time, a search qualifier like
`author:` — names no credential. One parameter value isn't a config line with a
sentence underneath it, so an endpoint, a header value and a positional read
that value through decoded `%0A`, `%0D` and `%0D%0A`, literal newlines and
carriage returns alike, beside the `%0B`, `%0C` and tab controls that already
refused. `user?token=expired%0AFAKE-…` refuses for empty, boolean, status,
reference and placeholder openings alike, plain `expired%0Ahunter` and the
header spelling refuse beside it, and `id-token=write%0A…` refuses too, since
the permission reading got the same flag rather than its own bargain. A real
`&sha=` or `,sha=` still ends the value, and ordinary encoded newlines run
(`user?q=hello%0Aworld`, `user?token=expired%0A&sha=abc123456`), while a spaced
`;` after a decoded newline is still a comment, so
`user?token=expired%0A;sha=abc123456` refuses where `&sha=` runs. Config lines
keep their first line, because a line really does have the next one underneath
it. The header's scheme readers see the decoded value the named scans see, so
`Bearer%20…`, `%09`, `%0A` and `%0D` refuse where a literal newline always
did, and the whole-text scheme question in a field file or raw input decodes
the same way (`Bearer%0A…`, `Bearer\n…`). An unnamed scheme in an endpoint
query is scanned beside them, so `user?x=Bearer …` refuses while
`user?x=oauth%20flows` runs. A `+` inside a query counts as the space a query
ordinarily spells with it, so `user?x=Bearer+…`, a Digest whose pairs a `+`
joins, a semicolon behind the `?`, an escaped `%2B` and a link's query inside a
header value or a field's text all answer as their spaced spellings do, while
`user?x=oauth+2.0+flows` and `search/issues?q=C%2B%2B+templates` run. The seat
decides, and only a query is one: a path, a matrix parameter, a fragment (a `?`
inside one included), a header carrying no query and a field's own `q=Bearer+…`
keep their `+`, since nothing form-decodes those, so `Accept: Bearer+FAKE-…`
still travels beside `repos/o/Bearer+FAKE-…`. One target or header value reads
through its spacing, while a line of text ends a query at the spacing that ends
its token, so a sentence behind a link isn't the link's query.

One spacing definition serves the classifier, the credential readers, both
scrubbers, the loose reader and both wide decoders, and the places that split
text into words ask it now too. That last clause is the fix, because the
predicate was one definition for a round while the scrubbers still split on
White_Space: a literal space in `repo clone https://github.com/o/r?x=Bearer
FAKE-…` put the value into the refusal record itself, and `token<U+200B>FAKE-…`
was one word to the named pass although the call had refused it as two. The
token, segment and named passes all take their words from the shared predicate,
any spacing introduces a named value rather than a space or tab alone, and a
scheme separated from its value by a zero-width space, a bidi embedding or a
Hangul blank refuses where a space would and doesn't stay in the audit either;
the pricing section names the set. Two spans may still cross that spacing,
because a span the call reads whole can't be cut where a word ends. A target's
query or fragment goes whole with the rest of its own text, since nothing after
it can be told from its continuation, and an authority whose `@` stands behind
spacing stays one token, invisible marks inside a password included. The price
is visible in the record rather than in the call: `see https://e.com/a#section
and details` records only `see https://e.com/a` where that text is one argument,
although the next argument keeps its words because each one is scrubbed on its
own, and a plain spaced password with no authority marker beside it isn't a span
any reader can name. Ordinary text keeps its spacing exactly as spelled beside
that, invisible marks, controls, bidi embeddings and Hangul blanks included.
Controls stay out of the shape reader's spacing on purpose, which that section
prices, because a CJK unit's bytes are
controls as readily as `\x01` is.

The strict scans' 1,024-byte bound is a limit of the call itself, not only of a
scan taken alone, and its routes are worth naming, because an earlier version
of this guide called it the endpoint's alone. Only a target carries it — every
place read as one, an api endpoint and the clone, homepage, gist and
`search/issues` targets among them — while a header, a clone branch and a
positional aren't bounded that way, and
a field file, raw input and an inline field meet other readers beside it and
refuse at every length. The strict scans trim a target value's opening spacing
and then examine its first 1,024 bytes, beginning with the first byte that isn't
spacing; spaces before the value don't spend the bound, a decoded newline
inside it doesn't end the value, and material whose first byte is the 1,025th
or later travels in a target. Behind `token=""`, 1,021 spaces leave the shaped
word's first byte as the 1,024th and it refuses, while 1,022 spaces put that
byte outside and it travels with nothing of it in the record. The turn counts
bytes rather than characters, and a character starting inside the bound counts
whole, so an `é` whose first byte is the 1,024th refuses where the plain shaped
word in that position does, a `€` starting at the 1,023rd refuses beside it,
and an `é` starting at the 1,025th travels; a shipped test pins that exact
turn. Config lines and the scrubber aren't bounded that way any more. The
trailing reader's 2,048-byte cap, the second one behind a plain word and the
scrubber's 8,192-byte pending cap are gone, so a shaped word after thousands of
spaces or words of comment refuses in a config line, and so does one far down
an indented block, in the call and in the audit alike. Nobody should read that
as trailing text without a bound anywhere, though, since a target's strict
bound is exactly the one that stayed, and it still governs endpoint material
past 1,024 bytes however the container holding it is spelled.
Named credentials in free text get the same over-approximate scrubbing in
records — `apikey=`, `pwd=`, `key_string=`, `sid=`, `id_rsa=`, `magic_link=`,
`nonpublic_key=`, every auth scheme the call knows with Digest pairs, arrows,
tables, `.netrc`, Dockerfile and fish lines, block scalars, YAML anchors,
command flags, an escaped `token%3D`, a bracketed `a[token]=…` and an XML
`<token>…</token>` element included — because the scrubber shares the key
grammar as well as the reader, and scrubbing its own output changes nothing.
A secret typed as ordinary prose, a bare token where a query or label belongs,
and the raw fullwidth or literal `\u0074oken=` spellings still stand as spelled,
which the audit section says plainly. Free-text labels, templates and bodies aren't
judged as targets beyond that redaction, whatever URL they mention. A bare URL whose host is a single
label counts, as `intranet/o/r/pull/1` does, and `secret set --repos` and
`variable set --repos` are read as the comma-separated list pflag parses, so
one entry naming another host refuses the line however the others read. An
attestation signer's `.github/workflows/...` directory reads case-insensitively
beside them, because counting the parts with exact case let `.GITHUB/workflows/…`
run unjudged.
`$GH_REPO` and `--repo` are judged even on a command gh-paced doesn't model,
because a repository naming another host doesn't become safe because the
command carrying it is an extension or a gh built-in newer than the command
tree. The rest of a modelled line is read by naming its target flags and its
text flags outright, `--repo` included, so a refusal follows what a flag
means rather than how the caller spelled it: `--url <url>` and `--url=<url>`
answer the same way, while body text, a search query, a label name, project
text and a Go template that happen to hold a URL stay text in every
spelling, a body that looks like `--repo=...` and a query standing after
`--` included. An unambiguous target flag is judged wherever it's named on a
modelled command, not only on the command it belongs to: `pr view --url
https://tenant.ghe.com/o/r/pull/1`, `pr view --repos tenant.ghe.com/o/r`,
`pr view --parent …`, a signer, `--branch-repo` and `search issues --hostname
tenant.ghe.com x` all refuse, and an empty `--hostname` counts as absent while
the configured host runs in any spelling. The tables answered by command
before while the unknown-flag refusal answered by name, so those lines were
known enough to run and not known enough to judge. Real gh presumably rejects
most of them today, but a `--hostname` on a read command is a plausible
addition, and that's the same future-gh bargain the unknown-flag refusal
exists for. Two names keep their scope, plainly, because they really do mean
something else elsewhere: `--template` is a repository only on `repo create`
and a Go template or a template name on other commands, while `--source` is a
repository only on `repo sync`, a local path on `repo create` and a filter on
`repo list`. Gh giving either name a repository meaning on a third command
therefore wouldn't be judged until the tables say so. The shorthands stay
scoped for the same reason, since `-r` names the repositories on a secret or
a variable and a reviewer, a reason or a ref elsewhere. A local line answers
for the target flags it names outright in the same way, `alias list --hostname
tenant.ghe.com` included, while `$GH_REPO` and its positionals stay unread
there because it needs no login and gh doesn't target it. A help or version
flag before the command can't hide it either. Cobra strips a flag carrying `=` without looking at its value, so
`--help=false auth setup-git` names that command exactly as the bare line
does, and the walk that finds the command words strips it the same way now;
a later `--help=false` also cancels an earlier `--help`, as pflag has it. A
flag standing before the command words that gh-paced doesn't know refuses
outright, because it may take the command as its value and there's then no
command left to judge; cobra's `__complete` and `__completeNoDesc` refuse
beside it, since a completion request carries a half-typed line gh-paced
can't read as the call it would become, and answering one can reach the API.
Cobra's own walk gets the same respect in the other direction. It skips an
empty token and a bare `-` while it looks for the command, so a lead token
spelled either way refuses here rather than turning `"" config get
oauth_token` or `auth "" git-credential get` into an opaque write with only
`--repo` judged. A bare `--version` below the root refuses beside them,
because cobra treats it as a boolean only at the root and may consume the
next word elsewhere. `codespace ports` is the one runnable group, so a flag
standing there may belong to `ports` itself or hide the child cobra would
find after stripping it, and a line where a child is in reach refuses. That
covers an unknown flag, as in `--bogus=x forward`, and it covers the
documented codespace flag too, which is a break worth finding here rather
than in a script: `codespace ports -c name forward 8080` refuses, as do
`-cname forward` and `--codespace=name forward`, although gh itself runs
those lines. Put the child first and its flag after it, `codespace ports
forward -c name 8080`, and the call runs paced. A codespace actually named
`forward` still runs as `codespace ports -c forward`, because `-c` takes that
word as its value and no child stands behind it.

An unknown flag on a modelled command refuses outright, long or short. The
easier bargain — judge every positional one reading produced — doesn't
cover the others, because after a bare unknown flag nothing has a settled
alignment: in `pr view --newflag --json <tenant URL>` a value-taking
`--newflag` would consume `--json` and leave the URL as the positional,
while a parser that trusted the known flag let `--json` consume the URL
instead. The cost is worth saying plainly. A flag a newer gh adds to a
command gh-paced models is unusable through the pacer until the tables name
it, however harmless the flag looks. A name the tables already have remains
a limit in two narrower cases: gh reusing it with the opposite value-taking
behaviour, since the tables still read it the old way, and the scoped
`--template` and `--source` gaining a repository meaning on a third command.
A same-arity target flag simply standing on another command isn't a limit any
more, because the tables judge that name wherever it stands. What stands
after `--` keeps its own rules — a clone's git parser included — while an opaque command's own
arguments stay unread beyond `$GH_REPO` and `--repo`.
Positionals count by the place they stand in, from gh's
own usages, because guessing from shape failed in both directions: a
single-label Enterprise host in `repo view intranet/o/r` ran, while a skill
path with a version in it and a clone's directory refused. The repository
position therefore takes a host of any shape, while a command whose
positional is a number, a path, an owner or a filename has no target in its
ordinary places, so only a plainly URL- or host-shaped word answers there, as
the paragraph below says. An autolink's template is an
external tracker's address by design and `issue artifact create` names the
issue first and then the files or links to attach, so only that first
positional is a target there, while the commands that take several issues
or artifacts take a URL in every position and a local skill directory is a
path. A gist name maps back to the host beside it, which is how gh's
documented `https://gist.github.com/OWNER/ID` and the credential request
git makes for it run on github.com, while a tenant's gist name still
refuses. An empty positional uncounts those places, and a bare `-` on a
command with a target does the same work, so every positional then answers in
both readings, URL and repository alike: alias resolution runs before the lead
refusal, which is how `"" pv <tenant URL>` expanded to `pr view "" <tenant
URL>` and ran, as `pr view - <tenant URL>`, a clone behind a dash and an alias
expansion ending in one did while every empty spelling refused. A non-empty
extra word is the same bargain in a weaker form, so a word past the judged
places answers in both readings too — `pr view 1 <tenant URL>` and its issue,
repository and gist equivalents — while a clone's directory, a gist's directory
or new name and a skill path keep their exemptions, since those places really
are a path or a name, and a third word behind one of them doesn't. That's a
judgment of the extra word rather than a refusal of extra arguments as such, so
a benign `pr view 1 2` still goes to gh for gh to reject, and only an extra word
that names another host or carries a credential refuses here. `config get`
and `config set` get the stricter version, one key and a key with a value and
no other arguments, because the word in second place is exactly how an identity
key stands behind a harmless one. A plainly URL- or host-shaped positional on
a modelled command with no target in its ordinary places answers for itself
beside them, a run, release, workflow, codespace, `browse` or project view
included, while positionals that really are text, a value, a path or another
program's arguments stay unread: a search query in every family that takes one,
an autolink's tracker template, an artifact create's files and links behind its
issue, a variable's value, a gist's files, a repository path under
`repo read-file` or `read-dir`, a key file under `ssh-key add` or `gpg-key add`,
a local skill directory however dotted, an attestation `oci://` image and what
a codespace hands its child. A password needs no punctuation beside it all the
same: a plainly shaped `user:secret@github.com/o` refuses on a run, a release,
`browse`, a project or a codespace, after `--` included, while an email
address or `foo@bar` carries no password and stays a name. `gh api` judges every positional as an endpoint, its scheme,
host, class and admin check included. Cobra probably rejects most extra
arguments today, and nobody here has confirmed that, so the wrapper doesn't
lean on it. Gh itself resolves a
reference flag such as `--parent` through the configured API today, which we
checked behind a local proxy;
naming another host in one is still a target the caller named, and it refuses
rather than depending on gh keeping that habit.

Plain http refuses wherever a target stands, the configured host included,
since `repo clone http://github.com/o/r` would have the credential helper
asked for a token to send unencrypted; a plain-http credential request
quits here too, rather than leaning on gh's helper refusing it. On the api
line only https or a plain endpoint path runs. Fields don't get a quieter
reading than the endpoint, since gh moves them into the URL for a read and
beside `--input`: every `-f`/`-F`/`--raw-field`/`--field` spelling answers,
nested keys such as `a[access_token]` and `config[secret]` included. A typed
`false`, `true`, `null`, `[]`, `{}` or a JSON string holding only a status or
reference (`-F token='"expired"'`) holds nothing and runs, exactly as it does
in JSON, while a raw `-f token=false` or `-f token=expired` sends that
string under a credential name and still refuses by name, however plain
the word is, as a nonempty `-H Authorization:`
does whatever its value says. A typed `@file` or `@-` value gets no quieter reading for standing in a
file, either. The key alone used to answer there, so `-F data=@file` holding
`{"token":"…"}` ran the call the inline spelling refuses; the wrapper reads
the content itself after the snapshot now, and one stdin read serves
`--input -` and `@-` together, so both meet the same bytes gh gets. The field's
key travels with its file, too, because a query file that doesn't open like a
document still holds one.

What stands in a field value decides the reading, rather than whether it happens
to hold whitespace. That last test was the hole: canonical YAML, TOML and INI all
put spaces around the separator, so `token: …` under `name: x`, `token = "…"` and
a section's `token = …` ran while `token:…` refused, and a GraphQL document only
refused once somebody removed every space from it. JSON now reads as JSON, a value
opening as XML reads as XML, a GraphQL document reads as code, and every other
line answers for every assignment standing on it, wherever each one stands.

- **JSON, including JSON nobody can parse.** The one reader the credential check,
  the content guard, an admin entry's `fields=` and GraphQL query extraction share
  keeps every duplicate key. Keeping the last copy read
  `{"token":"…","token":""}` as a body with no token in it while gh sent the
  original bytes, and a large first `body` beside a small second one hid from the
  content guard the same way; which occurrence GitHub's front end keeps is exactly
  the habit this wrapper won't lean on. Material is the question under a
  credential-named key, so `{"token":false}`, a boolean either way, `[]`, `null`,
  `{}`, `""`, `{"token":"expired"}` and `{"token":"${{ secrets.X }}"}` carry
  nothing and run at any depth, while a number can be a PIN and
  `{"token":123456}` refuses. Bytes that read as a loose JSON document and don't
  parse as JSON refuse as uninspectable rather than falling through to a raw scan
  that read them clean. Depth past the parser's recursion limit, NDJSON, a second
  document, a trailing or missing comma, a byte order mark, invalid UTF-8 beside
  the token, JSON5 spellings — comments before or inside the document, unquoted
  or single-quoted keys, single-quoted and template strings, `NaN`, `Infinity`,
  hex and signed numbers, `=` or `=>` where a colon belongs — and a number
  outside the finite `f64` range all land there, clean contents included, since
  nobody can say what's inside them. The markers in front of a document and
  between documents are the whole list — `//`, `#`, `;`, `%`, `--` tight or
  document-marked, and the `/* */`, `<!-- -->` and `(* *)` blocks — and a
  carriage return ends a line comment the way a newline does, in every marker,
  so `// t\r[1e999]`, furniture behind `//c\r` and `[1] //c\r[2]` answer as
  their newline spellings do. Blank lines count whole line endings, so CRLF
  counts once and two carriage returns are a blank line. Inside a container only
  `//` and `/* */` comment. One block scan serves the shape reader, the
  credential index, the number walk and the tight-semicolon lookahead, and `/*
  */` and `(* *)` nest in it, because Rust and OCaml write them that way and a
  reader that stopped at the first closer read the leftover `*)` as prose, which
  sheltered `(* (* c *) *) [1e999]` whole. Each opener keeps its own cached
  answer, since a nested block's matching closer isn't the inner opener's and
  lending it there would swallow the second document the inner closer leaves
  standing. A block whose nesting never balances ends at its first closer
  instead of running to the end of the text, so `(* (* c *) [1e999]` still
  refuses, while a block with no closer at all holds the rest. HTML comments
  don't nest in HTML, so `<!-- -->` still ends at its first closer, and the
  leftover closer in `<!-- <!-- c --> --> [1e999]` is prose that shelters the
  number; a stray or mismatched closer (`(* *) *) [1e999]`, `(* /* *) */
  [1e999]`) pays the same way. An OCaml string or quoted string inside `(* *)`
  is a string, a character literal holding a quote included, while a quote
  inside `/* */` decides nothing, as in C and Rust. Only `#` and an HTML comment
  keep the heading
  bargain, so a blank line behind `%` or `(* *)` doesn't free the document under
  it, exactly as a blank line behind `//` never did. That blank line is ASCII
  spacing, so `# t\n\u00a0\n[1e999]` refuses where a line holding a space runs,
  and a control byte isn't spacing anywhere here: `\x01[1e999]` keeps
  travelling, because a CJK unit's bytes are controls as readily as `\x01` is
  and spacing them away made unmarked wide prose read as the document its
  marked spelling isn't. A comment on its own
  doesn't turn one container into a document, plain or loose, though, so
  `# Title` with `[1]` on the next line and `<!-- t -->` with `[ ]` behind it
  run without a blank line anywhere. A `#` line or an HTML comment with a blank line behind
  it is a Markdown heading or an issue template rather than a comment on what
  follows, so clean JSON under a heading runs beside them. An integer the parser
  can hold stands exactly as written
  and runs, 30 digits and `1e308` included, while `2e308`, four hundred
  nines, their negative and their `.0` spelling refuse beside `1e999`; an
  earlier version of this guide promised an integer however long, which the
  code and its test never did. The decimal edge is `f64::MAX` itself, the way hex already answered it: `17976931348623156
  * 10^292`, `17976931348623157 * 10^292` and `f64::MAX` written out as an integer all
  run, and anything past the maximum refuses, one sticky digit included.
  An earlier version of this guide said nobody had changed that sliver, and a
  new reader had: it trusted Rust's `f64` parse where serde didn't read the
  number, so the answer depended on the route into it. Matching serde made it route-independent in one build, and the digits make it independent
  of the build too, since plain serde's edge depended on the spelling while the
  workspace's arbitrary precision rejects nothing. Alone, in `{"a":…}`, in `[x,…]`, behind
  a tail or a comment, behind a mismatched bracket and bracketed inside a JSON string, the
  maximum runs and what stands past it refuses, with syntax errors around the number still
  serde's to judge. A string's contents
  aren't numbers on their own, so `{"body":"1e999"}` runs, but a string that
  opens as a container answers for the numbers in it the way a direct body
  does, so `{"body":"[1e999] is what it returned"}` refuses. A mark names the
  encoding and the decoded text meets the same questions as UTF-8, so marked
  UTF-16 and UTF-32 in both endiannesses decode whole however many units don't
  fit the ASCII pattern, and whether a front end would decode those bytes is
  inference rather than a reason to let a marked payload through. One spacing
  definition serves the loose reader and both wide decoders beside the
  classifier and the credential readers, so a marked line separator or
  zero-width joiner in front of a container answers the way its UTF-8 spelling
  does instead of becoming `?`; controls stay out, as above. Both UTF-16
  decoders judge a surrogate pair as the scalar it spells rather than one unit
  at a time, because no astral spacing ever reached the predicate the old way
  and a marked Egyptian format character became two question marks where its
  UTF-32 spelling was spacing. A pair still leaves a byte per unit, so a decoded
  line's offsets name units and a suffix finds itself in the line's one
  decoding, and a growing prefix that cuts a pair in half reads past the cut
  rather than settling there. Two CJK characters in front of `[1e999]` or
  `{"a":1,}` travel the way words in front of a container do, in UTF-16 and
  UTF-32 in both endiannesses, as an issue and a
  field file alike, while a CJK string inside the container, an escaped run
  behind the same prefix and a labelled loose container answer as their UTF-8
  spellings do. Unmarked bytes are wide text when at least half their units
  carry the pattern — a nonzero byte where the character belongs and zeroes
  elsewhere, or spacing in the endianness that position names, a surrogate pair
  counting for both its units — and no unit gets a vote of its own beyond that
  count, the first included. Spacing fits because spacing is text however much
  of it stands in front of a payload: counting only the ASCII pattern left eight
  zero-width spaces in UTF-16 past the half-units line as an issue body, while
  the api routes saw the same container, and the route shouldn't decide whether
  anyone saw it. A zero unit still doesn't fit, however spacing a control is
  between words, and the middle positions of a four-byte reading name no
  endianness, so they keep the ASCII pattern alone. Bytes whose units mostly
  don't fit — a mostly CJK document, sparse binary, zero units included — aren't
  read as wide text at
  all. Spacing is spacing and a word is a word in every encoding, so two
  zero-width spaces won't shelter a container and two CJK characters in front of
  one are prose. Two edges are worth their exact sentences: a marked wide
  nested-null field file refuses at 64 where its UTF-8 spelling runs, and
  unmarked UTF-32 zero-width spacing in front of a broken document answers 65
  at the content guard rather than 64. Nothing in unmarked bytes says they're
  text rather than binary, which is why the count, rather than a decoding of
  everything, is what an unmarked source meets first.
  Shape turns on furniture and on where the container ends, because one character
  behind a bracket wasn't enough in either direction, and punctuation inside a
  bracket isn't furniture either. There's no "malformed" answer any more:
  either every token fits the loose grammar or the container is prose,
  whatever order its entries stand in. A log date or a version bracket opening
  an issue body is therefore the prose it is. `[2024-01-01] ERROR cache
  missed…`, `[10:30] the deploy started`, `[1.2.3] release notes…`,
  `[192.168.1.1] …`, `[::1] …`, `[100%] …`, `[3/4] of the tests passed`,
  `[?] unclear`, `[!] the deploy failed`, `[#123]`, a MAC or CIDR address and
  a prerelease version all run, through a body file, `--input`, a field file,
  `--body`, `--title`, gist, the stdin spellings and inside a JSON body string
  alike. A plain container closing into prose runs beside them — `[1] First,
  we tried the cache…`, `[true story]…`, `[2024] was when this broke`,
  `[false starts] aside…`, `{} is what the API returned`, `[ ] unchecked item`,
  `["quoted"] and then…`, `[[1]] nested…`, `{"key": ...} is the shape we send`,
  `{'a': 1} is the dict it printed`, `{3:2} aspect ratio…` and `[1;2]` stay the
  Markdown they are, beside `{owner}/{repo}`, `{ viewer { login } }` and a
  Markdown link. A comment around one plain container doesn't change that
  answer, on either side or both, and a comment around one loose container is a
  label on it however loose the container is: `[] # no labels came back`, `{} #
  empty result from the API`, `[1,2,3] # the shard ids`, `["bug","ui"] # the
  labels`, `{'a': 1} # the dict it printed`, `['bug','ui'] # the labels`, `{3:2}
  # aspect ratio`, `{count: 2} # a note` and `[NaN]`, `[+1]`, `[.5]`, `[0x10]`,
  `[01]` or `[Infinity]` with a label in any marker run as an issue body and on
  the api routes alike, `[1] /* unterminated` beside them: `{'a':1} % note`,
  `{'a':1}(*tight*)`, `[1] % [2]` and `[1] (* [2] *)` run, tight and spaced alike,
  while `[1] % c\n[2]` doesn't. Furniture, a second document of any shape and a
  container nobody labelled or closed keep refusing, behind every marker above
  as readily as behind `//`, and `[1] [2] both papers agree` stays a sentence.
  A comment label frees the shape, not a credential in the comment, so
  `{'a':1} % token: …` refuses on the api routes. A number behind a label answers at
  the content guard rather than the shape reader, so `[1e999] # a note` and `//
  t` with a blank line in front of `[1e999]` refuse at 65 on an api route,
  exactly as `[1e999] is what it returned` always did. Ordinary prose doesn't
  pay a shape price beyond the furniture sentence that follows, and this guide
  shouldn't widen that into a promise that prose never pays for the JSON check
  at all. The price is paid only where a double-quoted key and its separator, a
  comment inside the container, a trailing comma, a missing comma, or a quoted
  key with its separator or value missing say somebody meant JSON. `{"a":1} is
  what came back`, `[{"a":1}] is what came back`, `[1,2,] in the docs` and `[1
  2] is what the parser accepted` all pay it, clean contents included, and
  quoted-key JSONC such as `{"x":1, /*b*/ "sha":"abc123456"}` remains
  uninspectable content, at 64 as a field file or raw `--input` and 65 as an
  issue.

  The `Log:` price belongs to the api routes, where an assignment introduces the
  container. `Log: {"a":1,} was in the middle.`, the clean double-quoted
  spelling, `[1,2,]`, `[1 2]`, `[/*c*/1]`, `Log: {'a':1}` and `Log: {count: 2}`
  standing whole all refuse at 64 as a field file, `--input` and a JSON body
  string, while the same bodies run as an issue, because the guard reads only
  the container a source opens with. Without an assignment there's no price
  anywhere, so `the log said {"a":1,} in the middle` runs on every route, and a
  plain or loose container closing into words (`Log: [1] was there.`, `Log:
  {'a':1} was there.`) runs too. A fenced example is prose however its lines are
  introduced, so a fenced `Log:` line and a fenced Python snippet run
  on the routes tried; a credential in the fence still refuses on the api routes, in its
  container, under its own name, in a scheme and in a plain container's string
  alike. A strict container a line opens with answers for its strings wherever
  the line stands — in a fence, under a heading, behind a paragraph, quoted or
  listed, with comments in front of it aside and a second container behind the
  first included — because no assignment has to introduce it for anyone to find
  it. Only the shape stands down inside a fence or under a heading, so a fenced
  `{"a":1,}` runs there while `["[1e999]"]` doesn't on the api routes, and only a
  container that parses answers this way. A container spread over several
  lines, whose string stands on a line of its own, isn't read this way, and the
  bare escaped string keeps its named limit below. Inside a fence only the
  document shape behind a benign name stands down beside that. A fence is read
  the way Markdown writes one, in a blockquote or a list item as readily as at
  the start of a line — `> ``` `, `- ``` `, `1. ``` `, nested quotes and nested
  lists included — and its closer has to stand at the same quote depth and
  within the list's indent, which keeps a quoted delimiter inside an ordinary
  fence as content. At most three spaces stand in front of the delimiter itself,
  three or more backticks or tildes open it, a closer in the same character is
  at least as long with nothing behind it, no backtick stands in a backtick info
  string, and an unclosed fence runs to the end. A pasted margin of other spacing
  counts where spaces would, so a non-breaking space in front of a fence runs
  through `--input` too; a tab and four spaces are still an indented block. Two
  edges are exact rather than implied. An
  escaped credential key in a fenced example travels whether a name introduces
  it or not (`Log: {"\u0074oken":"…",}`), which is the same limit as an escaped
  stringified credential in a fence, and a bare shaped word in a fence travels
  too, as it does with no fence at all and as a `token:` whose wait a fence
  delimiter ends, since no key is still waiting on it in any of those. A fence indented
  four spaces at the very start of a field value or a JSON string reads as a
  fence, because those readers trim the value before anybody sees its margin;
  `--input` and a fence with text in front of it keep the indented reading and
  refuse.

  Four spaces and a tab are JSON spacing, so an indented `{"a":1,}`, an indented
  `[1e999]` and a whole indented `{'a':1}` refuse (64 on the api routes, 65 as
  an issue), while indented text after a paragraph runs and an indented loose
  container with a label runs beside it. A pasted snippet pays an api price an
  issue doesn't: `x = {'a': 1}`, `y = [1,2,]`, and the same lines indented or
  under `code:` all refuse at 64 as a field file, `--input` and a JSON body
  string and run as an issue, because a whole loose container standing as an
  assignment's value is a document however its keys are joined. `y = {"a": 1}`
  and `y = [1, 2]` run, since both parse, and a label or a sentence behind the
  loose spelling runs too, so `x = {'a': 1} # the dict` is ordinary work again.
  A fence around the snippet runs on the routes tried. A whole input that's one container
  is a document however its keys are joined, so `{count: 2}`, `{data-x: 1}`,
  `{'a': 1}` and `{3:2}` refuse, while the same containers closing into prose or
  carrying a comment label run. A whole input of documents, NDJSON with scalar
  or bool lines included, `[1] # c` with `[2]` behind it and an unclosed
  container count in the same way; comments alone around one container, plain or
  loose, aren't documents in that sense.
  A bare word where a value belongs is prose or a YAML flow mapping in either order, so
  `{name: x, count: 2}` and `{count: 2, name: x}` read as config where the whole
  numeric `{count: 2}` refuses as uninspectable JSON5. A quoted variable
  reference standing whole as a mapping value reads as config beside that,
  whether the loose container is the whole input or only comments stand around
  it, which is what gives the canonical Actions step back:
  `with: {token: "${{ secrets.GITHUB_TOKEN }}", fetch-depth: 0}`,
  `env: {NODE_AUTH_TOKEN: "${{ secrets.NPM_TOKEN }}", CI: "true"}` and
  `env: {TOKEN: "$TOKEN", CI: "true"}` run as a field file, `--input`, `-f`,
  `-F`, a body string and an issue. A shaped literal under the credential's own
  name refuses in a flow, while one under any later name of its own runs and
  remains in the audit: `env: {TOKEN: "$TOKEN", SHA: "FAKE-…"}` and the `OTHER:`
  spelling both ran on every route, where `TOKEN: "FAKE-…"` beside a reference
  refused. A comment inside a quoted-reference flow runs in the spelling tried —
  `env: {TOKEN: "${{ secrets.X }}", # hi` with `CI: "true"}` on the next line
  ran as a field file, raw input and inline, and an HTML comment there ran as a
  field file too — although a `/* … */` block in that place still refuses at 64
  as a field file, because a comment inside the container is furniture to the
  shape reader. The reference reader is the credential check's own, so a literal
  default like `${TOKEN:-hunter}`, a shaped word inside the braces in the cases
  below and material concatenated beside a reference don't free anything. A bare
  `${TOKEN:?required, x: FAKE-…}` with no key in front runs on every route and
  the searched audit is clean, because the comma and the name read as a field
  nobody named a credential with; under `token:` the same text refuses, and the
  bare `${TOKEN:?FAKE-…}` and `${TOKEN:?required # x: FAKE-…}` refuse as well.
  The reference also has to be a mapping value, whole: one inside an array
  (`with: {labels: ["${{ vars.LABEL }}"], count: 2}`), a complex expression like
  `${{ secrets.X || secrets.Y }}` and one nested under a credential-named
  container all still refuse on api routes, as a reference beside a quoted key,
  a trailing comma or a missing comma does. Clean flow without a reference keeps
  its price there too, so `{name: "build", count: 2}`, `with: {fetch-depth: 0,
  path: "src"}` and `env: {CI: "true", NODE_ENV: "production"}` refuse on api
  routes although the `with:` example runs as an issue body, because a body that
  doesn't open as a container meets only the content guard. Ordinary YAML flow
  therefore still isn't always readable as config, and nobody should read the
  quoted workflow as a promise that all quoted flow runs.

  A prose answer doesn't stop the guard inspecting, though, which is the other
  half of loosening the shape safely, and its section states what the escapes
  and an opening container's numbers answer for. A plain container closing into
  prose has its strings inspected, so `["[1e999]"] tail`, the strict
  `["[1e999]"] # note` and a stringified token behind a trailing word refuse,
  and an out-of-range number behind a mismatched container refuses because
  nobody can name where that container ends. A loose container's strings aren't
  inspected as strings, with one exception that isn't about the container at
  all. Nobody can hand back a parsed container that didn't parse, so
  `['[1e999]'] # note` and `['[1,2,]'] # note` travel in every quote a loose
  array is written with, where the strict spelling refuses, and a prose tail
  already answered that way. A quoted value behind a name is a value the line
  reader introduces, though, so `{'a':'[1e999]'} # note` and `{'a':'[1,2,]'} #
  note` refuse at 64 on the api routes while the body runs; silencing that would
  mean the line reader stopped answering for `Log: "[1,2,]"` in a loose
  mapping's clothing. Freeing the label didn't free what the line and escape
  readers can see, so a token in a loose container or in its label still refuses
  on an api route. An example under a heading is prose for its shape and its
  number, and that reaches further than clean JSON: `# t` with a blank line in
  front of `[1e999]`, `<!--t-->` spelled the same way, and a heading in front of
  `{"a":1,}` run. A heading doesn't free the strings of a strict container on
  the api routes beside them, so `# t\n\n["[1e999]"]` exits 64 there while the
  body runs, and a quoted or listed strict container answers for its strings
  the same way. The `//`, `/* */`, `;`, `--`, `%` and `(* *)` spellings of the
  same blank line refuse, because none of them is a Markdown heading, and an
  escaped run under a heading still refuses wherever it stands. A token in a
  string under a heading still answers to the line reader on an api route,
  though an issue body meets only the guard.
  The credential check recurses through JSON-shaped strings at any depth, valid, commented or
  double-nested included. Sixteen stringified levels aren't reachable through
  any route, because the 8,192-byte size limit answers first: a clean
  `{"body":"plain words"}` nest runs at nine levels (4,173 bytes) and refuses
  for its size at ten (8,276), and the smallest chain there is, `[]` in arrays,
  runs at eleven (4,118) and is too big at twelve (8,216). The sixteen-level
  bound stays in the code as defence in depth and fails closed, but nothing a
  caller can configure gets near it. An api `--input` or field source meets the
  credential check first, so a shape the shared reader claims — `{count: 2}`
  included — refuses there at 64, while a non-api write body and the guard's
  own size, escape and number questions refuse at 65. There isn't a second
  guard-only JSON5 shape any more, since it would only re-claim the prose the
  shared reader just freed.
- **Assignment lines, and the values that only exist across lines.** Each
  assignment answers where it stands, however it's spaced, because requiring the
  key to open its segment is what left the canonical forms running beside the
  one-assignment spelling of each. The reader knows canonical YAML, TOML and INI
  spacing, a second shell assignment (`DEBUG=1 TOKEN=… curl …`), `sudo`, `env`
  and `declare -x -r` with their flags, command lines (`curl -u user:…`, a clone
  URL with userinfo), fish's `set -x TOKEN …`, `os.environ["TOKEN"] = "…"`, a
  YAML flow mapping with bare words or a quoted reference standing whole as a
  mapping value, anchors and tags (an anchor defined on the
  next line included; a material or undefined alias is the credential by
  reference, an empty or boolean one runs), block scalars, a plain multiline
  value or a list under the key, a TOML multiline string, `//`, `/* */`,
  `<!-- -->`, `--` and `%` comments with the trailing kind beside them (`#`
  already counted), `<?php … ?>`, Markdown bold, a table row and a checkbox, a
  `.netrc` line, Dockerfile `ENV` in both spellings, `token -> "…"`, a header
  line, `export TOKEN=…`, a nested `data: token: …`, and a Markdown code block's
  `TOKEN=…`, fenced or indented, since an assignment line doesn't need the
  fence the shape reader does. Material indented under a credential key counts, a
  nested mapping
  and a shaped word under a status included, while an indented sentence under a
  status stays a sentence and an empty `Authorization:` with `Accept:` under it at the same
  indentation holds nothing. That list is the honest shape of the claim: these are
  the spellings this reader knows, not every format anybody might invent, and a
  format it doesn't know answers only for the assignments, schemes and URLs it
  can still see in it.
  References and reports aren't supplied credentials, and the GraphQL reader
  always knew that while the config lines didn't. A canonical Actions snippet —
  `token: ${{ secrets.GITHUB_TOKEN }}` — runs now, in the quoted flow spelling
  above as readily as the block form, beside `$TOKEN`, `${TOKEN}`,
  `$(NAME)`, `%TOKEN%` (neither percent comments, so `token: %TOKEN%, sha:
  abc123456` runs), templates whose names a template could actually look up,
  plain angle placeholders, YAML booleans in any case (`False`, `no`, `off`)
  and status reports (`Token: expired`, `Authorization: failed with 401`), in
  config, in JSON strings and in typed JSON fields. The Actions `id-token`
  permission is value-aware beside them, because the hyphenated name GitHub
  spells is a permission only where its value says so: `id-token: write`,
  `read` and `none`, quoted or nested in flow, run in a field file, a raw body,
  a JSON mapping and a JSON string, while `id-token: hunter`, a shaped word in
  a comment or behind a comma beside `write`, and `id_token`, which is an OIDC
  token's own name, all refuse. A JSON permission reads its whole string rather
  than its first line, so `{"permissions":{"id-token":"write\nFAKE-…"}}`
  refuses through `--input`, stdin and a field, indented, `\r`, comment,
  comma and body-string spellings included, while every ordinary permission
  scope keeps running. Only the permission word with at most a plain comment
  beside it counts as the permission in a complete value, since a string holds
  no next permission for a comma to introduce; a config line keeps the flow
  bargain below. A workflow granting `id-token: write` for OIDC is therefore
  ordinary data again, quoted flow step included, and an earlier version of
  this guide listed that line as a permission while the reader refused it. The
  scheme reader
  finishes the curl question in either direction. `curl -H "Authorization:
  Bearer $TOKEN" …` runs the way it should, single or double quotes, `${TOKEN}`,
  `${{ secrets.GITHUB_TOKEN }}`, a template and an f-string included, and so do
  `Basic $CREDENTIALS`, `Token {{ env.TOKEN }}` and the other named schemes'
  references; a shaped value behind that same scheme, or in a comment beside
  the reference, refuses, because the plain-word path doesn't get to treat
  `Bearer` as the value once the scheme reading has answered. A scheme's name
  inside a variable reference isn't a scheme, in the line reader and the bearer
  scrubber alike, and that one fix frees the ordinary neighbours: `Bearer $TOKEN
  https://api.example.com/x?sha=abc123456`, a bare `?per_page=100`, `Bearer
  $TOKEN ?per_page=100` and `token: $TOKEN https://example.com/docs#rotation`
  run in a field file and inline. A quoted scheme concatenated to a code
  expression runs beside them, so `{'Authorization': 'Bearer ' +
  os.environ['TOKEN']}`, the `os.getenv(...)` spelling, a template literal
  (`` `Bearer ${process.env.TOKEN}` ``), an f-string
  (`f"Bearer {os.environ['TOKEN']}"`), `'Bearer '+vault.read('token')` and
  `'Basic '+base64.b64encode(creds)` run, while `+ "hunter"`, `+ 'FAKE-…'`,
  `+ echo('hunter')` and a shaped literal inside the call itself stay material
  and scrub clean. Angle brackets, an error message and a template
  don't excuse a shaped literal either: `token=<FAKE-SYNTH-123456>`,
  `${TOKEN:?FAKE-SYNTH-123456}`, `{{ FAKE-SYNTH-123456 }}` and `${{
  secrets.FAKE-SYNTH-123456 }}` refuse in a field, an endpoint and JSON, while
  `<your-token>`, `<GITHUB_TOKEN>`, `${TOKEN:?token is required}` and `{{
  env.TOKEN }}` run. A literal default (`${TOKEN:-hunter}`), a command
  substitution (`$(gh auth token)`, and `export TOKEN=$(gh auth token)` in a
  field, which stays expressly priced) and material concatenated beside a
  reference refuse for the same reason, because the literal is exactly what
  would travel. `${TOKEN#prefix}`, `${TOKEN:0:4}` and `${TOKEN:-$OTHER}` aren't
  references this reader accepts either, so each refuses at 64 as a token value;
  the first holds no comment span, which doesn't make it a reference. The price
  is plain: a password that's really `expired`, `false`,
  `<hunter>` or `<your-token>` travels.
  Furniture doesn't end the value question any more. A per-line index reads each
  text once for its shaped atoms, its comment spans and the assignments a
  separator introduces, and every value then asks that index what stands behind
  it, so a comment hasn't introduced a field in any marker the readers know. One
  reader carries the comment boundary for the call, both scrubbers and the
  number walk — its interior, and now the shape reader's opening position in
  front of a document and between documents, whose whole marker list the shape
  paragraphs state — and the rule is exact rather than a list of friendly
  boundaries. Inside a container only `//` and `/* */` comment, as the guard
  section states. A block marker (`/*`, `<!--`, `(*`) opens a comment wherever
  it stands outside an address, and a line marker (`#`, `//`, `%`, `--`, `;`)
  opens one unless the punctuation is plainly doing another job where it stands.
  Those jobs are three, plus the semicolon. An address is the first: once a
  scheme's `://` stands, with the run behind the colon opening with a letter so
  `1://` and `}://` name no scheme, nothing is a marker until spacing, a quote,
  an angle bracket or a list delimiter ends the address, and that delimiter
  byte isn't a marker either, so a matrix `;` belongs to the address. A balanced
  bracket pair belongs to an address's path, which keeps a parenthesised title,
  an IPv6 host, a URI template and a comma inside the pair inside one address —
  a Wikipedia link beside `$TOKEN` or behind `expired`, and
  `https://[::1]/x#frag, sha: …`, run for that reason — while an unmatched close
  is still the delimiter prose put around an address, and a quote or an angle
  bracket still ends one, since no address spells those unencoded.
  `https://example.com/x?a=1&b=2#rotation` and
  `https://example.com/a/*b*/c#frag` therefore hold no comment. A run of slashes
  is one marker or one path however long it is, so `[a///b, 1e999]` doesn't hide
  the number and `$TOKEN///old` joins the ordinary `$TOKEN//old` bargain rather
  than commenting. A word is the second: a line marker glued to a word character
  — a letter, a digit or `_`, unicode letters included — on both sides belongs
  to that word, so `[a//b, 1e999]`, `${TOKEN#prefix}` and `a#b a%b a--b a;b` hold
  no comment span, while one side is enough for a comment and `$TOKEN// old`,
  `}#FAKE-…`, `"%old`, `1# note` and `$/* …` all count. `$` isn't a word
  character here, and neither percent of a Windows `%NAME%` comments. A long flag
  is the third: `--` behind a known program on its line is that program's long
  flag or its end of options. The order is the rule: a flag in front of the
  program comments, because naming curl later on the line doesn't reach back for
  a flag already judged, while `---`, and `--` anywhere else, is the comment. The
  programs are curl, wget, gh, git, docker, kubectl, helm, ssh, scp, rsync, tar,
  jq, make, cmake, cargo, npm, npx, node, deno, bun, python, python3, pip, pip3,
  go, java, aws, gcloud, az, terraform, ansible, grep, rg, sed, awk, find,
  xargs, sudo, sh, bash, zsh, fish, openssl, gpg, helmfile, podman, systemctl,
  journalctl, brew, apt, dnf, yum and pacman, matched without regard to case.
  `env`, `run` and `set` aren't there on purpose, since `env: {…}--old` has to
  stay a comment, and address words don't name a program either. A separator is
  the semicolon's own job: a tight `;` that introduces an assignment, a closed
  block between the two included, is the separator it looks like, while a spaced
  `;` is an INI comment whatever follows it and a tight one in front of anything
  else (`}; old, x: …`) is a comment too. Tight semicolon cuts don't recognise
  every assignment shape, though: `;sha->`, `;sha:=`, `;café=` and `;@scope=`
  keep refusing at 64, while `;2fa=` names a credential key anyway. A block
  nests as the shape paragraphs state, so a shaped word between a nested
  comment's first closer and its matching one stands inside the comment where
  Rust and OCaml put it: `token: expired /* /* */ , x: FAKE-… */` and its `(*
  *)` and line-spanning spellings refuse now, where an earlier version of this
  guide called that correct C with the comma introducing a real field. A C
  comment written that way, with a field behind its first closer and a stray
  closer behind the field, pays that price honestly rather than getting a second
  grammar. A block that never balances ends at its first closer, HTML still
  doesn't nest, an OCaml string inside a comment stays a string, and the comma
  after a genuinely closed comment really does introduce a field. A line comment
  ends at its newline or carriage return. Nothing in this
  reader knows what a quote is, so `NOTE: "# abc123456"` beside a token keeps
  its priced refusal; the number walk decides its own strings first and then
  asks this reader only about `//` and `/* … */` inside a container, which the
  guard section states where numbers are the question. Block markers wherever
  they stand have their own small price beside that: bare `f(*args)`,
  `print(*args)` and `(*p).x` run, while `f(*args)` with a shaped field behind it
  (`, sha: abc123456`) refuses.

  Tight markers are comments under that rule, which is how JS, C and LaTeX
  actually write them. `env: {TOKEN: "$TOKEN", CI: "true"}/* old, x: FAKE-… */`,
  the bare `}# FAKE-…`, `}//`, `$TOKEN/*`, `$TOKEN// old`, `${TOKEN}#`, `%old,`,
  `%% old,`, `--old,`, `--- old,`, `expired)#` and `expired}#` refuse as a field
  file, raw `--input` and inline `-f`, with the searched audit clean, as
  `}<!--FAKE-…-->`, `}(*FAKE-…*)`, `}%FAKE-…` and `}--FAKE-…` do. The spaced
  cases refuse beside them: `token: expired # rotated, old: FAKE-…`, its `;
  old=` spelling, `token: "" # TODO, value: FAKE-…`, `id-token: write # old, x:
  FAKE-…`, `Bearer $TOKEN # old, x: FAKE-…`, `Bearer [REDACTED], x: FAKE-…`,
  indented `// note:` and `<!-- note: -->` continuations, the endpoint
  `user?token=expired,x:FAKE-…` and `token: ${TOKEN:?required, x: FAKE-…}`. A
  trailing comment after a flow mapping answers the same way, spaced or tight,
  because the comment opening on the value's own line still belongs to the
  question, and a block comment closing lines later doesn't lose the key that
  left it open. `Authorization: failed with 401`, a date, a runbook URL and an
  indented sentence stay reports beside those.

  A shaped word under its own later name outside a comment stays that field's
  data, though, and a closed block between fields doesn't change that. `{token:
  expired, /* build */ sha: abc123456}` runs with `<!-- -->` and `(* *)`, every
  separator in `, ; & |`, quoted sha values and keys, several blocks in a row, a
  block closing lines later and a block on the next line, and the audit keeps
  the sha; `token=expired;/*note*/sha=abc123456` is a parameter list for the
  same reason. `{token: expired, sha: abc123456}`, `token: expired, other:
  FAKE-…`, `token=expired&sha=abc123456` and a JSON `"sha"` beside an expired
  token all run, since a separator that introduces an assignment really has
  introduced one. The cuts read back through every ended comment in a row, line
  comments that ended at their newline included, so a shaped word inside the
  block still refuses because the segment runs through it, an unclosed block
  still holds the key, and an indented field under an empty or plain pending key
  still refuses. A plain word behind a closed block travels with the bargain, as
  in `token: expired, /*x*/ hunter, sha: abc123456`, and a shaped word under its
  own later name keeps its bargain in a URL query too, so `Bearer $TOKEN
  https://api.example.com/x?a=1,x:FAKE-…` travels in a field, with nothing of it
  in the record because the target tail goes whole. A shaped key hasn't
  introduced a field at all, though, since a comma in front of `FAKE-…:20` would
  otherwise invent the field the comment reader refuses to invent and leave the
  shaped key outside the segment its credential answers for; `token: expired,
  FAKE-…:20`, its quoted spelling and `token=expired,FAKE-…=no` refuse, while a
  plain key keeps its bargain, `sha: abc123456` and `thing123: x` included, and
  a key nobody can shape stays a field as it did. What may introduce the next
  field depends on the place: a colon names no field in a query or behind a
  scheme, while a curl snippet's `?per_page=100` and a header's `;
  charset=utf-8` stay real.

  The boundary charges ordinary text in places worth naming plainly. A percent
  sign, a glob, an unlisted program's long flag and a YAML document marker on a
  credential's line read as comments, so `token: expired 100% done, sha:
  abc123456`, `token: $TOKEN %s, sha: abc123456`, `token: $TOKEN src/*.rs, sha:
  abc123456`, `token: $TOKEN mytool --url
  https://api.example.com/x?sha=abc123456`, `token: $TOKEN C#, sha: abc123456`
  and `--- {token: expired, sha: abc123456}` refuse, while a listed program and
  its ordinary arguments run, `python3` included even though it's in the list a
  few pages earlier. The exemptions answer for shapes rather than for the
  examples somebody named, which is why the suffixed tag most people paste isn't
  refused for being one character from `python:3.12`: `token: $TOKEN python3
  --version`, `python3 script.py`, `script2.py` and `test123.py`, `curl
  --http1.1`, `--tlsv1.3` and `--socks5`, `docker run python:3.12-slim`,
  `node:20-alpine`, `postgres:16.2-alpine3.19` and
  `python:3.12.4-slim-bookworm`, `ubuntu22`, `ubuntu2204`, `python312`, `alpine319`, `openssl3` and `sqlite3`, `x86_64`
  and `aarch64` beside the other architectures builds write, `sha-256`, `curl
  --output=response2024.json`, `tar --file=backup2024.tar`, `chart-1.2.3`, `ssh
  -o StrictHostKeyChecking=no host`, `make --jobs=4` and `gpg --keyserver
  hkps://…` all run beside a reference or a status. A release carrying a plain
  suffix, a filename with a digit in its stem, a date in a backup's name, a
  family with its number and a runtime with its release glued on are the shapes,
  and a name puts an acronym at an end, so `GitHubActions` and `PostgreSQL` stay
  names.

  Both sides of every punctuation mark answer beside that, because judging one
  was the same bug in the other direction. An assignment used to be ordinary
  when its value was plain, whatever the key was, and a tag when its tag was a
  release, whatever the name was, so `token: $TOKEN python3 FAKE-…:20`, `token:
  expired FAKE-…=no`, `oauth 2.0 FAKE-…:20` and `token: expired # FAKE-…:20`
  travelled, in a comment and a header included, while the same value without
  the punctuation refused. The key and the value, the name and the tag, and
  every segment of a dotted or hyphenated name meet the same plain-component
  test now, and a value meets the shaped test itself, so a plain key shelters
  nothing shaped and a shaped key is sheltered by nothing plain; `abc123456:20`,
  `syntheticsecret1.2`, `FAKE-….json` and `python:FAKE-…` refuse with them.
  Nested assignments walk rather than recurse, so a long `a=a=a=…` atom costs
  its length once. The edges are shapes with edges, and they're worth naming:
  standing bare, `abc123` keeps refusing where `openssl3` runs, since a stem may
  carry more digits where a filename or a tag puts one; a long or hyphenated word with a dotted number behind it isn't a version flag on its own,
  although a known long or digit-bearing name reaches the glued-release test now, so
  `elasticsearch8.11` runs beside `timescaledb2.14` where `syntheticsecret1.2` refuses; the families and
  architectures are finite sets on purpose, since letters and three digits in
  general are exactly what a short secret is, and what may follow a family stays
  short, so `sha123456`, `python123456` and `hunter123` don't ride along, since a
  glued release belongs to a known program, runtime or distribution rather than
  to any word at all. A shaped literal behind the program
  still refuses. Three address neighbours keep their prices here rather than
  joining the balanced-bracket bargain: `https://[2001:db8::1]/x` refuses on its
  own shaped atoms beside a token, a fragment assignment (`#sha=abc123456`)
  refuses where query and matrix spellings run, and
  `//café.com/x?sha=abc123456` beside a reference refuses. A spaced `;` reads as
  the comment an INI file writes, so
  `TOKEN=expired ; SHA=abc123456` refuses where the tight `;SHA=…` runs, and a
  shaped word behind a comma and a colon in a header refuses however the name
  reads, since a scheme's value isn't a field list. A raw `--input` body isn't a
  place for prose beside those, so `token: $TOKEN https://example.com/docs`
  refuses there although the field file and inline spellings run. The other side
  is a bargain rather than a charge: `$TOKEN//old, x: FAKE-…` runs and the
  record keeps the shaped word under its own name, because `//b` tight against a
  word on both sides belongs to that word rather than opening a comment, and
  `#old`, `%old` and `--old` in that place answer the same way. The bare
  `$TOKEN//FAKE-…` still refuses, and one space on either side makes it the
  comment again. Only a word shaped like the credential counts in a comment or
  under a status, so a plain word there travels, and a commit hash typed beside
  a credential key refuses because it can't be told from one. A comment on a
  later line, after a named field ended the key's wait, isn't the credential
  line's comment either, so a shaped word there still travels. An unclosed quote
  stays open whatever it opened with, beside those cases: `TOKEN="expired` with
  the shaped value on the closing line refuses, as `$TOKEN`, `false`,
  `<your-token>`, `null` and `Bearer $TOKEN` in front of anything that follows
  do, in single, double and triple quotes and indented YAML alike, because a
  quoted value that continues isn't the status it opened as. Ordinary multiline
  strings run, and so does a status that closes on spacing. A bare or commented
  shaped line the pending key was still waiting on counts without indentation
  too, since a named field in between is what ends the wait rather than the
  margin. A Python traceback runs again in the same spirit, because `KeyError:
  'a'` reports a missing key in either joining, while `key_error_data:` still
  refuses. Error labels generally travel and remain in a searched audit —
  `KeyError: 'FAKE-…'`, `ValueError:` and `Error:` alike, in a search query
  included — because a traceback names the key it couldn't find and a
  hash-shaped cache key such as `KeyError: 'abc123456'` can't be told from a
  secret somebody named one with; ordinary tracebacks, quoted names and
  `session123` run beside them. `TokenError:` and `AuthError:` refuse as data,
  although gh's own search commands never refuse a credential, so the same
  spelling travels in a query with the value scrubbed out of its record, which is where the bargain stops.
  A key naming no credential still answers for a value standing alone under it,
  so `callback: //…@evil.example/x` and a scheme under `Accept` don't become
  prose for having a benign name, and an unnamed scheme in an endpoint query
  answers the same way: `user?x=Bearer …` refuses where `user?x=oauth%20flows`
  runs. The schemes aren't Bearer, Basic and Token
  alone, and the set is the reader's whole named list rather than nine
  remembered names: bearer, basic, token, negotiate, ntlm, hoba, digest, oauth,
  hawk, signature, aws4-hmac-sha256, scram-sha-256, scram-sha-1, apikey,
  api-key, jwt, kerberos, spnego, mutual, vapid, gnap, private-token, dpop and
  concealed. A capitalised spelling of any of them refuses through `-H` and a
  field alike, extra words after the value included, while `<scheme> tomorrow`
  runs in a field and reads identically in the audit for every scheme, `basic
  checks`, `oauth flows`, `jwt tokens`, `note: negotiate tomorrow morning` and
  `x: basic checks` beside them. Capitalisation draws most of the line, since
  headers write `Basic` and sentences don't, and the word behind a lowercase
  scheme draws the rest: an ordinary prose word is lowercase letters in any
  script joined the way prose joins them (`-'’/—–`), a number of at most four
  digits, a dotted release, `v2`, or a family with its number, hyphenated or
  not. The families came hyphenated only at first, so `jwt hs256 tokens` refused
  where `hs-256` ran, although `hs256` is how a JWT algorithm is normally
  written; `sha256`, `md5`, `utf8`, `krb5`, `ntlmv2`, `base64`, `x509` and
  `HS256` answer through the same family test the atom reader uses, in any case,
  since headers capitalise the scheme rather than the algorithm, and every part
  of a joined word answers on its own, so `oauth 2.0—flows` and `utf8/utf16`
  can't carry a shaped part on a release. So `oauth 2.0 flows` — a more
  canonical spelling than `oauth flows` — runs beside `kerberos 5 tickets`,
  `ntlm v2 hashes`, `basic 401 errors`, `digest sha-256` and `digest sha256
  hashes`, `jwt hs256 tokens`, `basic utf8`, `oauth flows:`, `jwt
  tokens/claims`, `basic (checks)`, `basic checks—fast` and
  `basic café`, while `oauth 2.0 FAKE-…` and base64 (`oauth dXNlcjpwYXNz`)
  refuse. A lowercase scheme carrying a plain word in a field therefore travels
  (`basic hunter` runs), and that's the price of the prose running; a shaped or
  mixed-case base64 value behind every lowercase scheme refuses and scrubs
  clean, as the scheme's first word and a word behind its prose alike.
  Mixed-case base64 carries no digit a good share of the time, so `oauth
  dXNlcjpwYXNz` refused while `oauth 2.0 dXNlcjpwYXNz`, `token: expired
  dXNlcjpwYXNz`, `Bearer $TOKEN dXNlcjpwYXNz` and the comment spelling
  travelled; every component of an atom answers for it now, because punctuation
  beside base64 doesn't change what it is, and a shipped test sweeps every
  scheme in both seats. A name puts an acronym at an end, which is most of the
  line between `PostgreSQL` and `dXNlcjpwYXNz`, with a second capital cluster or
  the consonant run base64 writes deciding the rest, since `MySQLClient` carries
  one cluster too. Base64 that happens to read as a CamelCase name therefore
  travels, which is the stated price of `GitHubActions` running. Every capitalised scheme refuses however plain its value is — `Basic 401
  errors`, and a capitalised `Token` behind a colon or `=` (`x: Token hunter`,
  `note: Token tomorrow`) included — `token\thunter` keeps refusing because a tab
  is a format's furniture, and a real header meets the strict reader, which
  knows no prose at all, so `Accept: oauth 2.0 flows` refuses. A shipped test
  sweeps the constant itself, so a scheme added to the reader can't quietly miss
  the prose half again. The whole-text scheme question stops at the value's line
  beside that. The spacing in the gap may hold newlines, a prose noun included,
  so `Bearer\n…` and `Bearer%0A…` join a scheme to its value; a backslash
  continues the line, and a comma continues a paired value, so a Digest folded
  across lines answers whole in the call and the scrubber sees the same span,
  while an ordinary comma in prose doesn't continue anything. One parameter or
  header value still reads through its decoded newlines, because it isn't a
  config line. The prices sit where the boundary does: a bare shaped word on the
  line under a finished scheme travels (`Bearer $TOKEN\nabc123456`), a Digest
  comma folding onto a `sha:` line refuses, and `oauth 2.0 flows\ncommit
  abc123456` and `Bearer $TOKEN\nsha: abc123456` run. Headers read a Digest
  whole, so parameter order can't
  decide: `Accept: Digest realm="r", qop=auth, response="FAKE-…"` refuses
  exactly as the `username=`-first spelling does, through `-H` as readily as a
  field file, since HTTP doesn't fix Digest parameter order. A descriptive
  pair answers for a shaped value beside the response, so `qop=FAKE-…`,
  `scope=`, `algorithm=`, `type=` and `charset=` refuse in any order and in
  the audit, while the challenge's own spellings keep running — `qop=auth` and
  `"auth,auth-int"`, `algorithm=SHA-256`, `MD5-sess` and `SHA-512-256`,
  `charset=UTF-8`, `scope=read:org`. The realm alone still doesn't answer,
  however it's spelled, and a shipped test enshrines that bargain rather than
  implying the reader reached it. A redaction marker doesn't shelter what follows
  it in the audit either, so `Bearer [REDACTED] extra FAKE-…` refuses and the
  record doesn't keep the value at rest, while `Bearer [REDACTED]` on its own
  is the report it looks like. A URL with userinfo counts however
  its authority is introduced, a scheme with its slashes half-spelled or a bare run
  of separators included, because requiring `://` here while the target parser
  reads `//evil.example/x` as a host was exactly the disagreement a protocol-relative
  callback rode through; `git@` and a bare `x-access-token@` stay, as they do on a
  target.
- **XML, however it's printed.** An element or attribute whose name is a credential
  counts with namespaces, pretty-printed CDATA, a comment before the value, a nested
  element and a nested attribute all included, where a reader that only saw text
  immediately after the opening tag let each of those through and leaked them through
  the scrubber too. A comment or a processing instruction can hold the value as
  well, since the bytes travel either way, so `<token><!--FAKE-…--></token>` and a
  processing instruction carrying a shaped word, a lone word or a named assignment
  refuse, while `<!-- nothing here -->` and `<!-- rotated in 2024 -->` are remarks.
  Metadata and namespace attributes aren't the value, and an empty, self-closing
  or remark-only element carries nothing. That metadata bargain has a named
  edge: a shaped XML `id=` travels, since `id`, `name`, `type` and their kin
  identify a credential held elsewhere and the reader can't tell a shaped
  identifier from the credential itself there. A plain passphrase spelled as a
  sentence inside an XML comment travels, for the same reason a config line's
  does, as a bare comment with no key beside it and a plain value after an
  unlisted wrapper do; those are leftovers nobody fixed this round, and naming
  them is more honest than implying the shaped-word reader reached them.
  A `_method` override refuses as an element or an attribute beside them (see
  [Request classes](#request-classes)).
- **GraphQL as code.** A collected document isn't prose, so an argument or object
  field naming a credential refuses with any material value, and a string
  literal answers for what it wholly holds. The scan tracks which variables
  feed a credential argument, since indirection through a short name is how
  GraphQL is normally written: `query Q($x: String = "FAKE-SYNTH-123456")
  { y(token: $x) }` refuses, through lists, input objects, directives and
  fragments, in either definition order, and the scrubber cuts from the
  definition because no named assignment stands beside that value. A fragment
  belongs only to the operations that spread it, through fragments those
  fragments spread, with a cycle visiting each scope once. That's what lets a
  valid two-operation document run where operation A's ordinary default never
  feeds the credential argument only operation B reaches through `...F`, and
  its unspread and differently-spread neighbours run beside it, while direct,
  list, object, directive, inline, renamed, mixed and transitive defaults that
  actually feed one still refuse. The invalid two-hop default isn't a limit
  any more either: `$y: String = $x` carries the value in the text whatever
  GraphQL allows, chains included, and the scrubber cuts from the first
  definition so the value doesn't stay standing, although a default naming an
  undefined or nonmaterial variable still runs and a fragment name defined
  twice reaches both definitions. Benign defaults keep running beside those —
  a search string, a page size, an order, a status feeding the credential
  argument, an empty list, and a second operation reusing the name for ordinary
  data — because only a default that actually feeds a credential argument
  answers. Reading the
  syntax is what keeps the ordinary document running beside it: an alias
  (`token: viewer`), a variable used rather than supplied (`token: $token`), a
  status (`token: "expired"`) and a sentence inside a `body:` string all stay
  what they are, which a flat named-parameter scan over the document couldn't
  say, while a config line, a block scalar or a second shell assignment inside
  that string refuses, escapes decoded. A comment is the travelling limit, and
  it belongs here rather than only in the prose paragraph below:
  `query { viewer { login } } # token: "FAKE-…"` still reaches the server in
  both spellings, deliberately and with a test enshrining it, because the bytes
  go to the server whatever the pricing says and the reader skips comments to
  keep ordinary documents running. Don't put a credential in one: a GraphQL
  comment remains the limit it was. A bare `{…}` meets GraphQL's own grammar
  rather than a character list, because mapping furniture is structure rather
  than characters. An inner brace, an `@`, a `$` or an ellipsis used to claim
  canonical YAML flow for the code reading, where the alias rule read the value
  as a field name; none of that parses as a selection set, since an alias's
  field is a name, a set holding `=` assignments isn't one, and the whole text
  has to be the set. An email address (`{name: x, email: a@b.com, token: …}`),
  a nested `labels:` mapping, a variable, a note ending in `...`, a shell brace
  group (`{ TOKEN=…; }`) and quoted keys in any position —
  `{"a": ..., "token":"FAKE-SYNTH-123456"}` included, which the grammar itself
  rejects whatever the JSON shape makes of it — all meet the config reading and
  refuse. Key-colon pairs separated by commas read as a mapping however much
  furniture their values carry. `query: {token: …}` and `mutation: {token: …}`
  are config keys in the same way, not operations, since an operation's name,
  variables, directives or selection set follow the word. The price needs its
  exact sentence, and it's wider than alias-only: a bare set meets the config
  reading under a key that doesn't say `query` when commas separate selections
  that are all aliases, or when it has no furniture at all and any alias, so
  `{a: b c}` isn't alias-only and still meets config. A bare selection beside
  aliases and furniture still gets the GraphQL reading, since that text is
  valid GraphQL rather than canonical YAML flow, and the code reading still
  gets any of it wherever the key does say `query`. A
  `query` key says a document belongs there, so its value meets the code reading
  however it opens, inline, in a file and inside a `--input` query string alike,
  with JSON or XML standing there read as itself.

Every authority the text actually has answers, not the first marker in it. One shared
reading finds every opening the target grammar reads, wherever it stands, and the scan then
moves forwards: a path, a port or a bracketed host finishes one authority and the scan takes
the next, so a finished link in front of a marked password —
`https://e.com/a,https://user:FAKE-…?x @github.com/o/r`, a semicolon list, a port in front,
`//e.com/a,//user:…`, an email in front of both, or no `@` at all — refuses with clean
records in a clone, a homepage and a searched audit. A password colon still owns every
opening inside the password, whatever punctuation it holds and however long it runs, since a
password may hold a slash run of its own; the span takes every following word up to the `@`
or `%40` word, and to the end of the text when there's no `@`, so no bound decides how long
a marked password may be before the record keeps it. Plain words behind an empty colon are a
password only where shaped material stands there or the `@` word names a host — a dot or a
slash behind the sign — so `//TODO: fix the deployment @mention today` keeps its sentence
whole while a shaped word behind a mention or an email still claims the span, since the join
looks through both rather than stopping at the first sign (a comment with a commit hash
behind its mention refuses for the same reason), and plain spacing inside a username no
longer drops the marker. A known scheme needs a boundary in front of its name beside that,
since the `file` in `profile:` and the `git` in `digit:` aren't authorities. A bare password
answers at every colon rather than the last one, so `user:FAKE-…:xx @github.com/o/r` and a
punctuation word between the password and its `@` refuse with clean records where a time or
a ratio stays digits in each segment it has. Bare, with no marker, four plain words are
still the bound that remains, a punctuation word counting as one of them, so five plain
words keep the value in a searched audit and a bare shaped colon standing alone stays the
price it was.

A bare list item's username has no one spelling, because the head test is inverted from the
guard it replaces. That guard listed the characters a name may hold, so
`https://e.com/a,user+tag:FAKE-…` put its password back into the refusal record, `~user` ran
as a homepage, and a bracket in front of a plain name sheltered the password behind it; the
reader asks instead for the one thing the guard was actually protecting, which is a quoted
key with a quoted value. Only a matching quote pair keeps that price — the quote that closes
the head has to open it too, or stand there alone as an escaped named credential leaves it,
and the value has to open and close with that same quote — so `{"a":1,"sha":"abc123456"}`
and the escaped named credential travel while a stray trailing quote, an unclosed value,
`user":FAKE-…`, `"user":"FAKE-…` with nothing closing it, a mismatched pair, an empty item
and furniture around a name all refuse. Every shaped colon gets asked rather than the first
one beside that, since a furniture-headed colon used to hide the item behind it and a plain
segment in front of the shaped one put a colon in the head, which is why `user:x:FAKE-…:xx`,
`user:8080:FAKE-…`, `user:::FAKE-…`, `:FAKE-…` and four colons in a row refuse where a time
or a ratio stays digits in each segment it has. Sub-delimiters in any position, `üser`,
`user%x`, `o'reilly`, a CJK or emoji name, a combining mark and a percent head aren't
enumerated either, because nothing about a username is a list any more.

Where the item stands doesn't matter any more, and neither does what stands beside it. The
scan keeps the ranges its authorities took and asks the gaps between them, so an item before
the first link, between two finished links or after the last one refuses with a clean
record, however the later links are spelled and whether they carry ports, bracketed hosts,
userinfo or a `%40` tail; asking only the suffix behind the last authority is how a finished
link behind the item first sheltered it. Context may stand anywhere in a tight word, behind
the item as readily as in front of it, and the marks that count are the ones a list, an
address or a path actually uses — comma, semicolon, pipe, ampersand, `@`, slash and
backslash, `?`, `#` and `=`, with the fullwidth spellings of each beside them — so
`b.com?user:FAKE-…`, `b.com#user:FAKE-…`, `b.com#user:FAKE-…?x=1`, `docs？user:FAKE-…` and
`user:FAKE-…,docs` refuse, although a scheme's own slash and query marks aren't company for
its colon and a colon inside a fragment whose segment holds only a query's material is that
fragment's. Spacing is a list too. A link, a bare host or address, a bracketed host, an
endpoint path such as `repos/o/r`, a separator standing as its own word, or percent-encoded
context in front of or behind the item claims it through as many as four plain words between
the two, because the context itself is the fifth word the reader looks at; five plain words
between them travel and keep the value in a searched record, in either order, and that's the
spaced bound stated exactly rather than rounded. An item in front of its context answers on
the same terms, so `user:FAKE-… https://e.com/a` and `curl user:FAKE-… https://e.com/a`
refuse, and an opening inside the item word (`user:FAKE-…?https:b.com/docs`) doesn't stop
the join. Newlines are spacing in a header and an `--input` body, CR, CRLF, blank lines and
lines of plain words between included, since a list item on the next line is still the
list's item. A field file still reads lines, though, so a spaced item there is prose until a
command stands on its own line, and an item on the line after a command runs there and as an
inline field and a body file; that's the field's standing distinction rather than a gap in
the spacing. An api endpoint scrubs before it's cleaned as well as after, because cleaning
strips the scheme and host that a spaced item claims through, and `https://e.com/a
user+tag:FAKE-…` used to reach the scrubber as `a user+tag:FAKE-…` and record the password
the call had just refused.

An ordinary instant, address or UUID answers as an anchored subspan of the core that holds
it, which is what lets a label, a quoted key, an XML tag or a sentence period stand around
one. Judging the core whole made a well-formed JSON log line and an Atom feed refuse
outright; `Log: {"a":1,"created_at":"2024-01-01T10:30:00.123456Z"}`, a feed whose `updated`
carries that instant beside a `urn:uuid:` identifier, `ts:2024-01-01T10:30:00.123456Z`, a
chained pair of datetimes closing a sentence, an unpadded `9:30:00.123456Z`, lowercase `t`
and `z`, a named zone and Java's bracketed zone all run now, with the calendar and clock
still asked of the subspan itself, so an impossible date refuses while `99:10:30:45.123456`
and `24:00:00.123456Z` run on the valid clock standing inside each, and nothing shaped in
front of the subspan or behind its separator travels on the instant's back. A zone index is
an interface name in a list and in a real authority alike, at most fifteen bytes with no
list inside it, so `[fe80::1%eth0]`, `[fe80::1%enp0s31f6]` and `[fe80::1%vlan100]` run where
`[fe80::1%eth0-FAKE-…]` and `[fe80::1%eth0,user:FAKE-…]` refuse as a list item and as
`https://[fe80::1%eth0-FAKE-…]/x` too, and a shaped word where a host belongs behind a colon
(`10:30:45@FAKE-…`, doubled sign included) doesn't stay in the record for being a host. The
prices beside those are worth naming rather than smoothing over. A `Content-Digest` carrying
two algorithms refuses, as the one-algorithm spelling does, because shaped material behind a
colon in a list is the claim and a digest isn't a name this reader vouches for. A link
followed within four plain words by `commit:3cda9943ff3f` or `host:buildhost030` refuses for
the same reason, since a labelled sha beside a link can't be told from a password beside
one, while `and/or commit:3cda9943ff3f passed`, `Results, commit:3cda9943ff3f passed` and
`hello, host:buildhost030 is up` run, because prose punctuation isn't a link; `o/r
user:FAKE-…`, `and/or user:FAKE-…` and `Results, user:FAKE-…` travelling is the other half
of that bargain, since one slash between two words isn't a link in either spelling. A shaped
word with no colon at all stands as a price of its own: `https://e.com/a,FAKE-…`, a shaped
path, a shaped host and `docs FAKE-…` travel and stay in a searched record, since a commit
sha in a path is the honest version of the same word, although shaped material behind an
instant's separator or in front of one is still the segment's and refuses the way a single
colon's segment always held it.

An accented line isn't a panic, a dotted suffix isn't a hang, and Java's bracketed zone runs
where these documents say it does. The instant reader extends its 96-byte window to the end
of a character that starts inside it, the way the 1,024-byte bound already reads one, so `x:
üü…` in a field file or an `--input` body stops taking the pacer down before it writes any
record; the other fixed-byte slices in the crate were audited beside it and were already
guarded by an ASCII prefix, a digit or ASCII check, a byte slice, `get`, or a boundary walk
of their own, so that window was the only reachable one then; a colon search a later round
shared across signs sliced its own 96-byte window the same way until it learned to read the
bytes, which the tail paragraphs below name. The same reader judges a candidate before
anything behind it and answers the shaped question about a suffix once per trimmed range,
since hundreds of candidates nobody had judged each re-read the same long suffix, and a
valid clock in front of a run of parens would have kept much of the constant through the
reordering alone. Through the release binary the 40 KB dotted token went from 31.741 s to
about 0.06 s in a field file, with the bang and timestamp spellings beside it, and the
dotted, clock and paren shapes now stand in the charged table against the 64-times bound,
where the counter would have caught them at once. Java's zone needed three seams closed
rather than one: the furniture trim took the closing bracket off before the branch looked
for it, the slash inside the zone cut the core in half, and a labelled value lost its
bracket to a trailing trim, so `2024-01-01T10:30:00[America/New_York]` now runs alone,
behind a link, with a fraction or an offset, labelled, quoted, chained and closing a
sentence. The name answers to the tzdb's shape rather than to a list — a known continent,
legacy `US/` and kin included, in front of at most two capitalised components, the `Etc/`
offsets, an offset zone, a lone country or short abbreviation, and the digit-bearing
singletons that really exist — so `America/Argentina/Buenos_Aires`,
`America/Port-au-Prince`, `EST5EDT` and `Factory` run while `[America/FAKE-…]` and a name
with digits in it meet the ordinary shapes again. The spellings Java prints run beside them:
a dated instant with no seconds, a meridian offset zone such as `[GMT+01:00]`, and the
seconds a historical offset carries, `1880-01-01T10:30:00-00:25:21[Europe/Dublin]` among
them, since a dashed date's year is the calendar's alone where a compact date keeps the
bound a digit run needs. A comma fraction isn't Java's own spelling, but the dated grammar
already read it whole, so a list and a glued colon answer the way the instant alone does.
One offset reader serves the clock, the dated atom and the bracketed zone, and it doesn't
call `10:30:45+99` a clock whole; an offset past fourteen hours isn't one either, so a
`+15:00` or `+14:30` instant refuses in a list although Java itself allows eighteen, and an
impossible date, an unclosed bracket and shaped material inside the brackets, behind the
close or behind its separator refuse with them.

An escape is context in any spelling, and furniture doesn't hide a host. The spaced reader
used to decode a word and ask whether the result held a list mark, which is how `a%3Ab
user:FAKE-…` travelled beside an `a%2Fb` that refused, with the api refusal keeping the
value in its own record; it reads the spelling now, so any percent escape counts whatever
byte or nesting it carries, beside `%u`, `\u` and `\x`, an HTML character reference named or
numeric, and the short escapes, `a\nb` and `a\"b` included, while a percent sign doing a
percent's ordinary work (`100%`, `50%off`, `%TOKEN%`) stay prose, while a regex's `\d`
standing alone is context outside prose (`\d user:FAKE-…` refuses there) and only the glued
`x\d` ran. A word also answers for the pieces its furniture and list marks cut it into and
for a host behind a colon in one of them, so `(b.com)`, `[b.com]`, `"b.com"`, `<b.com>`,
`**[::1]**` and `[link](example.com)` refuse the way `b.com)` already did, where `(docs)`,
`[1]` and `(o/r)` cut into pieces that are still prose. `localhost` is the one single label
that's a bare host, in any case and with a trailing dot, a port or a path behind it, because
no reader tells `myhost` from a plain word without refusing prose. Non-percent escapes don't
stop at context either. One decoded reading answers wherever percent did, so a colon or a
sign inside the item — `user\u003aFAKE-…`, `user\x3a…`, `user&#58;…`, `user&colon;…`, a
fullwidth colon or sign, `token\u003d…` — refuses or scrubs the way `token%3D…` always did,
nested however the families mix. Only structure decodes in it, so a letter stays in its
escape and a literal `\u0074oken:` and a raw fullwidth key keep their prices, while ordinary
entities in a field's prose meet the same readers the punctuation would have met, which is
what keeps a docs sentence with `&amp;`, `&mdash;`, `&#39;` and `%20` running. Compatibility
marks answer for the punctuation they spell whole, so a fullwidth `＆` isn't a list somebody
has to remember beside `，` and `；`.

The joins beside those contexts answer on the same terms, in the call and in the record
alike. A backslash-continued command is one shell command in every seat: the reader joins a
group holding a command it knows, tight where the writer left it tight, a fold right at the
colon included (`curl https://e.com/a user:\` with the value on the next line refuses clean
in a header, a homepage, an api endpoint, a clone, a gist, `--input`, stdin, a field and a
searched record), where a plain newline after a command, a blank line, and folds that aren't
one command we know — `gh` and `echo` among them, beside a Windows path, LaTeX and a
Markdown hard break — don't join, and an ordinary fold keeps its backslash and newline in
the record exactly as written. A header keeps the mark its value opens with, so `Accept:
=user:FAKE-…` and `==user:…` refuse where every other seat already did. An unnamed colon
claims the shaped word right behind it whether it stands alone beside a context
(`https://e.com/a : FAKE-…`) or glued to one (`(b.com): FAKE-…`, `[localhost]: …`, `a%3Ab:
…`, `b.com:8080: …`, Java's zone and its comma fraction), because the glued colon asks the
spaced colon's context question now rather than a narrower target test, and a host joined to
its item by the colon itself (`b.com:user:FAKE-…`, `example.com:3cda9943ff3f` standing
alone) answers from the word's own pieces. A shaped host behind a sign in a list refuses in
every separator, empty and doubled signs included — `https://e.com/a,user@FAKE-…`,
`,git@FAKE-…`, `https://e.com/a,@@FAKE-…`, `b.com @FAKE-…` — and an empty sign is claimed by
a link, a host, a pin or an instant behind it as readily as by one in front, since a tight
list says the same thing in either order; ordinary addresses, numbered hosts
(`buildhost030`, `server2024`), profile paths and mentions in a list keep running, because
an empty sign needs machinery beside it rather than another mention. A target command's
parser also answers for what it consumed: a shorthand it doesn't give that meaning, a git
branch, an upstream name, a template token a boolean letter stood in front of, the api
parser's method and bundled token, and a clone's directory and its `--` spelling all meet
the reading a target gets, so `-b.com user:FAKE-…`, `-https://e.com/a user:FAKE-…` on the
api line and `repo clone -- -localhost user:FAKE-…` don't run in one seat alone. Text keeps
its exemption by meaning — a long name wherever it stands, and a shorthand only where this
command gives it the text — so an edit's body, a view's template spelled as itself and a
label name don't become targets. The record had its own half of most of these, and it merges
the raw join with the decoded one now, holds the shaped word behind a trailing sign, and
drops what an item claims beside a redacted dash-headed argument, so a spaced escaped colon
(`b.com %3A FAKE-…`, `%253A` included), `localhost @ FAKE-…`, `[fe80::1] @ FAKE-…`, a spaced
query, fragment or sign, and a cross-argument item a marker hid no longer keep the value in
the very refusal that refused it.

A pinned revision runs where people quote one, because the shaped-host claim took every
`@<hex>` pin with it at first. Hex is shaped on its own and a slash, a comma or a scheme
gave the sign its context, so `- uses:
actions/checkout@3cda9943ff3f9f715822b9cf94aa877dd32034b5 # v4`, a package manager's
`git+https://github.com/o/r.git@3cda9943ff3f`, requirements lines and an email regex all
refused in prose, and a search record emptied the pin entirely. One shared predicate now
answers for the call and the record alike. A revision is lowercase hex and nothing else,
which is what git writes; a path names the thing being pinned — `actions/checkout@…`,
`o/r@…`, or the path of a URL where the sign isn't in the authority at all — so seven hex
are enough there, a single plain name takes twelve, since a name at a host is the shape
itself, and the ceiling is a SHA-256 revision whole at 64. Only a literal single sign spells
a pin, every path segment has to be plain, and a colon in front of the name ends the
question, because `user:plain@3cda9943ff3f` is a password however hex its host is; capitals,
six hex, more than 64, nine or eleven behind one name, a doubled or encoded sign, shaped
material in front of the sign, and shaped material a colon claims behind a pin all keep
refusing. A regular expression's character class built from ranges
(`[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}`) runs beside the pins, where a bracket of lone
digits doesn't, since a class spells its digits as `0-9`. An instant answers for its own
colons in the gaps as well as in the bare item, so a bracketed zone or a second clock in
front of a pin is ordinary tight and spaced, the pin stays in the record where a claimed
item in front of it leaves, and a second shaped item behind the pin takes the suffix whole
instead. The prices stand where they stood. Twelve hex behind a single plain name is a pin
as far as any reader can tell, so `,user@3cda9943ff3f` travels in a header, raw input and a
field, and shaped material with no colon behind a pin alone keeps the standing no-colon
price a tag already carried, although a zone in front of that pin claims the bare word
behind it. `Pin actions/checkout@3cda9943ff3f in CI.` still refuses the field seats, not for
the pin but because `pin` is a credential name in front of a shaped word, and a port's colon
(`git+https://github.com:443/o/r.git@…`), an scp-like `git@github.com:o/r@…` and a tight
`uses:actions/checkout@…` still claim what stands behind them.

The four-word line stands as the bargain it is, and its prices are stated at the scope the
audits observed rather than the scope the examples suggested. Four plain words between a
context and an item claim it in either order, five travel with the value in a searched
record, and separator words don't extend the bound. One slash between two words travels
beside them, `o/r user:FAKE-…` and `docs/x user:FAKE-…` everywhere and not only `and/or
user:FAKE-…`, because no reader tells `o/r` from `and/or` without refusing ordinary prose in
non-prose seats too; the guide and the help carry that sentence with `o/r` as its example
now, where it once lived only in a verification paragraph. On the refusing side, a shaped
labelled item (`commit:3cda9943ff3f`, `id:abc1234567`) within four plain words of any escape
spelling (`hello%20world`, `a%3Ab`, `\u0061`, `&#65;`, a short escape), a named entity as
ordinary text (`fish &amp; chips commit:3cda9943ff3f`, `&copy; 2024 commit:…`), furniture
around a host, `localhost`, an instant, or any dotted filename (`report.pdf
commit:3cda9943ff3f` and `demo.txt commit:…` exactly as `libQt5Core.so.5 commit:…` does)
refuses in raw `--input`, a header and a homepage, and a search record drops the item. That
price lands only outside prose: a field, a body, an inline field and a JSON string,
`{"data": …}` included, keep the prose distinction, so docs sentences with `%20` URLs,
entities, markdown links, `(example.com)` and `` `localhost` `` all ran, and in practice a
custom header and the search record are where a caller meets it, since raw `--input`
markdown isn't valid GitHub JSON and a homepage doesn't take spaces. A digest price is
broader than two algorithms beside those, because `Content-Digest` and `Repr-Digest` refuse
with one algorithm and any structured-field byte sequence does too, where old `Digest:` and
`Content-MD5` run. Prose in a JSON body string and a query continuation in `--input` keep
travelling on the field's distinction applied consistently, a command inside the same JSON
string refusing clean and the tight spelling refusing everywhere. An instant is spaced
context now in its own right, so a zone beside `user:FAKE-…` refuses and a zone beside
`commit:3cda9943ff3f` pays the labelled sha's price, while a spaced sign beside one keeps
its decided shape: targets refuse it with clean records and a header and raw input run it,
exactly as `b.com @ FAKE-…` always did. The residues are exact. Lookalike colons `˸`, `∶`
and `ː` travel in every position tried, with the value in target and search records, where
fullwidth and small forms refuse clean, since only compatibility punctuation folds and a
ratio sign keeps its identity. `docs,@FAKE-…` runs in a header, input and a field with clean
records and refuses in targets, `o/r,@FAKE-…` runs everywhere, `ctx = FAKE-…` and `b.com :
one FAKE-…` travel, a bare `user@FAKE-…` or `git@FAKE-…` with no list or context beside it
keeps its bare price in the call although the record loses the shaped host, and a bare item
in furniture and a shaped word with no colon haven't moved. A name in front of its colon
keeps its own assignment, so `https://e.com/a sha: FAKE-…` runs in a homepage, a header and
raw input, and the value stays in a searched record and in the foreign-host refusal a clone,
api endpoint or gist already earned for the link, since `sha: abc123456` in canonical
spacing is a log line and a link in front of it doesn't change what it is. The call still
doesn't join arguments either: a context in one argument and an item in the next run,
usually with a clean record, and the records that remain needled there are mostly a bare
shaped word in its own argument.

An escape context and an escaped colon meet now, because one joint reading replaces the raw
and decoded spellings running separately. The raw reading knew `a%3Ab` was context but held
no colon, and the decoded one held the colon in `%3A` beside an `a:b` that isn't context at
all, so `a%3Ab %3A FAKE-…` ran home, header, input, clone and gist with the value in
records, `a%2Fb %3A FAKE-…` ran in every seat tried including the search record, and
`hello%20world`, `a%41b`, `a\nb`, `\u003a`, `&#58;`, `&colon;`, `a%253Ab` and a fullwidth
spelling went the same way on either side of the mark, although `b.com %3A FAKE-…` and
`a%3Ab : FAKE-…` each refused clean. Copying the scrubber's range union into the call
wouldn't have fixed it, since the scrubber rescanned the decoded token alone and the call
rescans a multi-word span the same way. The decoder therefore carries one flag per byte when
the caller asks for them — a byte an escape produced is flagged however the families nest, a
copied byte keeps its flag, and a replacement character takes the flag of the invalid
sequence it stands for — and the joint reading adds what each raw word was before decoding
split or changed it, so both halves of `hello%20world` keep the word they came from and the
nearest fragment preserves the raw word bound. That reading threads through the join, the
authority scan, the span rescan, the cross-argument redaction and the record, with flag
questions answered from prefix sums so a colon chain whose only escape sits at the end still
costs its length. Flags only ever add context, and the claim still goes through the scan's
taken ranges, instant and quoted-key skips and pin handling rather than a shortcut that
would reopen those neighbours; the blunt decoded clause at the end of the bare item is gone
with it, so a quoted key behind an escaped colon answers the way its literal spelling does.
An item's own mark isn't company beside that. A bare `%3A FAKE-…`, `docs %3A FAKE-…` and a
tight `%3AFAKE-…` keep the bare price, a name in front of its colon keeps its assignment
however the colon was spelled (`b.com sha%3A FAKE-…`, and `a%3Ab,sha%3A FAKE-…` too, since
the escape in front of the comma isn't in the core), five plain words travel in either
order, a plain word behind the colon still leaves the shaped one the no-colon price, and
prose in a field doesn't move because a field only reaches this reader when a command stands
on the line. A command an escape glued to its arguments is that command all the same, so
`curl%20a%3Ab %3A FAKE-…` in a field refuses where it used to arrive only through the plain
decoded candidate with its context already gone. A colon in another width is machinery on
the same terms: `a：b user:FAKE-…` refuses clean now, where literal `a:b` is still no context
at all, the other compatibility marks stay the punctuation their script writes (`（docs）` and
`hello，world` are prose where their ASCII forms are), and a lookalike ratio sign keeps its
identity. Spacing an escape produced right in front of a core glued it to the word before
it, a shaped host behind an escaped sign answers beside the colon cases, and the
labelled-sha price widens exactly where an escaped colon now claims a shaped word outside
prose.

The core GitHub calls run, and none of the three fixes needed an endpoint special case.
`assignees` was a missing English plural rather than a policy: the short stem `sig` crosses
the word, the tails listed `nee`, and that one omission is why `{"assignee":"alice"}` ran
while `{"assignees":["alice"]}`, `-F assignees[]=alice` and the fenced spelling in a body
refused with any value. Adding the plural also covers `Assignees`, `issue_assignees`,
`assignees[0]` and `a[assignees]`, which an exact-name carve-out would have missed.
`client_payload` was an owner with an unknown tail, and it's a container boundary now
instead of a benign tail, because a tail list would have to know every dispatch subkey
somebody writes and `client_payload[ref]` would keep refusing. The components behind the
container still answer for themselves, so `client_payload[token]`, `client_payload_secret`,
`client_payload[signing_hex]` and `client_payload_key` keep refusing beside `client_secret`,
`client_data`, `client2_payload` and an invented tail, and values don't get a free pass
either: the JSON reader recurses into a benign key's value, so a nested token, a Bearer
value or a userinfo URL refuses in an input and a field file exactly as it does under
`inputs`. A bare shaped string under a benign key keeps the price it already had under
`body` and `inputs`, and this round doesn't claim otherwise. The two-timestamp query failed
because the second instant arrived in two halves. The segment behind the first timestamp of
`repos/o/r/commits?since=2024-01-01T10:30:00Z&until=2024-12-31T23:59:59Z` stops at the
second instant's own colon, so the deferred reader met `until=2024-12-31T23`, no colon left
in the slice and shaped all the same, although either bound alone ran and a bare truncated
instant would have survived. A plain benign key introducing a validated instant now explains
its own span, with the value validated in the full text and its end required to land on a
real boundary. Nothing about the key is a list — `since`, `until`, `created`, `x` and
`filter[since]` run because the value validates, in either order, three at a time, with dot
and comma fractions, offsets, a bracketed zone, no zone, `&per_page=100` beside them and
percent-encoded or nested escapes — while `23:99`, an impossible date, `&sha=abc123456`
after a good timestamp, shaped material glued to an instant's end and a credential key
holding a timestamp keep their answers, since the truncated slice of an impossible time
looks like a fine dated atom until the minutes arrive. One realistic neighbour stays refused
and belongs in words rather than in a reviewer's notebook: a search range,
`q=created:2024-01-01T10:30:00Z..2024-12-31T23:59:59Z`, since no list mark cuts that core
before the instant reader judges it.

The rest of the ordinary audit's over-refusals stay, at the scope a probe of every seat just
confirmed rather than the scope an example suggests, and calling them standing shouldn't
hide that this stack is what introduces the guard: a decision to ship them anyway belongs to
the owner or the lead in words, not to this paragraph. Digest-pinned images refuse in the
api data seats and a header, fenced or not (`image: ghcr.io/o/r@sha256:…`,
`ubuntu@sha256:…`, `The digest sha256:… matches.`, `- uses: docker://alpine:3.19`), where an
input, a field file, an inline field and a JSON string all refuse at 64 while an issue or
pull-request body inline, in a file or on stdin, a title, a gist and a workflow run, since
those meet the content guard alone; freeing the api seats honestly means one span the
authority reader, the scheme reader and the scrubber all share, which is a follow-up of its
own. Every `Access-Control-Allow-*` name refuses in those same api seats,
`Access-Control-Allow-Origin: *` included, and a raw TOML inline table refuses there too (`x
= { a = 1, b = 2 }` and a real `Cargo.toml` alike) although the same text fenced or in a
sentence runs. `Bearer <YOUR-TOKEN>` refuses where api data stands, but the bare
placeholders beside it don't: `YOUR_TOKEN_HERE`, `-u user:xxxxxxxx` and `-u ${USER}:${TOKEN}` run in an input, a
field file, an inline field and a JSON string, and a name or a curl line is what refuses
them there (`token: YOUR_TOKEN_HERE`, `curl -u user:xxxxxxxx https://e.com`), where `Bearer
$TOKEN` and `<redacted>` run. Ordinary URLs standing alone refuse,
`https://en.wikipedia.org/wiki/Special:Search?search=hello%20world` as a homepage, a header
and in a field among them; the same link in a sentence runs in a field file and an inline
field, but a sentence still refuses in an `--input` body and a header, which doesn't help a
homepage either, and the search range above stands beside those. A search always runs and
passes its query intact to gh beside them, but its record still scrubs ordinary text — email local
parts, whole query strings and long arguments truncated, where ordinary search syntax and
now `assignees alice` stay intact.

An unseparated query tail behind a zone isn't a square any more, and no answer moves with
it. The labelled-instant loop cut its items only at spacing and `,;|&`, so `b.com
2024-01-01T10:30:00[UTC]?x?a=1?a=1…` was one item and the shaped question in front of every
sign re-judged a growing prefix from that item's head; the review timed a minute past 51 KB
in a header, the input and the searched record paid it too, a labelled UUID reached the same
loop, and `/a=1` kept what `&a=1` and a tail with no sign in it never had. The shipped chain
couldn't show it, because that chain joins its instants with `&` and every item there stays
short. What the questions in one item share settles it now. A plain key stands right behind
a mark that ends an atom, so the key is its prefix's last atom whole and the atoms in front
of it were finished by their own marks; those answer once in order, while the key itself, 64
bytes at most and the one atom that can change its mind once its value joins it, meets the
predicate each time, which is why a shaped prefix can't simply latch. A joined-base64 window
spans 39 bytes at most in one spelling and 24 in the other, so a window a later prefix has
and the last one asked about didn't — its padding can be that question's own sign — stands
whole in a bounded stretch in front of it, and the stretch's own head is the one start the
cut can invent. The signs share one colon search across items as well, because a value with
no colon in the window an instant could stand in holds no instant, and remembering where the
item ends means an instant a key explained early doesn't make the next one search the tail
for a separator again. A shipped differential asks the predicate itself about every plain
key in thousands of generated items, windows ending at the sign and shaped keys included,
and the unseparated tail stands in the same charged table as the separated chain, in a
header, an embedded reading, an input and the record, with a real instant and shaped
material at the end of it. Material at the end of a long tail still refuses with a clean
record; nothing caps the tail.

An ordinary query ending in `café` isn't a panic, and a pin or class tail behind a zone
costs its length. The colon search reads the bytes now rather than slicing the text, since a
colon can't stand inside a multibyte character, which keeps the shared search and its
charging as they were; no unguarded fixed-byte slice remains beside it, because the instant
window, a target's bound and a bounded joined stretch all extend to the end of a character
standing astride their fixed byte, the rest walk to a boundary, demand ASCII first, or slice
bytes, and an unfinished escape's join reads no fixed stretch at all. The pin loop answers
from the item rather than from the segment in front of each pin: the atoms a mark finished
and the joined-base64 windows build once with their suffix answers beside them, only the
atom a cut clips meets the predicate itself, and the one window a cut can invent starts at
the cut and stands whole in a bounded stretch. A character class's outside is what its
brackets say it is now, rather than what an earlier scan happened to keep. A character
stands in the outside starting at a position exactly where its innermost opener stands in
front of that position, so an outside is the direct characters of the block the position
sits in, from there to the block's end, followed by one fixed tail for that block — its
parent's direct characters behind the block, then the parent's own tail. Each block keeps
its direct text indexed once and its tail as a summary it shares with every class inside it,
however many blocks stand in front of the same tail and whether that tail is plain, joined
or shaped, and no state travels from one class to the next. A summary answers for a string
nobody builds, so atoms and outsides both carry one that concatenates in bounded work: an
atom summary holds what the long-atom predicate reads, the assignment keys and final value,
the last colon's name and tag, the segment budget's runs, the bracket chain a plain name
needs and the trimmed core included, while a short core still meets the predicate itself and
its own helpers decide every bounded piece. Percent escapes are part of that summary rather
than a reason to leave it. Read with its right end open, an atom is its decoded prefix in
front of at most one unfinished escape per decoding round, so each suffix a class cuts into
already knows the prefix it decoded, a join settles the few pending escapes round by round
against only the characters they consume behind it, and nesting past the bound answers as
written from the summary. No fixed stretch stands behind a join, so a wide letter there
isn't a panic, and a `25` chain costs its rounds rather than a square for the many classes
in front of a long unfinished atom. Joined-base64 windows are bounded beside that, so a
summary keeps which of its windows stand far enough from either end to survive a
concatenation and re-reads only the stretch around a join, where a window can appear, move
or stop being one. Suffix and tail summaries chain as deep as the text or the brackets, so
dropping one doesn't recurse along that chain either. Material behind pins or classes still
refuses with a clean record, and nothing caps the tail.

An open query isn't ended by a nested link, and a list's second link refuses for its own
query in every host spelling the target grammar reads. The query reader takes the same
openings the authority reading does, so it leaves a fragment at any fresh spelling —
`//b.com?x=Bearer+…`, `https:/`, `https:` and `custom:\\` behind a fragment alike, in a
field file, a header and an api endpoint — while it never leaves a query that's already
open. A comma or a semicolon opens the next list item behind a fragment however it's
spelled, so `custom:/b.com?x=Bearer+…`, `custom:b.com…`, `/b.com…` and a bare `b.com…`
refuse for their own queries too. A `+` is a space inside a query alone beside that, where a
path, a matrix parameter, a fragment with a `?` inside it, a header with no query in it and
a field's own `q=Bearer+…` keep theirs, since nothing form-decodes those. A query or a lone
fragment with no `=` scrubs too, because the record asks the call's own readers about its
spaced reading rather than claiming every mark: `user?token+FAKE-…` and `user#token+FAKE-…`
scrub clean where `really?basic+checks` and `user#basic+checks` stand. A mark at the very
end of a word with no authority marker in it is the sentence's punctuation beside that, so
`is v1.2? broken please fix it` and `time 10:30? really please check` kept their sentences
back, although a shaped word right behind that spacing is still a query's continuation and a
real target's tail still goes whole.

Spacing ends a fragment in a one-value seat, because an open query is the only seat that
needs to read through spacing there. `https://a.com#frag b.com?x=Bearer+FAKE-…` ran in a
header and as a homepage while the field file beside them refused, since the reader left a
fragment only at a fresh opening or a comma or semicolon; a bare second link behind a space,
a tab or a newline refuses for its own query now, `/b.com…`, `//b.com…`, `custom:b.com…`,
`custom:/b.com…`, `user#frag ?x=Bearer+…` and a spaced pipe or ampersand included. A query
opened behind that space still reads through the next one in one value — `a#f b?x=1
Bearer+FAKE-…` refuses in a target and a header — which is the control that proves the two
readings didn't collapse into one. A field line and an `--input` line still end that
continuation at their spacing, so the same text runs there, and the `--input` half of that
price is named here rather than left to the field's sentence. One fragment with no spacing
in it keeps its `+` whatever punctuation stands inside it, and only the pipe and ampersand
were named before: `user#frag|b.com?x=Bearer+…` and its `&` spelling travel with clean
records beside `)`, `]`, `>`, the quotes, a backtick, `}`, `=`, `+` and `/` in the same
seat, a `?` inside one fragment, a query then a fragment then a query, and a fragment opened
behind a spaced query, while a matrix `user;x=Bearer+…`, a path `user/x=Bearer+…` and
`user#f Bearer+…` travel and keep the value in a searched record, since nothing form-decodes
any of them.

GraphQL and the curl pair ask the shared spacing predicate, the two readers that once
trimmed and split on their own. `token<U+200B>:` and `token<U+202A>:` answer in a document
the way a config line does, defaults and the spacing behind a `$` included. One helper reads
the curl pair for the call and the named scrubber both, so an empty password claims the
following word — `--proxy-user`, `-U` and `wget` included, a quoted flag or pair as readily
as the bare one — without taking the command's own next piece, a URL, a following flag, a
reference or a status word. A command stands by its bare name or its basename with a Windows
extension beside that, so `/usr/bin/curl`, `bin/curl`, `./curl` and `curl.exe` answer the
same way, and every piece a shell, list, markup or bracket separator cuts is judged, a command starting an XML element's text included, so `true;curl -u …`, a
pipe, a finished link or an atom glued to the command and `user?x=1,curl+-u+user:FAKE-…` in
a field, a header and an endpoint all refuse where a link about curl still isn't one. A
colon doesn't separate a command, though, so `x:curl -u user:FAKE-…` travels as a field with
the pair scrubbed from its record; splitting there would make the scheme of every link a
command. A dash or an angle bracket in front of a shaped word is furniture rather than a
flag, which closes `x password<U+200B>-FAKE-…` while `x password --help` stays prose.

Mixed-case base64 answers in the runs of its own alphabet the text actually has, so
brackets, parens, braces, quotes, tildes, operators and wide letters are boundaries by
construction rather than by list. A slash is in that alphabet, though, so a mark inside the
value doesn't shelter it any more: `dXNlcj/wYXNz` and its kin refuse beside a credential, in
`token: expired # …`, a field and a header alike, where `# dXNlcj/wYXNz` and `a comment
dXNlcj/wYXNz here` run and keep the value in a searched record, since a comment on its own
names nothing and claiming it would refuse ordinary paths in prose. Consecutive slashes and
a slash beside a digit are ordinary base64 rather than chunking, so `dXNlcj//pwYXNz`,
`dXNlcjr///8=` and `YWJjZG/VmZ2hp/amts` refuse beside them. That joined reading has an exact
line all the same. Ordinary base64 answers where a digit, a run of marks or canonical
padding says it's the alphabet rather than a path, up to twenty-four alphabet characters
with capitals in two pieces; `HTTPServer/HTTPSClient` keeps running on that line, while
`v2/MySQLClient/OpenSSL` refuses beside a credential. A version tail, a distribution extra
and a family tail all answer in the case the text wrote them, since judging a lowercased
copy is what let `1.2-dXNlcjpw`, `1.2+dXNlcjpw-1ubuntu1` and `sha256-dXNlcjpw` travel as
words. A version head is bounded beside its tail too, at two to five parts and sixteen
digits in all, with one part allowed eight digits for a vendor build number, and a dated
exemption asks a real calendar and clock.

Nothing bounds how an atom's segments add up was the other half, and a budget across them
answers it. The count takes alphanumeric runs, so a colon, an equals sign, a bracket or a
`+` can't reset it, assignments and tags count their two sides together, and a name the
reader knows costs one share while the digits those names carry add up to fourteen at most.
A family beside a word carrying three or more unvouched digits doesn't fit at any share, and
the family test takes the same 64 bytes and the same budget as every other path, scheme
prose included. A distribution version doesn't bypass that budget whole any more, either.
Its upstream meets the version head's own bound once a suffix of at most three letters comes
off, and its revision counts its core the same way — three digits in front, two on a
distribution or `build`, at most two dotted parts of three, and eight core digits in all,
with each finite suffix behind the core carrying only its own one- or two-digit numbers — so
`12:1234.5678.9012.3456.7890f+abcd1234-999ubuntu999.999.999.999` refuses where a
twenty-digit head once rode through a guide that bounded a head at sixteen. Capacity is a
digit count rather than a value bound, though, so `1.2.3-999ubuntu99.999` runs at exactly
eight core digits and one more dotted part refuses. Chunking therefore doesn't launder a
value any more, in a dotted, `.json`, tag, comment, scheme-prose or program seat, while
`node20-alpine319` and `python312-slim1` keep room left over.

Ordinary shapes came back by validating what makes them that thing, rather than by loosening
the general shapes around them, and the canonical groups meet each other now instead of each
working alone. A rotated log and a soname (`server.log.1`, `nginx.access.log.1`,
`libc.so.6`, `libstdc++.so.6`, `libstdc++.so.6.0.30`, `libc++.so.1`, `libc++abi.so.1`), a
date closing a log's name (`access.log.2024-01-15`, `nginx.access.log.2024-01-15`, with
compact and underscored stamps, a clock, one compression extension and one rotation index
beside them), a glued port flag (`-p8080:80`, `-p8080:80/tcp`, `-p127.0.0.1:8080:80`), units
behind at most six digits (`1000ms`, `1024Mi`, `100Mbps`, `3000MHz`), a CVE with a calendar
year, C++ packages and the cross compilers beside them (`g++-12-aarch64-linux-gnu`, where
only the `gcc-` spelling used to run), distribution versions with their epochs and
revisions, Debian binary and backport revisions (`1.2.3-4+b1`, `0.9.8-1~bpo12+1`, the
security and rebuild spellings included), semver build metadata (`1.2.3+build.1234`),
timestamped files that validate a real time, and five pure digits where a name puts a number
of its own (`invoice-12345.pdf`, `myapp:12345`, `nmap -p1-65535`) all run. Each join
validates narrowly, which is what keeps the controls refusing: the `++` name answers the way
the package does before the soname tail is even asked, so `synth1234++.so.6` and
`libstdc++.so.123456` refuse, and a dashed date answers to the calendar the timestamped file
already asks, so `access.log.2024-13-45`, a February 29 that wasn't one and
`abcd1234.log.2024-01-15` refuse too. `ssh -oStrictHostKeyChecking=no` runs beside them,
with its value still meeting the shaped test, and the vocabulary holes are filled,
`elasticsearch8.11` and `timescaledb2.14` among them. A real header stays stricter than a
field all the same, so `Accept: token expired server.log.1` refuses there.

A dated log keeps its sentence, which took a second look rather than a wider atom. `access`
is an owner and `log` is its benign tail, but the stamp's digits join into an eight-digit
run that reading can't reach, so the spaced reader took anything shaped behind the filename
as its value and `curl --output access.log.2024-01-15 https://e.com/a` refused while the
atom alone ran. A word a real stamp validates isn't a name waiting for a value in that
reader now, since a spaced assignment is an inference from two words; a real assignment
keeps its credential key, and only a stamp earns the filename its sentence, so `auth.log.1
1` and `secret.log.1 1` still refuse because a rotation index isn't a calendar. Percent
escapes that stay inside an atom come off before the shape question beside that, so
`libstdc%2B%2B.so.6` and even `C%2B%2B` run beside a credential where an escape for a slash
or a space doesn't come off, since those decide where atoms end. A query's `+` is still a
space, though: a backport whose release stands alone once the plus spaces runs in
`user?x=token+expired+0.9.8-1~bpo12+1`, while a version whose plus joins an upstream extra
to its revision still refuses there.

Six-digit build and invoice numbers still refuse, and so does a five-digit stem glued to a
word (`myapp:build-123456`, `test12345.py`), because letters and five digits are a short
secret's own shape. A chain of one- and two-digit numbers reads as a version or an address
and travels, and four single-digit segments fit the same share. A mixed `GHSA-…` identifier
refuses for the same reason a chunked value does, however canonical its prefix is, where a
shouting `GHSA-ABCD-1234-EFGH` runs through the plain shapes, and an unlisted runtime or
family name refuses too: those lists stay finite, and they stay incomplete. `k3d5.6` refuses
beside a token because `k3d` isn't a runtime the reader lists, where `k3s1.29` runs and
`k9s0.32` stands with it; `scrypt16384` refuses because five digits glued to a word aren't a
version, and `scrypt8192` isn't a listed family either, where `bcrypt12` runs on its two
digits; and `app.9f3a.js` refuses as a hash-shaped stem, beside the hash-shaped tag, where
`main.1234.js` runs. A colon time such as `access.log.2024-01-15T12:34:56` reads as an
ordinary atom and then refuses in the field reader around it, exactly as
`access.log.20240115:20` already did, while a stamp behind a hyphen with a time and an
unpadded date still refuse where the hyphenated date alone runs. A value written as four
quantities or four releases with four digits each doesn't fit the vouched share, and neither
does an hour or a day in milliseconds, since seven digits aren't ordinary for ending in
`ms`. One four-digit stem in a filename is ordinary wherever the filename puts it, rotated
log and soname included, so `abcd1234.log.1` and `server.log.1-synth1234` travel for the
same reason `test1234.py` does; a second chunk, a five-digit stem, or a chunk beside a
canonical shape doesn't. Only a timestamped file keeps 96 bytes, because a long Rails name
is words around a stamp, a C++ tail counts its segments, and `issuecomment-` is a fixed
anchor whose number stops at sixteen digits. `1.2-abcd1234` still runs, since a four-digit
prerelease stem is a plain name, and one structured chunk fits behind build metadata for the
same reason it fits there.

A list separator closes a port however the list is spelled, so a valid port in a pipe or
ampersand list runs the way the comma and semicolon spellings always did, and `see
https://e.com:8080,docs and more` runs beside them. Where no link stands behind the
separator, the segment up to the next opening has to hold neither shaped material nor a
sign, because shaped material with no `@` only marks a span ambiguous and `8080,FAKE-…`
would travel on that; `https://e.com:8080,FAKE-…`, the pipe spelling and
`https://e.com:8080,hunter@host` refuse, and a plain word behind the separator is the price
a port with a path already carried. An invalid port refusing is a settled bargain and it
hasn't moved. `https://[v1.fe80::a+en1]/x` refuses in every seat, which is a choice rather
than an oversight: the bracket reader asks `IpAddr` and a bounded zone, and it doesn't
accept the general IPvFuture grammar, because `[v1.user:FAKE-…]/x` satisfies that grammar —
unreserved characters and colons are all it asks for — so a zone index runs and an IPvFuture
address doesn't. The finite atom lists gained a CamelCase soname and a Debian experimental
upload beside those. `libQt5Core.so.5`, `libQt6Widgets.so.6` and
`libKF5ConfigCore.so.5.15.2` run beside a token, bounded whole at `lib`, a short capitalised
identifier, one short digit run, a CamelCase tail in the case it was written and the numeric
components the C++ library already bounds, because widening the general three-run
component's lowercase tail would reopen the base64 line it draws; a four-digit run
(`libSynth1234Core.so.5`), digits in the tail, a base64 tail and a six-digit component
refuse. `1.0-1~exp1` runs with `1.0-1~exp12` beside it, one more finite revision suffix
taking its own one or two digits, while `1.0-1~exp123` and `1.0-1~exp1synth1234` refuse, and
those lists stay finite and incomplete.

Records have their own reaches, and they're worth naming exactly. A real target's query or
fragment still costs the rest of its own text, and so does a word with content behind its
mark — `what?x=1 and details` records `what` — where only a mark at the end of a word, with
ordinary words behind it, kept its sentence back. The port and bracket ambiguities answer
where shaped material and an `@` stand there, so `https://user:8080/FAKE-… @…` and
`https://[user:FAKE-…?x @…]` don't keep their values, and an invalid port refuses the call
rather than only claiming the record. A port with only plain material behind it stays one,
though: `https://user:8080/hello @github.com/o/r` and an empty port such as
`https://github.com:/o/r` run with their records intact, and five digits before a `?` stay
the ambiguity a reader can't resolve where nothing shaped stands behind them. A plain empty
password to an undotted host travels beside that (`https://user: x hello @intranet`), since
a mention can't be told from it, where an `@` right behind the colon and a comment aimed at
a dotted host go the other way; a shaped dotted authority beside a mention goes with them,
because it can't be told from a username spacing split. Invisible spacing inside a name or a
flag is a price rather than a fix here: `curl -<U+200B>u user:FAKE-…`, `curl --<U+200B>user
…` and `tok<U+200B>en: FAKE-…` run as a field and keep the value in a searched record, in
every reader alike, although a split command name still loses its pair to the scrubber.
`my-curl`, `curl-wrapper` and `curl-8.5` travel as a field beside those, with the pair still
scrubbed from the record, since a basename is the command and a longer name isn't. Bare,
with no marker, a plain White_Space password past four plain words still keeps its value,
and a bare `user:FAKE-…` standing alone in a search does too, the way any bare token in free
text does; an escaped named credential in free text stays in the searched audit beside them,
in its stringified spellings as readily as the bare one. `curl -u user: please check the
deployment today` refuses, because the following word is the password unless it's the
command's own next piece, and spacing answering as a space does is the whole design. Two
prices an earlier version of this guide got wrong are worth stating correctly. `curl
--ciphers ECDHE-RSA-AES128-GCM-SHA256` runs as a field file, a body, an inline field and a
header, and it refuses in a field only with a URL behind it, which is the spelling that
costs somebody something; the header with the URL behind it still runs. The cert-manager
image refuses under `x:` and `image:` as readily as under `cert:`, and beside a token and a
`docker run` too, so `cert` as an owner isn't what takes it.

A sentence stays a sentence, and what's judged per assignment is narrower than
it was. Plain words in front of a plain value with plain words behind it are
notes, so `a token=example in prose` and `Token: the stored token has a shape`
run, as does a sentence that merely mentions a URL with userinfo (`note: see
https://u:…@h.example/ for it`), since no command stands on its line. A shaped or
quoted credential doesn't travel for standing in a sentence, though, which is a
wider refusal than the old line reader made and the price of reading a second
assignment at all: `a token=FAKE-SYNTH-123456 in prose`, a quoted string, a
scheme with material after it or a single value refuse in the places the reader
judges, which isn't a claim about a bare comment, an array with no key or a
value past a target's strict bound. That
bargain leaves stated limits worth finding here. An unquoted passphrase of plain
words on one line, `password: correct horse battery staple`, can't be told from
a sentence and travels, although the quoted spelling refuses and the same value
continuing on indented lines doesn't, because that's a YAML multiline value
rather than notes. A secret in a GraphQL comment, a body sentence, a
sentence-shaped XML comment, a plain word in a trailing comment or under a
status, a shaped XML `id=`, a plain value after an unlisted wrapper and a
bare comment with no key beside it travel in the same spirit, and a token
standing alone in an array or a top-level string travels too, since no key
names it. A lowercase scheme carrying a plain word, a Digest realm on its own
and a shaped word in a comment on a later line, after a named field ended the
wait, travel beside them.
An escaped stringified credential under a heading or inside a fence does too,
and it's narrower than it sounds. The plain object beside it refuses on an api
route — a plain `{"token":"FAKE-…"}` under a heading refuses at 64 as a field
file and raw `--input`, while it runs as an issue, because clean JSON under a
heading is prose there and a body, title, gist, workflow or recover route meets
the content guard alone. `"{\"token\": \"FAKE-…\"}"` under a heading or inside a
fence travels as a field file, as `--input` from a file and from stdin, inline
and inside a JSON body string, with the audit clean in each case, because
decoding escaped JSON standing in prose would be a wider reading than this
reader takes. Shipped tests pin that limit, and one set of shape and credential
joins, on the title, gist, workflow, recover and stdin routes as well as on api
data — thirteen routes in all, five api and eight prose, with the escaped limit
itself on the five api ones. The set is worth naming, because an earlier version
of this guide let a reader take the table wider than it is: the plain container
with a comment, the quoted Actions step, furniture, NDJSON, a mismatched
bracket, a comment comma and a shaped flow literal, and now a loose container's
label, a fenced `Log:` line and a closed block between fields running
everywhere, `[don't, 1e999, can't]` refusing at 65 everywhere, and the unfenced
`Log:` line and a shaped word behind a tight marker paying the api price while
prose carries them with the audit clean. The credential joins split there on
purpose, refusing where api data stands and travelling where prose does. That
round's newest number and shape neighbours — ranges and money, elisions in front
of a possessive, international and intranet hosts, the whole marker list in
front of a document, quoted and listed fences — answer through unit tests plus
probes that crossed the routes, so the table shouldn't be read as covering every
join this guide names, and the table gained none of them: what it gained in that
round was the previous round's neighbours, whatever a condensed copy of these
documents said at the time. 0.14.0's content joins stand in the table itself, and the exact cases are
worth naming rather than letting "content" do the work. Five shapes refuse at 65
on every one of the thirteen routes: a hex float (`[x, 0x1.8p9999]`), a nested
block comment in both markers (`(* (* c *) *) [1e999]` and `/* /* c */ */
[1e999]`), an emoji host (`[x, //😀.com, 1e999]`) and a Hangul blank, U+3164,
inside a loose container (`[x,<U+3164>1e999]`). Two ordinary neighbours run on
every route beside them, `[x, 0x1.8p1]` and `(* (* c *) *) [1]` — the table
doesn't carry a running `/* */` neighbour, an emoji sequence or a Hangul blank
in front of a container — and a second document behind a nested comment, `[1] (*
(*c*) *) [2]`, keeps the api 64 and the prose 65 apart. The thirteen are the
five api routes (input from a file and from stdin, a field file, an inline field
and a JSON body string) and the eight prose ones (a body file and body stdin, a
title, a gist file and gist stdin, workflow JSON and a workflow field, and
recover). The rest of that round didn't join it, and those shipped seats are
narrower than thirteen routes in a way worth stating rather than smoothing over.
Shipped cli tests carry those routes between them rather than each behaviour on each
route, and the seats are worth naming exactly. A target's query going whole and a query's
`+` meet only on a clone, which gets both a literal space and a `+`, a Digest query beside
the space; a homepage, an issue URL and `-R` get the space alone, a gist clone, a run URL,
an api endpoint, `search/issues` and a header carrying a link's query get the `+` alone,
and a search query's audit gets a spaced query. The atom test is narrower still: ten
shaped cases, both sides of an atom's punctuation and mixed-case base64 among them, run as
a field file, as an inline field and in a search query's audit, `--input` gets exactly one
of them, the comment spelling, a header gets two shaped cases beside a strict `jwt hs256
tokens` that refuses there, and the eighteen ordinary and scheme-prose neighbours run as a field file only, so no
running neighbour stands in `--input`, a header or a search audit, the header's strict
`jwt hs256` refusing rather than running there. A shipped unit test sweeps all 543 spacing spellings that aren't NUL behind a name in a
field file and the scrubber, behind a scheme in the scrubber, and in a target query in the
scrubber and the target reader; the same test's header cases are the named ones beside
that sweep rather than part of it. The unit tests beside the table carry different cases in different readers, too: the
number walk carries the nested blocks, hex floats, emoji hosts and Hangul blank, the shape
reader carries nested blocks in both markers, a hex float and astral spacing in a growing
prefix, and both wide decoders carry astral spacing, one nested block and one hex float,
with no emoji host or Hangul blank in the wide tests, while probes crossed the key shapes
over the routes. Probes, rather than the table, carry the cli route cross of astral spacing in wide text —
the wide unit test itself ships in both widths and both endiannesses, marked and unmarked,
over body and input sources — beside wide credential reading beyond containers and shape,
since wide prose carrying a plain `token:` still runs; the scrubbers' word splitting and
the atom shapes on title, gist, workflow and recover routes; a query's `+` seats beyond
the cli and unit seats just named; and the route crosses of an HTML leftover or stray
closer, a trigram host, an emoji sequence such as a ZWJ family or a flag, and the exact
`f64` maximum in hex, whose readers the unit tests price. That isn't a closing list
either, since the gist edit, release notes and editor named next and the other search
seats in the paragraph after them rest on probes too. A reader shouldn't take the new cli tables wider
than the routes and cases they name. A gist edit, a release's notes,
a secret or variable value, an alias's or extension's positional text and the
editor route aren't in that cli route table either, so those joins rest on
probes there; a gist edit refused at 65 for every case probed, clean containers
included, so it isn't a route those joins can be read on at all without
understanding what gh would do with the positional first.

The shipped seats are narrower than the probes, and they say so in their own comments. Unit
tests carry the authority tables, all 543 spacing spellings in the list, the empty-password
and username joins, a bare password's colon tails and punctuation words, commands glued to
separators, known schemes inside ordinary words, and every second-link spelling across six
fragment fronts in a target, a field file and a header, beside the `+` bargains, the
scrubber for every authority spelling, GraphQL and curl, and wide field-file tables for
base64, the segment bound and each canonical group beside its laundering neighbours. The
canonical joins stand in real sentences there rather than as atoms alone, since the atom
tables passed while `curl --output access.log.2024-01-15 https://e.com/a` refused. The cli
tests carry the seats that were missing: `repo clone`, a homepage and `search issues`
records for a finished link in front of a marked password, an endpoint, a field file and a
header for each second-link spelling, and the five-word bare price in the audit itself.
Number shapes ship in the seats the combined run can judge — exact bytes and typed seats in
the reader, bounds and future keys in config, `-0` and a private limit in the snapshot, an
audit line that doesn't vanish, and the whole status report as exact JSON and exact text —
while clean pairs stand through production readers where the caller stands, as the
charged-test paragraph says. Those wide tables still don't claim the routes they don't
carry. The other 543-spelling positions stay probe evidence in eight further seats the audit
swept, a searched audit for every atom or endpoint case does too, the two stale prices are
pinned at function level rather than as whole calls, and a shipped test can't turn another
crate's features on from inside one package, so the combined workspace run stands in the
verification list by name. Containers and XML don't take one clean pair beside that — `<x
token="Digest response=expired"/>` and a lone pair in JSON, GraphQL, an anchor or a plain
`token:` line refuse where five repetitions run — which is an old strictness bargain rather
than a join this round made, and clean pairs with an atom behind them in a query refuse
where the same pairs and atom run in a header. That isn't a closing list either, since the
search seats, gist edit, release notes and editor named around it rest on probes too.

The shipped seats grew where the review and the audits found them missing, and they still
say so in their own comments. Unit tables carry a list item's username in the spellings the
guard used to shelter, tight, spaced, tabbed and bracketed, empty and multi-colon items,
quoted keys and their stray-quote and unclosed neighbours, datetimes, clocks, addresses and
UUIDs in lists beside the shaped material that rides with them, a finished link behind the
item, plain items and ordinary items between the context and the password, a bare host, an
endpoint path and the item in front of its context, `?#=` context tight and percent-encoded,
zones in a list and in an authority, prose punctuation running, port lists through every
separator, the spaced second link beside the open-query continuation and the unspaced
prices, and the soname, experimental upload and bare base64 prices with their controls. The
cli tests carry the routes: `repo clone`, a homepage, a header and `search issues` for a
`user+tag` list item with no `@` and its kin, a field file for the tight spelling and for a
command's line, a header, a homepage and a search for the spaced bare second link, an
endpoint and a search for a finished link behind the item, plain items between, a bare host
and the item first, the endpoint record by name, and a field file for the soname, the
experimental upload, a bare base64 comment and a port with `,docs` behind it. The charged
authority shapes stand in the charged-test paragraphs rather than here, distant context included.
Those tables still don't claim the routes they don't carry. Extra routes, the full spacing
cross, inline and body and stdin spellings of the spaced shapes, a searched audit for every
atom or endpoint case and the timing rows themselves stay probe evidence, and that isn't a
closing list, since the search seats, gist edit, release notes and editor named around it
rest on probes too.

The shipped seats grew again where the review and the audits found them missing, and they
still say so in their own comments. Unit tables carry Java's zone in every seat that can
refuse, alone, behind a link, labelled, quoted, in JSON and XML, chained and closing a
sentence, the tzdb shapes and the grammar itself, historical offsets, no seconds, meridian
zones and a comma fraction, controls for an impossible date, an unclosed bracket and an
offset no zone has, and a multibyte character astride the 96-byte window in every alignment
in a field and an input alike. Beside those stand every ASCII percent escape, furniture
around every core that was context bare, `localhost` and the dots IDNA spells, continued
commands whichever command opened them with ordinary folds beside them, a header's own mark,
spaced and glued empty colons, a shaped host and an empty sign in a list in either order,
escapes inside the item for the colon, the sign and the separator, short escapes, mentions
and instants with no item beside them, pins in the seats people quote them in with a control
for every line the pin draws, a pin behind a zone or a second clock, a claimed item in front
of a pin keeping the record clean, and the standing prices whole. The cli tests carry the
routes: a clone, a homepage, a header, `--input`, a gist, the api endpoint, a field and a
search for spaced context and a dash-headed target, for an escaped or glued mark with a
bundled api flag and a clone's git flags among them, and for a pin beside an instant or an
item, the api command field and the search record included. The charged shapes and the
suffix differential stand in the charged-test paragraphs rather than here. Those tables
still don't claim the routes they don't carry. The full spacing and escape crosses, the
ordinary audit's standing over-refusals, a searched audit for every pin or zone case and the
timing rows themselves stay probe evidence, and that isn't a closing list, since the search
seats, gist edit, release notes and editor named around it rest on probes too.

The shipped seats for this round carry the cross itself rather than an example of it. One
unit test puts every escape context — percent colon, slash, space, letter and nested, a
short escape, `\u`, numeric and named entities, `&copy;`, fullwidth and small colons, and a
host, `localhost` and a dotted filename beside them — against every colon spelling, spaced
unnamed in both orders, glued, tight and behind the colon, with a name between the context
and the colon, the four-word line in both orders, an escaped sign, furniture and a separator
in the same table. Its prices stand beside them: a bare escaped colon in every spelling, a
name in front of its colon, five plain words, a plain word behind the colon, literal `a:b`,
`（docs）`, `hello，world`, `x\d` running where a lone `\d` refuses outside prose, an instant
behind an escaped colon, prose in a field beside `curl` and `curl%20`, and charged chains
with the context at the very end. Another carries the keys and the query: `assignees` and
dispatch payloads through an input, a field file, typed and raw fields, duplicate JSON keys
and a fenced body, the nested-token and `client_secret` controls, both bounds in either
order with fractions, offsets, a zone, escapes and pagination in a target, an embedded
reading, a header, an input and a field file, an impossible second bound, a glued shaped
tail, `&sha=abc123456`, the search range, and a labelled-datetime chain in the charged
table. The cli test takes a representative subset on the routes — clone, homepage, header,
gist, api, input file and stdin, and a searched record for the leak in its families, a
dash-headed context beside it, a command an escape glued together in a field file — and then
the realistic calls themselves, with what the fake held beside the exit code: posting
assignees and a dispatch payload to their own endpoints, `assignees[]=` and
`client_payload[ref]=` as fields, the two-bounds commits query plain and percent-encoded,
fenced assignees in a body, a field file, an input and a JSON string, the unmodelled flag
values running with clean records, and the nested-token and impossible-bound controls. Those
tables still don't claim the routes they don't carry, and the remaining over-refusals above
stay probe evidence at their stated seats rather than shipped cases.

Gh's own search commands never refuse a credential at all: the query travels,
and what the audit keeps is the separate question the bare-comment limit
answers. A named credential, a bearer spelling or a comment comma in `search
issues`, `search prs`, `extension search` and `skill search` runs scrubbed,
while a bare `# FAKE-…` in `search issues` and `search code`, and the value
alone in `search repos`, travel and stay in the searched audit in full, since
the scrubber can't tell a commit hash in a search from a token. An escaped named
credential in free text stays in the searched audit beside them:
`["{\"token\":\"FAKE-…\"}"] # note` refuses on an api route, while the same search
query keeps the value, and a literal `\u0074oken:` travels in a field file and
stays in the searched audit. Error labels stay too, as above. The SEARCH class
also covers `gh api` on `search/...`, and there the same named credential
refuses at 64 in the endpoint, in a `-f q=` field and in `--input`, as it does
in a GraphQL search variable; `search/issues` is a target, so the 1,024-byte
bound stays there. The bare comment on the REST route ran, and it came back
scrubbed, so the audit half of the claim is about the command route too. The
shipped tests carry a named set of these spellings in `search issues`, an api
search field (`api search/issues -f q=`) and a field file, and the set is worth
naming because an earlier version of this guide claimed it before any shipped
test named `ValueError:` or `TokenError:` at all. The table holds `KeyError:`,
`ValueError:` and `Error:` travelling and staying in the searched audit,
`TokenError:` and `AuthError:` travelling in the query scrubbed while they
refuse as data, an escaped named credential and a literal `\u0074oken:` staying
in the searched audit, a bare comment and the value alone, a named control that scrubs, with the fake holding the value wherever travel is the claim
for those shaped cases and neither api seat leaving it in a record. Two ordinary
tracebacks stand beside them more narrowly, an exit in the search and an exit plus a start
as a field file, without the api search seat or a check that the fake held their text. Named
keys and bearer spellings stood in the search cases before that table, which is
all the older sentence could honestly have said. The other search commands, an
api search endpoint or `--input`, a GraphQL search variable and the rest of the
api routes still answer through probes, so a route somebody
adds there won't be noticed by the suite.
So the honest claim isn't that
a token can't be sent as data in any spelling somebody can devise. It's that a
credential standing where api data stands — a field, a typed field file, an
`--input` body, a JSON key, a config line the reader knows, an XML element, a
GraphQL argument — refuses outside the named limits above, while prose stays prose
and carries whatever
somebody typed into it. Issue and pull-request body files aren't in that scope
at all: they still meet only the write content guard, so its size, base64 and
uninspectable-JSON checks apply and a token standing in an otherwise clean body
file isn't refused for being a token. Checking or revoking a
token and setting a webhook's secret still happen by hand, and an `--input` body or a
field file past 1 MiB refuses because nobody can prove it clean, a large binary upload
included. A file that can't be copied refuses at the snapshot beside them, since the
wrapper won't hand over data it didn't open.

Every `--input` is judged on the snapshot the guard and gh share, stdin included, and
raw `--input` text stays stricter than a field value on purpose, plainly, because the
file is the request itself rather than a place for prose. A paragraph mentioning
`token=example` refuses there, while the same sentence inside `{"body":"…"}` runs.
JSON that won't parse refuses on its bytes in either place, and percent escapes come
off before the raw reading, with nesting past the decoding bound refusing rather than
being read half-decoded. A header answers by its name beside that, so `X-Api-Key:` and
`X-GitHub-Token:` refuse with `Authorization`, `Cookie`, `Proxy-Authorization` and
`Host`, since gh lets a caller's header win over the environment. A benign name
doesn't excuse the value either: any named auth scheme in any whitespace the
one spacing definition knows, a tab, a zero-width space and a bidi embedding
included, and in encoded spacing too, since the scheme readers see the decoded
value (`Bearer%20…`, `%09`, `%0A`, `%0D`) — `Accept: Negotiate …`, NTLM and a
Digest read whole in any parameter order, `Digest realm="r", qop=auth,
response="…"` as readily as `username=` first, and a shaped descriptive pair
such as `qop=FAKE-…` among them — a named credential or userinfo under `Accept`
is still a second credential on the wire. A header doesn't carry a target's
1,024-byte bound either, so material far past that turn still refuses here. A
reference or a status under a benign name holds
nothing, while a nonempty `Authorization:` refuses by name even when it says
`failed`. An empty header carries nothing however it's named, though, so
`Authorization:`, `Host:` and an empty `X-HTTP-Method-Override:` run, in every
case spelling and with spacing, tabs or an `=` beside the override; a quoted
`""`, a comment or a method behind a space holds something and keeps refusing.
A real header also meets the strict scheme reader, so the lowercase prose a
field lets travel doesn't become prose here. An unrecognised
`gh api` flag refuses too, because it may take the endpoint as its value
and the target then can't be proved. What stands after `--` on a clone is
git's, and several of its flags undo the rest of this section, so gh-paced
reads them the way `git clone` reads them. `--config`/`-c` can rewrite the
remote with `url...insteadOf` or replace the credential helper, a
`--template` does both from its own config file before the fetch and runs
its hooks, `--upload-pack`/`-u` names the program git runs for the
transport, and `--bundle-uri` fetches from a URI of the caller's choosing,
in every spelling git's parse-options accepts, abbreviations and bundled
shorthands included. A word that isn't a flag value refuses beside them,
because git takes its first positional as the repository, and so does a
flag git doesn't document, since it may take the next word. Arbitrary git
config can't be judged by name, so those flags refuse and the config can go
on after the clone. An allowed flag's value still answers, though: a
URL-bearing `--reference` or origin is a target however it's spelled, another
host, plain http and an unknown transport included. Userinfo with something
under it bears a target even with no colon anywhere, so a bare
`secret@evil.example/o/r` on a clone flag reaches target judgement where it
wasn't URL-bearing enough to before; `foo@bar/baz` keeps its exemption, since
nothing there looks like a host with a repository under it. A branch, a filter,
a date or a local path answers only for a password or a named credential, which
catches `--server-option=token=…` without touching `--filter=blob:none` or
`--branch -cfoo`, and a proper clone branch behind `-- --branch` carrying a
named credential refuses. `--depth=1` runs as it stands, and no git flag value
reaches the audit record. A flag value on a command nobody modelled as a target isn't judged that way, though, and
that's the scope rather than a reading nobody widened: a target command's parser already
answers for the flag values it consumed, as the joins above say, while `pr create --head
token=FAKE-…` and a `--label` spelling travel with the fake holding the value and the audit
clean, and `issue list --author`, `release download --dir` and `run list --branch` run with
clean records beside them. A homepage,
a TUF root, an OIDC issuer and a certificate
identity are external by design, so their host isn't judged. The first three get
the target reading all the same, because the place already says a URL
belongs there: the shaped reading they had missed a token standing where the user
name belongs, `https://secret@host/x`, since no password colon stands before the
`@`. `--cert-identity` and `--cert-identity-regex` get their own
credential-only readings, captured wherever they stand, and neither is a host
judgment in disguise — the identity a caller expects may name any host. The
full target reading refused an email identity, because a bare `something@host`
is userinfo in a homepage and an email subject alternative name here, so only a
bare email shape (one `@`, an ordinary local part, a domain of labels, a single
label or trailing dot included) is exempt from the userinfo question, and it
still answers for a named credential parameter. `user@example.com` runs again.
That exemption has a hard edge worth naming: `FAKE-SYNTH-123456@intranet` has
exactly an email's shape and runs too, because nothing in the value can tell a
local part from a token. A path, a port, a second `@`, a colon, a query or an
escape takes the value out of the shape, and the target reading then refuses a
token-only authority, a password and a credential parameter alike, while a
workflow URI, a DNS name, an address and a SPIFFE or URN identity keep running.
That gh accepts an email SAN is inference from what the flag names, since nobody
here ran a real gh. The regex is a pattern for an identity rather than anything
gh fetches, so its `@` and wildcards aren't userinfo and a token-only authority
inside it runs for the same reason. A password or a named credential parameter
standing in the pattern still refuses, escaped spellings included, which is the
protection the flag beside it suggested and this one didn't have; the price is a
pattern with a colon before an `@` in one segment (`.*:.*@.*`), which ordinary
anchored email and workflow patterns don't have.
A bare value counts however the host after the `@` is spelled, too, since only a
place that already says a target belongs gets this reading: `--homepage
…@intranet` doesn't become a branch for having a single label and nothing under
it, although `foo@bar` in a name place is still a name. The homepage's documented
shorthand answers to its long name on `repo create` and `repo edit`, in every
spelling (`-h URL`, `-hURL`, `-h=URL`, and behind a bundled boolean). Mapping
only config's `-h` had left a password in that shorthand unjudged, although the
arity table already knew the letter took the homepage's value there. The letter
keeps its other meanings all the same, since it's help almost everywhere, config's
host, and an auth leaf's hostname in its exact parser.

A clone's environment can't replace the transport either, and the rule there
is deny-by-default rather than a list of dangerous names somebody has to
keep complete. Naming the known ones is what let `GIT_EXEC_PATH` replace
`git-remote-https` outright — more than `--upload-pack` was refused for
doing — while `GIT_PROXY_COMMAND` named a program for a `git://` fetch. So
every `GIT_*` variable is dropped, `SSH_ASKPASS` beside them, except this
exact allowlist: `GIT_INDEX_FILE`, `GIT_PREFIX`, `GIT_CEILING_DIRECTORIES`,
`GIT_DISCOVERY_ACROSS_FILESYSTEM`, `GIT_TERMINAL_PROMPT`, `GIT_AUTHOR_NAME`,
`GIT_AUTHOR_EMAIL`, `GIT_AUTHOR_DATE`, `GIT_COMMITTER_NAME`,
`GIT_COMMITTER_EMAIL` and `GIT_COMMITTER_DATE`. Those say which index git
uses, where it stood in a tree, how far discovery from the working directory
may walk, whether it may prompt, and who a commit is by. None of them names
a program, a configuration file, a repository or a remote, and the last of
those took a review to get right: `GIT_DIR` and `GIT_COMMON_DIR` stood on
the list first, looking like mere locations, while each one names a
repository whose own `.git/config` git then reads. A prepared directory
therefore smuggled a whole configuration into one call — a
`credential.helper`, a `core.sshCommand`, a `core.gitProxy` and a
`url.https://tenant.ghe.com/.insteadOf`, which local git read without
complaint — and `GIT_WORK_TREE` completed the arrangement. Clone itself
ignores `GIT_DIR`, so the route was every command where gh runs git inside a
repository, which is exactly where a retargeted config matters.
`GIT_SSL_CAINFO` and `GIT_SSL_CAPATH` went with them, because a
caller-chosen certificate authority beside a proxy the caller also sets is
a man in the middle with the wrapper's blessing, although a standing
configuration can still name a CA. Dropping git's spelling alone didn't close
that, though, since gh is the program holding the proved token and Go's
`crypto/x509` reads `SSL_CERT_FILE` and `SSL_CERT_DIR` on Unix. The certificate
class therefore answers by stack rather than by one name at a time: the whole
`SSL_`, `OPENSSL_`, `CURL_`, `GNUTLS_` and `X509_` prefixes go,
`SSLKEYLOGFILE` and the other keylog spellings, `GODEBUG`, and the named CA
variables the common stacks an extension might use read, anything ending in
`_CA_BUNDLE`, `_CA_CERTS`, `_CAINFO`, `_CAPATH`, `_CAFILE`, `_CACERT`,
`_CA_STORE`, `_TRUSTSTORE` or `_KEYSTORE` included. A prefix list wasn't the
whole class, though. `NPM_CONFIG_STRICT_SSL` turns verification off for npm
without standing under any of those prefixes, and `PGSSLMODE` glues the word
in, so `SSL` or `TLS` as a whole run, at either end of one, or glued to the word
it governs (`PGSSLMODE`, `SSLKEYLOGFILE`) goes wherever it stands. Letters merely
crossed by another word govern nothing, which is why `CROSSLINE_DIR` and
`CLASSLOAD_DIR` survive where an earlier contains-the-letters reading took them.
Weakening TLS counts beside choosing an authority, so `NETRC` and `WGETRC` go too,
since each chooses a credential file. A CA or trust store also answers by its
components, bare or owned, rather than by a suffix list alone: `CA_FILE`,
`MY_CA_FILE`, `CERT_FILE`, `TRUSTSTORE`, `FOO_TRUST_STORE`, `FOO_KEYSTORE`,
`KEYSTORE_PASSWORD`, `MY_CA_PEM`, `CA_PEM`, `CERT_PEM` and a trust anchor go,
in either number, so `CA_BUNDLES`, `MY_CA_BUNDLES`, `TRUST_ANCHORS`,
`CA_CERTIFICATES`, `CA_PEMS` and `KEYSTORES` go with their singulars. The
glued compounds go by their halves in the same way, so `CABUNDLE`,
`CACERTS`, `CERTBUNDLE`, `TRUSTANCHOR` and `MYCAPEM` choose who the child
trusts however they're joined, in any case. `CA_STATE`, `EDUCATION` and `CERTAIN`, which
name no file, store or bundle, stay.

Code loading answers by family, for the same reason a prefix list wasn't enough.
Naming the startup switches one at a time dropped `PYTHONSTARTUP` while
`PYTHONPATH` — which preloads code into non-interactive Python more reliably than
the startup file does — rode through beside `PERL5LIB`, `RUBYLIB`, `NODE_PATH`,
`LUA_PATH`, `CLASSPATH`, `DOTNET_STARTUP_HOOKS`, `ZDOTDIR` and `GOFLAGS`. The whole
family of each named interpreter and build tool therefore goes, `PYTHON`, `PERL`,
`RUBY`, `NODE_`, `LUA_`, `PHP`, `DOTNET_`, `JAVA` and `JDK`, `CARGO_`, `RUSTC`,
`GEM_`, `BUNDLE_`, `JULIA_`, `DENO_`, `BUN_`, `NPM_CONFIG_`, `PIP_`, `UV_` and their
kin among them, with `RUSTUP_`, `NIX_`, `AWK`, `CRYSTAL_`, `GCONV_` and more of
the named homes and toolchains beside them, so a new variable in a known family
needs no entry of its own. Go can't be a bare two-letter prefix, or `GOLD` and
`GORILLA` would go with `GOPROXY`, so its family is `GO_`, a digit, `CGO`, or one
of the words Go builds its variables from: `GOPROXY`, `GOROOT`, `GOPATH`,
`GOMODCACHE`, `GOCACHE`, `GOENV`, `GOTOOLCHAIN`, `GONOSUMDB`, `GO_PRIVATE`,
`CGO_ENABLED`, `GOAUTH`, `GOTELEMETRY`, `GOAMD64`, `GOTRACEBACK` and
`GOMEMLIMIT` go, and a new `GOMOD…` needs no entry, while `GOLD`, `GORILLA`
and `GOAL` stay. A Go variable built from a stem nobody has used yet would
still stay, though, and that's the honest limit rather than a claim about
every stack.
A code path answers by what stands before `PATH`, failing closed when nobody can
say. A listed-owner shape only ever covered the stacks somebody remembered, so
`AWKPATH`, `AWKLIBPATH`, `NIX_PATH`, `CRYSTAL_PATH`, `GCONV_PATH`, `GTK_PATH`,
`FPATH`, `C_PATH` and an unlisted `FOO_PATH` or `ACME_FROB_PATH` go with
`CLASSPATH` now, in either number, so `FOO_PATHS`, `MODULE_PATHS` and
`PLUGIN_PATHS` load the same code their singulars do.
Hooks, code directories and trust stores answer in either number beside them,
glued as readily as separated and in any case — `FOO_HOOK` and `FOO_HOOKS`,
`FOO_LIB`, `FOO_MODULES`, `PLUGINS_DIR`, `MODULES_DIR`, `HOOKS_DIR`, `LIBS_DIR`,
`EXTENSIONS_DIR`, `MODULES_HOME`, `PLUGINS_HOME`, `PLUGIN_CACHE_DIR` and
`PLUGINSDIR`, since a code owner anywhere in the name makes its directory a code
directory — with preload and startup shapes, `SHELL` and `COMSPEC`, and the
shell startup files. The owners aren't the nine words they were. Script, bin,
binary, code, runtime, compiler, package, vendor, dependency, interpreter,
executable, exec, command, handler, loader, gem, wheel, driver, provider,
backend, engine, kernel, notebook, tool, transpiler, linker, assembler,
anchor, app, program, software, service, install, venv, class, jar, function,
macro, key, secret and credential join them, in either number, as a directory
or a home, glued as readily as separated and indexed where a stack indexes one
(`GEMS_DIR2`, `TOOL_HOME2`), with `_SCRIPT(S)`, `_BIN(S)`, `_BINARIES`,
`_EXECUTABLES`, `_TOOLS`, `_CODE` and `_GEMS` suffixes and bare `TOOLS`, `GEMS`
and `CODE` beside them, so `SCRIPTS_DIR`, `BIN_DIR`, `RUNTIME_DIR`,
`VENDOR_DIR`, `CODE_DIR`, `COMPILER_DIR`, `PACKAGE_DIR`, `FOO_SCRIPTS`,
`ANCHOR_DIR`, `APPS_DIR`, `PROGRAMS_DIR`, `SOFTWARE_DIR`, `SERVICES_DIR`,
`INSTALL_DIR`, `VENV_DIR`, `CLASSES_DIR`, `JARS_DIR`, `FUNCTIONS_DIR`,
`MACROS_DIR`, `KEYS_DIR`, `SECRETS_DIR` and `CREDENTIALS_DIR` go where every
plural from an earlier round already did. The short words answer whole or not at
all, so a short glued `ACMEBIN_DIR` and its kin stay, and transcripts and
manuscripts aren't scripts. A home on
its own isn't a code directory, though: `FOO_HOME`, `PROJECT_HOME`, `DATA_DIR`
and `CACHE_DIR` stay, since nothing in the name says code loads from there, and
`SOURCE_DIR`, `BUILD_DIR` and `TARGET_DIR` stay beside them, because choosing
where a checkout sits doesn't choose what code runs. Data, cache, config and
docs directories, `CA_STATE`, `EDUCATION`, `GOLD`, `GH_PATH`, `CI` and
`LOG_LEVEL` reached the child in the false sweep too, with only the
already-priced cases dropping.
The last component says what the path holds,
so the paths
that load nothing are spelled out instead: `PATH`, `MANPATH`, `DATA_PATH`,
`DATA_PATHS`, `MY_OUTPUT_PATH`, `MY_OUTPUT_PATHS`, `TEST_DATA_PATH`,
`CONFIG_PATH` and `REPORT_PATH` stay, as their listed kin do. The stated
price is that a caller who exports an unlisted `FOO_PATH` for an extension
doesn't get it through.
`GH_PATH` is deliberately kept despite the shape, in any case, because it's how
an extension calls back through the wrapper gh-team pinned there; dropping it
would send the callback to a bare gh. What's covered is therefore the named
families plus those shapes — a stack whose variables use none of them, and a Go
word nobody has used, aren't covered by a sentence claiming every stack is. The whole
dynamic-loader family goes with them — `LD_` and `DYLD_` entire — since `LD_PRELOAD`
preloads code into gh itself rather than into some stack beside it. That's a real
cost worth naming rather than smoothing over. A caller who exports `LD_LIBRARY_PATH`
or `PYTHONPATH` so an extension finds its code, or names a TLS version their stack
should use, doesn't get any of it through the pacer, and an interpreter variable that
chooses nothing dangerous, such as `PYTHONIOENCODING`, goes with its family. A standing
configuration can still say all of it.

GitHub token aliases answer by meaning rather than by position. A prefix reading let
`GHCR_TOKEN` and `MY_GITHUB_PAT` through, and the reading that replaced it still checked
glued spellings from the front of a component, so `ACTIONSTOKEN`, `MY_GHTOKEN`,
`XGITHUB_TOKEN`, `githubtoken` and `ghtoken` kept riding beside a dropped
`GITHUBTOKEN`. A name carrying a GitHub word anywhere in any run, in any case — `GH`,
`GITHUB`, `GHE`, `GHCR` or `ACTIONS` — and also naming a credential under the key
grammar above goes now, so `GH_KEY`, `GITHUB_RSA_KEY`, `ACTIONS_RECOVERY_CODE`,
`GITHUB_SID` and `GH_SID` need no spellings of their own. Carrying the letters is
enough on the GitHub side, which means `RIGHT_TOKEN` and `GHOST_TOKEN` go too; a
child losing a variable gh never reads costs less than a glued alias arriving.
`GHOST` on its own names nothing and stays, as `FAKE_GH_SIGSTATUS` and `GH_SIGMASK` do, as
`GITHUB_ACTIONS` and `ACTIONS_CACHE_URL` do, while `ACTIONS_ID_TOKEN_REQUEST_TOKEN`
goes, which a workflow that meant to mint an OIDC token through a paced child will
notice. The rule still stops
short of a generic `*_TOKEN` sweep on purpose, because that would take
`SSH_AUTH_SOCK` and the session bus the keyring needs, and another service's
token is that service's business, not a second GitHub login. `GH_DEBUG` goes for
the reason the git traces do, since it logs the request and its headers, and
`GH_BROWSER`, `BROWSER`, `GH_PAGER`, `PAGER`, `LESSOPEN`, `LESSCLOSE` and
`SUDO_ASKPASS` name a program gh or its pager would run for one call, so gh
keeps its own defaults through the pacer and a caller who wants a particular
pager doesn't get one. The editor stays, because the editor guard already
captures it. An empty `GH_NO_UPDATE_NOTIFIER` counts as unset beside them,
rather than turning a notifier back on for a local call. The proxies themselves
stay, and they're a named limit rather than part of this class. The rule covers
every spawn gh-paced makes, local calls, the identity proof, the drainer and
the editor included, because a proof running under a caller's environment
wouldn't be the local read it claims to be. The drainer sees the settled
account and host rather than the ambient copies, and the editor loses the
proved token altogether, since it needs no GitHub credential to edit a file.

It costs something real, and you should know before you go looking.
Repository discovery now comes from the working directory alone, so a hook
that exports `GIT_DIR`, and work in a bare repository or a separate git
directory named only that way, won't find its repository through the pacer;
run those from the working tree, or by hand. The traces are gone with the
rest, too, so debugging a clone through gh-paced won't trace, however you
set `GIT_TRACE` or `GIT_CURL_VERBOSE`. Run that clone by hand when you need
the trace.

What the allowlist doesn't do is choose your standing configuration for you.
`HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `GH_CONFIG_DIR` still point git
and gh at a configuration, and a `url...insteadOf`, a credential helper or an
`api_host` standing there is the configuration you chose. `GH_CONFIG_DIR` is
the sharp one, because it chooses gh's configuration, aliases included, for one
call. It stays all the same, since gh-paced reads that same configuration to
resolve the call and dropping it from the child alone would judge one config
and run another; ignoring it everywhere was the other coherent choice, and the
guide names it as a limit instead. The claim narrows to that, plainly: the
named families, shapes and git variables above don't reach the child, which
isn't a promise that no variable anybody invents could matter to some stack,
and `GH_CONFIG_DIR`, `HOME`
and the XDG directories are all per-invocation variables too, so a caller who
points any of them elsewhere for one call has chosen that call's
configuration, and it's theirs to answer for. `SSH_AUTH_SOCK` stays beside it, because dropping it breaks SSH
clones outright, which leaves an SSH clone authenticating through a key rather
than the proved token. `PATH` and the proxy variables are limits of the same kind.
Gh-paced runs the real gh by absolute path and never searches `PATH` for it,
but gh and git find their own helpers there, and a proxy you set is a proxy
your authenticated requests go through.

`auth status` and `auth token` are pinned instead, by an exact parser for
their flags rather than a scan, so a hostname standing where a template
belongs can't satisfy the pin. The status gains `--active` beside the
configured host, and a line that turns it off refuses: the command has no
`--user`, and without `--active` gh tests each known account on the host,
which is an identity probe of logins nobody configured. The token gains the
configured host and account, matched exactly, since gh's store lookup is
exact. A flag gh-paced doesn't know for either command refuses, because it
may take a pin as its value. An empty or whitespace-only `--hostname` or
`--user` is stripped from the line before the pin is decided, in every
spelling, because counting it as absent while leaving it standing was the
bug: pflag keeps the last scalar, so `--user=acct --user=` arrived at gh
with no pin after the empty one, on nobody's confirmed reading of what an
empty user means. A bundled shorthand keeps its booleans when the value flag
inside it goes, so stripping doesn't quietly drop a flag you asked for. The
api and attestation lines get the matching treatment. An empty `--hostname`
there is stripped, and a same-host spelling is rewritten to the configured
host, which is why `--hostname GitHub.COM.:0443` runs on github.com while a
repository value spelled that way still meets gh's own family reading. A
`--hostname` on any other modelled command is judged without being rewritten,
so an empty one counts as absent while staying on the line, and the same host
spelled with a trailing dot or a default port may still receive the fake
placeholder and fail authentication, as the limitations say.

`auth login`, `logout`, `refresh`, `switch` and `setup-git` refuse outright,
and so does a `config get` or `config set` that reaches identity state.
Setup-git isn't a store read: it clears git's credential helper for a host
and writes the real gh in by absolute path, for every authenticated host
when none is named, so git would then take the active login unpaced. A
per-host `config set` can move the active login, overwrite a stored token,
replace a host's login table or retarget its authenticated requests, while
`config get oauth_token --host github.com` prints whichever login happens to
be active — not the configured one — and `refresh_token` answers the same
way. `git_protocol` is the only per-host key a wrapper touches, then, in
either direction; `config list`, to its credit, shows no token and stays
local. An agent with a shell can still edit hosts.yml directly, so none of
this is a sandbox; it keeps the paced route from printing the active login's
token, or from undoing the identity it just proved.

Local calls need no login, so `--version` still answers on a machine where
nothing is signed in, but they don't keep the caller's token variables.
Gh-paced drops all four for a local call exactly as `gh-team` does before it
hands a call over, so a direct call and a wrapped one mean the same thing
there instead of the direct route quietly answering from an ambient token. A
direct local call also gets the configured `GH_HOST`, as a wrapped one
already did, rather than whatever host stood ambient in the caller's
environment.
`auth token --no-refresh` is the local spelling of that command; without the
flag gh may refresh the token over the network, so gh-paced paces it as a
WRITE under the proved identity.

Usually an existing account wrapper script hands every call to gh-paced as its
last step. It doesn't select a credential any more — gh-paced does that, in one
place, for wrapper and direct calls alike:

```bash
#!/bin/bash
# gh-paced-wrapper/v1
# A gh wrapper: the identity comes from the environment, then gh-paced
# proves and paces it. Nothing here is hard-coded to one account or host.
set -euo pipefail
paced=/opt/tools/bin/gh-paced   # wherever you installed it, by absolute path
real_gh=/usr/bin/gh
# ASCII trimming and case folding only, here and below: [:space:] and
# ${host,,} follow the locale otherwise, while the resolvers trim ASCII.
trim() {
    local LC_ALL=C v="$1"
    v="${v#"${v%%[![:space:]]*}"}"; v="${v%"${v##*[![:space:]]}"}"
    printf '%s' "$v"
}
normalize_host() {  # the form gh-paced compares: lower case, no trailing
    local LC_ALL=C host name port digits   # dot, :443 dropped, another port kept
    host="$(trim "$1")"; host="${host,,}"
    # Only an empty port: x.example:8443: keeps its second colon.
    if [[ "$host" == *: && "${host%:}" != *:* ]]; then host="${host%:}"; fi
    if [[ "$host" == *:* ]]; then
        port="${host##*:}"; name="${host%:*}"
        if [[ "$port" =~ ^[0-9]+$ ]]; then
            name="${name%.}"; digits="$port"
            while [[ "$digits" == 0?* ]]; do digits="${digits#0}"; done
            if (( ${#digits} > 10 )) || { (( ${#digits} == 10 )) && [[ "$digits" > 4294967295 ]]; }; then
                printf '%s:%s' "$name" "$port"; return
            fi
            [ "$digits" = 443 ] && printf '%s' "$name" || printf '%s:%s' "$name" "$digits"
            return
        fi
    fi
    printf '%s' "${host%.}"
}
# A host has to be one before it's normalized, because normalization alone
# launders . and :443 into an empty host and github.com:443:443 into a
# spelling gh-paced accepts. The refusal doesn't echo the value.
valid_host() {
    local LC_ALL=C host name port digits
    host="$(trim "$1")"
    if [[ "$host" == *: && "${host%:}" != *:* ]]; then host="${host%:}"; fi
    name="$host"; port=""
    if [[ "$host" == *:* && "${host##*:}" =~ ^[0-9]+$ ]]; then
        name="${host%:*}"; port="${host##*:}"
    fi
    if [[ -n "$port" ]]; then
        digits="$port"
        while [[ "$digits" == 0?* ]]; do digits="${digits#0}"; done
        if (( ${#digits} > 5 )) || (( 10#$digits < 1 || 10#$digits > 65535 )); then return 1; fi
    fi
    name="${name%.}"
    (( ${#name} <= 253 )) && [[ "$name" =~ ^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?(\.[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?)*$ ]]
}
account="$(trim "${GH_PACED_ACCOUNT:-}")"
[ -n "$account" ] || { echo "gh: GH_PACED_ACCOUNT is not set" >&2; exit 78; }
host=""
for variable in GH_HOST GH_TEAM_HOST; do
    value="$(trim "${!variable:-}")"
    [ -z "$value" ] && continue
    valid_host "$value" || { echo "gh: $variable=<invalid host> isn't a hostname (a host name with an optional port, and no scheme, path, userinfo or empty name), so $account has no host to run on; an empty or laundered host isn't github.com" >&2; exit 78; }
    value="$(normalize_host "$value")"
    if [ -n "$host" ] && [ "$host" != "$value" ]; then
        echo "gh: GH_HOST and GH_TEAM_HOST name different hosts ($host and $value)" >&2
        exit 78
    fi
    host="$value"
done
host="${host:-github.com}"
# A relative name is one file to a -x test, which reads the working
# directory, and another to exec, which searches PATH.
[[ "$paced" == /* ]] || { echo "gh: the gh-paced path must be absolute, not $paced" >&2; exit 78; }
[[ "$real_gh" == /* ]] || { echo "gh: the real gh must be an absolute path, not $real_gh" >&2; exit 78; }
# BASH_SOURCE, not $0: `bash gh` through PATH leaves $0 as the bare name,
# which readlink would resolve against the working directory. Readlink
# comes from an absolute path or not at all, since an empty PATH entry
# would run the working directory's ./readlink and let it pin GH_PATH.
# A readlink that isn't there refuses, because export would mask an
# empty GH_PATH.
readlink=""
for candidate in /usr/bin/readlink /bin/readlink; do
    if [ -f "$candidate" ] && [ -x "$candidate" ]; then readlink="$candidate"; break; fi
done
if [ -z "$readlink" ] || ! self="$("$readlink" -f "${BASH_SOURCE[0]}" 2>/dev/null)" || [ -z "$self" ] || [ ! -f "$self" ]; then
    echo "gh: can't resolve this wrapper's own path with readlink -f; refusing, because GH_PATH has to pin the file that ran" >&2
    exit 78
fi
# Regular files, both of them: a directory passes -x, and the real gh
# wasn't checked at all.
if [ ! -f "$paced" ] || [ ! -x "$paced" ]; then echo "gh: $paced is missing; refusing to call GitHub unpaced" >&2; exit 127; fi
if [ ! -f "$real_gh" ] || [ ! -x "$real_gh" ]; then echo "gh: $real_gh is missing; refusing" >&2; exit 127; fi
# -ef compares device and inode, so a hardlink refuses as a symlink does.
if [ "$paced" -ef "$self" ] || [ "$real_gh" -ef "$self" ]; then
    echo "gh: gh-paced or the real gh resolves to this wrapper; refusing to recurse" >&2
    exit 78
fi
unset GH_TOKEN GITHUB_TOKEN GH_ENTERPRISE_TOKEN GITHUB_ENTERPRISE_TOKEN
export GH_PATH="$self"
export GH_PACED_ACCOUNT="$account" GH_HOST="$host" GH_TEAM_HOST="$host"
exec "$paced" --account "$account" --hostname "$host" --real-gh "$real_gh" -- "$@"
```

It reads the account and the host from the environment rather than naming
`--account octocat`, because a hard-coded identity couldn't honestly carry
the marker: the resolver would hand this script one configured account and
the script would run another. It pins `GH_PATH` to itself beside that, so
an extension calling back through the path gh hands it arrives here again
instead of reaching the real gh, and it doesn't dispatch on its own name,
since the resolver executes the canonical target. Both programs have to be
regular executable files, gh-paced and the real gh alike, because a directory
passes an execute test, and readlink comes from an absolute path or not at all.
The script doesn't judge the real gh beyond that, and it doesn't need to: it
hands the file to gh-paced with `--real-gh`, where the one judgment every
route meets refuses a hardlink to the pacer or a readable file that isn't a plausible ELF binary and might wrap it, shebang or not, with the crafted-ELF polyglot above standing as the hostile limit that heuristic can't stop.
Copy it whole, or use the shipped one below and skip the maintenance.

A ready-made account wrapper ships beside the crate as `rs/gh-paced/gh-team`.
Link it into a team's own tool directory under the name `gh`, put that
directory first on the agents' `PATH`, and name the account in the team's
environment (for example the file every agent's `BASH_ENV` points at):

```bash
ln -s "$CHECKOUT/rs/gh-paced/gh-team" "$TEAM/bin/gh"
export GH_PACED_ACCOUNT=octocat         # in the team env file
```

Each call then runs the real gh as that account, with gh's machine-wide active
account untouched, through gh-paced. The wrapper reads no credential itself:
it drops every ambient token variable, local calls included, and names the
account and host outright, so gh-paced's proof is the only one. A direct
gh-paced call gets that same proof and the same local-call environment, with
one difference the direct route can't close: `gh-team` pins `GH_PATH` to
itself, so an extension calling back through the path gh hands it — gh's
documented extension mechanism — arrives at the wrapper and is paced and
proved again. That rests on gh honouring a `GH_PATH` somebody already set
rather than overwriting it with its own path, which the committed tests
can't show, since they only check what a fake saw; nobody here has confirmed
it against a real gh. Gh-paced itself isn't a drop-in `gh`, since its arguments stand
after `--`, so it has nothing equivalent to pin. If you call gh-paced
directly and extensions matter to you, set `GH_PATH` to your wrapper in the
environment you call it from. An earlier wrapper
selected the token here while gh-paced trusted whatever the environment held,
and it put an Enterprise token in `GH_TOKEN`, the variable gh ignores for that
host. The wrapper finds the real gh in `$GH_PACED_REAL_GH`, `/usr/bin/gh` or
`/usr/local/bin/gh`, never on `PATH`, and both that path and `$GH_PACED` have to
be absolute, since a relative name is one file to a `-x` test and another to
`exec`'s `PATH` search. It refuses either program when it's the wrapper itself,
hardlink included, and it refuses rather than pinning an empty `GH_PATH` when
`readlink -f` can't resolve the file that ran (exit 78). Judging the real gh
against the pacer isn't the script's work, since `gh-team` execs gh-paced with
`--real-gh` and gh-paced makes that judgment once for every route; a configured
hardlink to the pacer, or a readable non-ELF file proving another account inside, therefore
refuses at 78 on this route too, where it ran before because the check lived
only in the tools' resolvers. It refuses `gh auth login`, `logout`, `refresh`, `switch` and `setup-git` (exit
64), as gh-paced now does for every route, aliases included. A named account
with no stored login refuses in gh-paced at exit 78 rather than falling back.
gh-paced is `$GH_PACED`, else this checkout's release build; when neither
exists the wrapper refuses rather than call GitHub unpaced (exit 127).
`GH_HOST` and `GH_TEAM_HOST` select another GitHub host under the one rule
above, and the wrapper refuses at exit 78 when either is invalid or they disagree, which matters
because direct `PATH` callers meet no resolver first. Set any proxy
variables in the team environment, not in the wrapper.

That wrapper is also the sanctioned route where networked commands run
through an allowlisted pane, a draft pull request included. Herdr-run's
default policy allowlists `git` and `gh`, and the `gh` it can safely mean is
this wrapper, linked under that name and first on the pane's `PATH` with
`GH_PACED_ACCOUNT` set in the team environment:

```bash
herdr-run run 'with-proxy gh pr create --draft --title t --body-file note.md'
```

Keeping the program named `gh` is what keeps the pane policy honest, since
herdr-run still sees `pr` as the subcommand and its denials for gh's alias,
extension and codespace commands still bite. Allowlisting `gh-paced` itself
wouldn't do the same work: its gh arguments stand after `--`, where a
subcommand policy can't see them, and `--real-gh` names the program it runs.
The allowlist is a human-only knob in any case, so an agent that finds the
pane's `gh` isn't the wrapper, or doesn't know that it is, stops and asks
whoever owns the host setup. A bare `gh`, an `auth status` probe to see who
it would act as, and a direct api call are all the thing this section exists
to prevent, not a way to check whether the route is set up.

Everything after `--` is passed to gh exactly as given, with five named
exceptions:

1. An ordinary alias arrives as its expansion, so gh never sees the alias name.
2. A shell alias moves the flags that stood before its name to after it. The
   alias is named right after its command path so gh finds exactly it, which
   is the only reason `issue -R o/r sh1 x` arrives as `issue sh1 -R o/r x`;
   every word is still there, in a different order.
3. A body file arrives as its private copy, the file the guard actually checked.
4. The auth pin. `auth status` gains `--active` and the configured
   `--hostname`, `auth token` gains the hostname and `--user`, whenever the
   line didn't name them, and an empty or whitespace-only `--hostname` or
   `--user` is stripped first, bundled shorthands keeping their booleans.
5. The hostname rewrite on `api` and `attestation`. An empty `--hostname`
   is stripped there too, and a same-host spelling is rewritten to the
   configured host before gh reads it. A `--hostname` on any other modelled
   command isn't rewritten, so that line really does arrive exactly.

That list is the whole of it. Stdin a write sends is replayed byte for byte,
a credential request likewise, and the editor guard works through the
environment rather than through your arguments.

When git's credential helper is `!gh auth git-credential` and that `gh`
resolves to the same wrapper, the helper goes through the pacer too. That
condition is the whole claim: a different helper, an SSH key, a stored token
or `$FLEET_REAL_GH` leaves networked git outside, as the inventory says.
Where the helper is the wrapper, `git fetch` and `git push` are paced as
GIT_CREDENTIAL calls. Such a call
never waits long, because git runs the helper while it may hold its caller's
locks: it is refused at once during a cooldown and waits at most
`GH_PACED_GIT_MAX_WAIT` (30 s) for its budget (see
[Waiting and refusing](#waiting-and-refusing)).

## What passes through unchanged

- **stdout** goes straight to the real gh's stdout, so pipes and `--json` output
  are untouched. The one exception is `gh api -i/--include`, whose stdout is
  copied through so its response headers can be read (see
  [pushback](#github-pushback-and-the-cooldown)).
- **stderr** is copied through while it is scanned for GitHub pushback (see
  below). When stderr is a terminal, gh sees a pseudo-terminal, so colours and
  prompts behave as before. A copied stream is scanned before it is passed on,
  and every byte gh-paced reads from gh reaches the consumer however slowly the
  consumer reads; gh feels the same back-pressure it would without gh-paced
  once 8 MiB is queued.
- **A consumer that goes away** (a closed pipe, as after `| head -n1` exits)
  is passed on to gh: gh's next write to that stream fails (EPIPE, and SIGPIPE
  by default; EIO through a pseudo-terminal) just as it would without
  gh-paced, so gh stops instead of writing on, and gh-paced reports gh's exit
  status or dies by gh's signal. Pushback already read from the stream still
  counts.
- **Output written after gh exits.** gh can leave a background process holding
  a copied stream open. After gh exits, gh-paced keeps reading until end of
  file, 2 s of silence, 5 s after the exit, or 64 MiB more, whichever comes
  first. The silence is counted from gh-paced's last read, so time it spends
  waiting for the state file's lock to record a cooldown counts too; before it
  stops at one of these limits it therefore reads, scans and delivers whatever
  can be read at once, up to 1 MiB, which is normally all that gh itself wrote
  before it exited. If the stream is still open then, gh-paced does not close it: it
  starts a copy of itself, `gh-paced --drain`, hands it the stream, and exits
  with gh's status at once. The drainer copies the rest of the stream to the
  same place until the last writer closes it or the consumer goes away, and
  keeps scanning stderr for pushback: a refusal there records the same
  cooldown and prints one `GH-PACED PUSHBACK` line. It holds no lock and no
  write slot. If gh-paced cannot find its own executable, or the drainer
  cannot start, the stream is closed instead, anything written to it later is
  lost, and gh-paced prints a warning saying so. See
  [Limitations](#limitations).
- **A signal after gh has exited** (INT, TERM, HUP or QUIT, sent to gh-paced
  or typed at its terminal, while gh-paced is still delivering gh's output)
  drops the output not yet delivered, nothing is handed to a drainer, and
  gh-paced dies by that signal promptly, even when the program reading its
  stdout or stderr has stopped reading. Pushback already read still counts.
  What gh wrote that gh-paced has not read yet is scanned for pushback but not
  delivered: whatever can be read at once, up to 1 MiB of each stream, at
  least what a pipe holds by default, so normally all that gh itself wrote
  before it exited.
  gh-paced waits for this normally well under a second, and at most
  `lock_wait_secs` plus 1 s, because a reader may first be waiting for the
  state file's lock. A header block on stdout that the signal cuts off counts
  as output cut short (see **Output cut short** below). Every
  message it prints after that (warnings, a PUSHBACK banner), however gh
  itself ended, is printed only if stderr accepts it within 2 s. A signal
  while gh is still running goes to gh instead, and one during the identity
  proof or a rate-limit refresh kills that child group before gh-paced dies
  by it (see the exit status
  below); if gh then exits while the reader is stalled, gh-paced goes on
  waiting for the reader, and a second signal ends it. A signal that arrives
  within a few milliseconds of gh's exit, before gh-paced has noticed the exit,
  has no effect; send it again. KILL ends gh-paced at once.
- **stdin** and the controlling terminal are inherited. A body arriving there
  is the exception: `--body-file -`, `--input -` and `-F body=@-`, typed or in
  the expansion of one of gh's aliases, are read first and then replayed to gh
  byte for byte, with one read serving `--input -` and `@-` on the same line.
  An api call's stdin is judged whatever class the call takes, so
  `api -X GET ... --input -` doesn't get the inherited stdin unread, whatever
  an earlier version of this guide said; the content guard's size and encoding
  checks still belong to writes alone.
- **The editor.** For a WRITE, gh-paced sets `GH_EDITOR` so that gh opens your
  editor through gh-paced's editor guard, which checks the saved text before gh
  uses it (see [Text written in gh's editor](#text-written-in-ghs-editor)). You
  edit in the same editor as before.
- **Body files** named by a write (`--body-file`, `-F field=@file`, `--input
  FILE`, gist files, and so on) are copied to a private snapshot before
  anything inspects them, and gh is given the copy. What the guard checked is
  therefore exactly what gh sends, even if the original changes during a long
  pacing sleep. See [State](#state-the-audit-log-and-status).
- **The exit status** is gh's own. If gh is killed by a signal, gh-paced dies by
  the same signal, without a core dump. INT, TERM, HUP and QUIT sent to gh-paced
  are forwarded to gh. A signal that was ignored when gh-paced started (for
  example HUP under `nohup`) stays ignored in gh.
- gh-paced sets `GH_NO_UPDATE_NOTIFIER=1` and `GH_NO_EXTENSION_UPDATE_NOTIFIER=1`
  unless the caller set them, because the update checks are unpaced API calls.

gh-paced's own exit statuses are listed under [Exit status](#exit-status).

## Request classes

Each call gets exactly one class. Each class except LOCAL has its own token
bucket and hourly window. `gh-paced classify -- <args>` prints the class, the
cost, and the reason for any command line, without running it. It shows the
refusals decided from the command line, the configuration and gh's aliases
(every command, when gh's `config.yml` cannot be read); a real run can still
refuse for the body, the budget or the wait, and it can also refuse a target
naming another host or a login the credential store doesn't hold, since
`classify` knows neither the configured identity nor the store.

| Class | Covers | Cost |
| --- | --- | --- |
| LOCAL | `help`, `--version`, `--help` after one of gh's own commands, `completion`, gh's own `config` and `alias` subcommands (`config get/set/list/clear-cache`, `alias list/set/delete/import`), the help topics (`environment`, `formatting`, `reference`, ...), `auth token --no-refresh`, `auth git-credential store/erase` with a clean request (their stdin is judged whole, so a password there refuses; a `config get` or `config set` that reaches identity state, and `auth setup-git`, refuse instead; see the identity section) | free, not audited |
| READ | `gh api` GET, HEAD or OPTIONS on an ordinary endpoint; a GraphQL GET or POST whose inspected query has no `mutation`; `pr view/list/status/checks/diff/checkout`; `issue view/list/status`, `issue artifact list/view/download`; `run view/list/download/watch` (a watch needs `GH_PACED_ALLOW_WATCH=1`, see below); `workflow view/list`; `repo view/list/clone/set-default/gitignore/license/read-file/read-dir`, `repo autolink list/view`, `repo deploy-key list` (gh has no deploy-key `view`); `discussion view/list`; `skill list/preview`; `release view/list/download/verify/verify-asset`; the `list` and `view` forms of `label`, `gist`, `secret`, `variable`, `cache`, `ssh-key`, `gpg-key`, `org`, `project`, `ruleset`, `codespace` (its `logs` and a bare `ports` listing included, while `ports forward` and `ports visibility` write), `extension`; `auth status`; `browse`; `credits` | 1 |
| READ | `gh status` (it makes several GraphQL and REST read requests, more as notifications grow) | 10, the default READ burst |
| SEARCH | `gh search ...`, `gh extension search`, `gh skill search`, and an api GET, HEAD or OPTIONS on `search` or `search/...` however the endpoint is spelled, an Enterprise `api/v3/search/...` and a full Enterprise URL included | 1 |
| WRITE | `gh api` with POST, PATCH, PUT, DELETE, TRACE, CONNECT or a method gh-paced doesn't know, a writing method on search included; `gh api` with no endpoint; `gh api` with any `-f`, `-F`, `--raw-field`, `--field` or `--input` and no explicit method (gh sends those as POST, so a GraphQL query still reads); GraphQL under any method but GET or POST (DELETE, TRACE, HEAD or OPTIONS carrying a query included), a mutation, an empty or missing query, or a request that cannot be inspected (stdin or a missing typed file under any name, `--input -`, a nested query name on any route, an unreadable real key or endpoint name, an unreadable body assignment in a segment with no ASCII letters or digits whose glued value says mutation, a query-shaped non-string in the variables, a valueless `query` mid-document in a URL); `repo deploy-key view` and anything else the tree doesn't name; `pr create/comment/edit/merge/close/reopen/review/ready`; `issue create/comment/edit/close/reopen/delete/transfer/lock`, `issue artifact create/edit/delete`; `label`, `release`, `gist`, `secret`, `variable` changes; `workflow run`; `run rerun/cancel`; `repo create/edit/delete/fork`; **every command gh-paced does not recognise** (shell aliases, including one beneath one of gh's groups such as `issue publish`, extensions, new gh subcommands; an ordinary alias takes the class of its expansion), and the commands that hand their arguments to another program (`extension exec`, `copilot`), even with `--help`, because an alias or extension may turn that argument into anything | 1 |
| GIT_CREDENTIAL | `gh auth git-credential get` and `gh auth git-credential -- get`, which git calls before each network operation | 1 |

A `gh api` line can name more than one method or endpoint, and no reading of
it gets to vouch for its neighbour. Gh-paced prices each method on each
endpoint on its own, with pagination already inside that reading's cost, and
the call then takes the tightest bucket among them — WRITE over SEARCH over
READ — beside the largest cost any reading could make. Those two maxima
matter separately, since picking one reading whole could hide a 10-token
search behind a 1-token write, while summing them would price one call gh
makes as several; the readings are alternatives for that call, not requests
known to all run. A benign GraphQL query beside a DELETE therefore stays a
WRITE in either order, and a search beside a query keeps its SEARCH bucket.
What `classify` and the records show is the winning reading, the first one
when several tie. `GET rate_limit` gets GitHub's free-on-the-primary-limit
reading only when it's the whole line, and it still costs a READ token here,
since secondary limits count it; beside another endpoint it won't downgrade
anything.

For a GraphQL call, the documents are collected from every candidate the line
carries, and one name reader judges them all. That reader is the point: the
endpoint used to fold `Query=` while the field beside it still wanted the exact
word, although gh moves fields into the URL for a read, so the same wire spelling
answered two ways depending on which half of the code read it. A name splits into
components on the punctuation that separates names (`. [ ] / \ @ : ; , | & ? # =`),
neighbouring pieces of a component may spell the word between them, and percent
escapes come off a field or input key first. `Query`, `QUERY`, `'query '`,
`'"query"'`, `--query`, `_query`, `(query)`, `a(query)`, `qu ery`, a control
character or quote inside the word, `a.query`, `a/query`, `a@query`, `a:query`,
`%71uery` and `queryé` therefore carry a document in a field, an input and an
endpoint alike, the benign spelling reading as a document in its own right.
Brackets anywhere around the word or another component behind it —
`nested[query]`, `query[x]`, `query.x`, `query/x`, `query.é` — is the nested
form nobody can inspect as one document, and a name with no letters or digits at
all is unreadable. A nested name writes whatever its value says on every route
tried — a body string with either assignment character, a real `-f` key, a JSON
key in the variables, a JSON key at the top of an input, and an endpoint behind
`;`, `?` or a colon — with the endpoint's exotic exceptions and a colon's
ordinary jobs stated below. An unreadable name splits by route, as the next
paragraph states, since `{"!!!":1}` in the variables staying data is a
deliberate price rather than a leftover. Merely mentioning `query.x` or
`nested[query]` in a body string isn't carrying one either.
Letters that say something else stay ordinary data at cost one: `myquery`,
`querystring`, `x-query`, `query-x`, `123query`, `qu/ery`, `QUéRY`, `café`, and a
persisted-query or document id, since nothing here has evidence GitHub honours
one. Collecting documents from fields and inputs alone priced
`api -X GET 'graphql?query=mutation{x}' -f 'query=query{x}'` as a read, because
the benign field was the only document anyone read.

Fields and inputs contribute more than their top-level query, and the prices are
deliberate. A typed `@file` is read under any document name, while a typed `@-` or
a missing or unreadable file writes as uninspectable under any name, not only
under `query`, because the classifier can't say the line carries no document in it
and gh would fail on the file anyway. A field under another name answers for a
document standing in its value, so `variables={"query":"mutation{y}"}` and
`x=query=mutation{y}` write the way the endpoint always charged for them. A body
string isn't a parameter list, though, and that's the route distinction an
earlier version of this guide missed while it promised ordinary data didn't
pay, and an assignment in one doesn't inherit the sentence in front of it as
its name. Valueless names inside a body string are skipped in every shape, at
any depth the input itself reaches and behind any separator its prose uses, while
free text before a
qualifier is ordinary data: `q=query.py is:issue`, `q=repo:o/r slow query` and
`q=the query is slow` read whichever field stands first, and a version
(`query 1.2.3 label:bug`), a bracket tag, a bracketed log time or IPv6
literal (`q=query [12:30] is:issue`, `q=query [::1] is:issue`, priced in full
below), an `@` mention, `filename:query.py`,
`is:issue query.py label:bug`, `Fix the query. status: open`, `fix query, then
ship`, `title=My query`, a variables array or a typed file holding `slow
query`, and a mention of `query.x is:issue` or `nested[query] is:issue` all
read beside them. Pagination doesn't change that answer. The filename search
paginated and slurped reads at cost 10 and runs at the default budgets with
ten read tokens really charged, where pricing it as a write used to refuse it
at 75 with nothing past auth and `rate_limit` reaching the server; the REST
spelling still costs one search token, and a pasted non-breaking space in the
filename search answers the same way, paginated at ten read tokens.
Assignments in a body string still price, because the assignment carries its
contiguous name, extended across whitespace only inside a name — inside the word
itself, in front of component punctuation, behind an opening bracket, or in
front of a closing one. The segment answers wherever the narrow key isn't
already nested, which is the guard a space before `]` used to slip: `x=query[ x
]=mutation{y}` paginated at the default budgets refuses at 75 as WRITE 10, with
nothing beyond auth and `rate_limit` reaching the fake, where it once ran at
read prices because the narrow key was `]` alone and nobody looked at the wide
segment. `query[x ]=`, `query [x ]=1`, `nested[query ]=`, `nested[ query ]=1`,
`query[ 0 ]=1` and `query[ ]=` write beside it in both assignment characters and
every position tried, tabs, newlines, CR, CRLF, VT, FF, DEL, `%00` and a
percent-escaped bracket spelling included, and the decisive cases ran through
`-f`, `-F`, variables JSON, a nested array, two stringified levels, typed text
and JSON files, `--input`, a deep `--input`, a JSON-escaped input, `--paginate`
and `--slurp`. A nested name wins over a narrow document one, so `nested[
query]=1` writes too, although the narrow key there says `query]` and used to
count as a document; a narrow document still vouches where its name isn't
nested, so `z={query:1}` keeps reading.

A bracketed log time and a bracketed IPv6 literal are ordinary data too,
although they weren't for one round: the name reader joins `query [12` for the
same reason it joins `query [x]`, so `q=query [12:30] is:issue` and
`q=query [::1] is:issue` priced as nested queries and pagination refused both
at 75, where `query 12:30 is:issue` and `query ::1 is:issue` read at ten. A colon
inside a bracket its own word opened hasn't reached the end of a bracketed name,
so it answers through the value glued to it instead, and a digit colon the name
reader joined (`query .12:30`) answers the same way. `[16:9]`, `[1:2:3]`,
`[2020-01-01T00:00:00Z]`, `[fe80::1ff:fe23:4567:890a]`, `[C:\x]`, `[perf:slow]`,
`[bug:123]` and `[src/main.rs:12]` read on every body route, paginated and
slurped at the default budgets included. The colon keeps its assignment, because
`:mutation{y}` needs one to exist, so `[12:mutation]`, `[::mutation]`,
`[perf: mutation]` and `.12:mutation` still write, while a mutation behind
whitespace is another search term and `query [12:30] a=mutation{y}` reads the
way `query 12:30 a=mutation{y}` always did. A bracket closed before the colon
names a nested component even where the component is digits, so `query [x]:1`,
`query [12]:1` and `query[ 12]:1` write on the routes where the colon assigns,
and a word that itself carries `query` (`query[12:30]` with no space,
`[src/query.py:12]`, `query/[x:1]`), a spaced bracket whose colon names a field
(`query[ is:issue`) and every `=` neighbour (`query [x]=1`, `query .12=1`)
didn't move. Neither did real keys or endpoints, where the text really is a name
or a parameter list, and an ordinary colon can't supply the query a request was
missing. A digit value stringified twice or more is the exception an earlier version of this
paragraph smoothed over, since three levels read for the same reason two do: digits that
end at a slash or a backslash are a port rather than an assignment, and the escaped quote
behind the `1` supplies that backslash, so `query [12]:1`, `query [x]:1` and `query[
12]:1` read at READ 1 stringified twice or more where the same strings write on the other
routes tried. That's
pre-existing, and it carries no mutation cheaply, since `query [12]:mutation{y}`
and `query [12]:x` write stringified the same way and `query [x]:1/mutation{y}`
read before the bracketed time changed anything. Admin fields and
the override check see exactly the parameters they saw before from the colon,
since only the charging changed there. They didn't see exactly the same
parameters from the round whole, though, because spacing moved in the same
commit and has moved again since: the Mongolian free variation selectors made
`hooks?name=x<U+180B>y` name a valueless `y` a restricted entry refuses, and the
blanks and fillers below separate parameters in exactly that way now. Two prices in that paragraph are worth naming rather than
discovering: `query[12:30]` with no space still writes, because a bracket glued
to `query` is a bracketed name, and `query ]12:30` and `query [a]/12:30` write
too, since a closing bracket in the word is what keeps `query [12]:1` nested.
`query [12:30]=1` reads now, because the colon resets the hard segment. The
shipped evidence is the family in classification plus a cli test that runs the
decisive pair whole at the default budgets; the 568-spelling mutation fuzz with
no read, the 2,230-string differential that changed 85 strings in this family
alone and the 218 route checks are probes.

A word with no letters or digits can't disconnect a name, so `query _=`, `query
-=`, `query (=`, `query[ x ]=`, `query _ .x=` and `qu - ery=` all carry the name
a real key would, and a closing bracket carries its opening one however many
words stand between them, which leaves `query[ a x]=1` and `nested[ a query]=1`
writing beside `query[ x]=1`. A qualifier behind a closed tag has no closing
bracket of its own, so `query [perf] is:issue` didn't move. A readable word
still disconnects it: `query a .x=1`, `query a [x]=1` and `query é .x=1` read
beside a benign query, as `query. x=1` and `query/ x=1` do, because a space
after the joining punctuation is a sentence or a path. The mutation spellings of
the last two write through the glued value. `x=query=mutation{y}`, `x=a qu
ery=mutation{y}`, `qu ery.x=1`, `query [x]=1`, `query .x=1`, `nested[qu ery]=1`,
percent and control spellings, nested `query.x=1` or `nested[query]=1`, and an
empty assignment there (`q=query=;mutation{y}`), which answers for a mutation
behind its separator without vouching on its own or sinking a benign query
beside it, therefore all write.

An assignment in a body string whose segment holds no ASCII letters or digits
at all answers through the value glued to it, so `!!!=mutation{y}`, a bare
`=mutation{y}`, `:mutation{y}`, `..:mutation{y}`, `é=mutation{y}` and a
fullwidth `ｑｕｅｒｙ=mutation{y}` write beside a benign query. The segment is the
boundary rather than the narrow key, because a readable word in it is a name
however little the key says: `a=1 !!!=mutation{y}`, `is:issue !!!=mutation{y}`,
`slow ..=mutation{y}`, `slow _=mutation{y}` and `count -=mutation` all read at
cost 1. `!!!=1`, `=1`, `_=1`, a divider of `=` signs and `count -= 1` stay data
beside them. An empty or unreadable real key — a field, a key at the
top of an input, or a name on the endpoint — stays uninspectable, while
`{"!!!":1}`, `{"":1}` and `{"é":1}` inside the variables stay data, since a
request's own keys are the ones whose meaning the wrapper has to know. An
earlier version of this guide called an empty real key uninspectable as an input
key at any depth, and an empty key in the variables read at cost 1 in the probe
that caught it. Three route disagreements remain, and each has a reason.
Punctuation hanging off the word (`query _`, `query -`, `query ..`, `query (`,
`query{`, `query<`) is a document in a field and in a body string, so `query
_=1` reads in both and its mutation writes, while an endpoint's unreadable
narrow key and a non-string JSON value (`{"query _":1}`) fail closed either way.
An unreadable name with nothing in its value (`!!!`, empty, `é`) writes as a
field key, at the top of an input and on an endpoint, and stays data in a body
string and in the variables. A brace inside the word still reads in a body
string and behind `;`, as below.

Whitespace here isn't ASCII whitespace. The Unicode White_Space property — 25
characters, U+0009–U+000D, U+0020, U+0085, U+00A0, U+1680, U+2000–U+200A,
U+2028, U+2029, U+202F, U+205F and U+3000, which is a non-breaking space, the
em, thin, ideographic, narrow non-breaking, ogham and medium mathematical
spaces, a next-line, and the line and paragraph separators — separates words
exactly as a space does, and so do the zero-width, bidi and blank characters
pasted text carries although Unicode won't call them whitespace, a byte-order
mark and a soft hyphen included. The reader names that kin outright rather than
sampling it: controls, every assigned format character (category Cf, the full
Egyptian format range U+13430–U+1343F included, where an earlier set stopped at
U+13438 although current Unicode runs the range further), the other assigned
default-ignorables, variation selectors in both planes, and the characters
Unicode names as blanks, fillers or spaces outside those classes. Spelled out,
that's a combining grapheme joiner, Arabic format characters and an Arabic
letter mark, Hangul and Khmer blanks, the Mongolian vowel separator and the free
variation selectors around it (U+180B–U+180F), U+200B–U+200F, the bidi
embeddings and isolates, a word joiner and the invisible operators, a braille
blank, the Hangul fillers, an ideographic half fill space, SignWriting location
spaces, the Devanagari, Manichaean, Newa, Dives Akuru, Bhaiksuki, Kawi and
Khitan fillers, U+FEFF, interlinear annotation characters, and the Egyptian
blanks and mirror modifier beside the shorthand, musical and tag format ranges.
Lost signs, damaged modifiers, viramas and phonetic combining marks, visible
word separators and blank symbols don't stand in it, and neither do unassigned
points however a default-ignorable range is spelled, so U+2065, U+2422 and
U+13443 stay outside. The principle is that a character which renders as
nothing, or which copied text inserts between words, separates words here, and
the spacing test runs before the alphanumeric one because a halfwidth Hangul
filler, U+3164 and the Egyptian blanks are alphanumeric in Unicode. That set —
544 code points in the union, 460 named outright beside 65 controls and the 19
White_Space points that aren't controls, with a shipped test pinning the count
where the definition lives —
isn't pricing's alone. One spacing definition serves the classifier, the
credential readers, both scrubbers, the loose reader and the wide decoders, so
a scheme separated from its value by a zero-width space, a bidi embedding or a
Hangul blank refuses where a space would and doesn't stay in the audit either,
and `token<U+202A>: …` answers as `token: …` does. It wasn't always one definition, and one definition wasn't the whole fix either.
The scrubber knew White_Space alone for a round, which let six invisible
characters put a value the call refused into the log; the predicate then became
one while the scrubbers went on splitting text into words on White_Space, which
let a literal space in a target query and a zero-width space behind a name do
the same work. The word splitting asks the shared predicate now, a target's
query or fragment goes whole, and a shipped unit test sweeps all 543 spellings that aren't NUL behind a name, a scheme and a target query. The header's
scheme readers see the decoded value the named scans see beside that, so
`Bearer%20…`, `%09`, `%0A` and `%0D` refuse where a literal newline always did.
Controls are the one deliberate exception in the shape reader, whose spacing
leaves them out so unmarked wide prose doesn't read as a document; `\x01[1e999]`
travelling is the price, stated where shapes are. Every unicode space tried
reads at cost 1 in
`query.py is:issue`, `Fix the query. status: open` and `query is:issue
mutation`, and at cost 10 paginated, while the hostile direction kept every join
for each one. A letter or a digit in any alphabet stays itself, and every other
non-ASCII mark reads as soft punctuation (a quote), so `query` and `x` with an
em dash or an emoji between them carry a document the way `query!x` does. The
marks meet the reader after percent escapes come off in the superset scan and
the standard endpoint reading, and inside the key reader, so a pasted space, a
percent-escaped one at any depth, a JSON `\u00a0` escape, a field name and an
input key all answer alike. Compatibility and lookalike spellings aren't folded:
a fullwidth dot is soft punctuation, which means `query．x=mutation{y}` writes
and `query．x=1` reads, a fullwidth `＝` or `：` isn't an assignment at all,
`ｑｕｅｒｙ.x=1` reads although `ｑｕｅｒｙ=mutation{y}` writes as an assignment nobody
can name, and a Cyrillic letter in the word says something else.

An opening bracket joins unconditionally where it ends the word in front of the
assignment, or stands alone there, so the malformed `query[ is:issue` and `query
[ is:issue` write where `query[0] is:issue`, `query[] is:issue`, `query[ key]
is:issue`, `query[perf is:issue` and `query[ a is:issue` read. A bracket that
hasn't closed is still a bracketed name, and loosening it would let `nested[
query:1` read beside it; text behind the bracket in the same word, or another
word between it and the qualifier, leaves the qualifier its own name. Where the
word stands before an unrelated assignment, the glued value answers only for the
first such assignment in the same hard segment. `slow query a=mutation`,
`query.py timeout=mutation`, `query. x=mutation{y}` and `query. x=;mutation`
write, while `query is:issue a=mutation{y}`, `query.py is:issue
timeout=mutation{y}`, `query, a=mutation{y}` and its `;`, `&`, `|`, `?` and `#`
spellings, `query 12:30 a=mutation{y}`, `query T00:00 a=mutation{y}`, `query
https://example.com a=mutation{y}`, `query. x=; mutation{y}` and `query a=1
mutation{y}` all read, because an intervening qualifier, a hard separator or
whitespace in front of the mutation is a real boundary. A time doesn't reopen
that, since the colon's own glued value is `30` and the `a=` behind it stands in
another hard segment. `query is:issue mutation` reads because the mutation is
another search term, `query is:issue,mutation` writes again for want of a word
boundary, `q=query: mutation mentioned` writes through its narrow key, and
`query.py:12` still writes, since a nested assignment spelled outright carries
the nested name itself, where `query:12` and `query:1` don't, because a document
name with `12` where its value belongs isn't nested. On an endpoint the wide
segment is still the name, so the same search text there writes.

Every `--input FILE` has to be a JSON object with a document at the top of it —
a duplicate key's first copy counted, since it can hold the mutation the last
one hides — and a query-shaped key at any depth contributes too.
`{"query":"mutation{y}"}` in the variables therefore writes, `{"query":123}`, an
empty one, `{"query":null}` and a `query[x]` key however deep write as
uninspectable, and stringified JSON counts the same way, although nobody here
has confirmed that GitHub reads a document out of the variables. An unreadable
or empty name at the top of an input (`{"é":1}`, `{"":1}`, `{"!!!":1}`) writes
as well, while those three inside the variables stay data and `{"café":1}` and
`{"123":1}` read. A 200-deep clean input still writes for depth beside those,
since nobody inspected what the parser couldn't reach.
What doesn't pay is ordinary data in the
sense just stated: valueless words and free text before an unrelated qualifier in
a body string, not assignments standing
in one and not a valueless name on an endpoint, which really is a parameter
list. The raw
`--input` text isn't a document of its own any more: the duplicate-aware parser
decodes every key and string, so reading the bytes beside it only charged for the
word `mutation` in ordinary variables when it was spelled plainly and missed it
when it was escaped. `{"s":"mutation"}` now reads however the word is escaped, a
persisted-query extension and an `operationName` of `mutation` in an input read
beside it, and so do `subscription{x}` and `MUTATION{x}`, since the word the reader
looks for is the exact lower-case operation word.

An endpoint gets two readings, because the two jobs need different ones and neither
reading may replace the other. The standard reading splits the raw text before
anything decodes: the part behind each `?` or `#` cuts on `&` alone, and each key
and value then decodes on its own, with the part behind a `?` running to the end
rather than stopping at a `#`. That's the reading a document needs, since commas
are insignificant in GraphQL and a `%26`, `%3F`, `%23`, `%3B` or `%2C` inside a
string was never a separator; decoding first and splitting after truncated
`query=query+Q{x},mutation+M{y}` at the comma and dropped the mutation as a key
with no `=`, and a semicolon inside a string did the same work. The decoded
superset reading stands beside it for what the standard one can't see. It decodes
the whole endpoint to a fixed point and then reads every assignment anywhere in
it, with the name read back over the key bytes behind each `=`, rather than
anchoring on a `?` or a `#`. Anchoring returned nothing without a query mark, while
the canonical segments beside it already read `hooks;private=true` as `hooks` and
`graphql%3B...` as `graphql`, so the two halves contradicted each other rather than
merely trusting GitHub. A valued parameter really does answer at any `=`, spacing,
quoting, control characters and trailing punctuation in front of it included
(`private%20=`, `query%0B=`, `query%1F=`, `query%7F=`, `(query)=`), and a `=` with
no name at all stands as an empty one rather than vanishing, because `hooks;=x` and
`graphql;!!!=x` send something nobody can name. A colon assigns unless it's
doing a colon's ordinary job, rather than only where the narrow key looks like a
name, since `query[ x ]:mutation{y}`, `query ..:…`, `!!!:…` and a bare
`:mutation{y}` weren't assignments anyone read, and `hooks;private:true`,
`graphql;query:mutation{x}` and `user?_method:DELETE` used to disappear from a
reading that knew only `=`. A known scheme, `//` or two backslashes behind the colon and digits that end at a slash or a
backslash still don't assign, bracketed name included: `query[x]://mutation{y}`
and `query[ x ]://mutation{y}` read, `query[x]:8443/x` and
`query.py:8443/x` read where `query.py:12` writes, and a known scheme keeps
its colon even half-spelled, so `query https:mutation` reads. That sentence is
about the endpoint, and it isn't the whole answer: a body string charges a colon
inside a bracket its own word opened, and a digit colon the name reader joined,
through the value glued to it, as the bracketed-time paragraph above states,
while the colon keeps its assignment in both places. An empty name
right behind another assignment character isn't read again either, for a colon
exactly as for `=`, which leaves `a::mutation` and `x:=mutation` reading where
`::mutation` writes. Whether the parameter names an admin field is a separate
question, and digits, an empty name and an opening bracket don't, which keeps
`12:30`, `2020-01-01T00:00:00Z`, `hooks;:x` and `https://[::1]/repos/o/r/hooks`
ordinary as fields while `hooks;private[ x ]:1` refuses beside its `=` spelling
and `graphql;:x` writes beside `graphql;=x`. No convention anyone here knows
assigns with a colon, which makes it hygiene rather than a claim about GitHub,
and the admin section states what it charges. A matrix suffix, a comma, a pipe,
a slash, a `.json;`, `%00`, `%20` and a double-escaped `%2526query=...` are
therefore one question rather than a list of spellings, and
`graphql;query=mutation{x}` beside a benign field writes. Unicode spacing
charges for its reach here in the same way an escaped space always did, so a
non-breaking space in an endpoint value separates parameters:
`hooks?name=x<NBSP>y` names a valueless `y` a restricted entry refuses, where
`hooks;private<NBSP>=1` and the emoji spelling beside it now name `private`
outright. That's the superset charging for its reach, and it's the same answer
`%20` gives.
A valueless name doesn't answer behind just anything, and the set is worth stating
because it isn't the valued rule. The separators themselves are `? # & ; , |` and
spacing in the unicode sense above or control characters; a valueless name may also hang off a segment
behind `@ ! $ ~ ^ * % ( <` (`hooks@private`, `hooks!private`, `hooks(private)`),
and the closing marks can end one. A slash or a dot can't introduce one, since
every path segment would name a field then, a brace or a parenthesis behind a name
is a document's own furniture, and a name with more text behind its space doesn't
count, because `,query R{y}` inside a document is a second operation rather than an
empty parameter. An assignment behind the trailing punctuation means the valued
scan already has the name, colon assignments included, so `(query)=x` doesn't also
stand as an empty query beside its own document.
The endpoint also carries a wide key beside the narrow one, since the narrow key
alone stops at the space in `graphql;qu ery=mutation{x}`. That wide reading is
careful in two places, and both keep ordinary calls reading at cost one: a brace
ends the name, so `query{x@include(if:true)}` isn't a nested query, and a valueless
segment has to end in the word before it counts. Charging for a wide name isn't
vouching for one, which is the correction that brace needed. A wide segment
supplies a query only when it ends in the word, as `qu ery=` and `a.qu ery=` do,
so a brace no longer invents a document where no query key stands:
`graphql;z=query{a(b:1)}`, `-f 'x=query{mutation a(b:1)}'` alone,
`z=query x=1`, `z=slow query a=1`, a snippet after a closed selection set and
the same shapes behind an `=` as well as a colon all write for want of a query,
which is what the table above says an empty or missing query does. One that
doesn't end in the word still contributes its tail, so a mutation behind the
assignment isn't lost; it just can't be the query a request was missing. That
prices a benign exotic name as a write, and the price is worth stating in both
directions: benign `graphql;query{x}=query{y}` and `graphql;query x=query{y}`
write where their field spellings read, because a field's name is a real key
rather than a segment. A narrow query assignment in the text does vouch
(`z={query:1}`, `z=query{a qu ery=1}`), a mutation in front of a snippet's colon
reads as data beside a benign query (`x=query{mutation a(b:1)}`) while one
behind it writes (`x=query{a(b:mutation)}`), and `z=query.x{a:b}` writes either
way. Two exotic spellings still don't agree with the field beside them, and they're
the price of not breaking canonical documents rather than a promise of agreement
everywhere. `graphql;qu{ery}=mutation` reads while the field writes, because a
brace ends the wide name, and a valueless `graphql;query x;` reads because the
segment doesn't end in the word. A brace inside the word isn't the only brace
spelling that reads, either: `x=qu{ery}=mutation{y}` in a body string reads
beside `graphql;qu{ery}=mutation{y}`, where the real `-f qu{ery}=` key writes.
None of those looks like a request a front end would honour. An override split
by a space, `_me thod=DELETE`, still runs in a field and on the endpoint alike;
the identity reader owns that name, and at least the two routes agree there. The
endpoint didn't loosen with the body string beside it: the same search text
there writes, valueless and nested names write, an unreadable endpoint name
writes, and REST search stayed one search token and ten paginated.

A superset document's cut value is what makes an empty `graphql;query=&x=1`
uninspectable, and the tail behind the earliest document keeps a mutation behind an
insignificant comma in it, since nobody here knows which separator a front end would
have stopped at. That tail charges for its reach, and the prices are worth knowing
before you put a query in a URL. The word `mutation` in the variables or the operation
name writes only when it stands behind a URL query; before the query it reads, in a
field it reads either way, and the spelling gh documents is the field. It's an odd
line to have to state, and still the safe side of not knowing where a front end stops
reading a document — a query-shaped key in those variables is a different thing, and
it writes wherever it stands, as above. A valueless `query` in the middle of a URL
document is an empty query parameter to the superset and prices an uninspectable
write, in a string as much as in the selection set (`graphql?query=query{a,query,b}`,
`query{x(s:"a,query,b")}` and their escaped spellings), while the same name at the end
of the list reads and the field spelling reads anywhere. The endpoint didn't
loosen when body strings did, because it really is a parameter list:
`graphql?query=query{x}&q=slow+query` and a URL document holding
`search(query:"slow query")` still write for their valueless query, as
`query{a,query,b}` does, while JSON variables in the URL
(`variables={"q":"slow query"}`, in either order) read, since the quoted word
doesn't stand as a parameter there. The documented spelling is the field or the
input. A `_method=` behind a comma in a URL string refuses outright beside them.
Ordinary documents a URL query really carries keep reading at cost one,
directives and aliases included: `query{x@include(if:true)}`,
`query{a:viewer{login}}`, arguments with colons and strings, and a date, a port
with a path behind it or a scheme elsewhere on the endpoint. Digits behind a
colon are a port only where a path follows them, which is the correction the
admin section prices in full: digits that end the text or meet a separator
assign, so `hooks;private:1` and `graphql;query:/mutation{x}` answer instead of
riding an exemption meant for an authority, while a colon shape that really
looks like an authority still passes. A fragment counts in both readings, although gh presumably
doesn't send one, since nobody here has confirmed that. Whether GitHub or a front end
honours a matrix parameter, a URL document beside a field, or any of these separators
is inference in the same way, and the rule is not to lean on the front end rejecting
the shape.

Reading an endpoint this way grows with its length rather than being fast in
every shape, and the distinction matters on a hot machine. Parameters are ranges
into one decoded text instead of a copy of the tail behind each `=`, and each
endpoint is read once for pricing, overrides and admin fields together within
one classification. "Read once" describes one classification rather than a call,
though, and an earlier version of this guide let a reader take it the wider way.
An ordinary call that reaches its snapshot classifies twice, and an expanded
alias does too, since the expansion's reading is reused as the pre-snapshot one;
the pre-snapshot and snapshot readings both stay because the snapshot has to
decide, and guard and audit scrubbing still sit beside them. A local call, a
refused alias and a call refused before its snapshot classify once. A line
carrying `git-credential` as its own argument pays two early checks beside those
— four classifications where it reaches a snapshot, three where it's local or
refused first, credential store and erase included — because the command word
standing there is what gates them, while a name that merely holds the word
(`repos/o/git-credential`) doesn't. The counts above are the wrapper's. A call
refused before the wrapper exists at all — a bad account or host, nesting past
the depth limit, a non-UTF-8 `GH_PACED_REAL_GH`, `GH_PACED_DEPTH` or
`GH_PACED_INFLIGHT_CHAIN`, a real gh that can't be resolved, or an unreadable
config or state directory — classifies zero times, or once with `git-credential`
standing as its own argument, since that's the one line the early check reads.
Shipped tests pin the wrapper's counts and the early credential check
separately, an expanded alias at two and a refused alias at one included, plus a
call refused before the wrapper exists at zero, or once with `git-credential`
on the line. The same test builds synthetic aliases through the wrapper's own
loader and pins an alias whose expansion can't be made at one and exit 64, and an
unreadable configuration at one and exit 78; a shell alias isn't pinned, because
this guide doesn't name its count. The whole-call sums follow from those pieces and
from reading the two call sites; no shipped test observes the composition in one
process, because that would take production instrumentation nobody should ship
for a count.

The first superset stored that tail for every assignment, so a legal 120 KB
endpoint spelling `a=` sixty thousand times took a release build 11 seconds and
nearly 7 GB. On the combined binary, at host load about 65 on 316 threads,
`12:30;` repeated 500 to 8,000 times on a classify call took 3, 4, 6, 10 and 18
ms where it had taken 1,070 ms at the largest, `token=expired;` took 19 to 141
ms over 1,000 to 8,000, and `a=1;` and `a:b;` answered in the same range as the
colon shape, since the square there was never colon-specific. A long bracketed
name keeps a large constant all the same: `a[` repeated 1,000, 2,000, 4,000 and
8,000 times took 49, 101, 198 and 382 ms in release, almost all of it list
questions at every component, so that name grows with its length without being
cheap. The body-string reader's own long shapes are cheaper. Through `--input`
on the same binary, thirty thousand words, eight thousand qualifiers, ten
thousand times in one body string, thirty thousand non-breaking-space words and
twenty thousand bracket tags each classified in 3–12 ms, and twenty thousand
`.a` components or twenty thousand words inside one bracket took 2–4 ms, because
the walk answers each boundary once and the bracket balance is answered once per
joined word.

The body readers beside the endpoint got the same question, and one long atom is
the shape that taught it. The per-line index records every atom and word
boundary during the pass it already made, so a clipped query finds the atoms it
clips with two binary searches and the index holds the answer for an exact
clipped range past 64 bytes; thousands of `${x:?` openings sharing one long
unbroken word pay for their shared tail once, where each opening once re-read
that atom whole. Two smaller squares sat beside it. The build now decides which
cuts are fields for each trailing mode and which a comment holds, asking the
comment question once per cut, and it records where the first tight `=`
assignment stands, so a segment query is one binary search plus at most one
straddling cut and a credential key no longer walks every earlier assignment.
Earlier scans went the same way: a template search that looked for `}}` in the
whole tail behind every `{`, a long line that asked the shape reader and a
number scan about the remainder behind every assignment, and a plain word with
no spacing in it, re-read behind every assignment in it. Exact-range caching is
the honest limit of the mechanism. Queries that share an end share a tail,
queries that don't clip different atoms, and a target's strict window stays
bounded at 1,024 bytes where a header's doesn't; neighbour probes couldn't build a reachable family of
distinct long clipped ranges, but the cache alone wouldn't save one if a future
reader started asking that way.

Integrating the shapes together exposed four more squares, and all four lived
outside the counter below, which is why re-running the shapes' runtimes beside
their counts is what found them. A line with no spacing in it was the first: the
scheme reader searched the whole remainder behind every credential value for
spacing, and `token=expired;/*note*/sha=abc123456;` repeated hasn't got any, so
each field paid a scan of the suffix. The scheme name decides the question from
its own bytes now. The endpoint scrubber was the second, colon shape included:
it asked the pending and value readers about every separator before it checked
the key, and each of those scans to the next newline, so `graphql;12:30;` and
`a=1;` repeated charged a suffix to names that weren't credentials, while a long
bracketed name joined the remainder again for every component. The key answers
first now, the index's recorded line breaks cut a value's line, and tails are
slices of a name already joined once. A container full of addresses was the
third, since every `https:` value opens with `//` and the loose shape reader ate
the rest of the line as a comment behind each one; one line holds no document
behind a line comment, so that question isn't asked any more, while a block
comment still gets its reading because it can close in front of a container. A
block comment that never closes was the fourth. Assignments inside it each
searched for the closer, so a 96 KB line took 1.09 s in release where the closed
spelling took 0.026 s; the index already recorded that comment's span, so the
shape question skips it by the span now, which covers a huge closed block with a
container behind it too. The shipped tests hold each shape, which means the
suite's own runtime guards them where a clock on a hot machine can't.

The next round found a hang in that same gap, and it's the clearest example this
guide has of why a counter's scope matters: a 1,266-byte closed container of
nested nulls (`[null,` 180 times) didn't finish in 20 seconds in the review that
found it, while 200 levels didn't finish in 60 and 4,000 didn't finish in 180;
an earlier version of this guide gave the 1,266-byte input the longer input's
timing, which isn't the observation on record however the author may have rerun
it. The shipped deep-nesting shape refused early meanwhile, so no timed shape
held an empty nested value at all. The reader doesn't recurse any more, and a
depth bound isn't what fixed it. It finds the container once and judges the
whole container in one forward pass with an explicit stack, asking strict JSON
exactly where an escaped double-quoted value could make the two grammars
disagree, since that's the one spelling the pass can't settle alone; a material
token settles the container where it stands at any depth and 180 levels get the
answer 20 levels get. Marked wide field text
and nested curly quotes were quadratic beside it. The shape reader decodes a
wide spelling only as far as the reading needs, from a 128-byte prefix growing
by fours; the same square in UTF-8, where every assignment inside a comment
label or a block comment searched for the same newline or closer again, went
with it, the closers cached by marker beside the search that found each one so a
far closer can't swallow a second document. A long closed block on a wide line
isn't a price either: suffixes of a line share that line's one decoding, with
its identity, width, endianness, alignment and length proved before anything
reuses it. Curly quotes match in one stack pass per line. Through the whole
wrapper with a recorder fake, at load 48 to 50, the closed nested nulls took
0.022 s and ran, 16,000 levels at 112 KB took 0.021 s, pure brackets at 64 KB
went from 3.4 s to 0.014 s (128 KB, 0.020 s), marked UTF-16 token fields at
480 KB from 6.5 s to 0.069 s beside 0.164 s for the same line in UTF-8 at
240 KB, wide benign text at 160 KB from 8.5 s to 0.032 s, 32,000 curly openers
with one closer from 1.38 s to 0.021 s and 8,000 curly groups 0.017 s, and the
UTF-8 comment-label and block shapes at 8,000 took 0.015 s and 0.018 s; the
wide closed block went from 2.724 s to 0.037 s at 176 KB in release, 0.064 s at
352 KB. Doubling stayed flat to linear in every row, and the wrapper's own
start-up is most of what's left.

The hang's own neighbour was quadratic all the same, because the empty-value
reader's callers didn't share its answer. `token=` followed by `{token:`
repeated took 0.572 s at 2,000 levels and 2.263 s at 4,000 as a field file in
the review's rerun, with 16,000 timing out at 25 seconds, while `value:` keys
and a material centre stayed flat; each credential key inside the excused
container got its own full pass over the remainder. One container pass records
every container it met now, material and mismatched ones included, because the
scrubber visits every assignment on a line however the first one answered, and
the assignments that follow borrow those readings under the same slice end
instead of rescanning the text behind them. The end is part of the question,
since a container cut by the strict bound, a value cut at its line and the same
container read whole can all answer differently, so only a caller asking about
the same text to the same end borrows one. A line of YAML anchors was the
pre-existing square beside it (`&a ` repeated went 0.112, 0.416 and 1.602 s as n
doubled from 4,000 to 16,000, and timed out at 20 seconds at 64,000, where tags
stayed linear), and it's fixed rather than named: one strip walks a whole chain
and records where the chain ended for every anchor and tag in it, with the
anchor reader sharing its line's containers and chains without borrowing a line
index it never had. Two smaller lookbehinds went with them. The range boundary
counts two dots rather than the whole run behind the cursor, since two are the
whole question, and an address doesn't recount its slash run at every slash,
where `[x,` plus 64,000 dots took 1.539 s as a title against 0.013 s for commas.
Lines with no spacing in them, a scheme standing at the end behind thousands of
another scheme's repeats and a query full of `+` runs stand in the shipped
shapes beside those, because three readers around the index each searched a
suffix there. The shape question needed the same sharing one level down, since
caching an exact clipped range still left every assignment inside an excused
container asking about a different length of the same closing braces, and the
predicate trimmed each one before it could say nothing stood there. The index
records each predicate's trim runs in trim order now, a search finds the core a
range keeps, and ranges that differ only in the furniture at their ends share
that core's answer.
That red work test wasn't a defect of joining the slices, whatever it looked
like at first: the perf slice failed it alone, at 8,604,346 examined against the
integrated tree's 8,624,351, so cred and content hadn't moved slice ends,
indexes or cache keys under it, and the container cache had worked all along —
the unshared question was each container's trim runs. The join audit did find
real problems beside it. Prose question marks and hashes were quadratic in the
scrubber, because the tail reader judged the whole segment at every mark, and one pass in `truncate_target_tail` took 120 KB of `a?` from 7.37 s to 0.096 s in the
timed probe, with a shipped shape at half that size — `a?` and `a#` 30,000 times each, 60
KB apiece — pinning prose marks beside a target's. The atom shapes had
also lost glued releases the old list ran, which a finite runtime family
restores, so `ubuntu2204`, `python312` and `kubectl129` run while `hunter123`
and `python123456` refuse. Clippy had never run on the integrated tree, either,
where it found three errors, two of them the perf slice's.
0.14.0's shapes ran whole in release, the whole wrapper with the fake
included, at load 132 to 140 on 316 threads, three runs each and the fastest
named: `token=` with `{token:` repeated took 0.031 s at 2,000 levels (16 KB),
0.054 at 4,000, 0.098 at 8,000 and 0.199 at 16,000 (128 KB) as a field file,
where `value:` keys at 16,000 took 0.023 and a material centre 0.024, and the
same excused container as a search took 0.118, its mismatch 0.057. Anchors took
0.014 s at 4,000, 0.028 at 16,000 and 0.087 at 64,000 (192 KB) beside tags at
0.055, 120,000 dots took 0.020 s as a title beside commas at 0.020, and 64,000
slashes in an address took 0.014 beside a glued run at 0.015. Anchors in front
of that container took 0.351 s at 176 KB, 16,000 nested nulls 0.065 and a
16,000-deep nested comment 0.030. The field-file and title shapes exit 65 for
size at these sizes, since the credential reader pays for the text first either
way, and the search rows are the ones that show the scrubber.

A chain of prose nouns isn't a square, and neither is a chain of pairs, in the header seat
that once paid for both. The pairs fold already shared its summaries within one call, but
the header's scheme call held no line index, so each clean status value built a fresh index
over the whole suffix behind its pair; descriptive pairs skipped the question and material
ones returned before it, which is exactly why the charged tests missed it.
`scheme_credential` builds one index over the header value now and shares it through the
noun strip, the pairs fold and every trailing question, with a backstop that builds one
index for a lone value on a cache miss, which is what makes a clean value linear in JSON, a
quoted container string, an XML attribute and a GraphQL string. The seats beside the header
got the same treatment where the audit found them: YAML anchors hold one index per anchored
line, the record's `+` reading builds one index for both its halves, the scheme-line and
spaced-line readers hold an index themselves where a caller gives them none the line stands
in, and smaller helpers use the index their caller already held. Nothing caps a chain, so
material at the centre, at the end or in a sibling scheme still belongs to its scheme. At
function level in release, clean Digest qop and response pairs went from 1.869 s at 500
pairs to 0.032 s, and 8,000 pairs take 0.515 s, with `a=expired,`, `token=expired,` and the
Hawk spelling flat beside them, at load about 39 to 53 on 316 threads and no hot-host claim.
One answer moved where comment context matters, and a test pins it: a wider index lets the
comment reader see a program or address in front of a marker, so `Accept: Digest
curl=expired, a=expired --url x?sha=abc123456` runs in a header as it already did in a field
file.

The noun chain beside it was settled a round earlier and its timings still stand: 16,000
`token` nouns took 18.9 s in a field file, 19.7 s in a header and 3.3 s in a search query,
and they take 0.06, 0.09 and 0.09 s, at host load about 33-42 on 316 threads, where
`token=token` repeated 16,000 times took 10.3 s in a field file and takes 0.06 s. Each
sharing mutant went red by orders of magnitude rather than by a margin when it actually ran,
and that evidence belongs to that round.

Nested XML was hiding beside that header, and it was worse. Each element re-scanned its
content and re-assembled its text, and benign assignments carrying XML documents recursed
through suffixes badly enough that fifty didn't finish in 180 seconds. One scan records each
tag step and content step once for a text now, a line collects its benign documents'
openings and builds one scan for all of them, and a document answers for its document shape
alone, since the line itself already reads the assignments, schemes and spaced names inside
it; an encoded spelling isn't in the line at all, so it keeps the whole reading. Twenty
benign assignments cost 2,366,165 units per byte and 21.8 seconds in release before, where a
thousand now cost 18.1 units per byte, and nothing caps depth or length. Four documents
changed their answers across 5,911 probed neighbours, all of them because context in front
of a marker or a clean anchor now counts inside a document as it does outside one, and every
XML, override, scrubber and header answer stayed put. A closed comment, CDATA section or
processing instruction goes whole for matching beside that, with its interior read where it
stands, so a token inside an instruction refuses and scrubs and a close tag in a comment
can't end the element around it; a bare shaped word in an instruction runs with the word in
its record, since nothing beside it names it a credential.

Two adversarial XML shapes still aren't flat, and they're given closely enough here for a
reader to check the numbers rather than guess at them. Both go through
`api_field_file_credential`, with `n` the repetition count. The first is `"<token>"*n +
"Digest " + "response=expired, "*n + "</token> x"*n`, nested elements whose texts share a
start but each add a tail, so the pairs fold walks the pairs once per distinct end; it
carries no credential, and it costs 171.8 units per byte at n=100 (3,507 bytes) and 620.7 at
n=400 (14,007 bytes). The second is `"x: " + "a=<?pi a=<token>expired ?> "*n`, many unclosed
tokens inside instructions; it does carry a credential, and it costs 89.2 units per byte at
n=100 (2,703 bytes) and 283.9 at n=400 (10,803 bytes). Neither is a document anybody writes,
and a correct fix would redesign the pairs cache so a step's boundary doesn't carry its end
with it, so that scope is better named than capped — capping depth would cost a real
document. Those two are the XML shapes that aren't flat rather than a claim about every
reader, since the authority scan beside them needed its own counter before anybody could say
even that much.

Many addresses in one token aren't a square, and neither is the bare-item loop beside them.
`at_sign` makes one pass to whichever spelling stands first, where searching for both
regardless made the missing spelling cost the whole remainder at every sign, and the scan
beside it collects every sign, host boundary and closing bracket once in a single pass, so a
host with no path behind it and a bracket nobody closed answer from that list by binary
search rather than reading the suffix again. A port asks the openings the scan already
derived whether another link stands behind it instead of rediscovering them over the whole
suffix, no address spelling is longer than 45 bytes so a bracket's zone stands inside a
46-byte window or the bracket holds no host, and an empty colon's question about everything
behind its sign answers from one word list with suffix sums, only the partial word behind
the sign judged on the spot. The bare join counts its whitespace gaps once before each word
rather than all the way to a distant address at every step of every range, both scp-like
loops take their candidates from one pass over the signs, colons and slashes, and the
bare-item loop indexes every list mark and every spaced context in its word once, judges
only the ordinary piece since its last mark or settled core, and charges each of those
scans. A datetime's first colon doesn't hand its whole suffix to the assignment reader
either, since an assignment whose key an instant already covers is skipped where it stands.
Through the real release binary with a recorder fake, `a@b` repeated 100,000 times in a
field file went from 25.595 s at 300 KB to 0.348 s, `a%40b` at the same count from 56.703 s
to 0.471 s, and a comma-joined mailing list of 30,000 addresses from 13.398 s to 0.530 s, at
load about 33 to 44 on 316 threads, so none of it is hot-host evidence; a search pays the
same shape flat on a call that runs, which is the seat that made the square worth more than
a refusal's cost. Nothing caps a chain, and material at the end of one still belongs to the
chain.

The charged tests need their scope beside them, because the old sentence said more than they
held. Fourteen noun shapes and sixteen pairs shapes go through two indexes each test builds
itself — the call index, asked in both line and one-value modes, plus a scrubber-style
second index over `token` occurrences, where two pairs shapes contain no `token` and their
second replay only builds its index — and none of that reaches a caller that holds no index.
The counter therefore sums every line index as it drops now, builds, queries and shared
passes included, so an index invented for a trailing slice stands in the count, and it sums
XML scans beside them. Twenty-two charged shapes go through production readers where the
caller stands: twelve through `credential_header` itself, clean Digest and Hawk pairs, a
quoted descriptive value holding pairs, nouns before pairs and material at the centre, the
end and in a sibling scheme among them, at 59.9 to 95.6 units per byte against a bound of
128 where the same counter read roughly 4,000 at 500 pairs before; and ten beside it through
anchors, the record's `+` reading, JSON, a quoted container, an XML attribute, a GraphQL
string and a pending key. Eighteen XML shapes join those at 5.4 to 47.7 units per byte
against a bound of 96. The line-index counter's own limits and the authority counter beside
it are in the paragraph after this one, since a scan that charged neither is how a square
stayed green here.

The authority machinery has a counter of its own now, and it stands apart from the
line-index counter on purpose. The scan charged no index and no XML scan, which is exactly
how a token full of addresses stayed quadratic beside twenty-two green production-reader
shapes, while folding it into the older counter would move those tests' constants for
reasons that aren't theirs. A pass charges the bytes it actually travelled — a sign search
the distance to the sign it found, an openings or context build its whole input at each call
so a suffix call still shows up whole, a shaped question the segment it judged, the bare
item's mark index and ordinary piece included — because a fiat multiple of the input is
where a square hides, and production keeps no counter at all. The shipped shapes go through
production readers where the caller stands, at 500 repetitions against a bound of 64 times
the length: addresses, escaped addresses, a mailing list, ports, hosts with no path, escaped
hosts, unclosed brackets and links through a field file and the record, spaced passwords in
the record's decoded token, bare and invisible chains and queries through a header and the
record, addresses through a target and a repository value, and material at the end of a long
chain. Distant or absent context stands in that table too, since every comma in the first
half sits a few bytes from its item and none of these does: a shaped colon chain with no
context at all, unseparated quoted shas, and datetimes, clocks and zoned addresses behind
one leading comma with queries between them, beside a colon-joined datetime chain through a
field file as well as a header and the record. What the two counters still can't see is
worth stating in the same place. The line-index counter doesn't see the scheme name search,
the spaced-name and value readers beyond their shared passes, the anchor reader's own cache,
wide decoding, the number walk's string cache or anything a whole call does around one
line's index; the authority counter doesn't see the rest of a scrubber pass around the scan
it charges — percent decoding's fixed rounds, the target tail, segment, bearer and
named-credential passes — or the sorting of the openings it charges once by length, the
binary searches a scp candidate list makes, a shaped question's inner alphabet runs beyond
the segment's width, and any reader that examines text without charging an index, a scan or
the authority machinery at all. A scrubber pass a test doesn't read is still a pass no
counter here judges. No shipped test asserts a clock for these readers.

The audits found two clean squares beside the dotted token, and a dense constant behind
them, so this round doesn't claim the timing clean on one shape. Repeated ordinary clocks
colon-joined in one token made the bare item re-judge the whole rest of the token at every
clock — 40 KB took 14.006 s as a homepage, 12.580 s in raw input and 19.337 s at just 20 KB
as an api endpoint, about 3.7 times per doubling, with field files paying the full scan
before the size refusal fired — and a bare run of signs squared in positional argv seats, 80
KB of `@` taking about 3.31 s as a homepage and 19.582 s in api, because the record trimmed
the run at every sign and charged nothing for it. A suffix index built once per piece
answers the colon cuts from run sums, bracket jumps and assignment segments, with a short
core still meeting the predicate itself and percent pieces decoded beside the raw copy, and
a shipped differential checks it against that predicate at every colon cut of a corpus built
to reach its branches, since a speedup that moves an answer in the leaking direction isn't
one. The host behind a run of signs is settled once and the stretch it travelled is charged.
The final timing run then found dense `:@` runs linear with seconds of constant that hadn't
been there before — 40 KB took about 11 to 12 s as a homepage and 18 to 19 s in api —
because each sign re-judged every slice within 96 bytes in both directions; the instants,
addresses, ports and labelled UUIDs in a word build once per word now, lazily, from pieces
that can open one, `ip_or_clock` rejects signs, missing digits and excess colons in one
pass, and the counter charges the bounded windows the span build reads, which it didn't see
at all before. On the release binary a 40 KB clock chain costs at most about 0.20 s outside
api and 0.75 to 0.83 s in it, 80 KB of `@` at most about 0.20 s anywhere, dense `:@` at 40
KB runs in about 0.02 to 0.11 s by seat with `@:`, `a:@` and the escaped spellings beside
it, and the original dotted token, escaped chains and long pin, zone, escape and
continuation lists a separator cuts are linear — an unseparated pin tail behind a zone was a
square until the pin loop shared the item's atoms, which the tail paragraphs name — at loads
well under the host's 316 threads and with no hot-host claim. The charged table grew with
each shape rather than after it: the dotted suffix, clock and paren shapes, clock, IPv6,
fraction, bang and datetime chains with a comma in front, behind and escaped, spaced and
escaped sign runs, the api seat itself, and dense colons and signs in embedded, header and
record readings, all against 64 times the length. Its scope still has an edge worth stating.
An escaped-comma clock chain in a field file timed linear in the audits and isn't a shape in
the 64-times table, and api keeps a linear constant of its own — about 1.2 s at 40 KB on an
IPv6-zone list and roughly 1 to 2.5 s at 80 KB on ordinary dense shapes — because the
guard's endpoint and the classifier's winning endpoint can differ, so no single duplicate
scan was safe to drop and the endpoint still meets more than one reading by design. Three
scans that were genuinely the same question are gone beside that, which is why the api rows
roughly halved. The two adversarial XML shapes above are unchanged in a field file, 3.620 s
and 1.264 s at n=1600 with the same exits and intermediate sizes confirming the square, and
the api seat makes the first one much worse: 23.076 s at 56 KB, already 1.475 s at 14 KB, on
a call that runs, with the second at 2.526 s there. Those were the only ratios above five in
the final timing run, and they're named rather than capped for the reason the XML paragraph
gives.

The shipped tests assert examined work rather than a clock for these readers,
and the work tests replay the shapes the way the callers meet them now. That
replay is the point the old test missed: it charged the empty reader a flat
multiple of the length and called it once per shape, so a reader that was
already one forward pass stayed green while every key inside its container asked
it about the levels under that key. The shipped replay asks every credential
assignment on the line both the strict and the config value question — excused,
material-centre, mismatched, unclosed, quoted-key, equals-key, mixed-nesting and
side-by-side containers, anchors in front of one included — and it asks the
anchor reader for every anchor in chains of 16,000, with dot and slash runs charged in the walk alone, unbalanced block chains and deep
balanced blocks charged in the shape and comment readers, and one unbalanced block chain
in the walk, where no deep balanced block stands. The counters charge the passes those
readers actually make, a block scan's examined bytes and the bounded dot look
included, rather than a fiat multiple a square can hide inside.
The variable sweep asserts sixteen times the length, not six, and measures 11.62
units per byte for a closed `${x:?` body at 80 KB, 13.20 at 950 KB, and 7.80,
8.20 and 8.60 for one long unbroken atom behind the openings at 10, 40 and 160
KB, where that shape measured 504.70 to 2,004.70 before the index learned to
answer a clipped range once. An earlier version of this guide said the tests
asserted 5.20 bytes per byte for the shipped shape; they asserted a bound of
six, 5.20 was a measurement rather than anything the suite pinned, and 5.20
itself is gone, since the boundary searches are charged now. One line's index,
build and queries together, asserts 64 times the length; the container replay
asserts 32, the anchor chains 32, the walk's runs 12, and the block chains eight
in each reader that charges them. The line-index shapes measure, on this tree, token fields at 44.86 units per byte (120 KB), tight tokens at 47.33 (56 KB), a late tight `=` at 37.32 (76 KB), Digest pairs at 14.18 (176 KB), comment cuts at 34.65 and block comment cuts at
34.80 (84 KB each), blocks between fields at 22.49 (180 KB), tight semicolons at
27.10 (288 KB), a comment chain before a key at 10.00 (96 KB), many addresses at
7.79 (156 KB) and a long atom line at 14.60 (80 KB), with the shapes that
already held — braces, prose, flow mappings, assignments, shaped atoms, quotes,
brackets, block comments, many comment spans, URLs, deep nesting and
token-comment lines — between 6.50 and 14.60. The container replay measures 9.99
to 22.24 against its bound of 32, the excused container itself at 21.83 and
anchors in front of one at 22.24, and the anchor chains measured 2.00 to 4.54 against 16 before their count honestly included the line index's build and queries, which is why they assert 32 now. That's the whole set a range
over those shapes would cover; a shorter list isn't the same measurement, which
an earlier version of these documents let a reader assume by giving 6.50 in one
place and 6.67 in another, where the sets differed and nobody showed either
measurement false. The constants an earlier version gave at larger sizes aren't repeated here, since one set with its shapes and sizes is what a reader can check.
"Linear" in this guide means the work grows with the length and the depth of a
binary search over the measured range, rather than a flat constant. The tests
assert the bounds and not any measured constant, and the measured constants and
every release timing rest on the author's runs.

The counter's scope matters wherever those numbers stand, because it isn't a claim about a
call's total work. A slice one reader question reads counts at its width, however many fixed
passes that question makes over it, while a binary search or a list item counts per step or
item. The counter covers the index build — atoms, words, boundaries, assignments with their
variable sweep, comments, cuts, field cuts, the comment merge and the first tight assignment
— plus its queries, each credential field's bounded 512-byte prefix, and the shared passes
asked through the index, the container and anchor passes and a scheme's prose-noun strips
and pairs among them. It doesn't see the scheme name search, the spaced-name and value
readers beyond those shared passes, a reader that examines text without charging an index or
a scan, the anchor reader's own per-line cache, wide decoding, the number walk's string
cache, any scrubber pass through this counter, since each scrubber builds indexes of its own
that no test reads here, or anything a whole call does around one line's index. Four squares
were hiding in that gap one round, a hang was hiding in it the next, and the callers' square
behind that hang was hiding beside a counter that charged a flat multiple, which is the
honest reason to name the gap rather than to lean on the numbers. The authority machinery
has a separate counter beside this one, because the scan charged no index and no XML scan
and a token full of addresses stayed quadratic beside green production-reader shapes; its
shipped shapes run through a field file, a header, the record, a target and a repository
value, distant or absent context included, and it still can't see the rest of a scrubber
pass around the scan it charges, the sorting of the openings, a shaped question's inner
alphabet runs beyond the segment's width, or any reader that charges nothing at all. Two
adversarial XML shapes still aren't flat, and the paragraph above gives their exact
generators and numbers rather than a description a reader has to guess at; those two are the
XML shapes, not a claim about every reader. Separate shipped work tests charge other parts
of the gap now — the empty nesting replayed through its assignments, the anchor chains, the
walk's string scans, numbers, dot and slash runs and shared passes, and the shape reader's
decode and reading, the wide test replaying every benign suffix of a 4,000-assignment line
and a closed block in both spellings included — and they still aren't a whole call. The
release timings carry the shapes they name, and a shape nobody timed isn't covered by them.
The nested nulls, pure brackets, wide and UTF-8 token fields, wide benign text, curly
quotes, comment labels, blocks and the wide closed block stand in the paragraph above. On
the earlier combined binary, at host load 48 rising to 65 on 316 threads, each shape whole
through the binary with a recorder fake, the long atom took 0.087 s at 320 KB and 0.214 s at
900 KB, the shipped `${x:?` body 0.487 s at 950 KB, prose 0.779 s at 950 KB, braces 0.071 s,
and credential-dense fields 0.165, 0.315 and 0.586 s at 240, 480 and 900 KB. Tight semicolon
parameters took 0.126, 0.180 and 0.350 s as the size doubled twice, blocks between fields
0.106, 0.191 and 0.389 s, clean Digest pairs 0.077 s at 704 KB, token fields in front of a
comment full of cuts 0.336 s at 672 KB, a comment chain 0.011 to 0.024 s over eight times
the size, and addresses in brackets 0.073, 0.179, 0.243 and 0.486 s. Those numbers carry a
large constant in places and aren't a promise that a pasted minified config is free; nothing
among the shapes named here grew faster than its length in those runs. None of it is
hot-host evidence, this round's rows included, since load 132 to 140 on 316 threads is well
under 75% CPU, and repetitions at that load don't become hot-host evidence by passing.
Another square in a value reader wouldn't show in the line-index counter numbers all the
same, and this guide shouldn't smooth that over. No shipped test asserts a clock for the
readers. Elsewhere in the suite some shapes are still real-time, and they're worth listing
rather than summarising, because a summary is what let four of them go unnamed for a round
and a closing sentence claiming two shapes were left was the same mistake a round later. The
windows that round named really are redesigned — the 100 ms late-signal loop waits for the
reap and for gh-paced to stand in the loop that answers a late signal, the header block
stands its reader in the pushback hook, the stopped reader and the stalled stderr
synchronize on a blocked writer and a write in flight, and the lease child lives until the
test kills it, with each one made to wait past its old expiry in a scratch copy. Four
shorter windows in three places stood beside them unnamed, and each one asks for an outcome
now. A late signal bounds its banner's stderr write to two seconds from when the runner
returns, so a main thread descheduled past them drops the words whole while the signal, the
rescan and the cooldown are all correct; the bound is the behaviour, needing the words
inside it was a test choice, and the audit's pushback record names the cooldown gh-paced's
own scanner called for instead, which carries more than the banner did, since a reader's
hook can write a longer cooldown just before the process ends and only the process that took
the scanner writes that record. The replay suite pins the warning and banner wording where
nothing is flushed, a consuming half without a late signal still sees the banner in place
and unbounded, and cooldowns are read as each record's own duration, which drops the hundred
seconds of drift the old comparisons had to allow. A bucket that time can't refill replaces
the two refills the budget tests raced, the credential knob's single second and the budget
test's ten-second interval, whose comment claimed an immunity moving a window entry back
hadn't bought; a clock reading before a bucket's own `updated` refills nothing, so the
refusal computes the same wait on every pass, the sleeping halves wait for the throttle
record and only then get their token back under the lock, and a descheduled test only costs
the call another identical sleep, up to the hour-long bound the test chose for it. The clock
tests assert the absolute timer and the deadline reached, where a measured half second and
its five-second neighbours measured scheduling; they still sleep 50 ms and 0.6 s to get
there, with no upper bound to miss, and a suspend during the sleep itself isn't exercised,
since this host can't be suspended from a test. Nothing proved a stdout reader read the
first page or the open header block before the signal either, so a deschedule could change
what those tests proved without reddening them. The tests wait for the reader standing in
the pushback hook now — the only thing that opens the lock file while gh runs, seen as a
descriptor in `/proc/<pid>/fd` — and the second page doesn't exist until the first reader
stands there, because a release file replaced the pause between its pages. A snapshot
stamped half a grace period old was the same shape nobody had named, a thirty-second window
on the machine, and one clock reading now ages the directories and judges them. Simulated
deschedules past every old window still passed in a scratch copy, disabling the rescan still
reddened the held-reader and stopped-reader tests, and a late scan wait that ignores the
hook's bound reddened the held-reader test on the audit alone, which is what the banner used
to carry. The authority counter's shipped shapes now also cover the dotted suffix the
instant reader kept, ordinary clock and address chains colon-joined in one token, sign runs
spaced and escaped, dense colons and signs, and the api seat itself, with a shipped
differential holding the suffix index to the predicate it replaced at every colon cut; an
escaped-comma clock chain in a field file timed linear in the audits and isn't in the
64-times table, api keeps a linear constant of about 1.2 s at 40 KB on an IPv6-zone list
because the guard's endpoint and the classifier's winning endpoint can differ, and the first
adversarial XML shape takes 23.076 s at 56 KB in the api seat although its field-file
numbers didn't move.

What that census found is a list at its own scope, and no sentence here should be read as shorter than it is.
The slow-consumer test still sleeps four seconds on purpose, since reading late
is the behaviour and a late gh makes its proof weaker rather than red. The
cut-delivery tests still write a 429 in three stdout steps a second apart,
through a pipe whose reader is gone and through a terminal that closes after the
first write; that's a real fixed window in the terminal half, because a test
thread that reads two seconds late can get all three steps in one read and lose
the cut, and nobody redesigned it. The identity capture's ten seconds are a production bound no setting moves, and they're a
wall in front of nearly every paced test rather than one interrupt, since every paced cli
call needs the fake's identity read to answer inside them; the terminal-interrupt test
also has to land its Ctrl-C inside them, where a test thread descheduled past the bound
finds the capture already timed out and its group gone, and the assertions say so rather
than passing for another reason. Configuration took the neighbouring windows out of the
host's hands where it could, since the refresh capture in that test is given an hour so
its twenty seconds aren't a window there, although the first paced call in most sandboxes
still needs the refresh fake inside the default twenty seconds, while the unknown-403 wait
is the longest the configuration allows at 300 s, because the signal has to land inside it
and thirty seconds was a window the test had chosen for itself. The stopped reader keeps its three-second hook waits, since a hook
wait shorter than the two-second idle cutoff would never stop it, but the test
no longer has to arrive inside them, because a blocked writer keeps the
bookkeeping from starting until the lock is free. The held-reader half holds the
lock for at least 2.5 s after TERM, longer than the second gh-paced waits for
the readers beyond the lock's own wait, and a deschedule only lengthens that
spell against an hour-long lock wait. A watch's two-second deadline and the
five-second grace before SIGKILL are the behaviour under test, with the fake
standing on a release file nothing creates so it can't finish first; a late
helper writes its lines half a second apart, since keeping writing past the
elapsed cutoff is the shape; and production's own polls — five seconds for a
write in flight, a second for a refresh — lengthen a test without changing its
answer.

The generous walls stand beside those, far past the work in front of them and
named because a wall is still a number somebody chose. Test polls run to 300 s
throughout: a log line or a file's text, the reap, the late-signal loop, the
pushback hook, a signal repeated until the call exits, the reader stopping, a
cooldown record, a child exiting, a capture's group going away, a child becoming
a zombie, and the runner's stale hang-up, descendant and drainer waits. Most of the fake's release files expire after ten minutes against those 300 s polls, while
`FAKE_GH_LATE_GO` polls without a bound, which is a leak shape rather than a window a test
can miss; the lease child, a capture's fake and descendant and the runner's descendant
each live 300 s unless the test kills them first, and the lock waits a test has to
outlast, the budget and credential bounds behind a frozen bucket and the refresh capture
above are an hour. Default bounds stand behind the chosen ones too, and this census should
have named them beside the hours: thirty seconds for the account lock and for a credential
wait, and 900 seconds for an ordinary wait, so a process descheduled while holding the
lock past thirty seconds fails a concurrent neighbour at 70, and a cooldown assertion has
to run its next call inside the 900-second floor. The one-second credential bounds in the
lock tests are safe by outcome beside those, since the holder is indefinite and the first
`flock` try always happens whatever the deadline says. A bucket frozen a week ahead is in that list in its
own way, since the identical sleeps it computes are bounded by the hour the test
chose rather than by the week. One dependency is worth naming beside the walls:
the late-signal wait reads `/proc/<pid>/wchan` for a sleep, so a kernel that
answers `0` there would fail two tests loudly after 300 s rather than flake, and
the hook wait reads `/proc/<pid>/fd` for the lock file. Watch deadlines, lock
bounds with an indefinite holder, concurrent-budget spacing, the descendant
capture, late-helper lines and every replay clock otherwise answer by outcome or
fake time, which is a statement about the shapes this census found rather than a
promise that no other window stands in the suite. Nobody's ordinary call is 120
KB, but a wrapper agents invoke shouldn't be one pasted URL away from gigabytes
either, and every shape that used to grow a copy per occurrence still answers at
the class its short spelling gets.
Documents pool across every endpoint on the line, on purpose, and that isn't the admin
fields' rule. Fields answer per endpoint because the readings are alternatives and one
endpoint's parameters shouldn't sink another's entry, while a body belongs to the whole
line: the fields and the inputs can't be assigned to one reading at all, so a mutation
spelled on an ordinary endpoint beside a GraphQL one prices the call as a write rather
than being read as a document this call couldn't have sent. An earlier version of this
guide said GraphQL answered per reading, which was never what the code did. Only GET and
POST read GraphQL, because those are the methods it's served over, and even then the call
is READ only when a query stands there and none of the documents contains a mutation. A
query in the URL alone is a document, so `api -X GET 'graphql?query=query{x}'` and its
matrix spelling are READs rather than writes charged for want of a field; an empty or
nested `query[...]` there writes, as it does in a field.

A method override isn't a reading anyone can price, so the spellings the readers
know refuse at exit 64 wherever they stand. `X-HTTP-Method-Override: DELETE` and
`_method=DELETE` used to leave a GraphQL POST at READ and keep the
branch-rename exemption, because the classifier priced the method it could see
and ignored the one asking to replace it. Server support for either spelling
is unverified, and refusing them is simpler than pricing a call whose method
another part of the line asks the server to replace: spell the method with
`-X` instead. The refusal covers an override header in its case spellings, a
field, a parameter anywhere on an endpoint and a body file alike, a JSON
`{"_method":"DELETE"}`, TOML's `_method = "DELETE"`, an XML
`<_method>DELETE</_method>` or attribute and a field file included, with a colon
assigning beside an `=` (`user;_method:DELETE`, `user/_method%0B=DELETE`,
`a._method=DELETE` in a field) and an empty concatenation looked past
(`_method=""DELETE`). A plain `Method` header isn't an override, since nothing reads
it as one, and an override with nothing where its value belongs asks for
nothing: an empty `X-HTTP-Method-Override:` runs now, in every case spelling
and with spacing, tabs, a vertical tab, a non-breaking space or an `=`, duplicated
included, as `_method=` always did, while a quoted
`""`, a comment, `expired DELETE`, a bare `GET` and a method behind a space
hold something and keep refusing at 64. `_me thod=DELETE` is the named gap
above. Two smaller leftovers need their routes rather than a sentence, because `DELETE`
isn't shaped like a credential and only a shaped word counts in a comment or
beside a status. `_method=expired DELETE` travels only in data — a field's
value, a field file, a JSON body string, a GraphQL variable or a search term —
since a direct `-f` or `-F`, an endpoint query, colon or matrix parameter, an
`X-Note:` header carrying the text, raw `--input` and a direct JSON, TOML or XML
key all refuse at 64. `_method="" # DELETE` travels in data, raw input and a
note header, and refuses where a real key carries it: a direct field, an
endpoint in any of those three spellings, or a direct JSON, TOML or XML key.
Unicode didn't open anything beside them, since `_method<NBSP>=DELETE` on an
endpoint and in a field, and the emoji spelling on an endpoint, all refuse as
overrides. Nobody fixed those leftovers, so the honest claim is the spellings
and routes above rather than every place the word can stand, and a reader
checking the limit with a direct field shouldn't think it's gone.
A matrix suffix doesn't keep an exemption,
either, so `graphql;_method=DELETE` refuses where it used to run, and neither a branch rename
nor a collaborator delete survives one.

`--preview` and its `-p` shorthand get the matching treatment, because the value
reached no structure anyone could judge before this. A name is judged by what a
preview is — a short hyphenated word — rather than by a list of headers somebody
tried. Each piece of a comma list has to be at most 32 characters, start with a
lowercase letter, end with a lowercase letter or a digit, and hold only lowercase
letters, digits and single hyphens, without naming a credential. One ordinary space
behind a comma is the only spacing a list may carry, and no control character stands
anywhere, trimmed or not, because trimming each piece let a value carrying a carriage
return and a newline run under a guide that said it couldn't. A long hex run and a
long unbroken word aren't preview names either, whatever alphabet they use: a wholly
hex run of 16 or more, or an unbroken word of 20 or more, refuses, and so does a
credential-shaped name such as `api-key` or `token`. A shape is all the checker
proves, though, and an earlier version of this guide drew a wider conclusion from it.
A long unbroken or wholly hex token can't stand there, while a short hyphenated word
can't be told from a preview name: `hunter2` and `abcd1234-efgh5678-ijkl9012` have
the shape and read at cost one, beside `inertia`, `inertia-preview,nebula`,
`inertia-preview, nebula`, `ant-man` and `v2`. `Inertia` doesn't, and neither
do `inertia_preview`, `inertia.preview`, a leading or trailing hyphen, a doubled one,
an empty piece, a digit first, or spacing anywhere else; spell the name the way gh
documents it. Anything outside that shape refuses at exit 64, and the value goes whole into redaction like a header's,
since a refused spelling may be the credential itself. That gh turns a preview into
an `Accept` header is inference, plainly: nobody here has confirmed it against a real
gh, and a value that isn't a short hyphenated word can't be shown to be a preview name
either way.
A bare `search` counts as search for the same reason: nobody here has
enumerated what the front end answers there, so the tighter bucket is the
safe side of that doubt.

Some calls cost more than one token:

- `gh api --paginate` (or `--slurp`) fetches every page back to back. It costs
  10 tokens (`paginate_cost`) and prints a warning. This applies to writes and
  searches too, and since 10 is more than the WRITE burst (1) and the SEARCH
  burst (2), a paginated write or search is refused at the defaults (see the
  last item below). A paginated READ fits the READ burst of 10.
- `-L/--limit N` costs one token per 100 items requested, rounded up, because
  gh fetches up to 100 items per request. One limit reader serves every read
  and search, `browse`, `credits` and `gh status` included, so no path can
  quietly skip it again; `auth status` is the one exception, since its exact
  parser refuses a `-L` outright. `discussion list -L 1000` therefore costs
  10 READ tokens and `skill search x -L 1000` 10 SEARCH tokens, and
  `repo autolink list` and `repo deploy-key list` price their limits too. At
  the default READ burst of 10, `-L 1000` is the largest limit a READ list can
  ask for, and `-L 200` the largest for a search, so that skill search refuses
  at the defaults rather than running cheap. An occurrence nobody can price
  refuses the line at an unbounded cost instead (exit 64): zero, a negative
  number, a word, an empty or missing value, or a number past the 64-bit int
  pflag parses one as, since a limit gh itself can't read is unreadable rather
  than merely large. The largest number gh can read prices at the unbounded
  cost instead, and admission answers that one at exit 75, as it does any call
  past its burst; the two exits say different things, and an earlier version of
  this guide promised 64 for a huge parseable limit the code answered at 75. A
  valid limit beside one doesn't vouch for it, because the scan can't say
  which occurrence gh took, and gh-paced won't lean on gh rejecting a shape
  nobody here has confirmed on every list; one command reading zero as "no
  limit" would page without bound for the price of a single read.
- `gh status` costs 10 READ tokens before any limit it carries: it makes
  several GraphQL and REST requests, more when there are many notifications,
  and 10 is the default READ burst.
- Watch loops, `gh pr checks --watch` and `gh run watch`, keep polling for as
  long as they run, and gh-paced cannot count the requests each poll makes.
  They are **refused (exit 64) unless `GH_PACED_ALLOW_WATCH=1` is set**. The
  refusal suggests the paced alternative: run `gh pr checks <pr>` or
  `gh run view <run>` about once a minute in a loop, each call paced on its
  own. With the opt-in, a watch costs 20 tokens up front (`watch_cost`), and
  the tokens buy a fixed run time: `floor((cost - 2) / requests per poll) x
  interval` seconds. 2 tokens pay for startup (finding the run or pull
  request); a `gh run watch` poll is charged 4 requests (gh fetches the run,
  its workflow and its jobs, and more for large or failing runs) and a
  `gh pr checks --watch` poll 2. Both are estimates: a large or failing run
  can make more requests than its poll is charged (see
  [Limitations](#limitations)). At 30 s intervals that is 120 s for
  `run watch` and 270 s for `pr checks --watch`. A watch still running at that
  deadline is stopped (TERM, then KILL 5 s later) and gh-paced exits 75. A
  polling interval shorter than 30 s is refused (exit 64) unless
  `GH_PACED_ALLOW_FAST_WATCH=1` is set. Pass `--interval 30` instead. Every
  `--interval` value must be a plain positive whole number of seconds (`30`,
  not `0`, `-1`, `030` or `0x1e`, and a flag with no value at all counts
  rather than vanishing); anything else is refused (exit 64) even
  with the override, because gh treats zero or a negative interval as no sleep
  at all.
- **A call costing more than its class's burst is refused at once** (exit 75),
  before gh runs, unless it is a watch. One gh call makes all the requests its
  cost stands for back to back, and gh-paced cannot space out requests inside
  one gh call, so no amount of waiting would keep such a call within the burst.
  When the account-wide budget is low and the burst is halved (see
  [Account-wide feedback](#account-wide-feedback-get-rate_limit)), the halved
  burst is the limit: a paginated READ (10) is refused while the READ burst is
  5. The message suggests a smaller `--limit`, dropping `--paginate`, smaller
  calls, or a larger burst in the config file.
- A call whose cost is larger than its class's hourly cap can never be
  admitted, so it is refused at once (exit 75) rather than after a wait.

Every priced flag counts, however often it stands there. Each `-X/--method`
and each `--input` adds its reading or its documents, the largest `-L` and the
smallest `--interval` set the price, and `--paginate`, `--slurp` and `--watch`
are on when any occurrence is on. A single `--paginate=false` is off, while a
later false doesn't unprice the pagination beside it, and the guides won't
pretend a script's override works here: a wrapper that appends
`--paginate=false` to a caller's `--paginate` still pays 10 tokens, and one
that appends `--watch=false` still meets the watch refusal. Dropping the
caller's flag is the remedy, since gh-paced can't tell which occurrence gh
honoured, or whether a word was a flag at all rather than another flag's
value. `--include` keeps pflag's last occurrence all the same, because it
describes the output rather than pricing the call. Short flags are read the
way gh reads them, including groups: `pr list -dL1000` is `-d -L 1000`.

For costs, gh-paced reads every word that could be a cost or limit flag and
errs toward charging more, although inside a shorthand group only a letter this
priced command is known to give a value may stop the scan. Pflag gives such a
letter the rest of the token, so scanning on past one refused ordinary lines whose
attached value began with `L`: `pr list -lLTS` is a label, `issue list -aLinus` an
assignee, `run list -bLTS` and `browse -bL0` branches, `browse -cL0` a commit,
`status -eL0/x` an exclusion and `codespace ports -cL0` a codespace, and none of
them carries a limit. All of those run, browse's optional `-c` included, whose value
is only ever attached, so a bare `browse -c docs/readme.md` still leaves the next
word a positional. The browse and status lines were regressions an earlier round
introduced when it put every read through the one limit reader, and that round's
notes didn't disclose them; the list lines had been broken longer, and `browse -cL0`
kept refusing after the others were restored, because the scan asked a table that
didn't know the letter.
A letter this command doesn't have still doesn't stop the scan, however well some
other command knows it. The general arity table answers by letter across every
modelled command, so `pr list -bL100000` cost one token while a body or a branch
elsewhere could have taken that token, although `pr list` has no `-b` at all; the
limit behind such a letter prices now, and an unpriceable one refuses, as a watch
interval does. An earlier version of this guide said the tables knew which letters
take a value on this command, which wasn't true in either direction. The priced
inventory names only letters known to carry a value on the command beside them, for
every read and search the limit reader prices, a watch included. Omitting a letter gh
does give a command can overprice an attached value that happens to hold an `L`, while
listing one it doesn't have would underprice a limit, so the list errs toward the
refusal a caller can see. It doesn't replace the broader question, though, because the
two readers fail closed in opposite directions. The body scan must still read a `-b`
standing on a read as a body, and the target parser must still let it take its token,
or the secret behind a boolean exception stands in the audit and the digits of
`-bL1000` read as an unknown `-1` flag. Those really are two tables, whatever an
earlier version of this guide called them: the priced inventory
(`PRICED_SHORT_VALUES`, with the search family answering as a family) and the
broader arity table the body scan and target parser ask. Nothing derives one from
the other. What a test now holds is the drift that would matter, in the directions
it can check. It derives the priced commands from the classifier itself — every
`read_subs` entry, plus the twelve priced commands that stand outside that
derivation — and requires the inventory to list exactly those commands, so a read
added to the classifier without a line here can't quietly get the broad table back.
It also requires every letter the inventory lists to be a letter the broad table
gives that command a value for, so the priced scan can't stop at a letter the
target parser reads as a boolean, and it pins search answering as a family and a
write having no priced inventory at all. The converse isn't checked and isn't true,
since the broad table deliberately knows more letters, and no test here can say the
letters match gh's own reference; omitting one still overprices, as above.
Bundled booleans before a limit still price it, `pr list -dL1000` at 10 included, and
`-L` itself is known on every priced command, a view included, so its digits are its
value rather than flags of their own. The identity check can't afford even that much
superset, since it would make a refusal depend on a spelling, and it names its target
and text flags outright instead; see the identity section. A `--`
can be another flag's value (`--label -- --limit 1000` sets the label to `--`
and the limit to 1000), so gh-paced reads past every `--` and charges that call
10. The other side of the same rule hasn't moved: a separate value that looks
like a limit flag is still examined in its own right, which is where the
superset bargain earns its keep, and it's read as one. `pr list --label -L50001` (a label named `-L50001`) is charged 501
tokens and refused, while `pr list --label -dL --limit 1000` refuses outright,
because the `-dL` reading takes the next word and no number stands there. Write
such a value with `=` (`--label=-L50001`, `--label=-dL`), which gh-paced reads
as one word.

## Budgets and the GitHub limits behind them

Each budget is a **token bucket** plus a **sliding one-hour cap**. The bucket
holds up to `burst` tokens and refills at `per_minute`. A call is admitted when
the bucket holds enough tokens *and* the cost fits under `per_hour` in the last
3,600 seconds. A call costing more than the burst is refused (see
[Request classes](#request-classes)), with one exception: a watch loop
(`GH_PACED_ALLOW_WATCH=1`), whose requests are spread over its polling
interval, is admitted on a full bucket and charged its full cost, which leaves
the bucket in debt. Later calls wait until the debt is repaid.

Default budgets, per host, per account:

| Class | per_minute | burst | per_hour | Other |
| --- | --- | --- | --- | --- |
| READ | 20 | 10 | 500 | |
| SEARCH | 5 | 2 | 150 | |
| WRITE | 2 (one per 30 s) | 1 | 30 | at most 1 write in flight per host |
| GIT_CREDENTIAL | 6 (one per 10 s) | 1 | 120 | |

### What GitHub documents

From [Rate limits for the REST API](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api):

- "All of these requests count towards your personal rate limit of 5,000
  requests per hour."
- "No more than 100 concurrent requests are allowed. This limit is shared across
  the REST API and GraphQL API."
- "No more than 900 points per minute are allowed for REST API endpoints, and no
  more than 2,000 points per minute are allowed for the GraphQL API endpoint."
  Most GET, HEAD and OPTIONS requests cost 1 point; most POST, PATCH, PUT and
  DELETE requests cost 5.
- "No more than 90 seconds of CPU time per 60 seconds of real time is allowed."
- "In general, no more than 80 content-generating requests per minute and no
  more than 500 content-generating requests per hour are allowed. Some endpoints
  have lower content creation limits."
- "These secondary rate limits are subject to change without notice. You may
  also encounter a secondary rate limit for undisclosed reasons."
- On a secondary limit: "If the retry-after response header is present, you
  should not retry your request until after that many seconds has elapsed. ...
  Otherwise, wait for at least one minute before retrying."
- "Continuing to make requests while you are rate limited may result in the
  banning of your integration."

From [the search endpoints](https://docs.github.com/en/rest/search/search):
"30 requests per minute for all search endpoints except for the Search code
endpoint. The Search code endpoint requires you to authenticate and limits you to
10 requests per minute."

From [Rate limits and query limits for the GraphQL API](https://docs.github.com/en/graphql/overview/rate-limits-and-query-limits-for-the-graphql-api):
"For users: 5,000 points per hour per user."

From [the rate limit endpoint](https://docs.github.com/en/rest/rate-limit/rate-limit):
"Accessing this endpoint does not count against your REST API rate limit." The
REST guide adds that it "can count against your secondary rate limit".

### Four hosts on one account

| Class | Four hosts at the default budget | GitHub's documented limit | Share |
| --- | --- | --- | --- |
| READ per hour | 4 x 500 = 2,000 gh calls | 5,000 requests (REST) | 40% |
| READ per minute | 4 x 20 = 80 | 900 points per endpoint | 9% |
| SEARCH per minute | 4 x 5 = 20 | 30 | 67% |
| WRITE per minute | 4 x 2 = 8 | 80 content-generating | 10% |
| WRITE per hour | 4 x 30 = 120 | 500 content-generating | 24% |
| Concurrent writes | 4 x 1 = 4 | 100 concurrent requests (all kinds) | 4% |

Two caveats keep these numbers from being a guarantee:

1. **One gh call can make several HTTP requests.** For example, `pr view` with
   many `--json` fields, or `pr checks`, can make more than one. At two requests
   per call, four hosts at their full READ budget would make 4,000 requests an
   hour, 80% of the primary limit. The account-wide feedback below exists for
   this case.
2. **gh-paced sees only calls that go through it.** A browser session, the web
   UI, GitHub Actions running as the same user, or a script with its own HTTP
   client all draw on the same limits.

The WRITE budget is the strictest. GitHub's content-creation limit is the one
with undisclosed lower per-endpoint values, and content written by a suspended
account is hidden.

## Account-wide feedback: `GET /rate_limit`

Each host's budget is local. To see the whole account's position, gh-paced
regularly runs `gh api rate_limit` and caches the result in the state file. That
endpoint is free on the primary limit, but it counts against secondary limits,
so it is paced too:

- **When it runs.** A refresh is due when there is no snapshot, the snapshot is
  at least 300 s old (`rate_limit_refresh_secs`), or 50 calls have been admitted
  since the last one (`rate_limit_refresh_calls`). It never runs more often than
  once every 60 s (`rate_limit_min_refresh_secs`), never during a cooldown, and
  only one process on the host runs it at a time.
- **Cost.** One READ token, charged under the lock before the request is sent,
  so a refresh can never push the host past its READ budget. When a refresh is
  due and the READ bucket or hourly cap has no room for that token, READ,
  SEARCH and WRITE calls wait for room (or are refused past
  `GH_PACED_MAX_WAIT`) rather than run without current account numbers. The
  refresh gives up after 20 s.
- **After a sleep.** Every admission pass re-reads the state, so a call that
  slept (for a bucket, a cooldown, or a write slot) checks the account-wide
  numbers again, refreshing first if a refresh has come due, before it is
  admitted.
- **Halving.** If the tightest relevant resource has 50% or less remaining
  (`halve_below_fraction`), READ, SEARCH and WRITE run at half their per-minute
  rate, burst and hourly cap. READ and WRITE look at `core` and `graphql`;
  SEARCH also looks at `search`.
- **Blocking.** At 20% or less remaining (`block_below_fraction`), every READ,
  SEARCH and WRITE call waits until that resource resets. If the reset is
  further away than `GH_PACED_MAX_WAIT`, the call is refused (exit 75).
  GIT_CREDENTIAL calls are not blocked: they do not use the API pools.
- **Staleness.** A snapshot older than one hour is ignored. A resource whose
  reset time has passed counts as full. Any pushback (next section) discards the
  snapshot so the next call fetches a fresh one.

Between two refreshes on one host, four hosts can spend at most about
4 x 20 x 5 = 400 READ tokens (8% of 5,000), or 200 when halved. The 20% blocking
floor therefore leaves room for calls that land before the next refresh.

## GitHub pushback and the cooldown

gh prints server refusals on stderr. gh-paced scans that stream as it passes
through, keeping a 4 KiB overlap between reads so a phrase split across two
reads is still found. It looks for:

- `secondary rate limit`, `rate limit` (including `API rate limit exceeded`),
  `HTTP 429`, the word `abuse`, `submitted too quickly`;
- `HTTP 403`, which by itself is not a rate limit (see
  [How an HTTP 403 is classified](#how-an-http-403-is-classified)), and the
  phrases with which GitHub says the account lacks permission;
- a `Retry-After: N` value (the largest one seen). It is honoured in full up
  to 31,536,000 s (365 days). A longer value, or one too long to represent, is
  never shortened: it starts a cooldown with no end time, every paced call is
  refused (exit 75) with a message saying so, and the cooldown ends only when a
  person removes `<account>.cooldown` and the `cooldown` entry of
  `<account>.json` from the state directory (see
  [Ending a cooldown by hand](#ending-a-cooldown-by-hand)). A value whose
  digits run on past the 4 KiB kept between reads cannot be read whole, and is
  treated the same way. So is one that starts its line (after blanks, or after
  the `<` marker of gh's debug output) and runs up to the end of the first
  1 MiB of stderr, which is all that the rate-limit refresh (`gh api
  rate_limit`, run by gh-paced itself) keeps; the refresh prints a warning when
  it cut either stream there.
  The same words in the middle of a line of prose, cut there, are not a header
  and start no such cooldown.

For `gh api -i/--include`, gh prints the HTTP status line and response headers
on **stdout** instead. For that form only, gh-paced also reads stdout as it
passes through, looking only inside header blocks: a 403 or 429 status,
`Retry-After`, and `X-RateLimit-Remaining: 0`. gh prints a header block as an
`HTTP/<version> <status>` line, then header lines ending in CRLF, then a CRLF
blank line. stdout itself is passed on unchanged.

- **One response (no `--paginate`).** gh prints exactly one header block, and
  it is the first thing on stdout. gh-paced reads that first block and nothing
  after it, so a response body cannot start a cooldown, whatever it contains.
  The block counts even if it is cut off before its blank line (the stream
  ended, or a line of another shape followed); see "Output cut short" below for
  what a block cut by the end of stdout keeps.
- **`--paginate`.** gh prints one header block per page, each after the
  previous page's body, so gh-paced reads every block it finds in the shape
  above. A block counts when its CRLF blank line arrives, or when the output
  ends after at least one of its CRLF header lines, or when the output ends
  inside a block that began on the first stdout line. A later page's block that
  the output cuts before its first CRLF header line is complete may be a
  `--jq` page body cut short, so it does not count, and the cooldown is
  whatever stderr gives (900 s for an `HTTP 429`). Body lines that merely look
  like a status line and headers, such as lines printed through `--jq`, end in
  a bare LF and are not treated as a header. A page body that itself contains
  that exact shape with CRLF line endings is read as one more header block and
  can start a cooldown that was not needed. gh-paced cannot tell such a body
  from a real page boundary, so this errs on the safe side.
- **Over-long lines.** A stdout line of more than 8,192 bytes before its line
  end is not kept. In a
  403 or 429 block, such a line (a `Retry-After` with thousands of leading
  zeros, or any other header that long) means the wait GitHub asked for cannot
  be read, so it starts a cooldown with no end time, as for a `Retry-After`
  over 365 days above, never a shorter one. In a 403 block with no
  `Retry-After` line, this holds only when something else says the 403 was a
  rate limit (see [How an HTTP 403 is classified](#how-an-http-403-is-classified)).
  In any other block it ends the
  block. A status line that long (HTTP/1.1 lets the server choose its reason
  phrase) still opens its block. With `--paginate` a long line needs a CRLF
  ending to count. Before the block's first CRLF header line it also needs the
  shape a short header line has: a colon in its first 8,192 bytes. A long line
  there without one is body text and drops the block. After a CRLF header line,
  a long line counts whether or not its colon is in the bytes kept, so a
  `Retry-After` already read is never dropped. If the output ends inside such a
  long line of a 403 or 429 block (one with the colon, or one after a CRLF
  header line), before its line ending arrives (gh stopped mid-write), the
  block still counts, with no end time, when it began on the first stdout line
  or already holds a CRLF header line. A later page's block
  cut inside its first header line may be a `--jq` page body cut short, so it
  does not count, and the cooldown is whatever stderr gives (900 s for an
  `HTTP 429`).
- **Output cut short.** stdout can stop at any byte. gh can be killed, and when
  the terminal or the program reading stdout goes away, gh-paced stops reading
  after the chunk it holds; a terminal can hand over a chunk that ends in the
  middle of a header line, even when gh wrote that line in one piece. So a
  header line that the output ends without its line ending is not trusted:
  `Retry-After: 17` may be the start of `Retry-After: 172800`. If the output
  ends inside a 403 or 429 block that counts (see above) before a whole
  `Retry-After` line (one with its line ending) arrived, the wait GitHub asked
  for is not known, and the cooldown has no end time, as for a `Retry-After`
  over 365 days above, never a shorter one. With one response, a cut
  `Retry-After` line in a block of any other status does the same; with
  `--paginate`, a cut last line that is not the first line of stdout is not
  read. A `Retry-After` line that arrived whole is kept
  even when the block is cut later. With one response, a last line that ends
  in CR is whole: only its LF is missing. A cut before the status code arrives
  leaves nothing on stdout to read, so stderr decides, as for a call without
  `-i`. A 403 block cut before any `Retry-After` line arrived is held to the
  same rule as an over-long line in one: it makes the wait unknown only when
  something else says the 403 was a rate limit. So `gh api -i ... | head -n1`
  on a 429, or on a 403 that stderr calls a rate limit, starts a cooldown with
  no end time; on a 403 that was a permission error it starts none.

Any limit signal (one of the phrases, HTTP 429, a `Retry-After` value, or
`X-RateLimit-Remaining: 0`) starts a **cooldown** of the larger of `Retry-After`
and 900 s (`cooldown_secs`), which cannot be configured below 900 s. An
`HTTP 403` with none of these starts no cooldown; see
[How an HTTP 403 is classified](#how-an-http-403-is-classified). During a
cooldown, every paced call for that account on that host waits
or is refused. A new cooldown only ever extends an existing one. gh's own output
and exit status still pass through. The cooldown is recorded as soon as the
signal is read from gh's output, before that output is passed on, so other
calls on the host pause at once even if the program reading this call's output
is slow or has stopped reading. The banner below is printed after gh's output
has been passed on. Pushback that a `gh-paced --drain` process reads from
stderr after gh-paced has exited (see
[What passes through unchanged](#what-passes-through-unchanged)) records the
same cooldown and prints a one-line `GH-PACED PUSHBACK` message, but it is not
written to the audit log. A cooldown with no end time ends only when a person
ends it; see [Ending a cooldown by hand](#ending-a-cooldown-by-hand).

The banner looks like this:

```text
GH-PACED ********************************************************************
GH-PACED PUSHBACK [octocat] GitHub refused or throttled `api GET repos/o/r/issues/7/comments`: secondary rate limit, HTTP 403
GH-PACED PUSHBACK [octocat] every paced gh call for this account on this host is paused for 900 s, until 3:51 AM ET
GH-PACED PUSHBACK [octocat] STOP making GitHub calls and tell your coordinator. Do not retry in a loop. Never switch accounts to continue.
GH-PACED ********************************************************************
```

Apart from `--include` header blocks, gh-paced does not scan stdout. Error text
from GitHub arrives on stderr, and stdout often carries the caller's data
(`--json` output, `gh api` responses) that may legitimately contain these words.

### How an HTTP 403 is classified

GitHub answers HTTP 403 both when an account is rate limited and when it may
not make a request at all. Only the first is pushback: a cooldown stops every
paced call for the account on the host, the git credential helper included, so
starting one for a missing permission would break every agent's `git fetch`
and `git push` for 15 minutes and help nobody. So a 403 is put in one of three
classes. gh prints GitHub's message on stderr for every failed request
(`gh: Must have admin rights to Repository. (HTTP 403)` from `gh api`,
`HTTP 403: ... (URL)` from other commands), with or without `--include`, so
stderr decides:

| Class | What gh-paced sees | What happens |
| --- | --- | --- |
| Rate limit | any limit signal above: `secondary rate limit`, `rate limit`, `abuse`, `submitted too quickly`, a `Retry-After` value, or `X-RateLimit-Remaining: 0` in an `--include` header block | the host-wide cooldown, honouring `Retry-After` (`GH-PACED PUSHBACK` banner) |
| Permission denial | none of those, and one of: `Resource not accessible by integration`, `Resource not accessible by personal access token`, `Must have admin rights`, `Must have admin access`, `Must have push access`, `must be an admin`, `must be an organization owner`, `Write access to repository not granted`, `protected by organization SAML enforcement`, `OAuth App access restrictions`, `forbids access via a personal access token` (or a fine-grained one), `Not Found` | no cooldown; gh's output and status pass through at once, with a `GH-PACED FORBIDDEN` banner saying it was a permission denial |
| Unknown | none of the above | no cooldown; only this call waits `unknown_403_backoff_secs` (default 30 s, never more than `GH_PACED_MAX_WAIT`) before it returns, so a caller retrying it in a loop cannot hammer GitHub. It waits only when gh exited with a non-zero status; a GIT_CREDENTIAL call never waits, nor does a call whose caller signalled it to stop (INT, TERM, HUP or QUIT ends the wait, and gh-paced dies by that signal). The wait is not counted in the audit record's `waited_secs` |

A rate-limit signal always wins: a 403 whose output holds both permission
wording and a limit signal starts the cooldown. Matching ignores case, and the
word `abuse` inside a path or URL (a repository named `abuse-reports`) is not
a signal. A specific permission phrase is reported in preference to the broad
`Not Found`.

One trade-off remains. With `--include`, if the program reading stdout stops
early (`gh api -i ... | head -n1`), gh can be killed by the broken pipe before
it prints GitHub's message on stderr. A 403 cut off there, before any
`Retry-After` or `X-RateLimit-Remaining: 0` header, is then unknown rather
than a cooldown with no end time, as it was when every 403 counted. Neither
the permission denial nor the unknown 403 touches the state shared with other
calls, so the git credential helper is refused only during a cooldown that a
rate-limit signal (or state recovery) started. Both are written to the audit
log as a `forbidden` record.

The permission-denial banner looks like this:

```text
GH-PACED ********************************************************************
GH-PACED FORBIDDEN [octocat] GitHub refused `api GET repos/o/r/traffic/views` because this account may not make that request (HTTP 403, "must have push access"): a permission denial, not a rate limit
GH-PACED FORBIDDEN [octocat] no cooldown was started; other gh calls on this host are not affected
GH-PACED FORBIDDEN [octocat] Do not retry it: it fails until the account gets the access it needs (admin rights, a token scope, or an app permission). Tell your coordinator if the task needs it.
GH-PACED ********************************************************************
```

A cooldown recorded by an earlier gh-paced, which started one for every 403,
stays until it ends; see [Ending a cooldown by hand](#ending-a-cooldown-by-hand)
to end one you know came from a permission error.

### Endpoints that need admin rights

Some `gh api` requests are served only to repository or organization
administrators. gh-paced refuses them before they reach GitHub (exit 64), so a
missing permission cannot even cost a request:

| Request | Methods |
| --- | --- |
| `repos/OWNER/REPO` (repository settings: edit or delete) | writes |
| `repos/OWNER/REPO/actions/permissions...` | all |
| `repos/OWNER/REPO/hooks...` | all |
| `repos/OWNER/REPO/rulesets...` | writes |
| `repos/OWNER/REPO/branches/BRANCH/protection...` | writes |
| `repos/OWNER/REPO/collaborators...` | writes, except a `DELETE` naming exactly one collaborator (anyone may remove themselves) |
| `orgs/ORG` (organization settings) | writes |
| `orgs/ORG/actions/permissions...` | all |
| `orgs/ORG/hooks...` | all |
| `orgs/ORG/rulesets...` | writes |

"Writes" are every method but `GET`, `HEAD` and `OPTIONS`, an unrecognised
method included, so a `POST` or `PUT` on `repos/o/r` is the repository's
settings rather than a call this wrapper leans on GitHub rejecting. Reads that
GitHub serves with read or push access (listing rulesets or collaborators,
reading a branch) are not refused, and neither is GraphQL. The collaborator
exemption names exactly one segment, since anyone may remove themselves and
neither `collaborators/u/permission` nor a `DELETE` on the collection itself is
somebody leaving; the prefix reading they had covered both. Renaming a branch
isn't either, but the exemption admits a POST alone, spelled out or implied by
the fields it carries: a `PUT` or `DELETE` whose last segment spells `rename`
meets the branch-protection check like any other write there. One
normaliser and one canonical reading serve every judgment of an endpoint, and
gh's `{owner}` and `{repo}` placeholders count as names. Cleaning matters
because whether GitHub's front end resolves dot segments is exactly the habit
this wrapper won't depend on: `./repos/o/r/hooks`, `repos/./o/r/hooks`,
`x/../repos/o/r/hooks`, `https://api.github.com/./repos/o/r/hooks`,
`repos//o/r/hooks`, a plain backslash path and `x/%2e%2e/repos/o/r/hooks` all
used to run past the check. Backslashes become slashes, empty segments
collapse, a `.` segment goes and a `..` segment takes the one before it with it,
stopping at the root.

Percent decoding covers the letters as well as the separators, since decoding
only `%2e`, `%2f` and `%5c` left `repos/o/r/%68ooks` an ordinary write,
`s%65arch/issues` a read and `graphq%6c` with a mutation in it a read too, and
an unreserved character's decoding is more standard than the dot-segment
resolution the wrapper already refuses to leave to the front end. What decodes
in the form a record shows is still a short, safe list — the unreserved ASCII
set, the two separators and the percent itself — repeated until nothing
changes, so a double-encoded spelling arrives where a single one does.
Everything else stays escaped there, which keeps `labels/a%20b`, a `contents/`
path and the placeholders readable and stops decoding from manufacturing a
space, a query or a control character. The judgment then goes one step further,
in the one place the admin check, the allowlist, search, GraphQL and the free
rate limit all read from. Dot and matrix segments go in every shape they can
take, a leading Enterprise prefix drops however it's spelled and as often as it
stands there, and a structural word in a structural place reads as itself
whatever case or suffix it carries, so `SEARCH/issues`, `GRAPHQL`,
`hooks.json`, `hooks;` and `hooks.` answer as the calls they spell. Paths are
case-sensitive in principle and nobody here has confirmed that a front end
honours a format suffix, but a documented call never spells one that way under
`repos/o/r/`. Only those places get that reading. An owner, a repository, a
branch, a label, a `contents/` path and a ruleset or hook id stay exactly as
spelled, which is why a label called hooks and a file called `hooks.json` keep
their meanings, and why the allowlist can still tell a branch called `Main`
from `main`. Search gets the same prefix rule as the admin check now, where
`api api/v3/search/issues` and a full Enterprise search URL each used to charge
one READ token, nothing about which depended on a front-end habit. The
normaliser also serves every record that shows an endpoint, which is why an
audit line holds the cleaned endpoint rather than the spelling you sent; an
escaped slash inside a branch name does become a separator there. Every
positional counts as an endpoint and every method counts beside it, so the
check judges each reading of the line rather than the one that won the price:
a listed call in first place can't cover an admin one behind it, encoded or
not, and an allowlist entry for a hooks `GET` doesn't cover a `DELETE`
standing beside it. The list is a convenience, not a
complete catalogue: a request missing from it that GitHub refuses for lack of
permission is still classified as a permission denial and starts no cooldown. An account that does have
admin rights there sets `GH_PACED_ALLOW_ADMIN_API=1` for that one call:

```sh
GH_PACED_ALLOW_ADMIN_API=1 gh api repos/o/r/actions/permissions
```

#### The host-local admin allowlist (scoped alternative)

Where only a few exact admin calls should ever pass — for example flipping a
repository's default branch or editing its rulesets — prefer the host-local
allowlist over the blanket boolean. The file is consumer data and never lives
in the checkout: by default `~/.local/etc/gh-paced/admin-allow`, overridden by
`$GH_PACED_ADMIN_ALLOW_FILE` or `--admin-allow-file PATH` (the flag wins). The
variable counts as unset when it's empty or whitespace, since only the flag names
a file outright, and an empty flag refuses instead. The file must be a regular
file, not a symlink, owned by the current user, with mode
`0600` or `0644`; anything else, and any malformed line, makes the file
unusable and every admin call is refused (non-admin calls are unaffected).

One entry per line; blank lines and `#` comments are ignored:

```text
PATCH repos/OWNER/REPO fields=default_branch,allow_merge_commit
POST repos/OWNER/REPO/rulesets
PUT repos/OWNER/REPO/rulesets/{id}
DELETE repos/OWNER/REPO/rulesets/{id}
```

* The method and the exact path must both match. An entry goes through the one
  canonical reading a request gets, escapes, dot segments, Enterprise prefix
  and structural words included, so an encoded or suffixed spelling of a listed
  call matches it and a copy can't drift from the classifier again. Case folds
  only where GitHub doesn't tell two spellings apart — an owner, a repository,
  an organization and a collaborator — while a branch however many slashes it
  holds, a ruleset or hook id and an unnamed tail word stay exact, so an entry
  for `branches/Main/protection` admits `Main` and neither `main` nor `MAIN`,
  and `hooks/1.json` doesn't match `hooks/1`. An empty segment in an entry
  stays malformed all the same, because your own file's `//` is a typo worth
  naming rather than a spelling to clean away silently. There are no globs:
  `*`, `?` and any `{...}` other than the single form below are malformed.
* `/{id}` is allowed only as the final segment of a `PUT` or `DELETE` on a
  `.../rulesets` path, and matches exactly one further non-empty segment.
* `fields=a,b` (at most one third token) restricts every field that endpoint
  reading sends, not the body alone: `-f`/`-F`/`--raw-field`/`--field` keys, every
  top-level JSON key of every `--input` rather than the last one or the last copy of
  a duplicate, and the parameters the whole endpoint carries must all be listed,
  and a call whose body cannot be inspected (for example `--input -` anywhere on
  the line) is refused (fail closed). Gh moves fields into the URL for a read and
  beside `--input`, so a parameter is a field in another spelling. Reading only the
  body let `repos/o/r?private=true` ride an entry that admitted `default_branch`
  alone, and anchoring the reader on a query mark then let `hooks;private=true` do
  the same work, which is why the decoded superset scan reads the whole endpoint: a
  query, a fragment, a matrix suffix, a comma, a pipe, `%00`, a colon assignment, a
  control character before an `=` and a valueless `hooks;private` all answer to the
  entry (`hooks;private:true`, `hooks/private:true`, `hooks:private%0C=true`,
  `hooks@private`, `hooks(private)`, `hooks;pri vate=true`). A non-ASCII byte stays
  in a key, so `privateé` and a bare `é` stay visible rather than reading back as
  `private` and nothing, and an empty name (`hooks;=x`) makes the field set unknown
  rather than dropping it, although an unrestricted entry still admits the call.
  Each endpoint name stands whole and under its last dotted or bracketed piece, so
  `nested[private]` and `name.private` don't answer to something else the entry
  allowed. A body bracket stays its top-level field, deliberately, because
  `config[url]=…` is how gh spells a webhook and it runs under `fields=name,config`,
  while the endpoint spelling names the piece behind the bracket too. The parameters answer per endpoint rather than pooling
  across the line, because readings are alternatives for the one call gh makes and a
  parameter on an ordinary endpoint beside the admitted one shouldn't sink it;
  GraphQL documents pool deliberately, since a body can't be assigned to a reading.
  There are costs to state plainly rather than leave to be discovered. An innocent
  `?per_page=100` beside a restricted entry refuses unless the entry names
  `per_page` too, since the reader can't tell a paging parameter from a field a
  front end might honour, and a word behind a comma in a query value is a field as
  well. Colon assignments charge a label like `priority:high` and a custom scheme in
  a value (`?name=custom:tenant/x`) as fields a restricted entry has to list, and a
  GraphQL argument like `a(b:1)` on an admin endpoint does the same. Digits behind
  a colon are a port only where a path follows them, since an authority with
  anything behind it has that slash. Digits that end the text or meet a separator
  assign instead, so `hooks;private:1` no longer rides an entry that named `name`
  alone, and a dotted `a.private:8443` answers the same way however host-shaped it
  looks. The new prices run in that direction and they're worth knowing before an
  entry refuses an innocent value: a host and port with no path
  (`?name=api.example.com:8443`, `localhost:8443`), a one-slash scheme
  (`?name=custom:/x`, `private:/true`, since one slash doesn't make a scheme here)
  and a bare `T00:00` in a value now name fields a restricted entry must list, as a
  search qualifier and an IPv6 literal's inner pieces already did.
  A host and port names two fields rather than one, whole and under its last
  dotted piece, and the refusal names every name the entry would need, where a
  name is one the reader will show: `?name=api.example.com:8443` needs
  `"api.example.com,com"`, `a.b.c.d:8443` needs `"a.b.c.d,d"`, and
  `api.example.co.uk:8443` needs `"api.example.co.uk,uk"`, while a `T00` refusal
  names `"<field>"` rather than `T00`, because the reader won't show a name that
  starts with a capital, and an implausible or shaped field becomes `<field>`
  the same way. Listing both admits the classification rather than the call. A
  real run of `?name=api.example.com:8443` still refuses at 64 before gh,
  because the target check reads it as a credential in the query, and
  `user?name=api.example.com:8443` and the same value with a path behind it
  refuse the same way; `classify` can't see that check. `localhost:8443`,
  `a.b.c.d:8443`, `T00:00`, `custom:/x` and `priority:high` all ran once listed,
  so the example here is the one that can't run rather than a general problem
  with the listing. A colon's ordinary jobs don't name a field in the shapes gh
  spells them: a time, a date and a ratio (`12:30`, `2020-01-01T00:00:00Z`,
  `16:9`), a known scheme even half-spelled, two slashes behind a colon, digits
  that end at a slash as a port does (`api.github.com:8443/repos/…`), an empty
  `hooks;:x` and `https://[::1]/repos/o/r/hooks` all stay the admitted call they
  are, because digits, an empty name and an opening bracket don't name an admin
  field. A bracketed name isn't exempt beside them, so `hooks;private[ x ]:1`
  refuses beside its `=` spelling, and a non-breaking space in a value separates
  parameters the way `%20` does, so `hooks?name=x<NBSP>y` names a valueless `y`
  a restricted entry refuses while `hooks;private<NBSP>=1` names `private`
  outright. Colon shapes that look like authorities still pass, and those are
  the stated limits of reading the shape rather than a claim about a convention
  nobody here knows: `?private:1/x`, `?private://true`, `query:1/mutation{x}`
  and `query://mutation{x}` stay admitted or reading. That isn't a promise about
  IPv6 in general, because a fuller literal's inner pieces can still name a
  field, exactly as a label does, and `graphql;:x` writes as pricing even though
  the empty name names no field here.
A branch's `=` is a field called
  `feat` for `branches/feat=x/protection`, so a restricted entry refuses it unless it
  lists `feat` beside the real field, and an unrestricted entry admits it; the entry
  has to spell the exact branch either way. A valueless suffix or a colon changes the
  path itself, and a colon can't stand in an entry's path at all, because the parser
  reads it as a scheme and refuses the file. Name the parameters the call really
  sends, or drop them. Nothing here knows which of these spellings
  GitHub honours, and the safe side of that doubt is the one that refuses. Several entries
  may name one method and path with different fields, and any one of them may
  admit the call on its own, since taking only the first refused a
  description-only call in a file that listed `fields=default_branch` first;
  their fields don't pool, so a call that needs two entries between them stays
  refused, with every reason in the refusal.

An admitted call is charged as the call was priced, which isn't always a
write: an allowlisted `GET` on hooks or Actions permissions is a READ, and
pagination prices the call an entry admits without widening the entry. It prints one
`GH-PACED ADMIN-ALLOW [account] METHOD path fields=...` line on stderr, and
is recorded in the audit log as an `admin-allow` event with the method, path,
fields and time. The record waits until the body and content checks pass,
because auditing it first left an `admin-allow` event for a call a credential
in its input then stopped, which reads in the log as an admin call that ran.
Admission can still refuse the call for its budget afterward, so the event
says the entry admitted a clean call rather than proving gh ran it. `GH_PACED_ALLOW_ADMIN_API=1` is unchanged and admits any
admin call without the allowlist. See `admin-allow.example` beside the crate
for the format with placeholder names.

### Ending a cooldown by hand

A cooldown with an end time ends by itself; wait for it. A cooldown with no end
time (a `Retry-After` over 365 days, or a wait gh-paced could not read whole)
lasts until a person ends it. End it only after checking with GitHub that the
account is no longer limited, or once you know the refusal was not a limit (a
403 for a missing permission recorded by an earlier gh-paced, for example).

The cooldown is kept twice in the state directory: in `<account>.cooldown` and
in the `cooldown` entry of `<account>.json`. Every load takes the later of the
two, so both must be cleared. `gh-paced status --account NAME`, run with the
same `GH_PACED_STATE_DIR`, `XDG_STATE_HOME` and `HOME` as your gh shim, prints
the state file's path on its `state file:` line, and the refusal message names
both files. Set `state` to that path and run this. It holds the account's lock
(`<account>.lock`, the lock every gh-paced process takes) while it removes
`<account>.cooldown` and sets the entry to `null`, so no paced call reads or
rewrites the state halfway through:

```sh
state="$HOME/.local/state/gh-paced/octocat.json"
flock -w 30 "${state%.json}.lock" python3 - "$state" <<'EOF'
import json, os, sys, tempfile
state = sys.argv[1]
try:
    os.remove(state[:-len(".json")] + ".cooldown")
except FileNotFoundError:
    pass
with open(state) as f:
    s = json.load(f)
s["cooldown"] = None
d, name = os.path.split(state)
fd, tmp = tempfile.mkstemp(dir=d, prefix="." + name + ".clearing-")
try:
    os.fchmod(fd, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump(s, f, indent=2)
    os.replace(tmp, state)
except BaseException:
    os.unlink(tmp)
    raise
EOF
```

If `flock` gives up after 30 s, a gh-paced process is holding the lock; run the
command again. Then run `gh-paced status --account NAME` again: it prints
`cooldown: none`, and paced calls are no longer refused for the cooldown. What
the command leaves behind:

- No `<account>.cooldown` file (the next pushback writes a new one), and
  `"cooldown": null` in `<account>.json`, readable and writable by you alone
  (mode 0600) whatever your umask. The new content is written to a fresh
  `.<account>.json.clearing-<random>` file beside it and renamed over
  `<account>.json` at the end. If a step fails with a Python error, the
  command removes that file and `<account>.json` is unchanged. If the command
  is killed (TERM, KILL, or a closed terminal) before the rename, the file can
  be left behind with `<account>.json` unchanged; gh-paced ignores such a file,
  and it is safe to delete.
- Everything else in `<account>.json` as it was: the buckets and hourly windows
  (the calls of the last hour still count), the in-flight writes, and the
  refresh bookkeeping. The cached `GET /rate_limit` numbers were normally
  dropped when the call that met the pushback finished, so the next refresh
  fetches new ones (see
  [Account-wide feedback](#account-wide-feedback-get-rate_limit); at most one
  every `rate_limit_min_refresh_secs`, 60 s by default).
- The audit log as it was, with its `pushback` and `refuse` records. The
  clearing is not recorded: gh-paced does not see it.

Do not remove only one of the two: removing `<account>.cooldown` alone leaves
the entry in force, and clearing the entry alone brings the cooldown back from
`<account>.cooldown` at the next load. Do not delete `<account>.json` instead:
with no state file the next call starts from full buckets and forgets the calls
of the last hour. A call that met the pushback and is still running records
the cooldown again when it finishes, and a `gh-paced --drain` process still
copying a call's stderr records one again if it reads another limit signal, so
clear the cooldown after that call has exited, and check `status` afterwards.

## The write content guard

GitHub issues, comments and pull-request descriptions are for short notes that
people read. They are not a place to store logs, archives or encoded data.
Before running a WRITE, gh-paced reads every body source:

- `pr`/`issue` `create`, `comment`, `edit`, and `pr review`: `--title`,
  `--body`, `--body-file` (including `-` for stdin), and the short forms;
- `pr merge`: `--subject`, `--body`, `--body-file`;
- `pr`/`issue` `close` and `reopen`: `--comment`;
- `release create/edit`: `--title`, `--notes`, `--notes-file`;
- `gist create` (its files and `--desc`) and `gist edit` (`--add`, `--desc`);
- `label create/edit` and `repo create/edit`: the name and description;
- `secret set`/`variable set`: `--body`, `--env-file`, or stdin;
- `gh api -f/--raw-field`, `-F/--field` (including `@file` and `@-`), and
  `--input FILE` (including `-`). A JSON request file counts at its full size,
  and every string inside it is also scanned after JSON decoding, so a `body`
  field is caught however it is escaped;
- `gh workflow run -f/-F` and `--json` (stdin);
- for a command gh-paced cannot see into (an extension, a shell alias, an
  unknown command, a word beneath one of gh's groups that is not one of gh's
  commands, and `extension exec` and `copilot`, which hand their arguments to
  another program), every argument, flag-shaped or not (`--payload=<text>`,
  `--repo <text>`, `-- <text>`), and every occurrence of a repeated flag
  rather than only the last, because that program may pass any of them to a
  body flag;
- for one of gh's own aliases, whatever its expansion sends: gh-paced expands
  the alias itself and runs gh with the expansion (see
  [gh's own aliases](#ghs-own-aliases)), so the expansion is checked, and its
  body files snapshotted, exactly as if it had been typed;
- text typed in the editor gh opens for a write (see
  [Text written in gh's editor](#text-written-in-ghs-editor));
- for any other write, `--body`, `--body-file` and `--input`.

Whether a flag takes a value if it stands on the command there comes from the
broader arity table, the same one the target parser reads, with `gh api` going to
its exact parser. The body tables used to carry that fact another time, and the
copies disagreed wherever a flag is a boolean on one command and a value on
another, so `secret set S -u -b <secret>` let `-u` swallow the `-b` and put
the secret in the audit in full, while `repo edit --template -d <12,000 bytes>`
ran uninspected. This scan asks that broader table rather than the priced
inventory on purpose,
since inspecting and redacting what stands behind a `-b` on a read is the safe
direction here, while the priced limit scan may not let that same letter hide a
limit; [Request classes](#request-classes) says why they differ. A name the body
table doesn't list still never takes the next word in this scan, because reading
that word as a flag can only inspect and redact more.

Every body file is first copied to a private snapshot (see
[State](#state-the-audit-log-and-status)), and the guard and gh both read the
copy. A file that cannot be copied (missing, unreadable, or larger than 64 MiB,
a cap that applies even with `GH_PACED_ALLOW_LARGE_BODY=1`) is refused with
exit 65.

It refuses the call (exit 65), before anything reaches GitHub, when any of these
conditions holds:

- the sources total more than **8,192 bytes** (`max_body_bytes`; a config file
  may lower it to as little as 256, never raise it), with duplicate copies of
  an api input or field measured by the largest copy under each key;
- any source contains **base64-looking content longer than 1,000 characters**
  (`max_base64_run`; a config file may lower it to as little as 100, never raise
  it), raw or after the escapes decode wherever they stand;
- a source **reads as a JSON document and doesn't parse as it**, holds JSON
  inside a string that a level of which doesn't parse, or is or opens with a
  container holding a number outside the finite range, so nobody can say what
  its strings hold or the parser couldn't hold the number.

Every copy of an api input or field answers, because which copy gh sends is its
habit. The credential check always read every `--input` and typed field while
this guard kept only the last source per key, so an escaped payload in the first
of two inputs, or of two fields under one key, ran beside the token in the same
place that refused. The copies are alternates rather than extra bodies — a
workflow run's repeated field key keeps its copies too — so the size limit
measures the largest copy under each key instead of adding up bodies gh can't
all send at once, while everything else the call sends adds up. A scalar flag
elsewhere keeps pflag's rule outright: a scalar flag's last occurrence is the one
gh reads, and an overridden issue body file stays overridden. An alias's
arguments aren't alternates either, since an alias may hand every one of them to
a body.

The decimal edge is `f64::MAX` itself, the way hex already answered it, and the digits
answer for it in either build. Plain serde's edge depended on the spelling — it rejected
the maximum written out and the integer just under it while running the same values with
an exponent — and the workspace build turns on arbitrary precision, which rejects nothing,
so the per-package build and the build production ships disagreed. The maximum now runs
however it's spelled, in a document, alone, in a loose container, behind a tail, in a
range and inside a stringified level, and anything past it refuses, one sticky digit
included, with syntax errors around the number still serde's to judge. A float is a number
in either build beside that. Arbitrary precision handed every float over as a map, so an
ordinary `{"x":1.5}` refused in the workspace build and a float among GraphQL variables
overflowed the stack; the reader takes that map back only when its string is one in-range
JSON number whole.

Every JSON entry point judges numbers from their digits, and it doesn't stop at range any
more, so one build answers whether a config, state file, cooldown, rate-limit snapshot or
audit line loads. An exact zero meets serde as `0` when it was spelled as an integer and
`0.0` when it carried a dot or an exponent, which means a snapshot with `"remaining":-0`
stands with nothing left and blocks the call in both builds instead of warning in one and
refusing at 75 in the other, `"rc":-0` prints `rc=0`, and `-0.0` stays a float a typed
integer still refuses; a nonzero spelling that underflows keeps its sign, so `-1e-999` is
still `-0.0` in a value. The seats that read a value — the snapshot, an audit line, and the
config keys this version doesn't know — take the body reader's own private-number helper
beside that, so exactly one pair carrying one in-range number whole is that number and
everything else is the object somebody wrote:
`{"future":{"$serde_json::private::Number":"hunter"}}` loads with its warning, an unread
snapshot key can't lose the snapshot, `"limit":"5000"` in the map gives 5000, and an audit
line doesn't vanish, while extra keys, a repeated key, `"01"` and `"1e999"` stay objects and
an escaped key answers as the plain one does. Typed fields stayed serde's on purpose, since
the same map in a duration, a version or a stored limit still refuses as a map and the file
reading didn't need a second way to spell a number. A raw-value map is an ordinary key too,
which matters in the full workspace rather than the combined run, since serde would
otherwise parse it as an embedded document there.

Rounding is the part normalising couldn't reach, because serde's default parser doesn't
always round-trip the shortest spelling of the number it should return, so gh-paced declares
`float_roundtrip` in its own manifest and every float is the nearest `f64` in either build.
An ulp therefore doesn't decide anything: `halve_below_fraction:1.00000000000000011` loads
as 1.0, `0.49999999999999997` refuses with the value it is, and a `per_minute` of
`0.12345678901234567` prints the same digits in JSON and in the text table. Declaring the
feature also let the magnitude-308 rewrite go, since serde now reads the maximum written out
correctly by itself, and that changes a price an earlier version named: numbers of at least
`1e308` keep their distinction now, so a cooldown at `1e308` keeps its own value and only
the maximum itself is no end time, while positions after a huge number point into the
document somebody wrote rather than a rewritten one. A known field doesn't always refuse
them, either. Durations and fractions refuse a huge number for their own range, with its own
value in the error, but class rates clamp with a warning in the safe direction — read,
search and write meet ceilings of 900, 30 and 80 a minute and a burst meets ten minutes of
the rate that stands after that — and git credentials have no documented ceiling at all, so
a rate and burst at the maximum both stand with no warning. A huge negative bucket level
shows its level and a real wait beside those, where it once showed `null` and "now" while
the paced call refused. Integers past `u64` and long decimals hold an `f64` rather than
their spelling, keys sort at every depth with a repeated key keeping its last value, and
string contents that merely look like these shapes keep their bytes. Output order doesn't
depend on the workspace either: status prints its classes in paced order — read, search,
write, git_credential, the order production already printed — and a shipped test now holds
the whole report as exact JSON and exact text from a shuffled fixture, which the suite
didn't have at all.

A JSON-shaped source answers wherever it stands, not only on `--input`, because a field
file or a body file can carry the same escaped string, and the reader is the
duplicate-aware one, since an escaped first `body` beside a small second one is still
data gh sends. When it doesn't parse — one level past the parser's recursion limit
(a valid array at 127 levels parses and runs; 128 doesn't), NDJSON, a second
document or document furniture with trailing text, a byte order mark, invalid
UTF-8 beside a document, a number outside the finite range, JSON5 — the guard
refuses it as uninspectable rather than falling through to the raw scan as clean
text. Invalid UTF-8 in prose isn't a document, though, and the guard doesn't
claim it as one. The guard asks the shared reader, whose loose grammar covers the
comments, unquoted and hyphenated keys and single quotes this guard used to keep
a second, narrower JSON5 shape for; that second shape is gone, since an unquoted
key was all it ever asked for and it would now re-claim the prose the shared
reader just freed. A prose answer doesn't stop the guard inspecting, which is
what makes loosening the shape safe rather than a shelter. The escapes decode
wherever they stand, in a prose container, a table, a fence or behind a heading
included, so only a decoded run past the limit counts and clean prose doesn't
pay for the inspection. A run split across two strings or joined with a `+` isn't
one run, which is the same limit the raw scan has always had. The decoding runs
through up to 24 passes — `\u` with surrogate pairs, `\u{…}`, `\U`, `\x`,
octal, percent, numeric HTML entities, line continuations — so `["<escaped>"]
and then prose`, `[x, "<escaped>"]`, `{"a": x, "body":"<escaped>"}` in either
order and a payload behind a heading refuse for what they decode to, while an
unknown escape stays exactly as written and `\d` in a regex doesn't join the
runs around it. A number outside the finite range refuses when it stands alone
as the whole source or inside the container a source opens with, and an
apostrophe isn't a quote and an address isn't a comment. `[don't, 1e999,
can't]`, `[https://example.com, 1e999]`, `[//cdn.example.com, 1e999]`, `[a//b,
1e999]`, `{a: don't, b: 1e999, c: can't}`, a marker in a path, a marker in a
protocol-relative path and a number behind a tight comment therefore refuse for
the number on every write route, while a number genuinely inside a string or a
real `//` or block comment beside a value still runs. Two dots are a range or an
ellipsis rather than a fraction, and a dollar sign is money, so `[x, 1..1e999]`,
`[...1e999]`, `..1e999`, `a..1e999`, `1..-1e999` and `[costs $1e999]` (`$$`,
`$-` and `$.5e999` included) refuse where `x.1e999`, `v1..v2` and `1.2.3` run,
and the digits answer for the edge behind both. Hex, binary, octal and
underscore-separated literals answer beside decimal, through one number scan the
shape reader and the walk share, because two scans are how a hex float was a
number in one reader and punctuation in the other. A fraction and a binary
exponent belong to a base literal, so `[x, 0x1.8p9999]`, `0x1p1024`,
`0b1.1p9999` and `0o7.7p9999` refuse where hex and decimal literals already
answered beside each other, while a bare `0x1.8`, `0x1.8p3`, `0x0p9999` and the
exact `f64::MAX` in hex run, since a base literal's bits and exponent say where
it stands without a parse and one bit behind the maximum refuses. Reading the
same pieces in binary and octal costs ordinary text nothing, and a dot with
another dot behind it stays a range in every base. Underscores go where Rust
allows them, so `1_000e999`, `1__000e999`, `1_e999`, `1e_999`, `1e999_` and
`0x__1p9999` refuse; an underscore opening the whole token or standing just
behind a dot isn't one of these, since no language this reader follows writes
`_1e999` or `1._5` as a number, and `[x, _1e999]` and `[x, 1._5e999]` are the
stated price of that line. A word character in any script makes a number part of
that word, so `1e999µs` is a duration the way `1e999ms` is, `1e999_ms` and
`0x1p9999ms` stay words and `é1e999` stays one too. Spacing answers before that
word test, because the Hangul and Egyptian blanks are alphanumeric in Unicode: a
blank inside a loose container separates a number exactly as the same blank in
front of one does, so `[x,<U+3164>1e999]`, its U+115F, U+FFA0 and U+13441
spellings and `[x, 1e999<U+3164>]` refuse, where the interior spelling travelled
although the one in front refused. Quotes need the boundaries
a string token is written with, so `don't`, `users'`, `O'Brien` and `6'2"`
aren't strings however many of them a container holds, `'don't'` reads whole
because a contraction inside a string isn't its end, and `'tis, 1e999, 'twas`
stays two elisions rather than one string sheltering the number behind the next
quoted word. An apostrophe isn't a quote at either end beside that. Where an
elision stands in front of a plural possessive — `[x, 'tis, 1e999, users']`,
`[rock 'n roll, 1e999, dogs']`, `'cause` and `'90s` and the curly spellings
included — the reader doesn't pair the two, because no string stands there.
Neither end decides alone, so `'tis 1e999 today'` and `'the 1e999 users'` stay
strings somebody quoted. A quotation that really does open with an elision and
close on a plural pays for that, and an elision the list doesn't know can still
pair with a possessive behind it; the list is the class English actually
writes this way rather than a guess at every dialect. Curly quotes (`‘…’`,
`“…”`) nest, with `’` between letters staying an apostrophe, a Python prefix
(`f'…'`, `rb"…"`) counts as the string it is where a contraction's suffix beats
the prefix (`u's` and `f's` are words), and backticks keep their reading across
lines. The walk decides strings, brackets and numbers for itself and takes its
comment boundaries from the credential index's reader, carrying that reader's
address state as it goes, which is what leaves `https://`, `ftp://`, `file:///`,
`a:b//c` and `a//b` as punctuation it reads past. Its opening position comes
from the shape reader, which now knows that reader's whole marker list in front
of a document and between documents, carriage return included, as the identity
section states. A protocol-relative address stays an address too, because its
slashes stand exactly where a comment's would. An authority answers as an
authority, in every spelling one takes: an international or percent-encoded
host (`//café.com`, `//中文.com`), an emoji domain, userinfo with or without a
password (`//user@e.com`, `//user@intranet`), a port, a trailing dot, an
underscore, slashes past the second, a bracketed IPv6 host, a path, query or
fragment, and a bare intranet host standing as a list's item (`//intranet,`). An
emoji sequence stays whole inside one, since a zero-width joiner, a variation
selector, a keycap and a subdivision flag's tag characters are spacing
everywhere else and wrong inside `👩‍💻.com`, so flags, skin tones, digit keycaps and a joined profession read as authorities, a bare
`//😀,` included, and an address already running doesn't end at one; a `#️⃣` or `*️⃣` host
comments instead, since the `#` ends the authority and `*` isn't a host character, and no
resolver would take either host. The pictographic class is the pictographic
blocks rather than the Emoji property point by point, which is cheaper than
carrying a table that goes stale, so a trigram, a chess king or a black square in one of those blocks reads as a host where
it stands as one; currency and mathematics (`//€.com`, `//∑.com`), a plain arrow and
punctuation don't, and a symbol with
words behind it still comments, because the authority test decides rather than
the class alone. A run of slashes is
one marker or one path however long it is, so `[a///b, 1e999]` doesn't hide the
number. A balanced bracket pair belongs to an address's path, which keeps a
parenthesised title (`(computing)#fragment`), an IPv6 host (`[::1]/x`), a URI
template (`{id}`) and a comma inside the pair inside one address, and the `/*`
behind the close shelters nothing; an unmatched close is still the delimiter
prose put around an address. The span list stays
quote-blind on purpose and the walk doesn't ask it at all: the bare `["/*", /*
1e999 */ 1]` refuses, but for the content shape rather than the number, since
the walk finds no number in it and the prose spelling `[x, "/*", /* 1e999 */ 1]`
runs.

The honest edges belong beside that. A string written tight against letters
isn't a string token here, and neither is one holding an unescaped quoted word
of its own, so `['1e999'ms]` and `['users' 1e999']` refuse for a number somebody
meant as text. The walk reads an address rather than skipping it, so a number in
its own path or query refuses too. The prices sit where the ambiguity does. A
comment written tight against a domain or tight in front of a comma,
`//example.com, …` or `[x,//note,1e999]` (65), reads as the address it looks
like, while a spaced `// note` and a plain `//note` with words behind it still
comment, and a number genuinely inside one still runs. A quote or an angle
bracket still ends an address, since no address spells those unencoded, so
`[https://e.com/'a'/*,1e999]` runs. Unicode spacing in front of a container
answers from the one spacing definition, controls aside: `\x01[1e999]` travels.
The walk asks the shared reader only about `//` and `/* … */` inside a container,
because those are the
comments a container can hold: a `#` inside a bracket isn't a comment for the
walk, and neither are `;`, `%`, `--`, `<!-- -->` or `(* *)`, so `[1 # 1e999]`
refuses in every one of those spellings while `[x, // 1e999` with `1]` on the
next line runs, and a number between a nested block's first closer and its
matching one stays inside the comment (`[x, /* /* c */ 1e999 */, 1]`). A mismatched bracket doesn't end the walk before the number
either: `[{] 1e999]`, `[(] 1e999]` and a number past `f64::MAX` behind a mismatched bracket refuse on every write route, where the maximum itself runs there, and an out-of-range number in a sentence behind a mismatched
opening container refuses because nobody can name where that container ends,
while the same sentence behind a clean close runs. A plain container closing
into prose has its strings inspected, so `["[1e999]"] tail` refuses. A loose
container's strings aren't inspected as strings, with the one exception the
identity section states: `['[1e999]'] # note` travels, while a quoted mapping
value (`{'a':'[1e999]'} # note`) meets the line reader and refuses at 64 on an
api route. A number mentioned in a sentence or in a fenced example is prose, and
a string's contents aren't numbers on their own, so `[1e999] is what it
returned`, `[1e999] # a note`, a lone `1e999`, `[x, 1e999]`, a log date beside
one and `{"body":"[1e999] is what it returned"}` refuse while `the value 1e999
overflowed`, a fenced `[1e999]`, `{"a":"1e999"}` and a heading example run. A
heading frees the shape and the number under it, not the strings of a strict
container on the api routes, and a blockquote or list fence is a fence now;
those spellings stand in the identity section. An indented code
block isn't a fence here, because four spaces and a tab are JSON spacing on
every route, so an indented `{"a":1,}`, an indented `[1e999]` and a whole
indented `{'a':1}` refuse where the fenced spelling runs, while indented text
after a paragraph and an indented loose container with a label run.

UTF-16 or UTF-32 in either endianness goes back through the same shape questions
rather than getting a third. A byte-order mark names the encoding, so marked
text decodes whole however many units don't fit the ASCII pattern, clean prose
and a plain comment in all four encodings included, and the decoded text meets
the same questions as UTF-8: two CJK characters in front of `[1e999]` or
`{"a":1,}` travel the way words in front of a container do, as an issue and a
field file alike, while a CJK string inside the container and an escaped run
behind the same prefix answer as their UTF-8 spellings do, and spacing the
decoders once didn't list — a marked U+2028 or U+200C in front of a container —
is spacing now rather than `?`, and both UTF-16 decoders judge a surrogate pair
as the scalar it spells, so astral spacing reaches the predicate in either
width. Whether a front end would decode those bytes is
inference, and a marked payload still refuses; a marked wide nested-null field
file refuses at 64 where its UTF-8 spelling runs. Unmarked bytes are wide text
when at least half their units carry the pattern, spacing in the endianness a
position names counting beside the ASCII shape and a surrogate pair counting for
both its units, and no unit gets a vote of its own beyond that count, the first
included. Two zero-width spaces, eight or a hundred of them, twenty Egyptian
format characters, a CJK word or an emoji in front of a payload therefore don't
hide it, and the route no longer decides whether anyone saw a container behind
spacing alone. Bytes whose units mostly don't fit — a mostly CJK document,
sparse binary, zero units included — aren't read as wide text at all. Spacing
is spacing and a word is
a word in every encoding, so two zero-width spaces won't shelter a container and
two CJK characters in front of one are prose; unmarked UTF-32 zero-width spacing
in front of a broken document answers 65 here rather than 64. Recognised wide JSON refuses clean or not. That's a claim about containers and shape rather
than about credential reading, since wide prose carrying a plain `token:` still runs where
its UTF-8 spelling wouldn't, and probes are what showed it.
The guard also follows JSON inside a string the way the credential check already did,
arrays, mixed nesting and duplicates included, because decoding one level let
`{"data":"{\"body\":\"<escaped>\"}"}` run through an input, a field file and an issue
body alike. Sixteen stringified levels aren't reachable through any route,
because the 8,192-byte size limit answers first: a clean
`{"body":"plain words"}` nest runs at nine levels (4,173 bytes) and refuses for
its size at ten (8,276), and the smallest chain there is, `[]` in arrays, runs at
eleven (4,118) and is too big at twelve (8,216). The sixteen-level bound stays in
the code as defence in depth and fails closed, but nothing a caller can configure
gets near it, so this guide shouldn't say sixteen levels run and the seventeenth
refuses at 65. A config file may only lower the size limit, which is why no
configuration reaches the bound either. The credential check's own recursion
isn't bounded that way. Ordinary prose doesn't pay a shape price beyond the furniture the identity
section states, and clean prose doesn't pay for the escape inspection either,
since only a decoded run past the limit counts: a log date or a version bracket
(`[2024-01-01] ERROR…`, `[10:30] …`, `[1.2.3] …`, `[::1] …`), a plain container
closing into prose (`[1] First…`, `[true story]`, `[2024]`, `{} is what the API
returned`, a checkbox, `[[1]] nested…`, `{3:2} aspect ratio`), one container
with only a comment around it, plain or loose (`[] # no labels came back`,
`{'a': 1} # the dict it printed`, `['bug','ui'] # the labels`, `[NaN] # a note`,
`# Title` with `[1]` behind it), `{owner}/{repo}`, `{ viewer { login } }`, a
GraphQL alias, clean JSON under a Markdown heading, a fenced `Log:` line or
Python snippet and a Markdown link all run. `{"a":1} is what came back`, `[1,2,]
in the docs` and a whole `{count: 2}` don't, on any route. `Log: {"a":1,} was in
the middle.` and a pasted `x = {'a': 1}` belong to the api routes rather than to
this guard's list: both refuse at 64 as a field file, `--input` and a JSON body
string and run as an issue, because the guard reads only the container a source
opens with.
An api source
meets the
credential check before this guard, so a shape the shared reader claims refuses
there at 64 rather than here; this guard is what a non-api write body and the
size, escape and opening-number questions meet, and it belongs to writes alone.
A lone or opening-container number on an api write therefore answers here at 65
where no credential or document shape claimed it first. Issue and
pull-request body files meet only this guard, so don't read a clean answer here as a
credential check. A source the guard itself truncated already refuses for its size, and
it doesn't also claim the whole file wouldn't parse. Send valid JSON, or plain text that
doesn't read as a JSON document; `GH_PACED_ALLOW_LARGE_BODY=1` skips this guard,
as it does the size and base64 checks, although it doesn't skip the identity section's
credential check on an api body.

Base64-looking content is either of:

- one unbroken run of base64-alphabet characters (letters, digits, `+`, `/`,
  `=`, `_`, `-`), whatever it contains. A long hex dump, a lower-case-only
  encoding, and a long ruler of dashes all count, so nothing long slips through
  as a "word";
- a block of consecutive lines, each at least 20 characters and made only of
  base64-alphabet characters, counted together, whatever they contain. The
  usual 64- and 76-column wrapping therefore does not hide an encoding;
- a block of consecutive base64-alphabet lines of any width that all have the
  same width, except that the last may be shorter, counted together. This is
  the shape of an encoding wrapped at a fixed column, so wrapping at 16 or 8
  columns does not hide one either. Lines of differing widths, such as a list
  of test names one per line, do not form this kind of block;
- a block of consecutive base64-alphabet lines, each at least 4 characters and
  each holding at least one upper-case letter or made of one repeated
  character, of any widths, counted together. Standard base64 has an
  upper-case letter on nearly every line (and the encoding of zero bytes is
  all `A`), so an encoding wrapped at varying narrow widths (16, then 12, then
  16) forms this block, and so does a run of `/` (bytes 0xFF). A list of
  lower-case identifiers or hex hashes one per line does not. A list of
  mixed-case or upper-case names one per line (`CamelCaseTestName`) does,
  once it passes the limit. A line that has no upper-case letter and is not
  made of one repeated character ends this block. So an encoding wrapped at
  varying widths under 20 columns whose lines lack an upper-case letter
  (lower-case base32 or hex, or base64 that happens to have none, such as
  `abcd` repeated) is not counted by any of these shapes. Lines that are each
  one repeated character (`aaaa`), and upper-case base32 or hex, are counted.

Lists can match these shapes too. Bare commit SHAs one per line are refused at
26 or more full 40-character SHAs, or 143 or more 7-character short SHAs; a
column of 4-digit numbers one per line is refused at 251 lines; 59 or more
17-character mixed-case names one per line are refused. Put a word on each line
(`<sha> fix the parser`), or point at a commit range, instead.

These shapes are a guard against an accidental upload, not a proof. An encoding
broken up by spaces or punctuation is not seen, and neither is one wrapped at
varying widths in lines of under 4 characters, or one wrapped at varying widths
under 20 columns whose lines lack an upper-case letter (lower-case base32 or
hex, say), unless each such line is one repeated character.

The refusal names every reason that applies. Files are read only up to the
limit plus one byte, so a very large file is reported as "at least" that size:

```text
GH-PACED REFUSED [octocat] content guard: write body is 9000 bytes across 1 source(s), over the 8192-byte limit
GH-PACED REFUSED [octocat] not running `issue comment` (exit 65)
GH-PACED REFUSED [octocat] GitHub text is for short human notes. Keep evidence on the host and post a pointer (path + sha256, a tracked file, or a commit).
```

`GH_PACED_ALLOW_LARGE_BODY=1` skips the content guard for one call (the size and
base64 checks, and the refusals in the next subsection; the 64 MiB snapshot cap
still applies). Use it only for genuinely human-written long text, such as a
long design comment, and never for encoded or machine-generated payloads.

### gh's own aliases

gh expands an ordinary alias (the `aliases:` section of gh's `config.yml`)
inside its own process: with `upload: api -X POST repos/o/r/issues/$1/comments
--input -`, `gh upload 7` sends stdin as a comment, and with `w: run watch 99`,
`gh w` is a watch loop. So gh-paced reads gh's aliases the way gh does, expands
the alias (`$1`-style placeholders, leftover arguments appended, aliases of
aliases followed up to 5 deep), and runs gh with the expanded command line.
Classification, budgets, the watch rules, the content guard and the snapshots
all apply to the expansion, and gh is given the expanded command line instead
of the alias name. `gh-paced classify` shows the expansion on an `alias:`
line. gh reads its configuration again when it runs; see
[Limitations](#limitations) for what that leaves open.

gh's configuration file is found the way gh finds it: `$GH_CONFIG_DIR`,
`$XDG_CONFIG_HOME/gh`, or `$HOME/.config/gh` (a path relative to the working
directory when `HOME` is empty). A missing or empty file means gh's single
default alias, `co: pr checkout`. An alias name is placed the way gh adds it:
beneath gh's own groups only (`issue publish`, `cs mine` beneath `codespace`),
never in place of one of gh's commands, and it is found after flags gh skips
while looking for a command (`gh issue -R o/r publish`). A quoted last word
with a space in it is invoked by its first word, as gh names the command
(`"issue 'publish now'"` runs as `gh issue publish`). An installed extension
wins over a root alias of the same name, as in gh: the extension runs.

A shell alias (`!...`) is passed to gh by name and charged one WRITE token; gh
runs it with `sh -c`, and any `gh` it runs is paced only if that `gh` resolves
to gh-paced (see [Limitations](#limitations)).

When gh-paced cannot be sure which command gh would run, it refuses instead of
guessing:

- gh's `config.yml` cannot be read, is larger than 1 MiB, or uses YAML that
  gh-paced does not read (tags, anchors, merge keys, nested collections, tabs
  in the indentation, a key set twice, a byte order mark after the first
  character, the NEL, LS or PS line separators, control characters, a `---`
  or `...` document marker after the first setting), or one of `GH_CONFIG_DIR`,
  `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `HOME` is not UTF-8: every command
  line that names a command is refused with exit 78, gh's own commands and
  installed extensions included, because any of them can be an alias in that
  file (gh adds `help` after the aliases, a quoted name such as `"'pr x'"`
  gives gh a second `pr`, and an alias named like an extension runs when gh
  registers no extensions). Only a line naming no command, such as
  `gh --version`, still runs. That includes `gh auth git-credential`, so git
  cannot use gh as its credential helper until the file or variable is fixed;
- the position of the alias name depends on whether an unfamiliar flag before
  it takes a value (`gh issue --some-flag publish`): exit 64; put the alias
  name right after the command words;
- two aliases with the same name and different expansions, an alias whose
  name gives gh a second command of the same name (`"issue 'view all'"`
  beside `gh issue view`, or `"'myext now'"` beside an extension `myext`), an
  alias named like an installed extension that gh might not register (gh
  registers no extension when one entry of its extensions directory cannot be
  read; gh-paced is sure only when every `gh-*` entry is a directory without a
  `manifest.yml` or a symbolic link), any root alias when the extensions
  directory cannot be listed, an alias named `help`, an alias beneath a word
  gh-paced does not know as one of gh's commands, aliases nested more than 5
  deep or in a loop, or an expansion gh would reject for these arguments (a
  `$2` with one argument, an open quote): exit 64. The refusal names the alias
  but not its expansion, which can hold a body.

### Bodies gh composes itself

Some write forms make gh build the body after gh-paced has run, from a source
neither the argument check nor the editor guard sees. These are refused with
exit 65 unless `GH_PACED_ALLOW_LARGE_BODY=1` is set, which skips the whole
content guard:

- `pr create` / `issue create` with `--template`/`-T`, `--fill`,
  `--fill-first`, `--fill-verbose`/`-f`, or `--editor`/`-e`;
- `pr comment` / `issue comment` with `--editor`/`-e`;
- on a terminal, these forms that prompt for the body: `pr create` without
  `--body`/`--body-file` (or `--web` or `--recover`), because it offers a body
  composed from the branch's commit messages and submits it without opening an
  editor if the author just presses Enter; `pr comment` / `issue comment`
  without `--body`/`--body-file` (or `--web` or `--delete-last`); `pr review` without
  `--approve`, `--request-changes`, `--comment` or a body; `pr edit` /
  `issue edit` with no flags; `release create` without `--notes`,
  `--notes-file` or `--generate-notes`;
- `release create --notes-from-tag` (gh reads the tag's annotation or commit
  message after gh-paced has run and sends it as the release notes);
- `gist edit` without `--add` or `--remove` (it opens an editor or replaces a
  file gh reads later).

Two interactive forms are no longer refused, because the text the user writes
reaches gh only through the editor, which the editor guard checks: an
interactive `issue create` (its body) and an interactive `pr merge` (the merge
commit message, when the user chooses to edit it).

Boolean flags count by their value, as gh reads them: `--editor=false` is not
the editor form, and `--web=false` is not the web form.

The fix is always to write the text first and pass it with `--body` or
`--body-file`.

### Text written in gh's editor

For every WRITE, gh-paced sets `GH_EDITOR` (which gh prefers over every other
editor setting) to `gh-paced --edit-guard <account>`, and puts the editor you
would otherwise have had in `GH_PACED_EDITOR`. That is gh's own choice, in
gh's order: `GH_EDITOR`, the `editor` key of gh's `config.yml`, `GIT_EDITOR`,
`VISUAL`, `EDITOR`, then `nano`. When gh opens an editor, it runs the guard,
which runs your editor on the same file, waits for it, and then checks the
saved text with the same size and base64 limits as any other body. The size
limit is shared with the command line: gh-paced passes the number of body bytes
the arguments, files and stdin already used (for example a `--title`) to the
guard in `GH_PACED_BODY_BYTES_USED`, and the text saved in the editor (every
file gh opens in that editor run, together) is checked against what is left.
It is not one allowance for everything the call sends: a title or other answer
gh prompts for on the terminal is not counted, and if gh opens the editor more
than once in one call, each opening is checked against what the command line
left, not against what an earlier opening used. A value in
`GH_PACED_BODY_BYTES_USED` that is not a byte count is refused (exit 78). If
the text passes, gh carries on as usual. If it fails, the guard prints a `GH-PACED REFUSED`
banner, keeps a private copy of the text in the state directory as
`<account>.refused-edit.<nanoseconds>.md` (gh deletes its own file; at most the
first 1 MiB is kept, and the banner says when the rest was not copied), and
exits 65. gh then abandons the command, sends nothing, and exits with its own status
(usually 1), not 65.

A gh-paced started inside another one's gh keeps the outer guard rather than
wrapping it again. If gh-paced cannot find its own executable, the editor is
replaced by a command that refuses with exit 65, because the text could not be
checked.

What the editor guard does not cover is listed under
[Limitations](#limitations).

## Waiting and refusing

When a call cannot be admitted yet, gh-paced works out how long to wait. That is
the longest of: the cooldown, the account-wide block, a free write slot, the
bucket refill, and the hourly cap. It then prints one warning and sleeps:

```text
GH-PACED WARNING [octocat] write budget 1 per 30 s (burst 1) per host reached; sleeping 28 s (next slot 3:36 AM ET)
```

If the total time slept plus the next wait would exceed `GH_PACED_MAX_WAIT`
(default 900 s), the call is refused instead. Nothing is sent to GitHub:

```text
GH-PACED ********************************************************************
GH-PACED REFUSED [octocat] write budget 30/hour per host reached (30 used in the last hour)
GH-PACED REFUSED [octocat] the next slot is in 1712 s (at 4:05 AM ET), beyond GH_PACED_MAX_WAIT=900 s
GH-PACED REFUSED [octocat] not running `issue comment` (exit 75)
GH-PACED ********************************************************************
```

A GIT_CREDENTIAL call (`gh auth git-credential get`, run by git as its
credential helper) has a shorter bound, because git runs it inside a fetch or
push that may hold its caller's locks for as long as the helper sleeps:

- during a cooldown (or the pause after state recovery) it is refused at once,
  without sleeping, with one line that names the cause and the seconds left:

  ```text
  GH-PACED REFUSED [octocat] cooldown after GitHub pushback (secondary rate limit, HTTP 403) on `api GET rate_limit`; 842 s left (ends 9:19 PM ET); a git credential helper never waits out a cooldown, so git fails now instead of holding its caller's locks; not running `auth git-credential get` (exit 75)
  ```

- otherwise it waits for its budget for at most `GH_PACED_GIT_MAX_WAIT`
  (default 30 s; the smaller of it and `GH_PACED_MAX_WAIT` applies), counting
  time spent waiting for the state lock as well as sleeps, measured from the
  start of the call on a monotonic clock that keeps counting while the machine
  is suspended (setting the system time back does not lengthen it), and is
  refused beyond it with the banner above naming `GH_PACED_GIT_MAX_WAIT`. Each
  of its sleeps ends at a deadline on that clock, never past the bound, so a
  stall or a suspend before or during the sleep does not lengthen it either; if
  the system refuses that timer, the call stops with exit 70 and a message
  naming `GH_PACED_GIT_MAX_WAIT` instead of sleeping. A call that becomes
  admissible only after the bound has passed, because a sleep ended late or the
  machine resumed from a suspend past it, because the bound passed before a
  sleep began (it then does not sleep), or because it got the state lock only
  then, is refused the same way (exit 75), without using the budget. A call
  that waited for nothing is admitted however long its own work took, so a
  bound of 0 still runs a call whose budget and state lock are free, and the
  local identity proof keeps its own 10 s rather than what's left of this
  bound, since reading the credential store isn't waiting.
- it waits for the state lock only for what is left of that bound, not the
  whole `GH_PACED_LOCK_WAIT`: the bound counts from the start of the call, so
  this holds before gh runs (recording a refusal of one of gh's aliases
  included) and after it; a lock not free in time exits 70 with a message naming
  both variables. When the bookkeeping after gh exits cannot get the lock in
  time, the message says so and gh's own exit status stands, without `quit=1`,
  since gh may already have answered git. The exception is recording a cooldown
  that gh's output showed, which waits the whole `GH_PACED_LOCK_WAIT` as for
  every class, so that the cooldown is not lost.

Either refusal, and any other failure before gh starts (exit 70, 75 or 78: a
busy state lock, nesting too deep, a configuration error; or 127, when gh's
program could not be executed at all), also prints `quit=1`
on stdout. That is git's credential
protocol for "stop now": git ends the operation with `fatal: credential helper
'...' told us to quit` instead of trying another helper or prompting for a
password on a terminal. The cooldown, the budgets and every other class's
waits are unchanged; nothing is sent to GitHub.

Writes are also limited to `write.max_in_flight` (default 1) at a time per host.
A write that finds the slot taken checks again every 5 s and prints its warning
on every check, so a waiting write is never silent.

The slot lasts as long as the gh process doing the write, not as long as the
wrapper. An admitted write creates a lease file, `<account>.lease-<nonce>` in
the state directory, takes an exclusive `flock` on it, and passes that open file
to gh. The kernel keeps the lock while any process still has the file open: the
wrapper, gh, or anything gh started. So if the wrapper is killed with SIGKILL,
the gh it started keeps the slot until gh itself exits. Other processes test a
slot with a non-blocking shared `flock`; a lease that is no longer locked is
cleared, and so is a holder from an older state file whose process has died.

When the write ends but a process gh started still holds the lease (gh left a
background helper running), gh-paced closes its own copy and leaves the slot
taken; a later write clears it once that process has exited.

A gh-paced started inside a gh run by another gh-paced (for example by an alias
or extension that calls gh again) does not wait for its own parent's slot. It
must prove that it descends from the holder in two ways: the holder's nonce is in
`GH_PACED_INFLIGHT_CHAIN`, and it holds the holder's locked lease file, inherited
from the holder. The second is checked in `/proc/self/fdinfo`, where Linux lists
the `flock` only for the open file that took it, so opening the lease file
again (for example redirecting stdin from it) proves nothing, and neither does
setting the variable by hand. Nesting deeper than 8 levels is refused (exit 75).

A process counts as running only while its PID and start time both match and
it is not a zombie.

Caveats of the lease design, all of which err toward fewer calls except the
second:

- a long-lived background process that gh starts and that keeps the inherited
  file open keeps the slot taken until it exits; later writes wait and are
  refused after `GH_PACED_MAX_WAIT`;
- deleting a lease file by hand frees the slot while its gh is still running;
- a nested process that closed its inherited files waits for its parent like
  any other write.

Times in messages are US Eastern by default. Set `GH_PACED_DISPLAY_TZ=UTC` to
print UTC instead.

## Configuration

Settings come from three layers, applied in order:

1. **Built-in defaults**, shown in the tables above.
2. **An optional JSON config file** at `$GH_PACED_CONFIG`, else
   `$XDG_CONFIG_HOME/gh-paced/config.json`, else
   `~/.config/gh-paced/config.json`. A missing default file is fine. A file
   named by `$GH_PACED_CONFIG` must exist. An unknown top-level key is a
   warning and is ignored, because the file is often shared between machines
   running different versions; an unknown key inside a section (`read`,
   `write`, ...) is an error (exit 78).
3. **Environment variables**, which can only **tighten** a limit. A looser value
   is ignored with a warning. The exceptions are `GH_PACED_MAX_WAIT`,
   `GH_PACED_GIT_MAX_WAIT` and `GH_PACED_LOCK_WAIT`, which accept any value in
   their range because they decide how long a caller is willing to wait, not
   how fast GitHub is called.

Every duration must be a finite number of seconds no longer than 7 days
(604,800 s): `cooldown_secs`, `plain_403_cooldown_secs`, `max_wait_secs`,
`git_credential_max_wait_secs`, `min_watch_interval_secs`, `GH_PACED_MAX_WAIT`
and `GH_PACED_GIT_MAX_WAIT`. `rate_limit_timeout_secs` is
at most 3,600 s. A longer value is a configuration error (exit 78), so no
deadline computed from it can overflow.

Config file keys, with defaults:

```json
{
  "read":           { "per_minute": 20, "burst": 10, "per_hour": 500 },
  "search":         { "per_minute": 5,  "burst": 2,  "per_hour": 150 },
  "write":          { "per_minute": 2,  "burst": 1,  "per_hour": 30, "max_in_flight": 1 },
  "git_credential": { "per_minute": 6,  "burst": 1,  "per_hour": 120 },
  "paginate_cost": 10,
  "watch_cost": 20,
  "min_watch_interval_secs": 30,
  "max_wait_secs": 900,
  "git_credential_max_wait_secs": 30,
  "lock_wait_secs": 30,
  "cooldown_secs": 900,
  "unknown_403_backoff_secs": 30,
  "rate_limit_refresh_secs": 300,
  "rate_limit_refresh_calls": 50,
  "rate_limit_min_refresh_secs": 60,
  "rate_limit_timeout_secs": 20,
  "halve_below_fraction": 0.5,
  "block_below_fraction": 0.2,
  "max_body_bytes": 8192,
  "max_base64_run": 1000,
  "display_tz": "US-Eastern"
}
```

`plain_403_cooldown_secs` (at least 900, at most 604,800) is still accepted so
that a file written for an earlier version loads, but it no longer does
anything: a 403 that is not a rate limit starts no cooldown.

The config file is checked against GitHub's documented ceilings. A READ, SEARCH
or WRITE rate above GitHub's own number (for example WRITE above 80/min or
500/hour) is clamped to it with a warning. A burst of more than ten minutes of
refill is also clamped.

The safety settings have floors that no config file can weaken. A value outside
its range is a configuration error (exit 78), not a silent clamp:

| Key | Allowed range | Default |
| --- | --- | --- |
| `cooldown_secs` | at least 900 | 900 |
| `unknown_403_backoff_secs` | 1 to 300 | 30 |
| `block_below_fraction` | 0.2 to 0.9, and no larger than `halve_below_fraction` | 0.2 |
| `halve_below_fraction` | 0.5 to 1.0 | 0.5 |
| `max_body_bytes` | 256 to 8,192 | 8,192 |
| `max_base64_run` | 100 to 1,000 | 1,000 |
| `rate_limit_refresh_secs` | 60 to 300 | 300 |
| `rate_limit_refresh_calls` | 1 to 50 | 50 |
| `rate_limit_min_refresh_secs` | 10 to 300 | 60 |
| `write.max_in_flight` | 1 to 4 | 1 |
| `paginate_cost`, `watch_cost` | at least 1 | 10, 20 |
| `lock_wait_secs` | 0.1 to 3,600 | 30 |

Only `GH_PACED_ALLOW_LARGE_BODY=1`, set for one call, loosens the content
guard.

Environment variables:

| Variable | Meaning |
| --- | --- |
| `GH_PACED_ACCOUNT` | default for `--account`; required when the flag is absent, with no active-login fallback |
| `GH_HOST` | default for `--hostname`, under the one host rule. Every child gh-paced spawns, local calls and the proof included, sees the settled host here and in `GH_TEAM_HOST`, beside the settled account |
| `GH_TEAM_HOST` | the older spelling of the host, read by gh-paced itself beside the configured resolver routes and `gh-team`; a host one of those routes reads refuses there when it's invalid, and a disagreement refuses at 78. Routes that read no host leave it ambient |
| `GH_CONFIG_DIR` | chooses gh's configuration, aliases included, for one call. It stays, because gh-paced reads that same config to resolve the call; see the standing-configuration limit |
| `SSH_AUTH_SOCK` | stays, so an SSH clone authenticates through a key rather than the proved token; see Limitations |
| `GH_PACED_CALLER` | a short tag naming who asked, for git-credential audit records; free text isn't accepted as one, and a tag inside the charset is recorded as spelled, so don't put a credential there |
| `GIT_*`, `SSH_ASKPASS` | dropped for every spawn except the exact allowlist in the identity section, traces included |
| `SSL` or `TLS` governing a name, `OPENSSL_*`, `CURL_*`, `GNUTLS_*`, `X509_*`, keylog variables and a CA or trust store by its components, glued or separated and in either number (`CA_FILE`, `MY_CA_PEM`, `TRUSTSTORE`, `CABUNDLE`, `TRUSTANCHOR`, `CA_BUNDLES`, `TRUST_ANCHORS`), `NETRC`, `WGETRC`, `GODEBUG`, each named interpreter and build-tool family whole (`PYTHON*`, `PERL*`, `RUBY*`, `NODE_*`, `JAVA*`, `CARGO_*`, `RUSTUP_*`, `NIX_*`, …), Go as `GO_`, a digit, `CGO` or a known Go word (`GOPROXY`, `GOROOT`, `GOPATH`, `GOAUTH`, `GOTELEMETRY`), code paths, hooks and code directories in either number, the widened owners included, app, program, software, service, install, venv, class, jar, function, macro, key, secret and credential in either number, indexed homes and bare `TOOLS`, `GEMS` and `CODE` beside them (`PLUGINS_DIR`, `MODULES_HOME`, `PLUGIN_CACHE_DIR`, `SCRIPTS_DIR`, `BIN_DIR`, `RUNTIME_DIR`, `VENDOR_DIR`, `CODE_DIR`, `FOO_SCRIPTS`, `ANCHOR_DIR`, `SOFTWARE_DIR`, `KEYS_DIR`, `GEMS_DIR2`, `TOOL_HOME2`), startup and preload shapes, the whole `LD_`/`DYLD_` family, `SHELL`, `BASH_ENV`, `ENV`, `ZDOTDIR` | dropped for every spawn; the identity section states the families and shapes rather than promising every stack, and a Go variable built from a stem nobody has used yet would still stay. `LD_LIBRARY_PATH`, `PYTHONPATH`, `PYTHONIOENCODING`, a named TLS version, `FOO_PATH`, `FOO_PATHS`, `FOO_HOOK`, `PLUGINS_DIR`, `SCRIPTS_DIR` and `CA_BUNDLES` go with them, while `PATH`, `MANPATH`, `DATA_PATH`, `MY_OUTPUT_PATH`, `FOO_HOME`, `DATA_DIR`, `SOURCE_DIR`, `BUILD_DIR`, `TARGET_DIR`, `CROSSLINE_DIR`, `GOLD` and deliberately `GH_PATH` stay |
| GitHub token aliases (`GITHUB_PAT`, `GHCR_TOKEN`, `ACTIONSTOKEN`, `MY_GHTOKEN`, `githubtoken`, `GH_KEY`, …) | dropped for every spawn when a GitHub word stands anywhere in any run, in any case, beside a credential under the key grammar; `RIGHT_TOKEN` goes with them, `GHOST`, `GITHUB_ACTIONS` and `ACTIONS_CACHE_URL` stay, and there's no generic `*_TOKEN` sweep, so `SSH_AUTH_SOCK` and the session bus stay too |
| `GH_DEBUG`, `GH_BROWSER`, `BROWSER`, `GH_PAGER`, `PAGER`, `LESSOPEN`, `LESSCLOSE`, `SUDO_ASKPASS` | dropped for every spawn; gh keeps its own defaults and doesn't log headers |
| `GH_REPO` | gh's own variable, read only so a value naming another host, or carrying a credential of its own, refuses before the call |
| `GH_PACED_REAL_GH` | default for `--real-gh`, an absolute path here; a resolver resolves a bare value through a nonempty `PATH` entry first. Gh-paced judges the file on every route, hardlink and wrapper script included |
| `GH_PATH` | gh's own variable, handed to extensions as the `gh` to call back through. `gh-team` pins it to itself; set it to your wrapper when you call gh-paced directly |
| `GH_PACED_MAX_WAIT` | longest total sleep before refusing, seconds (default 900, at most 604,800); a larger value is an error (exit 78) |
| `GH_PACED_GIT_MAX_WAIT` | longest total wait for a GIT_CREDENTIAL call before refusing, seconds (default 30, at most 604,800; the smaller of it and `GH_PACED_MAX_WAIT` applies), including its waits for the state lock (exit 70 when the lock was not free in time). During a cooldown that call is refused without waiting |
| `GH_PACED_LOCK_WAIT` | longest wait for the state lock, seconds (default 30, 0.1 to 3,600); then exit 70 |
| `GH_PACED_{READ,SEARCH,WRITE,GIT}_{PER_MINUTE,BURST,PER_HOUR}` | tighten one budget |
| `GH_PACED_PAGINATE_COST` | raise the `--paginate` cost |
| `GH_PACED_DISPLAY_TZ` | `US-Eastern` (default) or `UTC` |
| `GH_PACED_ALLOW_LARGE_BODY` | `1` skips the content guard for this call |
| `GH_PACED_ALLOW_WATCH` | `1` runs watch loops at their estimated charge (refused with exit 64 otherwise) |
| `GH_PACED_ALLOW_FAST_WATCH` | `1` allows watch intervals under 30 s |
| `GH_PACED_ALLOW_ADMIN_API` | `1` sends `gh api` calls to [endpoints that need admin rights](#endpoints-that-need-admin-rights) (refused with exit 64 otherwise) |
| `GH_PACED_ADMIN_ALLOW_FILE` | admin allowlist file (default `~/.local/etc/gh-paced/admin-allow` when it exists); `--admin-allow-file` overrides it. See [the host-local admin allowlist](#the-host-local-admin-allowlist-scoped-alternative) |
| `GH_PACED_EDITOR` | set by gh-paced for its own editor guard: the editor gh would otherwise have used. Do not set it yourself |
| `GH_PACED_STATE_DIR` | state directory (default `$XDG_STATE_HOME/gh-paced` or `~/.local/state/gh-paced`, a non-UTF-8 `$XDG_STATE_HOME` refusing at 78 when it's consulted); give each GitHub host its own, since state is keyed by login name alone |
| `GH_PACED_CONFIG` | config file path |

## State, the audit log, and `status`

State lives in the state directory (mode 0700, files 0600), one set of files per
account:

- `<account>.json` holds the buckets, the hourly windows, the in-flight writes,
  any cooldown, and the last `GET /rate_limit` snapshot.
- `<account>.lock` is taken with `flock` around every short read-modify-write
  step. It is never held across a sleep, a network call or a write to stderr:
  messages decided under the lock are printed after it is released, so a
  caller that has stopped reading gh-paced's stderr cannot stall every other
  process on the host. The clock is read after the lock is taken, so a process
  that waited for the lock never charges at a stale time. A process that cannot
  take the lock within `GH_PACED_LOCK_WAIT` (default 30 s) gives up with exit
  70 and a message naming the lock file. A GIT_CREDENTIAL call waits for it
  only within what is left of `GH_PACED_GIT_MAX_WAIT`.
- `<account>.audit.jsonl` is the append-only audit log, rotated to `.1` past
  10 MiB.
- `<account>.cooldown` is a copy of the latest pushback cooldown, kept apart
  from the state file. Every load takes the later of the two, so a damaged
  state file cannot shorten a long `Retry-After` pause.
- `<account>.lease-<nonce>` is one file per running write; its lock is the
  write's in-flight slot (see [Waiting and refusing](#waiting-and-refusing)).
  It is removed when the write ends, unless a process gh started still holds
  it.
- `snapshots/snap-<pid>-<start ticks>-<nonce>/` holds one invocation's private copies of
  the body files it sends (directories 0700, files 0600, at most 64 MiB per
  file), plus a `.lock` file that the invocation locks and gh inherits. It is
  removed when the invocation ends, unless a process gh started still holds
  that lock. Every paced call also removes directories whose lock is free,
  whose creating process has exited, and that are at least 60 s old, so one left
  behind by a killed wrapper does not linger; any other `snap-*` directory is
  removed once it is a day old.
- `<account>.refused-edit.<nanoseconds>.md` is a copy of text the editor guard
  refused, at most its first 1 MiB (see
  [Text written in gh's editor](#text-written-in-ghs-editor)).
  gh-paced never removes these; delete them when you have recovered the text.

The state file is replaced atomically (written to a temporary file, then
renamed). A state file that cannot be parsed is kept for inspection as
`corrupt/<account>.json.corrupt-<unix-seconds>` (a hard link; `-1`, `-2`, ... is
appended if that name is taken) and replaced, by one rename, with a recovery
state, so the state path never goes missing and a crash during recovery cannot
leave a fresh start. Because the lost file may have held a full hour of calls,
gh-paced does not start from empty buckets: in the recovery state **every class
is blocked for the next hour** (a fixed end time, so raising a limit afterwards
does not shorten it), a cooldown of `cooldown_secs` is in force, and every write
whose lease is still locked is restored as in flight. An unreadable
`<account>.cooldown` file is moved aside the same way and triggers the same
recovery, because the pause it held is unknown. Paced calls for that account on
that host are therefore refused or delayed for the next hour, with a message
that says which file was unusable and where it was moved. It clears itself
after an hour; do not delete state files to get around it.

The sweep itself probes a lock once, so the tests that observe it synchronize on
the exit itself rather than on a log line. The cli suite's background helper
stands on a release file until the test lets it go, and a shared probe waits for
the snapshot lock to read free before a call sweeps it once, so widening the
window between the helper's last line and its exit changes nothing. Lock holders
live in a child of their own for the bounded waits beside them, because gh-paced
polls the account lock only within the bound a test chose; bounded polling is a
milder version of the question rather than no question, since a neighbour's
pre-exec child could otherwise inherit a copy and no probe after the fact gives
a running wait its time back. The in-flight tests stand their holder on a
release file and wait for the audit's throttle record. Five late-signal sites
carry six tests, with the stopped reader's late half a seventh neighbour that
still sends a single TERM, since the reader has stopped and delivery is stalled
indefinitely, so nothing can lose it. The tests wait for the reap itself, which
is observable as gh-paced having no child process; the header block and the
unread page then wait until gh-paced is provably in the loop that answers a late
signal — its main thread seen in a sleep through `/proc`, because nothing sleeps
between the reap and that loop — and send one TERM each, instead of computing a
deadline before a timed loop a deschedule could miss whole. Where a test has to
let something else go afterwards, repeating the signal wouldn't settle it, since
unpublishing gh follows the reap by a few instructions a hot host can stretch
past any spell a test picks. A kernel that answers `0` in `/proc/<pid>/wchan`
would fail those two tests loudly after 300 s rather than flake, which the
classes section names beside the other real-time shapes. The header block and
the unread page also wait for the stdout reader standing in the pushback hook,
seen as the lock file's descriptor in `/proc/<pid>/fd`, and the second page
doesn't exist until the first reader stands there; nothing weaker proved the
reader read anything, since the fake's log line, the reap and the main thread's
sleep can all happen while the reader was never scheduled, and a rescan covering
everything would have left the test passing with its proof quietly changed. The
windows that review named are redesigned: the header reader stands in the
pushback hook, a blocked writer holds the stopped reader's bookkeeping, the
stalled stderr waits for a write in flight rather than a token, and the library
lease child lives (`sleep 300`) until the test kills it. The four shorter windows in three places that a later census found — the late banner's two
seconds, the credential and budget refills at one and ten seconds, and the clock's half
second — ask for outcomes now too, the audit's pushback record naming the scanner's own
cooldown in the banner's place, and the classes section carries that census of the windows
and walls it found, without this paragraph closing the list here. Widening each redesigned
wait past its old expiry in a scratch copy passed, and a mutant that disables the rescan
still turns the held-reader and stopped-reader tests red, while the header block passes as
it should. Repetitions aren't hot-host
evidence beside that. State recovery has no integration observer with a lease
standing, which is worth
saying rather than implying the audit covered every seat.

Each audit line records the UTC and US Eastern time, host, PID, event
(`admit`, `throttle`, `refuse`, `pushback`, `forbidden`, `deadline`, `exit`,
`refresh`, `admin-allow`),
class, cost, command, a redacted argument summary, exit status, seconds waited,
and a short detail. A pushback's detail names the reason and the cooldown the
scanner itself called for (`; cooldown 172800 s`), a cooldown with no end
needing no length, since a late signal may drop the banner's words whole and the state files alone can't always say whose scan set the pause. In the argument summary, inline bodies are replaced by
`<N bytes>`, header values are redacted, and a `gh api` endpoint loses its host,
user name and password, query string and fragment (a query string can carry an
`access_token`). One of gh's ordinary aliases is recorded as its expansion,
with the expanded command's redactions. For a shell alias, an extension, an
unknown command, or an alias gh-paced refused to resolve, only flag names are
kept and every other argument becomes `<arg>`, and the same holds for such an
alias beneath one of gh's groups (`issue publish <arg>`), for `extension exec`
and `copilot`, and for a family whose flags gh-paced does not model; an
unrecognised flag of a known command keeps its name and loses its value
(`--token=X` becomes `--token`), on the rare line that still gets recorded
rather than refused. A `gh api` call carrying a flag gh-paced does not
recognise is recorded as `api <unparsed>`, because its endpoint cannot be told
apart from that flag's value.

The redactor and the target parser share one grammar now, because learning
the old spellings while the parser learned new ones is how
`https:user:secret@tenant/...`, `api //user:secret@tenant/...` and
`--repo=user:secret@tenant.ghe.com/o/r` put a planted secret in the log — and,
in that last case, in the refusal text too, through the host name. Credentials
standing in URLs, headers or body fields a record does name are scrubbed
over-approximately in every field, the recorded command included, rather than
only in the argument summary. Userinfo goes first, one token at a time in the
shared spacing, because splitting on delimiters first was the leak: commas,
semicolons, parentheses and apostrophes are valid URL sub-delimiters, and `?`,
`#`, `/` and `\` inside a password did the same work. An authority whose `@` stands behind spacing stays one token however many words the
password takes, invisible marks and its own `?`, `#`, `/` or `\` included, while a dotted
host, a port with its sentence punctuation and a path are finished, so a link beside an
email address keeps both. A marked password isn't bounded at all, since no bound should decide how long one may be
before the record keeps it. Bare, with no marker, four plain White_Space words are the
bound that remains, and a plain spaced password there — `note:hello user@example.com`
keeps both — is the price. A
target's query or fragment then goes whole with the rest of its own text, an
auth scheme loses the value after it, and a named credential — answered by the
shared key grammar and key reader after percent escapes come off, with `:`, `=`
or an arrow allowed behind spaces and a closing quote — loses everything from its value onward, since its value may hold spaces. The schemes
are the call's whole named list, stated once in the identity section, rather
than Bearer and Basic alone, so Negotiate, NTLM, `mutual FAKE-…` and a Digest
with its pairs in any parameter order don't land in the log for being spellings
the call now refuses. One spacing definition serves both scrubbers beside the
classifier and the credential readers, with a percent-decoded pass, and the
places that split text into words ask it too. The six invisible characters that
once put a refused value in the log went when the predicate became one, but the
token, segment and named passes went on splitting on White_Space for a round
after that, which is where the leaks moved: `repo clone
https://github.com/o/r?x=Bearer FAKE-…` refused at 64 and put the value into its
own refusal record, a Digest query kept whole and every White_Space gap tried
did the same, and `token<U+200B>FAKE-…`, `machine h login u password<U+200B>…`,
`ENV token<U+200B>…` and `curl<U+200B>-u user:…` stayed in a searched audit in
full where their space and tab spellings scrubbed clean. Any spacing introduces
a named value now rather than a space or tab alone, a query or fragment takes
the rest of its own text with it, and a shipped unit test sweeps the 543 spacing spellings that aren't NUL behind a name, a
scheme and a target query, scrubbing the output again included, since NUL can't reach
those readers in an argument or these texts. `Bearer%20…` goes with them. An
opaque scheme loses the word after it, a prose noun in between included in the
looking rather than the losing, while a paired scheme loses the rest of its span:
the scrubber sees the same boundary the call does, where the gap's spacing may
hold newlines, a backslash continues the line and a comma continues a paired
value, so a folded Digest goes whole. A shaped descriptive Digest pair
(`qop=`, `scope=`, `algorithm=`, `type=`, `charset=`) goes with the response
in any order. A shaped word beside a credential key counts here where the call counts it — a
trailing comment in any marker, tight against a closing brace or a reference as
readily as spaced (`}/* old, x: FAKE-… */`, `}# FAKE-…`, `$TOKEN// old`, `%%
old,`), a comma inside that comment (`token: expired # rotated, old: FAKE-…`), a
comment after a flow mapping or closing lines later, thousands of words of
comment in front of it, an indented continuation, and what stands behind a
redaction marker, since `Bearer [REDACTED] extra FAKE-…` doesn't keep the value
at rest. One reader carries that boundary for the call and both scrubbers, and
spacing and the word splitting are part of it now, so a marker the call reads as a
comment, or spacing it counts between a scheme and its value, can't leak through
a scrubber that split its words somewhere else. A shaped key behind a comma hasn't
introduced a field in the record either, and mixed-case base64 behind a scheme's
prose word, a status or a comment marker scrubs clean beside the call refusing it. A comment on its own still hasn't introduced a field, and a field behind
a block comment that closed keeps its own name in the record, sha included. The
scrubber's old 8,192-byte pending cap is gone beside the trailing reader's
bounds, so it reads the line whole where a target's strict bound still limits the
call.
A
GraphQL variable default that feeds a credential argument is cut from its
definition, the two-hop spelling from its first definition, because no named
assignment stands beside that value; a fragment only the other operation
spreads doesn't cost an ordinary default its words. The shared value reader looks
past empty concatenations, and a
block scalar, a table row, a `.netrc` line, Dockerfile `ENV`, a fish line, a YAML
anchor and command flags count in the shape the call's reader refused, with XML
elements cut before the token pass can mangle a declaration into a leak. Spacing
alone introduces that value only when the word after the name is credential-shaped,
a digit, a symbol, capitals or real length, so `token <secret>` goes while "the
stored token has a shape", "basic checks" and "negotiate tomorrow" read exactly as
they did. Scrubbing the output again changes nothing.
An escaped delimiter is still a delimiter here, so
`https://user:secret%40github.com/o/r` doesn't record the password it refused,
a bracketed `a[token]=…`, `key_string=`, `sid=`, `id_rsa=`, `magic_link=`,
`nonpublic_key=` and an XML `<token>…</token>` however it's printed lose their
values beside the plain spellings, a `--preview` or `-p` value goes whole like a header's,
and `--json=SECRET` loses its value like every other boolean's inline value;
an escape that hides nothing keeps its spelling exactly. Nesting past the
decoding bound can't be read at all, and a record won't carry it.
Over-approximately has a visible cost, and it's worth knowing before you go
looking for a record that isn't there: an email address loses its local part, a
list whose first URL has no userinfo can lose that URL to the second one's
password, an `@scope` path under a scheme goes with it, a `body=@file` field
loses its key, nothing after a named credential is shown at all, and a query or
fragment costs the rest of its own argument, so `see https://e.com/a#section and
details` records only the address where that text is one argument, although the
next argument keeps its words. In a sentence that can cost the words behind it. An `@` with nothing credential-shaped
before it stays, so `@mention` and `o/@user` remain readable. Not recording the
value is worth more than any of that. A credential record
doesn't copy its parents' command lines out of `/proc` any more, either. It
names a parent by pid, program and working directory, so a git parent
carrying `-c http.extraheader=Authorization: Bearer ...` — a header the wrapper
refuses on its own api line — can't smuggle that header into the log, and
`$GH_PACED_CALLER` counts only when it's a short tag in a narrow charset —
letters, digits and `._/-`, starting with a letter or a digit — while
anything longer or stranger becomes `env:<tag>` rather than free text in the
record. The shape is all that check can judge, though, and it isn't a promise
that a credential can't fit: a bare token and `team/<token>` both pass the
charset and are recorded as spelled, exactly as a label that happens to be a
token is. Don't paste a credential into a tag and expect the charset to save
you.

What that doesn't add up to is "the log holds no secrets," and it shouldn't be
read that way. The log holds no request bodies, no token gh-paced itself read
and no environment variables, while free text you typed as free text — a
search query, a label name, a branch, a path, the caller tag above — is still
recorded as you spelled it where nothing names a credential in it, because a
redactor can't tell a label that happens to be a token from a label.
Gh's own search commands never refuse a credential, so the query travels either
way and this record is the question: a named credential or a comment comma runs
scrubbed, while a bare shaped comment with no key beside it, and the value
alone, remain in a searched audit in full. An escaped named credential in free
text stays there too: `["{\"token\":\"FAKE-…\"}"] # note` refuses on an api route,
while the same search query keeps the value. An api search route isn't that
bargain, since a named credential there refuses at 64 and the bare comment came
back scrubbed. Raw fullwidth keys, a literal `\u0074oken:` (which travels in a
field file and stays in the searched audit), a plain passphrase spelled as a
sentence, a plain word in a trailing comment, a shaped XML `id=`, an error label
(`KeyError: 'FAKE-…'`, `ValueError:` or `Error:`; `TokenError:` and `AuthError:`
refuse as data and travel in a search scrubbed), a shaped word under a later name of its own in a flow (`SHA:` or `OTHER:`
beside a reference), `$TOKEN//old, x: FAKE-…` where the marker belongs to the
word, and that bare comment aren't promises the scrubber can make either.
Spacing isn't one of them any more, since one definition serves the call, both
scrubbers and the places that split their words, although a plain spaced password
with no authority marker beside it still isn't a span any reader can name. A target's strict 1,024-byte bound — every place read as a target, an
api endpoint and the clone, homepage, gist and `search/issues` targets among
them, where a header, a clone branch and a positional don't carry it — isn't a
leak either: the strict scans trim a value's opening spacing and then examine its
first 1,024 bytes, beginning with the first byte that isn't spacing, a decoded
newline inside it doesn't end the value, the turn counts bytes so a character
starting inside the bound counts whole, and material whose first byte is the
1,025th or later travels in a target with nothing of it in the record, while the
scrubber reads whole. An escaped stringified credential under a heading or a
fence travels with the audit clean, which is a travelling limit rather than a
leak, and a flag value nobody modelled as a target (`pr create --head
token=FAKE-…`, `issue list --author`, `release download --dir`, `run list
--branch`, each with a clean record, where a target command's parser answers
for the flag values it consumed) travels with the audit clean in the same
spirit.
Don't
put secrets in those places. LOCAL calls are not audited,
and neither is the editor guard (a refusal there shows in the audit only as
gh's non-zero exit) or pushback read by a `gh-paced --drain` process after
gh-paced has exited.

`gh-paced [--json] status [--account NAME | --all] [--json]` reads these files and
prints each class's tokens and burst, rate, use in the last hour, and time to the
next one-token slot. It also prints in-flight writes, any cooldown, the cached
GitHub numbers and their age, and the last 5 audit records. It takes no lock,
creates no files, never contacts GitHub and never changes state; it can run while
every other process is stuck.

## gh-paced's own commands

`status` and `classify` are the reports gh-paced owns, and `--json` belongs to
them. The flag may stand before or after either command — before `--`, in
`classify` — while a paced call refuses it before the separator, because that
call's standard output is gh's alone, credentials gh prints included. Everything
after `--` is gh's own argument list, so gh's `--json` hasn't moved and a
classification of `pr view 1 --json state` stays text until classify itself is
asked for JSON.

Status prints its classes in paced order and every JSON document prints one key order,
whichever crates the workspace build brought with it, because typed structs take their
order from the declaration rather than from a feature another crate turned on. The reports
keep the shapes callers already read. One account's status is the
same object, `--all` the same array, and a classification the same eight keys,
with a refusal the report names staying in the report at status 0. A failure
prints one document instead, with the words still on standard error:

```json
{"schema": "gh-paced-error/v1", "command": "status", "error": "...", "exit_code": 78}
```

`command` is null when the line never named one of gh-paced's own commands, which
covers a paced line refused before gh starts; `--help` and `--version` name
themselves alike. Status `--all` is the one partial case: it keeps every account
it could read and puts that document where a failed account stands, in account
order, at status 78. It used to drop the failed account and leave an array that
looked complete, while one failed account answered `null`. A state directory that
can't be listed isn't partial, because there are no account positions to be
partial about, so it's the one error at 78 where it once answered `[]` at status
0; a missing directory still has no accounts, and status doesn't create it. The
listing counts a state or a cooldown file, which matters because the cooldown
record is the one meant to survive a damaged state file, and a dangling symbolic
link fails instead of reporting fresh full budgets. Only the exact `--json`
before the first `--` earns a document, so a value flag's value doesn't turn a
broken line into JSON — but only the flags that belong to the command spend a
word, so `status --real-gh --json` still gets one.

A line is judged before any file is read. `status --all --account NAME` is a
usage error at 64 even when the configuration is bad too, an explicit empty
`--admin-allow-file` refuses instead of leaving the environment's or the default
allowlist in force, and the guides, help topics and `--version` no longer print
over arguments they don't take. `help status` and `help classify` print those
pages, the guides stay text, and help and the version stay text beside `--json`.

There's no project to find, and that's deliberate. The account and the real `gh`
are named outright or by environment variable, because a walk up from the current
directory could let a checkout choose whose budgets and credentials a call uses.
There's no `adv` tier either, since two reports beside the guides don't hide the
paced call. `--drain` and `--edit-guard` keep the exact argument lists the
programs that start them spell, and `gh-team` stays a drop-in `gh` with no options
of its own.

## Exit status

| Status | Meaning |
| --- | --- |
| gh's own | the call ran; gh-paced returns gh's status, or dies by gh's signal |
| 75 | refused: the wait would exceed `GH_PACED_MAX_WAIT` (`GH_PACED_GIT_MAX_WAIT` for GIT_CREDENTIAL, which then also prints `quit=1` on stdout, as it does when the call became admissible only after that bound), a GIT_CREDENTIAL call arrived during a cooldown, the cost is above the class's burst (not for a watch) or can never fit under the hourly cap, a watch ran past the deadline its cost paid for, or gh-paced is nested too deep |
| 65 | refused by the write content guard: body too large (duplicate api copies measured by the largest under each key, and a clean stringified nest runs at nine levels (4,173 bytes) and refuses at ten (8,276), the smallest chain runs at eleven (4,118) and is too big at twelve (8,216), and a nest with more text reaches 8,192 bytes much earlier, long before the sixteen-level defence-in-depth bound), base64-looking content raw or after the escapes decode wherever they stand (in an argument, a file, stdin, one of gh's alias expansions, a prose container, a table or behind a heading), a source that reads as a JSON document and doesn't parse as it — JSON5, marked wide text decoded whole and unmarked wide text at least half of whose units carry the pattern included, a log date, a plain container closing into prose or one container, plain or loose, with only a comment around it not — JSON inside a string that a level of which doesn't parse, a number outside the finite range standing alone, in an opening or mismatched container (a range, a dollar amount, an elision in front of a possessive, an international or intranet address or a comment in any marker in front of the document beside it included, a labelled loose container answering here at 65 rather than at the shape reader) or bracketed in a JSON string, a body gh would compose itself, or a body file that cannot be copied for inspection. Text refused by the editor guard makes the editor fail instead, so gh exits with its own status (usually 1) and sends nothing |
| 64 | usage error, or a refused command shape (a watch without `GH_PACED_ALLOW_WATCH=1`, a watch interval under 30 s or not a plain positive whole number, a missing one included, a `--limit` nobody can price (zero, negative, non-numeric, empty, missing or past Go's 64-bit int, beside a valid one too; the largest readable limit prices instead and admission answers 75), a method override in a header, a field, a parameter anywhere on an endpoint or a body file, a `--preview` or `-p` value that isn't a short hyphenated name or a comma list of them, one of gh's aliases gh-paced cannot resolve for certain (see [gh's own aliases](#ghs-own-aliases)), a `gh api` call to an [endpoint that needs admin rights](#endpoints-that-need-admin-rights) with neither `GH_PACED_ALLOW_ADMIN_API=1` nor an exact admin-allowlist match, a shared-state `auth` or identity `config` command, an unknown flag on a modelled command or standing before the command words, an empty or `-` lead token, a bare `--version` below the root, a flag standing where a `codespace ports` child is in reach, the documented `-c name forward` included, cobra's `__complete` or `__completeNoDesc`, a `config get` or `config set` carrying an extra word past its key and a set's value, an invalid `--hostname` or host variable on a direct call, or a target naming another host or account than the configured one, carrying a credential of its own in userinfo, a parameter, an api field, a typed field file or `--input` body — either of those past 1 MiB included, and api content the shared reader claims as JSON that couldn't be inspected — the credential check runs before the write guard, so that shape is 64 here and 65 in a non-api body — a header, a clone flag's value or a credential request that isn't clean, or standing in an extra, empty or dash positional that answers in both readings) |
| 70 | internal error: the pacing state cannot be read or written, or its lock was not obtained within `GH_PACED_LOCK_WAIT` (within what is left of `GH_PACED_GIT_MAX_WAIT` for a GIT_CREDENTIAL call, which then also prints `quit=1` on stdout), or a GIT_CREDENTIAL call could not set the timer for its sleep |
| 78 | configuration error, `$GH_HOST` and `$GH_TEAM_HOST` naming different hosts, a non-UTF-8 identity variable, or a non-UTF-8 real-gh, config, state, allowlist, depth or in-flight-chain variable, `$XDG_STATE_HOME` included when the default state directory is built from it (read as unset, each would quietly fall back to a default nobody chose; an explicit state directory still answers beside a broken XDG home), no usable stored login for the configured account on the configured host (a GIT_CREDENTIAL call then also prints `quit=1`), the real gh on any route is gh-paced itself by device and inode or a readable file that isn't a plausible ELF binary and might wrap it, a comment naming gh-paced, a missing shebang and a read that fails included, or gh's `config.yml` cannot be read and the command line names a command. `gh-team` also answers 78 for an invalid or disagreeing host, a relative program path, a wrapper it can't resolve with `readlink -f`, and a hardlink to itself |
| 127 | the real gh cannot be found or run, and a wrapper whose gh-paced or real gh isn't a regular executable file (a directory included) answers the same way (a GIT_CREDENTIAL call whose gh never started then also prints `quit=1` on stdout) |

A caller that sees 75 should not retry immediately. The message says when the
next slot opens.

## Limitations

gh-paced is a wrapper on the client. It sees gh's command line, the files and
stdin that command line names, the text gh's editor saves, and gh's output. It
does not see the HTTP requests gh makes. Everything below follows from that,
and none of it is fixed by configuration.

- **The identity proof covers the credential, not every target gh can
  invent.** Explicit hostnames, repositories in every spelling gh accepts,
  api URLs, standalone positional URLs and repositories, named URL and
  repository flags, and credential requests are judged, and gh receives one
  real credential beside a fake
  placeholder for the other host family. That placeholder does nothing in the
  configured family, so what's left matters and it's worth saying plainly: an
  extension's or shell alias's own arguments aren't read as gh flags beyond
  `$GH_REPO` and `--repo`, and one that aims itself at a same-family host
  receives the configured token before authentication fails. A gh built-in
  newer than the command tree stands in the same place. It's charged a WRITE
  and its `--repo` is judged, while its own positional or flag URL isn't
  modelled yet, which is exactly how `issue artifact` behaved before the tree
  caught up with gh 2.104; the tree has to keep up. A flag gh adds to a
  command gh-paced already models refuses outright instead, long or short,
  because after a bare unknown flag nothing has a settled alignment and
  judging the positionals one reading produced wouldn't cover the others.
  That flag is simply unusable through the pacer until the tables name it,
  however harmless it looks, which is the price of the refusal. A target flag
  the tables already have is judged wherever it stands on a modelled command,
  so gh adding `--hostname` to a read command wouldn't open a hole, and two
  narrower cases remain: gh reusing a known name with the opposite
  value-taking behaviour, where the tables still read it the old way, and the
  scoped `--template` or `--source` gaining a repository meaning on a third
  command, since a Go template and a local path share those names today.
  Keeping up is the real remedy in both cases.
  What stands after `--` keeps its own rules, and an opaque command's
  arguments stay unread beyond `$GH_REPO` and `--repo`. A repository
  remote is safer than it looks, because the child always sees `GH_HOST` and
  gh refuses a remote that doesn't correspond to it. Targets that aren't on
  the command line aren't judged either, and they're worth naming beside
  the extensions. `extension upgrade` and `skill update` follow the source
  recorded when each was installed, so one installed from another host in
  the configured family can be fetched from that host again with the
  configured credential in the environment. `--recurse-submodules`, whether
  git's after a clone's `--` or `pr checkout`'s own, fetches the remotes
  `.gitmodules` names; a credential request still gets its host judged
  when the helper is this wrapper, but the fetch itself isn't a target
  gh-paced can read. An attestation `--tuf-url`, a `--cert-identity`, its regex
  and an `oci://` image name endpoints or identities the caller chose rather than
  a GitHub host, so their host isn't judged. A password or credential parameter
  still refuses there, while a token shaped exactly like an email's local part
  (`FAKE-SYNTH-123456@intranet`) and a token-only authority inside the regex run,
  because nothing in either value can tell them from what the flag names. A
  `codespace ssh` hands what stands after its `--` to
  ssh. A global git config the owner keeps is still their own beside them,
  although the git variables that could inject one for a single call don't
  reach the child, since `GIT_*` is deny-by-default with a small exact
  allowlist and `SSH_ASKPASS` goes with the rest. Neither is a local program
  a `config set` names, such as
  `browser`, since that's a choice of program rather than of login. An extension that reads
  gh's credential store itself, rather than using the environment it's given,
  is outside the proof for the same reason an extension's own HTTP client is
  outside the pacing. The proof also can't say GitHub still accepts the login,
  and it reads the store once: credentials rewritten while a call waits for a
  slot are outside what gh-paced defends against, as a rewritten `config.yml`
  already was.
- **Api data refuses in the spellings the readers know, prose still can travel,
  and a large api body can't travel at all.** The key grammar fails closed on an
  unknown modifier, material tail, glued tail, glued prefix or index around a word
  it knows (`acmesigning_hex`, `signing2`, and `code_signing2` as the price), so
  checking
  or revoking a token, setting a webhook's secret, a `token_type` beside a token,
  `tokens=1`, a raw `-f token=expired` refused by name, a public `deploy_key`
  field, an unlisted `promo_code`, `key_thing`, `login_redirect_url`,
  `certificate_renewal` or `key_text`, a commit hash typed beside a credential key,
  a Markdown code
  block's `TOKEN=…` and storing a password through git's credential helper all
  refuse through the pacer, however legitimate each one is, and putting the data
  in a `-F data=@file` doesn't change that.
  References, statuses, a value-aware `id-token: write`, a quoted Actions flow
  step whose reference stands whole as a mapping value, a closed block between
  fields, lowercase scheme prose for every scheme the reader names (`oauth 2.0
  flows`, `kerberos 5 tickets`, `basic 401 errors`, `basic café`, and the
  families hyphenated or not, `jwt hs256 tokens`, `digest sha256 hashes`, `basic
  utf8` and `ntlm ntlmv2 hashes` included), a listed program and its ordinary
  arguments in the shapes people paste (`python3 --version`, `script2.py`, `curl
  --tlsv1.3` and `--socks5`, `docker run python:3.12-slim`,
  `postgres:16.2-alpine3.19`, `sqlite3`, `x86_64`, `make --jobs=4`), a Python traceback under an error
  label, a curl `Bearer $TOKEN` beside its URL and query, a quoted scheme
  concatenated to a code expression, a template literal and an f-string, indexed
  benign names (`session2_count`, `secret2_name`, `signingDepartment`),
  `Designer`, `sessions_per_day`, `keyframe`, `oauth_provider` and exact
  metadata in the width the identity section states run, and a password that's
  really `expired`, `false`, `<hunter>` or `<your-token>` travels with them.

  The other side shouldn't be read away either. A shaped or quoted credential
  doesn't travel for standing in a sentence, a trailing comment in any marker,
  tight or spaced, behind a comma inside that comment, after a flow mapping,
  indented under a status or behind a decoded newline in one parameter value. An
  unquoted passphrase of plain words on one line (not indented onto the next), a
  plain word in a comment or under a status, a lowercase scheme carrying a plain
  word, a Digest realm on its own, a secret in a GraphQL comment, a
  sentence-shaped XML comment, a shaped XML `id=`, a plain value after an
  unlisted wrapper, a bare comment with no key, a bare shaped word in a fence or
  with no fence at all, an error label (`KeyError: 'FAKE-…'`, `ValueError:` or
  `Error:`, which remain in a searched audit; `TokenError:` and `AuthError:`
  refuse as data and travel in a search scrubbed), a `+` where nothing
  form-decodes it (`Accept: Bearer+FAKE-…`, a path, a matrix parameter, a
  fragment, a field's own `q=Bearer+…`), mixed-case base64 that happens to read
  as a CamelCase name, a plain spaced password with no authority marker beside
  it, a shaped word under a later name of its own, `$TOKEN//old, x: FAKE-…`
  where the marker belongs to the word, a bare shaped word on the line under a
  finished scheme (`Bearer $TOKEN\nabc123456`), a shaped word in a comment on a
  later line after a named field ended the wait, a token alone in an array, a
  flag value on a command nobody modelled as a target (`pr create --head
  token=FAKE-…`, `issue list --author`, `release download --dir` and `run list
  --branch`, audits clean, where a target command's parser answers for the flag
  values it consumed and a proper clone branch behind `-- --branch` refuses) and a URL with
  userinfo mentioned in a body sentence all travel. An escaped stringified
  credential under a heading or a fence travels with the audit clean; the plain
  object beside it refuses on an api route and runs as an issue, so that sentence
  needs its route, and a strict container spread over several lines isn't caught
  by the bare reading. Gh's own search commands never refuse a credential either:
  the query travels, a named one runs scrubbed, and a bare shaped comment, an
  escaped named credential and a literal `\u0074oken:` remain in the searched
  audit, where an api search route refuses a named one at 64 and scrubs the bare
  comment. The shipped tests carry those error-label and search spellings in
  `search issues`, an api search field and a field file; the other search
  commands, an api search endpoint or `--input`, a GraphQL search variable and
  the rest of the api routes rest on probes, as a gist edit, release notes, a
  secret or variable value, an alias's or extension's positional text and the
  editor route do for the route joins, and title, gist, workflow and recover content does only for the scrubbers' word splitting
  and the atom shapes, since the table ships 0.14.0's content cases on exactly those
  routes and its cli tables name the routes they carry. Only a target carries the strict scans' bound — every
  place read as one, an api endpoint and the clone, homepage, gist and
  `search/issues` targets among them, where a header, a clone branch and a
  positional don't. The scans trim a target value's opening spacing and then
  examine its first 1,024 bytes, beginning with the first byte that isn't
  spacing; spaces before the value don't spend the bound, a decoded newline
  inside it doesn't end the value, the turn counts bytes so a character starting
  inside the bound counts whole, and material whose first byte is the 1,025th or
  later travels in a target, although config lines and the scrubber have no such
  bound any more. `_method=expired DELETE` travels only in data — a field's value, a field
  file, a JSON body string, a GraphQL variable or a search term — and
  `_method="" # DELETE` travels in data, raw `--input` and a note header,
  because `DELETE` isn't shaped; a direct field, an endpoint query, colon or
  matrix parameter or a direct JSON, TOML or XML key carrying either refuses.

  The reader's prices run the other way beside those. A spaced `;` is a comment
  where the tight spelling runs, and tight semicolon cuts don't recognise
  `;sha->`, `;sha:=`, `;café=` or `;@scope=` (`;2fa=` names a credential key
  anyway); a percent sign, a glob, an unlisted program's long flag, `C#` and a
  YAML document marker on a credential's line read as comments, `--` is a flag
  only behind a known program already on the line, a shaped word behind a comma
  and a colon in a header refuses, and `NOTE: "# abc123456"` beside a token in a
  flow refuses because the comment reader doesn't know quotes. A capitalised
  scheme refuses however plain its value is, `Token` behind a colon or `=` and
  `Basic 401 errors` included, and a real header knows no prose at all
  (`Accept: oauth 2.0 flows`). `https://[2001:db8::1]/x` refuses on its own shaped
  atoms beside a token, a fragment assignment refuses where query and matrix
  spellings run, `//café.com/x?sha=abc123456` beside a reference refuses, a Digest
  comma folding onto a `sha:` line refuses, and `f(*args)` with a shaped field
  behind it refuses where the bare spelling runs. A nested block holds what
  stands between its first closer and its matching one, so a C comment with a
  field behind its first closer and a stray closer behind the field refuses
  beside a token; a bare `abc123` and a family with too much behind its number (`sha123456`) stay shaped,
  since the families and architectures are finite and incomplete sets, while
  `elasticsearch8.11` runs as a known name; a real target's query or fragment still costs
  the rest of its own text, where a mark at the end of a word kept ordinary sentences
  back. Six-digit build numbers, a mixed `GHSA-…` identifier, an invalid port and
  `cert-manager-controller` refuse beside those, and the prices section above names their
  exact reaches rather than this bullet closing them. Command substitution refuses
  expressly, `${TOKEN#prefix}`, `${TOKEN:0:4}` and `${TOKEN:-$OTHER}` aren't
  accepted references, and clean flow without a reference, a reference in an
  array or a complex expression and one under a credential-named container keep
  refusing on api routes. The stems and owners are still a vocabulary, the config
  spellings are still the ones one reader knows rather than every format, and raw
  fullwidth keys, a literal `\u0074oken:` in a field file and `_me thod=DELETE`
  run. Issue and pull-request
  body files meet only the content guard, so a token in an otherwise clean one
  isn't refused for being a token.

  An `--input` body or a field file past 1 MiB refuses for a neighbouring
  reason, since nobody inspected it whole, which takes a large binary upload
  with it. Content that reads as a JSON document and doesn't parse refuses as
  uninspectable even when it's clean (`{"a":1} is what came back`, `[1,2,] in
  the docs`, a whole `{count: 2}`, quoted-key JSONC, an indented code block
  where a fence would run), while `Log: {"a":1,} was in the middle.` and a
  pasted `x = {'a': 1}` refuse on the api routes and run as an issue. A fence
  runs in a blockquote or a list item as readily as at the start of a line, its
  closer at the same quote depth and within the list's indent, and a pasted
  margin counts where spaces would; a tab and four spaces are still an indented
  block. Only the shape stands down inside one, though, so a strict container a
  line opens with answers for its strings in a fence, under a heading, quoted or
  listed. A log date, a version bracket, a plain container closing into prose and
  one container with only a comment around it, plain or loose, are ordinary
  Markdown; a plain container's strings still answer for what they hold, a loose
  array's strings aren't inspected as strings where a quoted mapping value meets
  the line reader, and a heading frees the shape and the number under it rather
  than a strict container's strings on the api routes. Only `#` and an HTML
  comment keep that bargain, the blank line is ASCII spacing, and `\x01` isn't
  spacing anywhere here. A range, a dollar amount, an elision in front of a
  possessive, an international, emoji or intranet host with its sequences kept
  whole, a hex float or another base's fraction and binary exponent, underscores
  where Rust allows them, a Hangul or Egyptian blank inside a container, a
  nested block comment in front of a document, a slash run and a balanced
  bracket in a path beside an out-of-range number no longer shelter it, although
  a string tight against letters (`['1e999'ms]`), a quotation that opens with an
  elision and closes on a plural, and a comment tight in front of a comma
  (`[x,//note,1e999]`) refuse for text somebody meant another way; an elision the
  list doesn't know can still pair with a possessive, and a quote or an angle
  bracket still ends an address (`[https://e.com/'a'/*,1e999]` runs). HTML
  comments don't nest, so a leftover closer there is prose that shelters the
  number, a stray or mismatched closer and a block with no closer at all pay in
  their own ways, an underscore opening a token or standing just behind a dot
  (`_1e999`, `1._5e999`) isn't a number, and a trigram, a chess king or a black square in a pictographic block reads as a host
  where it stands as one, where currency, mathematics, a plain arrow and punctuation
  don't, and a digit keycap reads as an authority where a `#️⃣` or `*️⃣` host comments. A run split across two strings or joined with a `+` isn't
  one run. Marked wide text decodes
  whole and meets the same questions as UTF-8, CJK prefix included, although a
  marked wide nested-null field file refuses at 64 where its UTF-8 spelling runs.
  Both UTF-16 decoders judge a surrogate pair as the scalar it spells, so astral
  spacing reaches the predicate in either width. Unmarked bytes are wide when at
  least half their units carry the pattern, spacing in the endianness a position
  names counting beside the ASCII shape and no unit voting on its own, so
  spacing in any quantity won't shelter a container and a word stays a word;
  bytes whose units mostly don't fit, a mostly CJK document, sparse binary or
  zero units, aren't read as wide text, and unmarked UTF-32 zero-width spacing in
  front of a broken document answers 65 rather than 64. Sixteen
  stringified levels aren't reachable because a clean nest runs at nine (4,173
  bytes) and refuses at ten (8,276), the smallest chain runs at eleven (4,118)
  and is too big at twelve (8,216), and more text reaches 8,192 bytes much
  earlier.
  Raw `--input` text is stricter than a field value on purpose, so prose mentioning
  `token=example` refuses as a request and runs inside `{"body":"…"}`. Run the
  legitimate credential calls by hand with the real gh, deliberately, rather than
  spelling the key around the check.
- **The real-gh scan reads a name, not an intention, and its ELF skip is a
  heuristic.** Only a header whose class, encoding, type and program-header table all
  agree skips the scan, and that isn't a proof the kernel could load the file. A
  crafted header satisfying every checked field — a foreign machine, a newline in
  the identification bytes, one zeroed in-file program header — in front of a shell
  script skips it too; the kernel answers `ENOEXEC`, gh-paced's pre-exec spawn
  retries the file through `/bin/sh`, and the script runs under whatever account it
  names, on a direct, environment or gh-team route alike. It belongs with the
  hostile-configuration limits rather than the accidental wrappers the scan stops. A
  readable file that isn't a plausible ELF binary and names gh-paced refuses, shebang
  or not, while a copy of the pacer binary, a script exec'ing a symlink alias under
  another name, and one that builds the name from separate strings also run. Scanning a non-ELF
  binary can also refuse one that merely carries the word. Anyone who can configure
  the real gh can configure anything, so the judgment stops an accidental or
  plainly-spelled second wrapper rather than a hostile configuration.
- **Only the first word of an explicit command is resolved, and only some
  routes read a host.** A bare `$AGENT_UTILS_GH`, `--gh-cmd`, transport command
  or `$GH_PACED_REAL_GH` names a canonical file in a nonempty `PATH` entry or
  refuses, while the `gh` inside `env FOO=1 gh`, a `bash -c` command, a dagrun
  step or a caller's own wrapper searches `PATH` on its own terms, empty entry
  included. Dagrun's git backend resolves git in the parent process in both
  editions now, so a checkout-planted `./git` doesn't answer there, and every
  Python spawn wrkviz makes itself resolves its first word.
  Python's generic seats keep that file as spelled, pathlib's small print
  included — pathlib drops any `.` component and collapses repeated slashes
  apart from exactly two at the front of an absolute entry, the parent's directory
  is the kernel's physical one, and `..` stays for the kernel to
  walk, which a shipped test pins beside a symlink loop yielding in one node, in
  two and as the entry itself — so a dispatching shim keeps its name there. The
  gh seats stay canonical, and Rust dagrun's sync resolver and the Rust
  planner's host resolver still canonicalize with different lists: dagrun's sync
  `git`, `gh` and `unzip` lose a shim's name, `unzip` belonging to dagrun alone,
  while the planner's `gh`, `git`, wrapper and `bash` do. A shebangless first
  Python candidate also shadows a working copy with `ENOEXEC`, and a missing
  interpreter gives `ENOENT`. Rust wrkviz still spawns bare `zstd`, `xdg-open`
  and `kill` and runs its backends and `git init` as spelled. Dagrun outside
  sync still spawns some bare names in either edition — Python's `ps` and Rust's
  `getconf` and perf-row `git` among the differences — while its profile
  programs split: Rust `b3sum` is bare and Rust `perf` and `wprof` canonicalize
  both the slash and `PATH` forms, and Python returns `shutil.which` as spelled
  for a bare name and `Path.resolve()` for a slash one. Other tools keep
  bare-`git` version stamps altogether.
A slash name stands
  as spelled only where a caller can supply one, which the hardcoded git backend
  isn't. Host validation has
  its own scope: the configured resolver routes, gh-paced and the wrappers read
  one, while the Rust planner, Rust dagrun, the override and no-account routes,
  Python's `--gh-cmd` and explicit transport and the planners' git fetches
  don't, although the ambient variables still travel to whatever they run. See
  [Installing and wiring it in](#installing-and-wiring-it-in).
- **The environment sweep takes ordinary settings with it.** The whole `LD_` and
  `DYLD_` family goes, so `LD_LIBRARY_PATH` doesn't reach an extension that needs
  it, each named interpreter family goes whole, so `PYTHONPATH` and a harmless
  `PYTHONIOENCODING` go together, an `SSL` or `TLS` governing a name goes wherever
  it stands, a named TLS version included, `SHELL`, `MY_CA_PEM`, `CABUNDLE`, an
  unlisted `FOO_PATH` or `FOO_PATHS`, `FOO_HOOK`, `PLUGINS_DIR`, `MODULES_HOME`,
  a directory of scripts, binaries, runtimes, compilers, packages, vendors,
  code, tools, apps, programs, software, services, installs, venvs, classes,
  jars, functions, macros, keys, secrets, credentials or trust anchors in either
  number, an indexed `GEMS_DIR2` and bare `TOOLS`, `GEMS` and `CODE`, and
  `CA_BUNDLES` go beside
  them, and
  `ACTIONS_ID_TOKEN_REQUEST_TOKEN` and `RIGHT_TOKEN` go with the GitHub aliases.
  `CROSSLINE_DIR` survives, since its letters govern nothing, as do
  `MY_OUTPUT_PATH`, `FOO_HOME`, `DATA_DIR`, `SOURCE_DIR`, `BUILD_DIR`,
  `TARGET_DIR`, a short glued `ACMEBIN_DIR`, `GOLD` and deliberately `GH_PATH`,
  because choosing where a checkout sits doesn't
  choose what code runs. The families
  and shapes are still the ones the sweep knows rather than every stack: a stack
  whose variables use none of them isn't covered, and a Go variable built from a
  stem nobody has used yet would stay, since Go can't be a bare two-letter
  prefix. A fake or shim that merely mentions
  gh-paced in a comment also refuses as the real gh. Standing configuration can still
  say all of it; one call can't.
- **An SSH clone authenticates through a key, not the proved token.** The
  target still has to name the configured host and it can't carry a credential
  of its own, but `git@github.com:o/r.git` and `ssh://git@github.com/o/r` hand
  authentication to ssh, whose keys, agent and `~/.ssh/config` gh-paced doesn't
  read. `SSH_AUTH_SOCK` stays because dropping it breaks those clones outright,
  while `SSH_ASKPASS` and the git variables that name an ssh command don't
  reach the child. So the account an SSH fetch or push runs as is whichever
  account the key belongs to, paced as a call and nothing more, and an HTTPS
  remote through the wrapper's credential helper is the route the proof covers.
- **Configuration that was already standing isn't checked, and
  `GH_CONFIG_DIR` chooses it for one call.** A `config set` that would write
  identity state refuses, and the git variables and named certificate families
  and shapes above don't reach the child, but gh-paced
  doesn't inspect the configuration you point the process at. `HOME`,
  `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `GH_CONFIG_DIR` choose it, the last of
  them per invocation and aliases included, so an alias there expands normally
  and a `url...insteadOf` or a credential helper in the git config, and an
  `api_host` or an `http_unix_socket` in gh's per-host table, can still send
  authenticated requests somewhere other than the host the proof named.
  `GH_CONFIG_DIR` stays because gh-paced reads that same configuration to
  resolve the call, and dropping it from the child alone would judge one config
  and run another; ignoring it everywhere was the other coherent choice. If you
  don't know what's in that table, look before you trust the proof. `PATH` and
  the proxy variables sit beside it.
  The real gh runs by absolute path, while gh and git find their own helpers
  on `PATH`, and a proxy you set carries your authenticated requests. The
  git allowlist costs something, too. The traces don't reach any spawn, so a
  clone through gh-paced won't trace however you set them, and repository
  discovery comes from the working directory alone, so a hook that exports
  `GIT_DIR`, and a bare repository or a separate git directory named only that
  way, won't find its repository through the pacer.
- **The resolver's wrapper check declares a contract; it doesn't prove one.**
  A script carrying `# gh-paced-wrapper/v1` and the right exec shape answers
  for a configured account, and any script can copy both, a dead exec after
  `exit 0` included. Probing the candidate would mean executing the unjudged
  script, and a hash of the shipped `gh-team` would break on version skew.
  Whoever controls `PATH` already chooses the code a tool runs, and a file
  swapped between the resolver's read and the exec is outside what it can
  pin. What the check does buy is that a plain binary, a stub and a passing
  comment no longer answer for a configured account.
- **A same-host URL spelled non-canonically can fail authentication.**
  `https://github.com:443/o/r` and a trailing dot name the configured host, so
  the target check lets them through, while gh reads any host carrying a port
  — and `github.com.` — as the Enterprise family and reaches for the
  placeholder instead of the real token. That holds for a target in a
  positional or a repository value and for a `--hostname` standing on any
  other modelled command, none of which gets a rewrite: the same host runs
  there, an empty hostname counts as absent while staying on the line, and
  the placeholder is what a non-canonical spelling may meet. `--hostname` on
  `api` and `attestation` is exempt, because the wrapper rewrites a same-host
  spelling to the configured host before gh sees it, and the configured host
  itself arrives normalized. The failure is in the safe direction,
  because the placeholder is what's sent and the real token never is, but the
  call still fails. Spell the host the ordinary way.
- **A documented `codespace ports` line refuses when its flag comes first.**
  `codespace ports` is the one runnable group, so `codespace ports -c name
  forward 8080` can't be told from a flag hiding the child cobra would find,
  and it refuses although gh runs it. `codespace ports forward -c name 8080`
  runs paced.
- **Shell completion doesn't run through the pacer.** Cobra's `__complete`
  and `__completeNoDesc` refuse, because a completion request carries a
  half-typed line that isn't yet the call it would become, and answering one
  can reach the API as the configured account without anything having judged
  its target. `gh completion`, which prints a script, stays local.
- **Budgets are per host.** Hosts do not share state. The defaults divide
  GitHub's limits by four. If more hosts share an account, tighten the budgets
  with a config file.
- **Only calls through gh-paced are paced.** Calling the real gh directly, curl,
  or a library's own HTTP client bypasses it. That includes an extension that
  calls the GitHub API through a library instead of running `gh` again: the
  extension's own call is charged one WRITE token and its requests are not
  seen. A shell alias (`!...` in gh's config) is covered only where the `gh`
  it runs resolves to gh-paced. An extension calling back through `GH_PATH`
  is the one callback that's covered by arrangement rather than by luck:
  `gh-team` pins that variable to itself, while a direct gh-paced call can't,
  so set `GH_PATH` to your wrapper yourself on that route. Routes in this
  suite that never reach gh-paced at all — the `$FLEET_REAL_GH` callers,
  configurable commands, GitHub Actions' own workflow token and vibe-talk's own
  HTTP client among them — are inventoried under
  [Installing and wiring it in](#installing-and-wiring-it-in).
- **Classification works from the command line.** Unknown commands, shell
  aliases and extensions are charged one WRITE token whatever they do (gh's
  ordinary aliases are expanded first and charged as their expansion). A GraphQL request whose
  query cannot be read is charged as WRITE. `gh status` is charged 10 READ
  tokens, though the number of requests it makes grows with the number of
  notifications. An endpoint's two readings charge for their reach in the same
  way: the word `mutation` in the variables or operation name behind a benign URL
  query prices a write where the same word before it or in a field reads, a
  valueless `query` mid-document or in `q=slow+query` on a URL writes where the
  field spelling reads in both word orders, `q=query.py is:issue` paginated and
  slurped at the defaults included.
  Assignments in a body string still write where the assignment carries the name
  — `query .x=1`, `query[ x ]=mutation{y}`, `nested[ query]=1` and `query.py:12`
  do, a pasted non-breaking space answers exactly as a space does in both
  directions, `query. x=1`, `query a .x=1` and `query is:issue mutation` read,
  and `query is:issue,mutation` writes for want of a word boundary — as a
  query-shaped key in the variables, a 200-deep clean input and a typed `@-`
  under any name do. A bracketed log time and a bracketed IPv6 literal read on
  every body route beside them (`q=query [12:30] is:issue` paginated at ten),
  because a colon inside a bracket its own word opened answers through its glued
  value; `query[12:30]` with no space, `query ]12:30` and `query [a]/12:30` still
  write, `query [12:30]=1` reads, and admin fields and the override check didn't
  move from the colon, although the spacing that joined the definition in the
  same rounds separates their parameters in the new spellings too. A digit value stringified twice or more reads as a backslash port, so `query [12]:1`,
  `query [x]:1` and `query[ 12]:1` read there where they write on the other routes tried,
  and they carry no mutation cheaply. The prices beside them are exact rather than implied. An assignment whose
  segment holds no ASCII letters or digits answers through its glued value, so
  `!!!=mutation{y}` writes where `a=1 !!!=mutation{y}` and `count -=mutation`
  read at cost 1, and `{"!!!":1}`, `{"":1}` and `{"é":1}` in the variables stay
  data; a
  readable word disconnects a name where punctuation alone can't; the malformed
  `query[ is:issue` writes because an opening bracket joins unconditionally
  where it ends the word; a glued value answers only for the first assignment in
  the same hard segment, so `query is:issue a=mutation{y}` reads; and
  compatibility and lookalike spellings aren't folded, so a fullwidth dot is
  soft punctuation and a fullwidth `＝` isn't an assignment at all. A wide
  segment that doesn't end in the word can't vouch, a `=` inside a branch name,
  a `priority:high` label, a host and port with no path, a one-slash scheme and
  a bare `T00:00` are fields to a restricted admin entry, and documents pool
  across endpoints while admin parameters answer per endpoint. The refusal names
  every name the reader will show — `"api.example.com,com"` in full, `"<field>"`
  for `T00` — and listing both admits the classification rather than the call,
  since the target check still refuses `?name=api.example.com:8443` as a
  credential in the query where `localhost:8443`, `a.b.c.d:8443`, `T00:00`,
  `custom:/x` and `priority:high` ran once listed. Colon shapes that look like
  authorities (`?private:1/x`, `query://mutation{x}`, `query[x]:8443/x`) and an
  empty name behind another assignment character still pass, although
  `graphql;:x` writes. Exotic brace spellings read where the field writes
  (`graphql;qu{ery}=mutation`, `x=qu{ery}=mutation{y}` in a body string, a
  valueless `graphql;query x;`), and a short hyphenated secret fits the preview
  shape.

  A long endpoint or body grows with its length and the depth of a binary search
  rather than being fast in every shape. The shipped tests assert bounds of
  sixteen, 32, 64, twelve and eight times the length in their several readers,
  not a measured constant — 11.62 and 13.20 units per byte for the closed
  `${x:?` body, 7.80, 8.20 and 8.60 for one long atom, and the line-index shapes between 6.50 and 14.60 where they already held, token fields at 44.86 and tight tokens at 47.33 where they're dense, Digest pairs at 14.18 beside them, the container replay at 9.99 to 22.24 against 32
  and the anchor chains asserting 32 now that their count includes the line index, with the classes section naming the shapes behind those ranges, and their sizes for the shapes it measures one by one — and the line-index counter covers the index build, its queries
  and each credential field's bounded prefix, with the shared passes asked through the index, a scheme's prose-noun strips and pairs
  among them, not the scheme name search, the spaced-name and value readers beyond those
  shared passes, a reader that charges neither an index nor a scan, the anchor reader's own
  cache, wide decoding, the number walk's string cache, any scrubber pass or a whole call. Separate
  work tests charge parts of that gap now. Four squares were hiding in it one round
  and a 1,266-byte nested-null hang the next — 180 levels not finishing in 20
  seconds, 200 in 60 and 4,000 in 180 — with the callers' container square, the
  anchor chain and the dot and slash runs behind that, all of them fixed by
  sharing the readings rather than named as prices. The timings in the classes
  section carry the shapes they name — nested nulls, pure brackets, wide text and
  curly quotes among them, and a long bracketed name at about 380 ms for 8,000
  brackets — rather than a whole call, and none of them is hot-host evidence. No
  shipped test asserts a clock for the readers.   The classes section lists the real-time shapes and generous walls that census found, and
  this bullet repeats them at the same scope rather than shortening the list into a
  promise: the slow consumer's four seconds,
  the cut-delivery stdout steps a second apart in their terminal half, the identity capture's ten seconds that no setting moves and that stand in front of nearly
  every paced test, the default twenty seconds the first paced call in most sandboxes
  gives the refresh fake, the unknown-403 signal's 300 s and the hour-long refresh capture
  in the interrupt test, the stopped reader's three-second
  hook waits, the late banner's two-second stderr bound, the held reader's 2.5 s
  lock hold, a watch's two-second deadline and five-second kill grace, a late
  helper's half-second lines, production's five- and one-second polls, and the
  clock tests' real 50 ms and 0.6 s sleeps with no suspend exercised, beside 300
  s test polls throughout (a log line or a file's text, the reap, the
  late-signal loop, the pushback hook, a repeated signal, the reader stopping, a
  cooldown record, a child exiting or becoming a zombie, a capture's group going
  away, and the runner's stale hang-up, descendant and drainer waits),
  release files that mostly expire after ten minutes, with `FAKE_GH_LATE_GO` polling without
  a bound, lease, capture and descendant children living 300 s unless killed, hour-long
  lock, budget, credential and refresh bounds beside the defaults behind them — thirty
  seconds for the account lock and a credential wait and 900 seconds for an ordinary wait,
  the one-second credential bounds in the lock tests safe by outcome — a bucket frozen a
  week ahead, and the `/proc/<pid>/wchan` and `fd` dependencies. This bullet repeats the
  census items at that census's own scope rather than closing them, since a summary that
  claimed wholeness is what let windows go unnamed before. An ordinary call that reaches its snapshot classifies
  twice, a local or early-refused one once, a `git-credential` argument makes
  those four and three, and a call refused before the wrapper exists — a bad
  account or host, nesting, a non-UTF-8 variable, an unresolved real gh, an
  unreadable config or state directory — classifies zero times, or once with
  `git-credential` on the line. Shipped tests pin those pieces, an expanded alias
  at two and a refused alias at one included, not the composition in one process;
  a shell alias isn't pinned.
  Whether a front end honours a matrix parameter, a colon assignment, a nested
  name with spaces in it or a URL document is inference nobody here has
  confirmed, and the safe side of that doubt is the one that charges or refuses.
- **A separate flag value can look like a cost flag, and a later flag can't cancel an
  earlier one.** `pr list --label -L50001` is charged 501 tokens and refused,
  because a word standing on its own is still examined in its own right, and
  `pr list --label -dL --limit 1000` refuses because that reading
  leaves the limit without a number; the identity check knows which flags take
  a value, and it won't read either label as a target. Write such a value with
  `=` (`--label=-L50001`, `--label=-dL`). An attached value behind a letter this
  priced command is known to give one is settled, so `-lLTS`, `-aLinus`,
  `browse -bL0`, `browse -cL0` and `status -eL0/x` run, while a letter the command
  doesn't have leaves the scan running and a letter the inventory omits can
  overprice an attached value holding an `L`. A script that appends
  `--paginate=false` or `--watch=false` hasn't turned anything off either,
  since any occurrence that's on keeps the price, so a wrapper that means to
  override its caller has to drop the caller's flag instead (see
  [Request classes](#request-classes)).
- **Watch charges are estimates, and watches are off by default.** With
  `GH_PACED_ALLOW_WATCH=1`, gh-paced sees a watch's command line and output,
  not the HTTP requests gh makes on each poll, so it cannot count them; the
  requests per poll are worked out from what gh fetches. A `gh run watch` on a
  run with more than 100 jobs, or with several jobs that fail during the watch,
  can make more requests than it paid for before its deadline; the deadline
  still bounds how long it runs and the 30 s floor how often it polls.
- **The in-flight slot is held by a lock on a file.** Deleting a lease file by
  hand frees the slot early; see [Waiting and refusing](#waiting-and-refusing).
- **The content guard checks what it can name.** It does not see:
  - text gh composes without an editor from a source gh reads later; those
    forms are refused instead (see
    [Bodies gh composes itself](#bodies-gh-composes-itself)), including
    interactive `pr create`, `comment --editor` and `create --editor`;
  - text typed at gh's prompts rather than in the editor, such as an
    interactive `issue create` title or a `pr merge` commit subject (short
    single-line fields), or a template default submitted without opening the
    editor;
  - text written in a browser after "Continue in browser" or `--web`.
- **gh reads its configuration again.** gh-paced reads gh's `config.yml` and
  extensions directory once, before admission, and gh reads both again when
  it runs. If either changes in between (for example, something rewrites
  `~/.config/gh` while the call waits for a slot), gh can run a command other
  than the one gh-paced classified, whether the call was an expanded alias, a
  shell alias or a plain command. That is outside what gh-paced defends
  against: it paces well-meaning agents, and does not guard against a process
  changing gh's configuration underneath a waiting call.
- **The editor guard has side effects of its own.** The write slot stays taken
  while you edit, so other writes on the host wait (and are refused after
  `GH_PACED_MAX_WAIT`). Any reads gh makes between prompts are not charged
  separately. A refusal is not in the audit log; it shows there only as gh's
  non-zero exit.
- **Encoding detection works by shape.** An encoding broken up by spaces or
  punctuation, a run split across two strings or joined with a `+`, one wrapped
  at varying widths in lines under 4 characters, or
  one wrapped at varying widths under 20 columns whose lines lack an upper-case
  letter (lower-case base32 or hex, say; a line of one repeated character
  still counts) is not seen. A long list of equal-width tokens, or of mixed-case names, one
  per line can be refused (see [the write content guard](#the-write-content-guard)).
- **Pushback detection depends on gh's error text.** gh-paced recognises the
  phrases GitHub and gh use today. A change in that wording could hide a
  pushback, but GitHub's account-wide counters (above) still apply. With
  `--paginate`, a page body containing a CRLF header block can start an
  unneeded cooldown (see [pushback](#github-pushback-and-the-cooldown)).
- **Output written after gh exits is handed to a drainer, with limits.** The
  `gh-paced --drain` process that copies a stream still open after gh exits
  (see [What passes through unchanged](#what-passes-through-unchanged)):
  - starts a fresh pushback scanner, so a phrase split exactly across the
    handoff can be missed;
  - scans stderr only, so `--include` headers on stdout after the handoff are
    not read (gh-paced reads what can be read at once, up to 1 MiB, before it
    hands stdout over, so this concerns what a process gh left behind writes
    later);
  - records a cooldown but writes no audit record;
  - writes alongside gh-paced's own final messages, which can interleave with
    the drained output.

  If gh-paced cannot find its own executable or start the drainer, the stream
  is closed instead, later output is lost (the writer gets a write error or
  SIGPIPE), and gh-paced prints a warning saying so.
- **A signal can arrive too early or too late to end gh-paced at once.** A
  signal sent while gh runs goes to gh; if gh exits but the program reading
  the output has stopped reading, gh-paced keeps waiting until a second signal.
  A signal in the few milliseconds between gh's exit and gh-paced noticing it
  is lost. See [What passes through unchanged](#what-passes-through-unchanged).
