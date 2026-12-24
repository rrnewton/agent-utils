# gh-paced quickstart

**Problem.** The GitHub CLI (`gh`) has no client-side pacing. A script or an
agent that loops over `gh` can make dozens of calls a minute. If several hosts
share one GitHub account, their calls add up. GitHub answers with secondary rate
limits, and an account that keeps calling after that can be suspended. The only
related feature in `gh` itself is the response cache, `gh api --cache`.

**What gh-paced does.** It runs in front of the real `gh`. It classifies every
call, charges it against a per-host, per-account budget, and sleeps when a
budget is used up, printing a loud warning line on stderr. It also:

- reads GitHub's own account-wide numbers (`GET /rate_limit`) and slows down or
  stops as the remaining allowance shrinks;
- pauses every call for 15 minutes (or as long as `Retry-After` asks) after a
  rate-limit or abuse response. An HTTP 403 counts only when it is a rate
  limit: a permission denial (`Must have admin rights`, `Resource not
  accessible by integration`, ...) is reported and starts no cooldown, and any
  other 403 holds only its own call for 30 s, so a missing permission never
  stops other agents' calls or git's credential helper;
- refuses `gh api` calls to endpoints that need admin rights (webhooks,
  Actions permissions, ruleset and branch protection changes, ...) before they
  reach GitHub, unless `GH_PACED_ALLOW_ADMIN_API=1` or the exact method, path
  and (when named) every field that reading sends match the host-local admin
  allowlist (`~/.local/etc/gh-paced/admin-allow`, or `$GH_PACED_ADMIN_ALLOW_FILE` /
  `--admin-allow-file`). Every method on every endpoint gets judged, so a
  hooks `GET` entry doesn't cover a `DELETE` beside it, every `--input` and the
  parameters the whole endpoint carries — a query, a fragment, a matrix suffix,
  a colon assignment or a valueless name alike — contribute their fields per
  endpoint, a branch rename is a POST alone, and only a `DELETE` naming exactly
  one collaborator is somebody removing themselves. That superset reading has
  costs to know about: an innocent `?per_page=100` or a `priority:high` label
  beside a restricted entry refuses unless the entry names it too. Digits behind
  a colon are a port only where a path follows them, so `hooks;private:1`, a host
  and port with no path, a one-slash scheme and a bare `T00:00` in a value now
  name fields too — a host and port names two, so `?name=api.example.com:8443`
  needs `api.example.com` and `com` alike, and the refusal names every name
  the reader will show rather than the first, although a `T00` refusal names
  `"<field>"`, since it won't show a name that starts with a capital — while a
  time, a date, a ratio, a known scheme, two slashes and a port with a path
  don't. Listing both names admits the classification rather than the call,
  though: a real run of `?name=api.example.com:8443` still refuses at 64,
  because the target check reads it as a credential in the query, where
  `localhost:8443`, `a.b.c.d:8443` and `T00:00` ran once listed. Colon shapes
  that look like authorities still pass (`?private:1/x`, `?private://true`,
  `query://mutation{x}`), and an empty `;:x` names no field, since `::1` has
  to keep running, although pricing reads that unreadable assignment and
  `graphql;:x` writes beside `graphql;=x`. A
  branch's `=` is a field called `feat` for `branches/feat=x/protection`, so a
  restricted entry refuses it unless it lists `feat` beside the real field, and an
  unrestricted entry admits it; a valueless suffix or a colon changes the path
  itself, and a colon can't stand in an entry's path at all. A body bracket stays
  its top-level field (`config[url]=…` under `fields=name,config`), where the
  endpoint spelling names the piece behind the bracket, or the last dotted
  piece, too. An admitted
  call is charged as priced, a hooks `GET` as a READ, and it prints one
  `GH-PACED ADMIN-ALLOW` line and is recorded in the audit log, once the body
  and content checks pass;
- refuses write bodies larger than 8 KiB, containing long base64 runs raw or
  after the escapes decode wherever they stand, or reading as JSON that doesn't
  parse, JSON5 and recognised wide encodings included. Sixteen stringified
  levels aren't reachable, since the size limit answers first: a clean nest runs
  at nine levels (4,173 bytes) and refuses for its size at ten (8,276), and the
  smallest chain runs at eleven (4,118) and is too big at twelve (8,216), so the
  sixteen-level bound is defence in depth and more text in a nest reaches 8,192
  bytes much earlier than either. A log date, a version bracket, a plain
  container closing into prose, `[] # no labels came back` and a loose
  `{'a': 1} # the dict it printed`, with only a comment on either side, are
  ordinary Markdown, while `{"a":1} is what came back`, `[1,2,] in the docs`
  and an indented code block pay the furniture price, as `Log: {"a":1,} was
  in the middle.` does on the api routes, where an assignment introduces the
  container; the same `Log:` body runs as an issue, and a fenced one runs
  everywhere. A number outside the finite range refuses alone, in an opening
  or mismatched container (`[{] 1e999]`, ranges, money, elisions, apostrophes
  and addresses beside it included) or bracketed in a JSON string, where a
  sentence, a fence, an example under a heading or `{"a":"1e999"}` mentioning
  one doesn't; marked wide text decodes whole, while unmarked bytes are wide
  when at least half their units carry the pattern —
  whether they come from an argument, a file, stdin, one of gh's ordinary
  aliases (which gh-paced expands itself, so gh never sees the alias name, as
  long as gh's `config.yml` is not rewritten while the call runs; a shell
  alias, `!...`, is passed to gh by name, only its arguments are checked, and
  what its shell command sends is checked only if the `gh` it runs is
  gh-paced), or
  the editor gh opens (gh-paced points gh's editor at a guard that checks the
  saved text);
- refuses writes whose body gh would compose from something it reads later
  (a template, `--fill`, the commit-message default of an interactive
  `pr create`): pass `--body` or `--body-file` instead.

Every process on the host shares the budgets through one locked state file. The
command's own output, exit status, stdin and terminal pass through unchanged.

**Dependencies.** Linux, the real `gh` binary, and a Rust toolchain to build.

## Install

Build it in the agent-utils checkout. agent-utils' own tools find this build
there, so no install step is needed for them:

```bash
python3 scripts/build_stamped.py gh-paced
```

To call it by name elsewhere, copy `rs/target/release/gh-paced` into any
directory on your `PATH`.

## How agent-utils tools choose their gh

The tools that resolve their GitHub command through the shared resolver —
wrkviz's pull metadata in both editions, and the Python dagrun
github-artifacts backend and pr-landing-planner — pick it in this order, first
match wins:

1. `$AGENT_UTILS_GH`, an explicit command (for example `gh` to run unpaced, or
   your own wrapper), carrying no added environment. A bare first word still
   has to name a file, though: it resolves to the canonical first executable
   in a nonempty `PATH` entry or refuses by name, since `AGENT_UTILS_GH=gh`
   under `PATH=:/nope` used to run the working directory's `./gh`. Only the
   first word is the program, so the `gh` inside `env FOO=1 gh`, a `bash -c`
   command or your own wrapper still searches `PATH` on its own terms;
2. gh-paced built in the agent-utils checkout the tool runs from
   (`rs/target/release/gh-paced` or `rs/target/<host>/release/gh-paced`), then
   a `gh-paced` in a nonempty `PATH` entry. It wraps the real gh:
   `$GH_PACED_REAL_GH`, else the first `gh` in a nonempty entry that might not
   itself wrap gh-paced, since any readable file that isn't a plausible ELF
   binary and names gh-paced anywhere in it, shebang or not, and a hardlink to
   gh-paced, are too wrapper-shaped to wrap again. Only a header whose class,
   encoding, type and program-header table all agree skips the scan, and that skip
   is a heuristic rather than a proof the kernel could load the file: a crafted
   header satisfying every checked field in front of a shell script skips it too,
   the kernel answers `ENOEXEC`, gh-paced's pre-exec spawn retries the file through
   `/bin/sh`, and the script runs under whatever account it names. It belongs with
   the hostile-configuration limits beside a pacer copy and a symlink alias. Magic
   alone doesn't earn the skip, because deleting the shebang, or opening with a mark,
   a blank line or bare ELF magic, still leaves a script the shell runs. A read that
   fails counts too, the first one included. A configured real gh meets that same
   judgment and refuses by name rather than being skipped for another file, a bare
   `$GH_PACED_REAL_GH` resolving through a nonempty entry first. Gh-paced makes the
   judgment again at its own door, which is the one place every route passes through,
   so a direct call and `gh-team` meet it too and the scripts carry no second copy; a
   fake that merely mentions gh-paced in a comment therefore refuses as the real gh,
   at exit 78, as a non-ELF binary carrying the word can, while a configured directory
   or missing file stays at 127 and a direct call skips a fixed location that isn't an
   executable file this user can run. A copy of the pacer, a script exec'ing a symlink
   alias and one that builds the name from strings don't name it, so anyone who can
   configure the real gh can still configure anything. The account is configured outright in
   `$GH_PACED_ACCOUNT`. With no account configured the tool refuses: the
   active gh login isn't a configuration, and nothing asks gh or GitHub who
   the caller might be;
3. `gh` in a nonempty `PATH` entry, when no gh-paced stands anywhere above. An
   account still isn't dropped quietly there. With one configured, `gh`
   answers only when the first one found declares the wrapper contract — a
   shell script carrying the exact marker line `# gh-paced-wrapper/v1` and an
   exec line that hands gh-paced the account and host — while a plain binary,
   a stub, an unreadable file or a comment naming gh-paced refuses instead,
   naming the account. Without an account the first plain `gh` in a nonempty
   entry still answers as the absolute file judged, since gh-paced stays
   optional for a tool installed alone, while no candidate at all refuses
   rather than returning a bare `gh` a spawn could read as `./gh`. That route
   is neither paced nor identity-proved.

One host rule covers every configured resolver route, gh-paced itself included, and
`gh-team` follows it for direct `PATH` callers too. Each nonempty `$GH_HOST`
and `$GH_TEAM_HOST` one of those routes reads first has to be a hostname
gh-paced would accept — `.`,
`:443` and `github.com:443:443` refuse there, since normalization
alone laundered the first two into github.com, while a trailing colon goes only
when it's an empty port, so `x.example:8443:` is invalid wherever a route reads
a host — and it's
then normalized, two
different hosts refuse naming both variables, one wins, and neither means
github.com. A direct call carrying only `$GH_TEAM_HOST` therefore runs on that
tenant. A configured route carries that identity in the environment it hands
the gh child, and every gh-paced child sees the settled account and host in all
three variables, so a wrapper branch or an extension calling back through
`GH_PATH` can't drop a tenant and run the same login name on github.com.
Empty `PATH` entries are skipped rather than treated as the current
directory, and a candidate comes back as the canonical absolute file the
resolver judged, so `PATH=:/team/bin` can't approve the team wrapper and then
run `./gh`. Plenty of routes read no host at all, and an earlier version of
this page didn't say so: the Rust planner and Rust dagrun, `$AGENT_UTILS_GH`,
which returns before the account or host are interpreted, the no-account
route, Python's `--gh-cmd` and explicit wrkviz transport, and the planners'
git fetches. The ambient variables still travel to whatever they run, so a
`gh-team` found that way validates the host itself. The marker declares a contract rather than proving one — any
script can copy it, and whoever controls `PATH` already chooses the code —
while a custom wrapper without one stops answering for a configured account
until its owner adds the marker and means it, or names the wrapper in
`$AGENT_UTILS_GH`.

No home-directory location is assumed, and nothing is built on demand. The
rest of the suite doesn't resolve, and a `PATH` wrapper reaches only some of
it. Rust dagrun's sync backends and the Rust planner's default resolve the
bare programs in that area to the canonical first executable in a nonempty
entry or refuse by name, so dagrun's `git`, `gh` and `unzip` and the planner's
`gh`, `git`, wrapper and `bash` still lose a dispatching shim's name —
`unzip` belongs to dagrun alone — reading no account or host of
their own, while Python
local-ci-hub's remote provider (which dispatches workflows, so it writes) and
the minibeads submodule still run bare `gh` from `PATH`. A `gh-team` whose
directory comes before any other nonempty entry holding one covers the first two,
and first on the
agents' `PATH` the rest — although minibeads' `--token` loses its meaning
there, since the wrapper drops that variable and a bot-attributed call goes
out as the configured account, with nothing warning anybody; that reading comes
from the pinned submodule, which an archive without submodules can't check,
since `ext/minibeads` is an empty gitlink there. The Python
planner's `--gh-cmd` bypasses the resolver's choice and identity, although a
bare program still resolves, the value isn't split, and an explicitly empty flag
now refuses at the first call in both editions rather than becoming the resolver's
command — Rust's parser used to refuse it while parsing, so help beside it exited 2
there where Python printed help. A live plan exits 2 at the open-PR list in both, and a
fixture plan exits 0. Whitespace isn't trimmed or split, so `" "` refuses a live
plan as a bare name only while no nonempty entry holds it; an executable literally
named a space runs in both editions. Help waits for the whole line in both
editions now, so `plan --help --gh-cmd` refuses the missing value at the end of
the line at exit 2 instead of printing help, and an unknown flag, an extra word
and a value its type or choices refuse answer the same way in either order. The
shapes still differ, in both directions. An explicitly empty typed flag exits 2
beside help in both editions and spellings, while string flags split:
`--gh-cmd ""` prints help in both, and `--repo ""`, `--net-wrapper ""`,
`--gate-check ""` and `--priority-label-pattern ""` print help in Python and
exit 2 in Rust. Rust's flat parser
takes every flag anywhere, so `status --help --batch`,
`graph --help --warn-threshold 3`, `--help=foo` and `--batch=foo` print help
there and exit 2 in Python, while `-hh` goes the other way and Python's
subcommands don't recognise `--gh-cmd` at the top level or after `quickstart`
at all. A flag-shaped value isn't a missing one in Rust either:
`plan --help --gh-cmd --bogus` prints help because `--bogus` is the value,
`plan --repo --help` runs a live plan with repo `--help` where gh resolves, and
`plan --gh-cmd --help --repo o/r` can run an executable named `--help`, while
Python refuses an option-like value. Values no type or choices govern still
wait, so `plan --help --prs x` prints help in both and
`plan --help --gate-check " "` prints help in Python where Rust refuses it,
although a real run exits 2 in both. `--version` is immediate only where a
parser recognizes it: `--version --bogus` prints it in both, `plan --version`,
`quickstart --version` and `--version=foo` exit 2 in Python and print it in
Rust, and `--bogus --version` and `--gh-cmd --version` go the other way, the
first printing the version in Python and exiting 2 in Rust, the second
becoming the flag's value there. Help beside `--version` prints the version in
either order and edition, Python's spelling having flipped from help, while
`--userguide` against help doesn't settle alike — Python's help wins, Rust's
guide wins, and `--userguide --bogus` exits 2 in both. Rust always prints the
same general help where Python's is per-subcommand, and the version line means
ordinary help isn't byte-stable across a release: in the comparison that
caught this, Python's top-level help differed in exactly that one line, at a
width the guide states exactly, and its five subcommand helps were
byte-identical.
Shipped tests pin that parser table in both editions now,
`--priority-label-pattern` and `status --format` in both spellings and the
flags the table leaves to its rule included, with no other value flag outside
the lists and a recorder showing what a live plan actually sent where a
flag-shaped word is a value. The planner's Python suite runs in the graph now,
as `python.planner.test` beside tick-hub's node: the edition stays archived,
but a plan that selects the planner runs its 157 tests, where the farm used to
build and package that planner while running none of them; a path-selected gate
that doesn't select the planner won't, and a shipped graph-contract test names
the step, its command and the paths that select it, since deleting the node used
to leave the contract green. Rust's own behaviour didn't move apart
from that version string, its embedded guide and those tests. Its
`--net-wrapper` in both editions stands in front of live calls and the
priority command but never local git, and the wrapper's own arguments stay
verbatim after the value is split into words. The splitting itself isn't the
same in the two editions, and the parser table doesn't cover it: Rust's
`shell_words` treats `#` as a comment and keeps a trailing backslash behind a
word, where Python's `shlex` keeps the `#` words and refuses the escape, and a
carriage return separates words only in Python. `# only` is the sharpest case,
since Rust reads no wrapper at all and runs the plan while Python tries to
spawn `#` and fails at exit 2; quotes, escapes, empty words, unicode and
newlines inside quotes arrive as the same argv in both, an unclosed quote
refuses at exit 2 in both, and whitespace alone means no wrapper in both.
Beside that, Python wrkviz's `GhApiTransport(gh=...)` resolves a bare first word at
construction, an empty command raising there, then judges its `GhCommand` again at
the spawn, as every Python *GitHub* transport does — dagrun's artifacts backend and
the planner's host beside it — since a cleared `argv` list used to run a planted
`./api`. The other Python spawns that resolve carry no `GhCommand` and resolve
their program through the same nonempty-entry reading, as spelled, while
`webbrowser.open`
and dagrun outside sync and its stamps stay bare. Those are explicit seams
beside it, and herdr-run's default allowlist is `git` and `gh`, so the pane's
own `PATH` decides what that `gh` is. Networked git is a
class of its own: the merge queue lands by pushing beside its fetches and
`ls-remote` reads, and anything that fetches, pushes, clones or runs
`ls-remote` authenticates however git's configuration says, so a wrapper
reaches it only when the credential helper happens to be
`!gh auth git-credential` with `gh` resolving to the wrapper, and an SSH clone
authenticates through a key rather than the proved token. Configurable commands
are another class, and it's wide: dagrun's step commands, tick-hub's gates,
wrkslots' hooks, local-ci-hub's validate and digest commands and probes,
agentctl's profile argv, progress commands and plugins, most of the merge
queue's shell seams beside `land.command`, the planner's `--priority-cmd` and
wrkviz's explicit pull-metadata transport. Whatever a configured command or a
supplied HTTP client runs is its author's choice, and the guide lists the seams
commands by tool. An empty `PATH` entry isn't defended against tree-wide either: the
resolvers, both planners, dagrun's sync backends in both editions, every Python
spawn wrkviz makes itself and the wrappers resolve the bare programs in that area
from a nonempty entry or refuse, with a relative entry counting from the process's
directory rather than `--git-dir` or a fresh checkout. Python's git backend
resolves git in the parent process to the first executable in a nonempty entry,
as spelled, so a checkout-planted `./git` can't answer there and the old
bare-git limit is retired. A relative entry is anchored to the parent's
directory without resolving symlinks or folding `..`, which is what lets
`codex`, `git`, `hg` and `zstd` symlinked to one dispatching shim run under
their own names in Python's generic seats. As spelled carries pathlib's
small print, though: pathlib drops any `.` component and collapses repeated
slashes apart from exactly two at the front of an absolute entry, and the
parent's directory is the kernel's physical one, so a process that arrived
through a symlinked directory anchors to the target, while `..` really is
kept for the kernel to walk. Shipped tests pin a symlink loop yielding in
one node, in two and as the entry itself, and `linkdir/../tools` refusing
where folding by hand would have found a planted copy. That doesn't cover
every spawn: the gh resolver's seats ask for the canonical file explicitly,
and Rust dagrun's sync resolver and the Rust planner's host resolver still
canonicalize, wrapper and `bash` included on the planner's side. A
shebangless first Python candidate also shadows a working copy with `ENOEXEC`,
and a missing interpreter gives `ENOENT`, where bare `execvp` moved on. A slash
name stands as spelled wherever a caller can supply one, which the git backend
isn't: both editions hardcode `"git"` there, so choosing that file means putting
its directory before any other nonempty entry holding an executable `git`. Every
Python spawn wrkviz makes itself
now resolves its first word — the version stamp, the workspace initializers, the
zstd decoder and the model backends, whose defaults are bare `codex`, `claude` and
`muse` — and only the browser opener isn't wrkviz's to resolve, since
`webbrowser` picks it from `$BROWSER` or its own search. Rust wrkviz didn't move
with it: its stamp is compiled in, but it still spawns bare `zstd`, `xdg-open` and
`kill`, runs its backends and `git init` as spelled, and finds hg or sl with a
`which` that reads an empty entry as the working directory. Python dagrun's git
stamps resolve the same way its git backend does, its perf-row `_git_sha` included,
while Rust dagrun's version stamps are compiled in and its perf-row `git_sha()`
still spawns bare `"git"`. Dagrun outside sync and those stamps still spawns bare
names in either edition, and the lists differ: Python has `systemctl`,
`systemd-run`, `ps`, `bash` for an unboxed step, and `sudo`, `b3sum`, `perf` and
`wprof` through `shutil.which` or a bare prefix, while Rust has `systemctl`,
`systemd-run`, `bash` and a bare `getconf`, and doesn't spawn `ps`. The
profiling defaults aren't bare in the same way, though. Rust's `b3sum` is
bare, but its resolver canonicalizes `perf` and `wprof` in both the slash
and the `PATH` forms, so a shimmed `perf` loses its name there too, where
Python splits the other way and returns `shutil.which` as spelled for a bare
name and `Path.resolve()` for a slash one. Either edition's pid-namespace
wrapper searches absolute entries only. Other tools keep bare-`git` version
stamps altogether: agent-scratch, tick-hub, herdr-run, local-ci-hub,
run-agent-prompt, parallel-experiment-runner and wrkslots. Only the first word
of an explicit command is anyone's to resolve. GitHub Actions writes with the workflow token GitHub
mints for each run instead: this repository's nightly notifier creates and
comments on issues with `issues: write`, several workflows upload artifacts,
and the Pages workflow deploys the site. The merge queue
and wrkslots' credential helper prefer `$FLEET_REAL_GH`, the real CLI by
design, and vibe-talk makes its own bearer-authenticated HTTP requests for
documents and pull-request names, with one token file, per-owner token files
or a token command as its source, so no arrangement of `PATH` covers those.
The user guide has the inventory.

For this repository the configured account is `rrnewton`, the owner's own
account. The shared bot the work used to run under is suspended, which is why
the identity is proved rather than assumed.

## Use

Call it directly, naming the identity the call runs as. Before admission —
before the rate-limit refresh, then, since that refresh is an API call too —
gh-paced reads that account's stored token for the configured host from gh's
local credential store with `--no-refresh`, refuses at exit 78 when there
isn't one, and gives gh that credential and no other real one. Ambient token
variables don't survive, the active account never answers for a configured
one, and a hostname, a repository in any spelling gh accepts, an api,
positional or named flag URL, or a git credential request naming another
host refuses at exit 64, as a same-host target carrying another credential in
its userinfo or query does, `git@`, the configured account and a bare
`x-access-token` excepted; a gist name counts as the host beside it, and a
positional counts by the place it stands in, so a clone's directory isn't
one. An empty positional or a bare `-` uncounts the places, though, and a word
past the judged places answers in both readings beside them, a clone's
directory and a skill path keeping their exemptions, while `config get` and
`config set` take no word past their key and a set's value. Every api positional
counts as an endpoint, and a plainly URL-shaped word answers on a modelled
command whose positionals aren't text. An
unambiguous target flag is judged wherever it stands on a modelled command,
so `search issues --hostname tenant.ghe.com` refuses beside `pr view --url
<tenant>`; only `--template` and `--source` keep their scope, since a Go
template and a local path share those names, and the guide names that limit.
So do plain http wherever a target stands, `--host` or config's `-h` naming another host, a credential header by name or value, a
clone's git `--config`/`-c`, `--template`, `--upload-pack`/`-u` or
`--bundle-uri` and a second repository standing where its flags belong,
`auth setup-git` and a `config get` or `config set` that reaches identity
state, since `config get oauth_token` prints the active login's token. An
unknown flag refuses outright, on a modelled command as well as before the
command words, so a flag a newer gh adds is unusable through the pacer until
the tables name it; an empty or `-` lead token, a bare `--version` below the
root, and cobra's `__complete` refuse beside it. One parser judges every
target, half-spelled schemes (`https:/`, `https:///`, `//`, a backslash
authority, an unknown scheme with no authority behind it), userinfo, a
single-label bare URL, collapsed empty parts and `secret`/`variable --repos`
lists included, while quoted list values and `auth git-credential -- get` are
read the way gh reads them. One endpoint normaliser decodes percent escapes
for the unreserved set, the separators and the percent itself, repeated until
nothing changes, and cleans backslashes and empty and dot segments; every
judgment then reads one canonical form, where an Enterprise prefix drops and a
structural word in a structural place reads as itself whatever case or suffix
it carries. `repos/o/r/%68ooks` and `hooks.json` therefore reach the admin
check, `api/v3/search/issues` charges SEARCH, and a branch, a label and a
`contents/` path stay exactly as spelled. `GIT_*` is deny-by-default for every
spawn, with a small exact allowlist, and the certificate and TLS variables go
by stack beside it — `SSL` or `TLS` governing a name, the `OPENSSL_`, `CURL_`,
`GNUTLS_` and `X509_` prefixes, keylogs, `GODEBUG`, a CA or trust store by its
components, glued or separated and in either number (`CA_FILE`, `MY_CA_PEM`,
`TRUSTSTORE`, `CABUNDLE`, `TRUSTANCHOR`, `CA_BUNDLES`, `TRUST_ANCHORS`,
`CA_CERTIFICATES`, `KEYSTORES`), `NETRC` and `WGETRC` — while
code loading answers by family, since naming startup switches one at a time dropped
`PYTHONSTARTUP` and left `PYTHONPATH` riding through. Each named interpreter and
build-tool family goes whole, `RUSTUP_` and `NIX_` among them, and Go goes as `GO_`,
a digit, `CGO` or a known Go word, so `GOPROXY`, `GOROOT`, `GOPATH`, `GOAUTH` and
`GOTELEMETRY` don't stay beside a dropped `GOFLAGS`. A code path fails closed on
its last component in either number, so `AWKPATH`, `NIX_PATH`, `FOO_PATHS`,
`MODULE_PATHS` and an unlisted `FOO_PATH` go with `CLASSPATH`. Hooks and code
directories answer in either number beside them, glued as readily as separated
and in any case (`FOO_HOOK`, `FOO_LIB`, `PLUGINS_DIR`, `MODULES_DIR`,
`HOOKS_DIR`, `MODULES_HOME`, `PLUGIN_CACHE_DIR`, `PLUGINSDIR`), since a code
owner anywhere in the name makes its directory a code directory. Those owners
reach well past plugins and hooks now: a directory of scripts, binaries,
runtimes, compilers, packages, vendors, code, tools or trust anchors goes in
either number, as a directory or a home, with interpreters, executables,
handlers, loaders, gems, wheels, drivers, providers, backends, engines,
kernels, notebooks, transpilers, linkers and assemblers beside them, and apps,
programs, software, services, installs, venvs, classes, jars, functions,
macros, keys, secrets and credentials joined them in either number too. An
indexed directory or home counts (`GEMS_DIR2`, `TOOL_HOME2`), as bare `TOOLS`,
`GEMS` and `CODE` and the `_TOOLS`, `_CODE` and `_GEMS` endings do, while
transcripts and manuscripts aren't scripts and a short glued owner still
answers whole or not at all, so `ACMEBIN_DIR` and its kin stay. It remains
the named families plus the shapes, honestly, rather than every stack anybody
might install, beside preload
and startup shapes, `SHELL`, the whole
`LD_`/`DYLD_` loader family and the
shell startup files; `GH_DEBUG` and the browser and pager programs go too. A prepared
repository's own `.git/config` therefore can't arrive through `GIT_DIR`, although
that's a claim about the families and shapes the sweep knows rather than every stack:
a Go variable built from a stem nobody has used yet would stay, since Go can't be
a bare two-letter prefix without taking `GOLD`, and `FOO_HOME` isn't a code
directory on its own. `LD_LIBRARY_PATH`, `PYTHONPATH`, a harmless
`PYTHONIOENCODING`, a named TLS version and that `FOO_PATH` go with them, which an
extension that needs any of those will notice, while `PATH`, `DATA_PATH`,
`MY_OUTPUT_PATH`, `FOO_HOME`, `PROJECT_HOME`, `DATA_DIR`, `CACHE_DIR`,
`CROSSLINE_DIR`, `SOURCE_DIR`, `BUILD_DIR`, `TARGET_DIR` and deliberately
`GH_PATH` stay — choosing where a checkout sits doesn't choose what code
runs, which is why the source, build and target directories aren't code
directories — and the last stays because it's how an extension
calls back through the wrapper. A GitHub token alias goes when a GitHub word stands anywhere in any run, in any
case, beside a credential, so `ACTIONSTOKEN`, `MY_GHTOKEN`, `githubtoken` and `GH_KEY`
can't sit beside the proved token. `RIGHT_TOKEN` goes with them, while `GHOST`,
`GITHUB_ACTIONS` and `ACTIONS_CACHE_URL` stay and `ACTIONS_ID_TOKEN_REQUEST_TOKEN` goes. There's still no generic `*_TOKEN`
sweep, because that would take `SSH_AUTH_SOCK` and
the session bus with it, while the drainer sees the settled identity and the
editor loses the proved token altogether. That
costs something real: the traces won't trace, and repository discovery comes
from the working directory alone, so a hook that exports `GIT_DIR` and a bare
repository named only that way won't find their repository through the pacer.
An empty auth `--hostname` or `--user` is stripped before the pin, and an api
or attestation `--hostname` is stripped when empty and rewritten when it names
the configured host another way; a `--hostname` elsewhere is judged without a
rewrite. One documented line breaks beside those refusals, because
`codespace ports` is the one runnable group: `codespace ports -c name forward
8080` refuses, while `codespace ports forward -c name 8080` runs paced. Text
keeps its meaning meanwhile: a search, a label, project text, a Go template,
an autolink's external template and a link attached to an issue artifact
aren't targets, whatever URL they hold, and they aren't judged beyond record
redaction. A credential key isn't text, though, wherever it stands. The key grammar
spells out only the benign side, so unknown material around a `key`, `code`, `phrase`
or `seed` fails closed in both directions, invented tails included — `rsa_key`,
`key_string`, `phrase_value`, `key_thing`, `rsakeyfoo` and the next algorithm nobody
thought of — and a benign word can't be borrowed by a suffix or a negation
(`nonpublic_key`, `non_public_key`, `vaultsort_key`). A known stem counts wherever it
stands, the short words no longer need known glue after them (`sid`, `pincodefoo`,
while `Designer` and `keyframe` run again), and the owners fail closed on invented
tails joined and separated, behind a glued, separated, camel-cased or indexed
prefix, with only the benign side spelled out as whole ordinary words.
`signing_hex`, `vault_hex`, `recovery_words`, `capability_url`, `share_link`,
`magiclinkfoo`, `encrypted_public_key`, `hash_key_material`, `acmesigning_hex`,
`acmeCertHex` and an index on its own (`signing2`, `signing_12`, `vault_on`,
`api2`) therefore refuse, while `identity_provider_url`,
`access_control_list`, `concert_hall` and `vaulting` run, as indexed benign
names do in every route — `vault2_name`, `api2_url`, `code_signing_name`,
`signing2_name`, `acmevault2_name`, `session2_count`, `secret2_name` and
`auth2_status` among them, with `signingDepartment` beside them — where
`vault2_hex` and `code_signing_hex` still refuse. The price is that
`code_signing2` refuses with the rest, although `code_signing` itself runs. A
benign modifier names its word rather than the
material behind it, so it doesn't keep its word benign with material behind it
except for `public_key_data` and its kin and a plain `status_code_value`. The
benign lists are the only escape, so `hash_key`, `config_key`, `calling_code: 44`,
`seed_value`, `keycode`, `key_value_store`, `id_rsa.pub` and exact metadata across
fourteen stems and thirty-eight metadata words run. That metadata now covers
`oauth`, `jwt`, `signature`, providers, rates and `sessions_per_day`-shaped units,
so `oauth_provider` and `sessions_per_day` run beside `apikey_name` and
`credential_id`. That's not a promise that no unenumerated variant exists,
since the stems and owners are still a vocabulary, raw fullwidth keys run, and
a literal `\u0074oken:` travels in a field file and stays in a searched audit;
what closes is the unknown modifier, material
tail, glued tail and glued prefix or index around a known word. An unlisted
benign compound beside one — `promo_code`, `login_redirect_url`, `key_text` —
refuses as the price, and whole ordinary words means the reader's list rather
than English generally, since `certificate_renewal` refuses where
`signing_department` and `identity_team` are listed now and run. One shared reader
finds the key before each `=` and `:`
for the credential scan, the override scan and the scrubber alike, taking spaces, tabs and
quotes off first, because the quote in `"token": "…"` and the space in `token = "…"` used
to empty the key. What stands in a field value then decides the reading rather than whether it
holds whitespace, and a shaped key hasn't introduced a field at all: `token:
expired, FAKE-…:20` refuses, since a comma there would invent the field the
comment reader refuses to invent, while `sha: abc123456`, `thing123: x` and a
key nobody can shape keep their bargains.
JSON keeps every duplicate key, so `{"token":"…","token":""}` doesn't
read as a body with no token, while a typed `false` or `null` and
`{"token":false}` carry no material and run and a number can be a PIN, while a
raw `-f token=expired` still refuses by name. A container holding nothing
material is empty in the spellings strict JSON wouldn't read too — `[null,]`,
`{x:false}`, `{x=null}` and `['expired',]` run — and at any depth, since one
forward pass with an explicit stack settles it where its material token stands
rather than recursing level by level or hiding behind a depth bound. `{x}` and
`[x: null]` stay material, as a number, a mismatched close or any other token
does wherever it stands, and a container the empty reading didn't excuse is
material: `token=(null]` refuses on the api routes where it ran, `[null
/*x*/,null]` refuses everywhere where a field file already did, and a
reference is asked first, so `{{ env.TOKEN }}` still runs. A target's bound
still governs its own route there, so material past 1,024 bytes in an endpoint
keeps the price named below. Bytes that read as a loose JSON document and don't parse — depth,
NDJSON, JSON5 comments and unquoted keys, UTF-16 or UTF-32 in either endianness,
a mark, a number outside the finite `f64` range — refuse as uninspectable, clean
contents included. The markers in front of a document and between documents
are the whole list — `//`, `#`, `;`, `%`, `--` tight or document-marked, and
the `/* */`, `<!-- -->` and `(* *)` blocks — while inside a container only
`//` and `/* */` comment. A carriage return ends a line comment in every
marker the way a newline does, CRLF counts once and two carriage returns are a
blank line, and furniture or a second document behind any of them keep refusing.
One block scan serves the shape reader, the credential index and the number
walk, and `/* */` and `(* *)` nest in it, as Rust and OCaml write them, each
opener keeping its own cached answer; a block that never balances ends at its
first closer, a block with no closer holds the rest, an OCaml string inside a
comment stays a string where a quote in `/* */` decides nothing, and HTML
doesn't nest, so a leftover `-->`, a stray closer or a mismatched one is prose
that shelters what's behind it. A comment alone doesn't turn a plain container
into a document
the same, so `# Title` with `[1]` behind it runs without a blank line. Only
`#` and an HTML comment keep the heading bargain: a `#` line with a blank line
behind it is a heading, so clean JSON under one runs, while a blank line
behind `%` or `(* *)` doesn't free the document under it, exactly as one
behind `//` never did. That blank line is ASCII spacing, so `# t` over a line
holding only a non-breaking space over `[1e999]` refuses, and a control byte
isn't spacing in the byte-level shape reading, so `\x01[1e999]` travels. An integer the parser
can hold runs exactly as written, 30 digits and `1e308` included, while `2e308` and
four hundred nines refuse beside `1e999`; The decimal edge is `f64::MAX` itself, the way hex already answered it, and the digits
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

A byte-order mark names
the encoding, so marked UTF-16 and UTF-32 in both endiannesses decode whole
however many units don't fit the ASCII pattern, with the shared spacing
definition in both decoders: spacing is spacing and a word is a word in every
encoding, so two zero-width spaces won't shelter a container and two CJK
characters in front of `[1e999]` are prose in front of one. Decoded text isn't
UTF-8 in every shape all the same, since a marked wide nested-null field file
still refuses at 64, as it did before, where the UTF-8 spelling runs. Unmarked
bytes are wide text when at least half their units carry the pattern — spacing
in the endianness a position names counting beside the ASCII shape, a surrogate
pair counting for both its units — and no unit gets a vote of its own beyond
that count, the first included. Both UTF-16 decoders judge a pair as the scalar
it spells, so astral spacing reaches the shared predicate in either width where
a marked Egyptian format character once became two question marks, and spacing
fits the unmarked pattern however much of it stands in front of a payload, since
counting only ASCII left eight zero-width spaces past the half-units line as an
issue body while the api routes saw the same container. A zero unit still
doesn't fit. What the count leaves is the limit: bytes whose units mostly don't
fit — a mostly CJK document, sparse binary, zero units included — aren't read as
wide text at all, and unmarked UTF-32 with zero-width spacing in
front of a broken document answers 65 from the content guard rather than
64.
Shape turns on furniture, and punctuation
inside a bracket isn't furniture: `[2024-01-01] ERROR…`, `[10:30] …`, `[1.2.3] …`,
`[::1] …`, `[100%] …`, `[3/4] …`, `[1] First…`, `[true story]`, `{} is what the API
returned`, `{'a': 1} is the dict it printed`, `{3:2} aspect ratio` and a checkbox
stay Markdown, as `[] # no labels came back`, `{} # empty result from the API`
and `[1] /* unterminated` do, with only a comment on either side or both. A
comment around one plain container is a label on it however loose the
container is, so `{'a': 1} # the dict it printed`, `['bug','ui'] # the
labels`, `{3:2} # aspect ratio` and `[NaN]`, `[+1]` or `[01]` with a label in
any marker run as an issue body and on the api routes alike — `{'a':1} %
note`, `{'a':1}(*tight*)`, `[1] % [2]` and `[1] (* [2] *)` among them, tight
and spaced — while furniture, a second document of any shape (`[1] % c` over
`[2]` included) and a container nobody labelled or closed keep refusing. A
number behind a label answers at the content guard rather than the shape
reader beside that, so `[1e999] # a note` refuses at 65 on an api route where
it refused at 64 before, and a label frees the shape rather than a credential
in the comment. A loose container's strings aren't inspected as strings, with
one exception that isn't about the container at all: a quoted value behind a
name is a value the line reader introduces, so `{'a':'[1e999]'} # note` and
`{'a':'[1,2,]'} # note` refuse on the api routes where the loose array
`['[1e999]'] # note` travels and the strict `["[1e999]"] # note` refuses, and
a token in the container or its label still refuses on an api route.
Ordinary prose doesn't pay a shape price beyond that furniture, but it isn't
a promise that prose never pays. The price is paid only where a
double-quoted key and its separator, a comment inside the container, a trailing
comma, a missing comma, or a quoted key with its separator or value missing say
somebody meant JSON, so `{"a":1} is what came back`, `[{"a":1}] is what came back`,
`[1,2,] in the docs` and `[1 2] is what the parser accepted` all pay it. The
`Log:` price belongs to the api routes, where an assignment introduces the
container: `Log: {"a":1,} was in the middle.`, `[1,2,]`, `Log: {'a':1}` and a
pasted `x = {'a': 1}` or `y = [1,2,]` refuse at 64 as a field file,
`--input` and a JSON body string, while the same bodies run as an issue,
`the log said {"a":1,} in the middle` runs everywhere for want of an
assignment, and `y = {"a": 1}` and `x = {'a': 1} # the dict` run. A fenced
example is prose however its lines are introduced, so a fenced `Log:` line and
a fenced Python snippet run everywhere, although a credential in the fence
still refuses on the api routes. A strict container a line opens with answers
for its strings wherever the line stands — in a fence, under a heading, behind
a paragraph, quoted or listed, a second container behind the first included —
because no assignment has to introduce it for anyone to find it. Only a
container that parses answers that way, and only the shape stands down inside
a fence or under a heading, so a fenced `{"a":1,}` runs while `["[1e999]"]`
and a stringified token there don't on the api routes. The bare escaped string
keeps its named limit, so `"{\"token\": \"…\"}"` on its own in a fence still
runs, and a container spread over several lines, whose string stands on a line
of its own, isn't read this way. A fence is read the way Markdown writes one —
at most three spaces, three or more backticks or tildes, a closer in the same
character at least as long with nothing behind it, and an unclosed fence
running to the end — in a blockquote or a list item as readily as at the start
of a line, nested quotes and lists included, and its closer has to stand at
the same quote depth and within the list's indent. A pasted margin of other
spacing counts where spaces would, so the non-breaking-space fence runs on
`--input` too, with one older edge worth knowing: a fence indented four spaces
at the very start of a field value or a JSON string reads as a fence, because
those readers trim the value first, where `--input` keeps the indented
reading. An indented block on its own isn't prose, because a tab and four
spaces are still an indented block rather than a fence, so an indented
`{"a":1,}`, `[1e999]` and whole `{'a':1}` refuse (64 on the api routes, 65 as
an issue), while indented text after a paragraph runs. A heading frees the
shape and the number under it, not the strings of a strict container on the
api routes: `# t` with a blank line in front of `[1e999]` runs, while the same
heading over `["[1e999]"]` exits 64 there and the body runs, which is also
what `Log:` and the whole input always did. The other markers' blank lines
don't free the document under them, and an escaped run under a heading still
refuses wherever it stands. A whole
input that's one container is a document however its keys are joined, so
`{count: 2}`, `{data-x: 1}`, `{'a': 1}` and `{3:2}` refuse while the same
containers closing into prose or carrying a label run, and comments alone
around one plain or loose container aren't a whole input of documents. `{name: x, count: 2}` reads as
config in either order, and a quoted reference standing whole as a mapping
value does too, which gives the canonical Actions step back:
`with: {token: "${{ secrets.GITHUB_TOKEN }}", fetch-depth: 0}` and
`env: {TOKEN: "$TOKEN", CI: "true"}` run, as a line or HTML comment inside
that quoted-reference flow does, although a `/* … */` block there still
refuses at 64 as a field file, since a comment inside the container is
furniture to the shape reader. A shaped literal under the credential's own name
refuses in a flow, while one under any later name of its own runs and remains
in the audit, so `env: {TOKEN: "$TOKEN", SHA: "FAKE-…"}` and its `OTHER:`
spelling ran on every route. All quoted flow doesn't run, though. A literal default, material
concatenated beside a reference, a reference in an array or a complex
expression, one under a credential-named container and clean flow without a
reference (`env: {CI: "true", NODE_ENV: "production"}`) keep refusing on api
routes. A prose answer doesn't stop the guard inspecting, though. The
escapes decode wherever they stand, in a prose container, a table, a fence or
behind a heading included, so only a decoded run past the limit counts and clean
prose doesn't pay for the inspection; a run split across two strings or joined
with a `+` isn't one run. A number outside the finite range refuses when it stands
alone as the whole source or inside the container a source opens with,
mismatched brackets included (`[{] 1e999]`), while a number in a sentence or a
fenced example runs. Two dots are a range or an ellipsis rather than a
fraction, and a dollar sign is money, so `[x, 1..1e999]`, `[...1e999]`,
`..1e999`, `a..1e999`, `1..-1e999` and `[costs $1e999]` in its `$$`, `$-` and
`$.5e999` spellings refuse where `x.1e999`, `v1..v2` and `1.2.3` run, with the digits answering for the edge behind both. Hex, binary, octal and underscore-separated literals answer
beside decimal through one number scan the shape reader and the walk share. A
fraction and a binary exponent belong to a base literal, so `[x, 0x1.8p9999]`,
`0x1p1024`, `0b1.1p9999` and `0o7.7p9999` refuse while a bare `0x1.8`,
`0x1.8p3`, `0x0p9999` and the exact `f64::MAX` in hex run, and underscores go
where Rust allows them (`1__000e999`, `1_e999`, `1e_999`, `1e999_`,
`0x__1p9999`); an underscore opening the token or behind a dot isn't a number in
any language this reader follows, so `_1e999` and `1._5e999` are the stated
price. A word character in any script makes a number part of that word, so
`1e999µs`, `1e999_ms` and `0x1p9999ms` stay words, but spacing answers first: a
Hangul or Egyptian blank inside a loose container separates `[x,<U+3164>1e999]`
exactly as the same blank in front of one does, where the interior spelling
travelled.
An apostrophe isn't a quote at either end beside that, and an
address isn't a comment. Where an elision stands in front of a plural
possessive — `[x, 'tis, 1e999, users']`, `[rock 'n roll, 1e999, dogs']`,
`'cause`, `'90s` and the curly spellings among them — the reader doesn't pair
the two, because no string stands there, while neither end decides alone, so
`'tis 1e999 today'` and `'the 1e999 users'` stay strings somebody quoted and
`u's` and `f's` are words where `u'bug'` is still a string. `[don't, 1e999,
can't]`, `[https://example.com, 1e999]`, `[//cdn.example.com, 1e999]` and
`[a//b, 1e999]` refuse for the number, while a number genuinely inside a
string or a real `//` or block comment beside a value still runs. A
protocol-relative authority answers as an authority, in every spelling one
takes: an international, emoji or percent-encoded host (`//café.com`,
`//中文.com`, `👩‍💻.com` with its sequence kept whole, a bare `//😀,` included),
userinfo, a port, a trailing dot, an underscore, a bracketed IPv6 host, a path,
query or fragment, slashes past the second, and a bare intranet host standing as
a list's item. The pictographic class is its blocks rather than the Emoji
property point by point, so a trigram, a chess king or a black square reads as a host where it stands
as one, where currency, mathematics, a plain arrow and punctuation don't.
A run of slashes is one marker or one path however
long it is, so `[a///b, 1e999]` doesn't hide the number and `$TOKEN///old`
joins the glued bargain below rather than commenting. A balanced bracket pair
belongs to an address's path, which keeps a parenthesised title such as
`Token_(computing)#See_also`, an IPv6 host, a URI template and a comma inside
the pair inside one address, while an unmatched close is still the delimiter
prose put around one. Quotes need the boundaries a string token is written
with — curly quotes nest, a Python prefix counts as the string it is, and
backticks keep their reading across lines — and the walk reads an address
rather than skipping it, so a number in its path and a marker in a path answer
too. Inside a container the walk asks the shared reader only about `//` and
`/* … */`, since those are the comments a container can hold; its opening
position takes the whole marker list named above, so `[1 # 1e999]` refuses in
its `;`, `%`, `--`, `<!-- -->` and `(* *)` spellings as well, and a number between a
nested block's first closer and its matching one stays inside the comment. Its prices sit
where the ambiguity does. A single-quoted phrase that opens with an elision
and closes on a plural refuses, an elision the reader's list doesn't know can
still pair with a possessive, and a comment written tight in front of a comma
looks exactly like a bare host standing as an item, so `[x,//note,1e999]`
refuses at 65 where a spaced `// note` and a plain `//note` with words behind
it still comment. A quote or an angle bracket ends an address, since no
address spells those unencoded, so `[https://e.com/'a'/*,1e999]` runs; a
string written tight against letters isn't a string token here, so
`['1e999'ms]` and `['users' 1e999']` refuse for a number somebody meant as
text, and the bare `["/*", /* 1e999 */ 1]` refuses for its content shape
rather than the number, since the walk finds no number in it and the prose
spelling runs. A string's contents aren't numbers on their own, so
`{"a":"1e999"}` runs, but a string that opens as a container answers for its
numbers, so `{"body":"[1e999] is what it returned"}` refuses. Two refusals get
wider there: a number behind a mismatched container, since nobody can name
where it ends, and the strings of a plain container closing into prose, so
`["[1e999]"] tail` refuses where it travelled. Every copy of an
api input or field answers too, measured by the largest copy under each key, while
a scalar flag elsewhere keeps pflag's last-occurrence rule. Sixteen stringified
levels aren't reachable through any route, because the 8,192-byte size limit
answers first: a clean `{"body":"plain words"}` nest runs at nine levels (4,173
bytes) and refuses for its size at ten (8,276), and the smallest chain, `[]` in
arrays, runs at eleven (4,118) and is too big at twelve (8,216). The bound stays
as defence in depth. An api source meets the credential check first, so a shared
shape is 64 there and 65 in a non-api write body or for the guard's size, escape
and opening-number questions; there isn't a guard-only JSON5 shape any more. Each assignment then answers where it
stands, in the spellings the reader knows rather than every format: canonical YAML,
TOML and INI, a second shell assignment, `sudo` and `declare -x -r`, command lines,
`set -x`, `os.environ["TOKEN"]`, flow mappings, block scalars, anchors, plain
multiline values, `//`, `/* */`, `<!-- -->` and `--` comments, `.netrc`, Dockerfile
`ENV`, a header line and a Markdown code block's `TOKEN=…`, with an empty concatenation
looked past (`token=""FAKE-…`) and an undefined YAML alias refusing by reference.
References and reports run beside them — `token: ${{ secrets.GITHUB_TOKEN }}`,
in quoted flow as readily as a block, `$TOKEN`, `Token: expired`, YAML
`False`/`no`/`off`, and a Python `KeyError:` traceback, although
`key_error_data` still refuses. Error labels carry that price generally, not
`KeyError:` alone: `ValueError:`, `Error:` and `KeyError:` all travel and stay
in a searched audit, because a hash-shaped cache key such as `KeyError:
'abc123456'` can't be told from a secret somebody named one with.
`TokenError:` and `AuthError:` refuse as data and travel in a search scrubbed,
which is where the bargain stops. Command substitution stays expressly priced
beside it, since `export TOKEN=$(gh auth token)` refuses in a field. The Actions `id-token` permission is
value-aware, so `id-token: write` runs in a field file, a raw body, a JSON
mapping and a JSON string while `id-token: hunter`, a shaped comment beside
`write` and `id_token` refuse. A JSON permission reads its whole string rather
than its first line, so `{"id-token":"write\nFAKE-…"}` refuses through
`--input`, stdin and a field. The scheme reader finishes the curl question in either
direction: `curl -H "Authorization: Bearer $TOKEN" …` runs, `Basic $CREDENTIALS`
and `Token {{ env.TOKEN }}` beside it, while a shaped value behind that scheme
refuses. A reference beside an address runs too, so `Bearer $TOKEN
https://api.example.com/x?sha=abc123456`, a bare `?per_page=100`, `token:
$TOKEN https://example.com/docs#rotation` and a parenthesised Wikipedia title
behind a reference or a status word run in a field, and a quoted scheme
concatenated to a code expression — `{'Authorization': 'Bearer ' +
os.environ['TOKEN']}` — runs everywhere, where `+ "hunter"` stays material.
Template literals and f-strings joined the concatenations that run: `` `Bearer
${process.env.TOKEN}` ``, `f"Bearer {os.environ['TOKEN']}"`, `'Bearer ' +
vault.read('token')` and `'Basic ' + base64.b64encode(creds)` run, while a
shaped literal inside the call refuses, and neither `process.env['TOKEN']`
alone nor `vault.read('x')` is a token value this reader accepts. Neither are
`${TOKEN#prefix}`, `${TOKEN:0:4}` or `${TOKEN:-$OTHER}`, which refuse at 64
although the first holds no comment span. A Windows `%TOKEN%` isn't a comment
at either percent, so `token: %TOKEN%, sha: abc123456` runs, and listed
programs carry their ordinary arguments beside a key now, as shapes rather than
as the examples somebody named: `python3 --version` and `script2.py`, `curl
--http1.1`, `--tlsv1.3` and `--socks5`, `docker run python:3.12-slim`,
`node:20-alpine` and `postgres:16.2-alpine3.19`, `ubuntu22`, `ubuntu2204`, `python312`, `openssl3` and
`sqlite3`, `x86_64` beside the other architectures builds write, `sha-256`, `tar
--file=backup2024.tar`, `ssh -o StrictHostKeyChecking=no host`, `make --jobs=4`
and `gpg --keyserver hkps://…` run beside a reference or a status. Both sides of
every punctuation mark answer beside that, because judging one was the same bug
in the other direction: `token: $TOKEN python3 FAKE-…:20`, `token: expired
FAKE-…=no`, `oauth 2.0 FAKE-…:20`, `abc123456:20`, `syntheticsecret1.2` and
`python:FAKE-…` refuse, in a comment and a header included, since a plain key
shelters nothing shaped and a shaped key is sheltered by nothing plain. The
edges stay named: a bare `abc123`, `elasticsearch8.11` and `sha123456` keep
refusing, because the families and architectures are finite sets and letters
with three digits in general are exactly a short secret. Mixed-case base64
answers in every component of an atom, so `oauth 2.0 dXNlcjpwYXNz` and `token:
expired dXNlcjpwYXNz` refuse where only the scheme's first word did, while
base64 that happens to read as a CamelCase name travels, which is the price of
`GitHubActions` running.
A raw `--input` body isn't a place for prose,
though, so `token: $TOKEN https://example.com/docs` refuses there although
the field file and inline spellings run, and quoted-key JSONC such as
`{"x":1, /*b*/ "sha":"abc123456"}` remains uninspectable content. Angle brackets, an error message and a template don't excuse a shaped
literal (`token=<FAKE-SYNTH-123456>`, `${TOKEN:?FAKE-SYNTH-123456}`,
`{{ FAKE-SYNTH-123456 }}`), though `<your-token>` and `${TOKEN:?token is required}`
remain the named price, as a password that's really `expired` does. Furniture
doesn't end the value question, because a per-line index reads comment spans
beside the assignments a separator introduces, so a comment hasn't introduced
a field in any marker. One reader draws that boundary for the call, both
scrubbers and the number walk, its opening position included: a block marker
(`/*`, `<!--`, `(*`) opens a comment wherever it stands outside an address,
and a line marker (`#`, `//`, `%`, `--`, `;`) opens one unless the punctuation
is plainly doing another job where it stands. Those jobs are an address, from
a scheme's `://` to whatever ends it, a marker glued to a word character on
both sides (`a//b`, `${TOKEN#prefix}`; `$` isn't a word character), a run of
slashes standing as one marker or one path, `--` behind a known program on its
line — curl, git, docker, python3, cargo and their kin, with the guide naming
the list — and a tight `;` that introduces an assignment, although a spaced
`;` is an INI comment whatever follows. The order is the rule for a flag: `--`
is a flag only where a known program stands in front of it on the line, so a
flag in front of `curl` is still a comment although the line names curl. A
block nests as above, so a shaped word between a nested comment's first closer
and its matching one stands inside the comment, a C comment with a field there
and a stray closer behind it paying that price honestly; a line comment ends at
its newline or carriage return in every marker, and nothing knows what a quote
is.
Tight markers therefore refuse and scrub clean:
`}/* old, x: FAKE-… */`, a bare `}# FAKE-…`, `$TOKEN// old, x: …`, `%% old,`,
`--- old,` and `expired)#`, as a field file, raw `--input` and inline alike,
beside `token: expired # rotated, old: FAKE-…`, `id-token: write # old, x:
FAKE-…`, `Bearer $TOKEN # old, x: FAKE-…`, a block comment closing lines
later, indented continuations and `user?token=expired,x:FAKE-…`. Under
`token:` the `${TOKEN:?required, x: FAKE-…}` spelling refuses too, while a
bare one with no key in front runs on every route with the searched audit
clean. A closed block between fields runs the other way: `{token: expired,
/* build */ sha: abc123456}` runs with `<!-- -->` and `(* *)`, every
separator in `, ; & |`, several blocks in a row and a block closing lines
later, since the cuts read back through ended comments, although a shaped
word inside the block still refuses. A shaped word under its own later name
outside a comment stays that field's data, though, so `{token: expired, sha:
abc123456}` runs, and that bargain reaches a URL query too, where the target
tail goes whole and nothing of `x:FAKE-…` stays in the record. The boundary
charges ordinary text in places, and the prices are plain. A marker glued to
a word on both sides isn't a comment, so `$TOKEN//old, x: FAKE-…` runs and the
record keeps the shaped word under its own name, although one space on either
side makes it the comment again. A percent sign, a glob, an unlisted program's
long flag and a YAML document marker on a credential's line do read as
comments, so `token: expired 100% done, sha: abc123456`, `token: $TOKEN
src/*.rs, sha: abc123456`, `token: $TOKEN mytool --url
https://api.example.com/x?sha=abc123456`, `token: $TOKEN C#, sha: abc123456`
and `--- {token: expired, sha: abc123456}` refuse, while a listed program's
flags run. The neighbours the exact rule predicts belong here too, since
nobody priced them for a round. A tight semicolon cut doesn't recognise
`;sha->`, `;sha:=`, `;café=` or `;@scope=`, so those shapes refuse at 64
beside a credential, while `;2fa=` is a credential key anyway; `f(*args)`,
`print(*args)` and `(*p).x` run bare, and `f(*args)` with a shaped field
behind it refuses; a fragment assignment such as `#sha=abc123456` refuses
where query and matrix parameters run; `https://[2001:db8::1]/x` refuses on
its own shaped atoms beside a token, where `https://[::1]/x#frag, sha:
abc123456` runs; and `//café.com/x?sha=abc123456` beside a reference refuses,
although the parenthesised Wikipedia title above runs behind a reference and a
status word alike. A shaped word behind a comma and a colon in a header
refuses, and
`NOTE: "# abc123456"` beside a token in a flow refuses because the comment
reader doesn't know quotes. Only a shaped word counts in a comment or under a
status, a plain word there travels, a commit hash beside a credential key
refuses, and a comment on a later line, after a named field ended the wait,
isn't the credential line's comment, so that shaped word still travels. An
unclosed quote stays open whatever it opened with beside that:
`TOKEN="expired` with the value on the closing line refuses, as `$TOKEN`,
`false` and `<your-token>` do, in single, double and triple quotes alike. XML
counts however it's printed, comments and processing
instructions holding a value included, although a shaped XML `id=`, a plain value
after an unlisted wrapper and a bare comment with no key travel. A GraphQL
document reads as code because a bare brace meets GraphQL's grammar rather than a
character list: an email, a nested `labels:` mapping, an ellipsis, a shell brace
group and quoted keys in any position meet the config reading, key-colon pairs
separated by commas are a mapping however much furniture their values carry, and
`query: {token: …}` is a config key rather than an operation. Aliases and variables
used rather than supplied stay what they are, while a variable default that
actually feeds a credential argument refuses through lists, input objects,
directives and fragments. A fragment belongs only to the operations that spread
it, through fragments they spread, so a two-operation document runs where
operation A's default never feeds the argument only B reaches through `...F`,
and the invalid two-hop default `$y: String = $x` refuses rather than travelling.
Benign defaults run beside those. A comment there is the travelling limit, so
don't put a credential in one. The alias price is wider than alias-only: a bare
set meets config under a key that doesn't say `query` when commas separate
selections that are all aliases, or when it has no furniture and any alias, so
`{a: b c}` meets config. A bare selection beside aliases and furniture still
gets the GraphQL reading.
A callback URL's userinfo and any named auth scheme — Negotiate, NTLM and a
Digest read whole in any parameter order, a shaped descriptive pair such as
`qop=FAKE-…` beside `response=` included — refuse, `git@` and
`x-access-token@` excepted. `basic checks`, `oauth flows`, `jwt tokens` and
`x: basic checks` run in a field and the audit, and so do the more canonical
spellings one character from them: `oauth 2.0 flows`, `kerberos 5 tickets`,
`ntlm v2 hashes`, `basic 401 errors`, `digest sha-256` and `digest sha256
hashes`, `jwt hs256 tokens`, `basic utf8`, `oauth flows:`, `jwt tokens/claims`,
`basic (checks)`, `basic checks—fast` and `basic café`. The families came
hyphenated only at first, so `hs256`, how a JWT algorithm is normally written,
refused where `hs-256` ran; `sha256`, `md5`, `krb5`, `ntlmv2`, `base64`, `x509`
and `HS256` answer through the same family test the atom reader uses, in any
case, and every part of a joined word answers on its own.
Capitalisation draws most of the line for every scheme in the named set the
guide lists whole — bearer, basic, token, negotiate, ntlm, digest, oauth, jwt,
kerberos and their kin, since headers write `Basic` and sentences don't — and
the word behind a lowercase scheme draws the rest: lowercase letters in any
script joined by the punctuation prose joins them by, a number of at most four
digits, a dotted release, `v2` or a family with its number is prose, where six digits, a long
run or capitals with a separator aren't. A lowercase scheme from that set
carrying a plain word therefore travels in a field (`basic hunter` runs), a
shaped or base64 mixed-case value refuses (`oauth 2.0 FAKE-…`, `oauth
dXNlcjpwYXNz`), a capitalised scheme refuses however plain (`Basic 401
errors`, and `x: Token hunter` or `note: Token tomorrow` behind a colon or
`=`), `token\thunter` keeps refusing, and a real header knows no prose, so
`Accept: oauth 2.0 flows` refuses. A scheme in text answers for the spacing
behind it and the line its value stands on beside that. Spacing in the gap can
hold newlines, a prose noun in the gap included, so `Bearer%0A…` and a scheme
with its value on the next line refuse in a field or raw input, while the
question stops at that line: `oauth 2.0 flows` over a commit hash runs, and
`Bearer $TOKEN` over a `sha:` line runs. A backslash continues the line the
way a shell writes one, and a comma continues a paired value, so a folded
Digest answers whole in the call and the scrubber alike, where an ordinary
comma in prose doesn't earn the continuation. Two prices follow, and they're
the ordinary ones: a bare shaped word on the line under a finished scheme
value travels, as a bare shaped word anywhere in prose does, and a Digest
whose comma folds onto a `sha:` line refuses, because the comma says the pairs
continue. A Digest realm on its own still doesn't answer,
however it's spelled. An empty `Authorization:` or `X-HTTP-Method-Override:`
runs where a nonempty one refuses. A shaped or quoted
credential doesn't travel for standing in a sentence, although plain words around a
plain word run and an unquoted passphrase on one line can't be told from notes; the same
value continuing on indented lines doesn't travel. A bare escaped stringified
credential under a heading or a fence travels with the audit clean, although
the plain object there and a strict container holding that string refuse on an
api route — clean JSON under a heading is prose on a body, title, gist,
workflow or recover route, so it doesn't refuse there. An escaped named
credential in free text needs its route beside that:
`["{\"token\":\"FAKE-…\"}"] # note` refuses an api route, while the same text
as a search query keeps the value in a searched audit, and a literal
`\u0074oken:` travels in a field file and stays in a searched audit too. Gh's
own search commands never refuse a credential at all: the query travels, a
named one runs scrubbed, and a bare shaped comment remains in the searched
audit. The SEARCH class also covers `gh api` on `search/...`, though, and
there the same named credential refuses at 64 in the endpoint, in a `-f q=`
field and in `--input`, as it does in a GraphQL search variable, while the
bare comment on the REST route runs scrubbed. Shipped tests carry a named set of
those spellings in `search issues`, an api search field and a field file —
`KeyError:`, `ValueError:` and `Error:` staying in the searched audit,
`TokenError:` and `AuthError:` travelling scrubbed while they refuse as data,
escaped and literal spellings, and a bare comment and the value alone, with two ordinary
tracebacks beside them more narrowly, an exit in the search and an exit plus a start as a
field file, without the api search seat or a check that the fake held their text — which
an earlier version of these documents claimed before any shipped test named `ValueError:`
at all. The other search commands, an api
search endpoint or `--input`, a GraphQL search variable and the rest of the api
routes still answer through probes, so a route somebody adds there won't be
noticed by the suite.
One parameter value
isn't a config line, either, so an endpoint, header or positional value reads
through decoded `%0A`, `%0D` and literal newlines: `user?token=expired%0A…`
and plain `expired%0Ahunter` refuse, a real `&sha=` still ends the value, and
`user?q=hello%0Aworld` runs, although a spaced `;` after a decoded newline is
still a comment and `user?token=expired%0A;sha=abc123456` refuses. Spacing
isn't pricing's alone beside that, because one spacing definition serves the
classifier, the credential readers, both scrubbers, the loose reader and both
wide decoders, and the places that split text into words ask it now too. That
last clause is the fix: the predicate was one for a round while the scrubbers
split on White_Space, so a literal space in `repo clone
https://github.com/o/r?x=Bearer FAKE-…` put the value into the refusal record
itself and `token<U+200B>FAKE-…` was one word to the named pass. Any spacing
introduces a named value, a target's query or fragment goes whole with the rest
of its own text — `see https://e.com/a#section and details` records only the
address where that text is one argument, although the next argument keeps its
words — and an authority whose `@` stands behind spacing stays one token, while
a plain spaced password with no marker beside it isn't a span any reader can
name. A `+` inside a query counts as the space a query spells with it, Digest
pairs, `%2B` and a link's query in a header or a field included; only a query is
that seat, so a path, a matrix parameter, a fragment (a `?` inside one included),
a header carrying no query
and a field's own `q=Bearer+…` keep their `+`, and `Accept: Bearer+FAKE-…`
travels.
Encoded spacing answers the same way, since the header's scheme
readers see the decoded value the named scans see, so `Bearer%20…`, `%09`,
`%0A` and `%0D` refuse where a literal newline always did, a whole-text scheme
in a field or raw input refuses across its decoded newline, and an unnamed
scheme in an endpoint query is scanned too, so `user?x=Bearer …` refuses where
`user?x=oauth%20flows` runs. Config lines keep the line their value stands on,
folded pairs and backslash continuations aside. The strict scans' 1,024-byte
bound is a limit of the call itself, and its routes are worth naming, because
an earlier version of this page let it read as the endpoint's alone. Only a
target is bounded — every place read as one, an api endpoint and the clone,
homepage, gist and `search/issues` targets among them, so the bound stays
there — while headers, a
clone branch and positionals are unbounded, and a field file, raw input and an
inline field meet other readers beside it and refuse at every length. The
strict scans trim a value's opening spacing and then examine its first 1,024
bytes, beginning with the first byte that isn't spacing; spaces before the
value don't spend the bound, a decoded newline inside it doesn't end the
value, and material whose first byte is the 1,025th or later travels in a
target. The turn counts bytes rather than characters, and a character whose
first byte stands inside the bound is inside it whole, so an `é` whose first
byte is the 1,024th and a `€` starting at the 1,023rd refuse, where an `é`
starting at the 1,025th travels. Config lines and the scrubber have no such
bound any more, since the old 2,048- and 8,192-byte caps are gone.
`_method=expired DELETE` travels only in data and `_method="" # DELETE` in
data, raw `--input` and a note header; a direct field, an endpoint or a
direct JSON, TOML or XML key carrying either refuses, and the pricing
paragraph below states the route matrix. Shipped tests pin the escaped limit
on the five api routes and one named set of shape and credential joins on the
title, gist, workflow, recover and stdin routes as well as on api data —
thirteen routes in all, five api and eight prose — and the credential joins
split there on purpose, refusing where api data stands and travelling where
prose does. The set is the plain container with a comment, the quoted Actions
step, furniture, NDJSON, a mismatched bracket, a comment comma and a shaped
flow literal, beside the joins the table gained in that round, which were the
previous round's neighbours rather than its own, whatever this page said at the
time: a loose container's label, a fenced `Log:` line and a closed block between
fields run everywhere, `[don't, 1e999, can't]` refuses at 65 everywhere, and the
unfenced `Log:` line and a shaped word behind a tight marker pay the api price
while prose carries them with the audit clean. That round's newest neighbours —
ranges, elisions and hosts, the marker, fence and wide spellings, scheme spacing
and the bound's routes — answer through unit tests plus probes that crossed the
routes. 0.14.0's content joins stand in the table itself. Five shapes refuse at 65
on every route — a hex float (`[x, 0x1.8p9999]`), a nested block comment in both
markers (`(* (* c *) *) [1e999]` and `/* /* c */ */ [1e999]`), an emoji host
(`[x, //😀.com, 1e999]`) and a Hangul blank, U+3164, inside a loose container —
two ordinary neighbours run everywhere (`[x, 0x1.8p1]` and `(* (* c *) *) [1]`,
with no running `/* */` neighbour or emoji sequence in the table), and a second
document behind a nested comment keeps the api 64 and the prose 65 apart. The rest of that round didn't join it. Shipped cli tests name their seats exactly rather than distributing behaviours over
routes: only a clone gets both a literal space in its query and a `+`, a homepage, an
issue URL and `-R` get the space alone, a gist clone, a run URL, an api endpoint,
`search/issues` and a header carrying a link's query get the `+` alone, and a search audit
gets a spaced query; ten shaped atom and base64 cases run as a field file, inline and in a
search audit, `--input` gets one, a header gets two plus a strict `jwt hs256` that refuses
there, and the eighteen ordinary and scheme-prose neighbours run as a field file only. A
unit test sweeps all 543 spacing spellings that aren't NUL behind a name, a scheme and a
target query, and the unit tests beside the table carry different cases in different
readers: the walk carries the nested blocks, hex floats, emoji hosts and Hangul blank, the
shape reader nested blocks in both markers, a hex float and astral spacing, and both wide
decoders astral spacing, one nested block and one hex float, with no emoji host or Hangul
blank there. The cli route cross of astral spacing in wide text — the wide unit test itself ships in
both widths and both endiannesses, marked and unmarked, over body and input sources — wide
credential reading beyond containers and shape (wide prose carrying a plain `token:` still
runs), the scrubbers' word splitting and atom shapes on title, gist, workflow and recover
routes, a query's `+` seats beyond those named, and the route crosses of an HTML stray
closer, a trigram host, a ZWJ or flag emoji sequence and the exact `f64` maximum in hex
rest on probes, and that isn't a closing list, since the gist edit, release notes, editor
and other search seats named around it do too. A gist edit, a release's notes, a secret or variable value, an
alias's or extension's positional text and the editor route aren't in that
table, so those joins rest on probes there.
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

The honest claim is that api data
refuses in the spellings the readers know, not that prose can't carry a credential, and
issue and pull-request body files meet only the content guard. Raw `--input` text stays
stricter than a field value on purpose, since that file is the request itself. The costs are
that checking a token or setting a webhook's secret happens by hand, `token_type`, `tokens=1`
and a public `deploy_key` refuse too, and an `--input` or field file past 1 MiB refuses, a
large binary upload included. An unknown endpoint scheme refuses however few separators it
carries, a bare password refuses without punctuation beside it, and a homepage in either its
long or `-h` spelling, a TUF root and an OIDC issuer meet the target credential reading
without a host judgment, so token-only userinfo and a bare `…@intranet` refuse there.
`--cert-identity` and its regex get their own readings: a bare email runs again, a path,
port, colon or query brings the target reading back, and a password or credential
parameter refuses in the pattern too. A token shaped exactly like an email's local part
(`FAKE-SYNTH-123456@intranet`) and a token-only authority inside the regex run, because
nothing in either value can tell them from what the flag names. A clone flag's URL value is a
target — a bare `secret@evil.example/o/r` included, `foo@bar/baz` not — while
its branch or filter answers only for a credential, and the proper clone
branch through `-- --branch` refuses. Flag values on a command nobody modelled as a target travel beside that, and that's the
scope rather than a reading nobody widened: a target command's parser already answers for
the flag values it consumed, while `pr create --head token=FAKE-…`, `issue list --author`,
`release download --dir` and `run list --branch` run with clean records. Credential `get`, `store` and `erase` read the
whole request — cased or duplicate keys, content after the blank line, malformed
or non-UTF-8 lines, CRLF and EOF alike — and only a clean one is replayed byte
for byte, so storing a password through git can't run through the pacer. The
login has to be a
non-expiring one, since nothing in this path refreshes it. Local calls need
no login, and they drop the caller's token variables and take the configured
`GH_HOST` too, so a direct call and a wrapped one mean the same thing there.
Ctrl-C during the proof or a rate-limit refresh kills that child group before
gh-paced dies by the signal, and the capture timeout is a hard bound, grace
included:

```bash
gh-paced --account octocat -- pr view 12 --json state
```

A direct call like that one can't pin `GH_PATH`, the path gh hands an extension
as the `gh` to call back through, so an extension reached this way may call
back around the pacer. Set `GH_PATH` to your wrapper yourself on this route,
or use the shipped `gh-team`, which pins it to itself.

Or make your own `gh` wrapper script hand every call to it:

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

Copy it whole, regular-file checks included, since a directory passes an
execute test for gh-paced and the real gh alike. The script doesn't judge the
real gh beyond that, because it hands the file to gh-paced with `--real-gh`,
where the one judgment every route meets refuses a hardlink to the pacer or a
readable file that isn't a plausible ELF binary and might wrap it, with the crafted-ELF polyglot above standing as the hostile limit that heuristic can't stop. A hard-coded `--account octocat` couldn't honestly carry the
marker, since the resolver would hand the script one account and the script
would run another, and a wrapper that doesn't pin `GH_PATH` lets an extension
call back around the pacer.

The shipped `gh-team` wrapper is that script ready-made. Link it as `gh` and
put it first on `PATH`, and it's also the sanctioned route through an
allowlisted pane, draft pull requests included, because herdr-run still sees
`gh` and its subcommand. If the pane's `gh` isn't the wrapper, stop and ask
whoever owns the host setup; a bare gh or an identity probe isn't a fallback.
The user guide says why allowlisting `gh-paced` itself wouldn't do the same
work. `gh-team` also pins `GH_PATH` to itself, so an extension calling back
through the path gh hands it is paced and proved again; a direct gh-paced call
can't do that, so set `GH_PATH` to your wrapper yourself on that route. Configuration already standing isn't checked, either: `HOME`,
`XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `GH_CONFIG_DIR` choose the git and gh
configuration, the last of them for one call and aliases included — it stays
because gh-paced reads that same config to resolve the call — while `PATH`, the
proxies and `SSH_AUTH_SOCK` are limits of the same kind.
A same-host target spelled with a port in a positional, a repository value or
a `--hostname` outside `api` and `attestation` reaches for the fake placeholder
and fails authentication rather than sending the real token; those two commands
are exempt, because the wrapper rewrites their hostname. The audit log scrubs
credentials in URLs, headers and body fields over-approximately, with the
call's own key grammar, readers and spacing definition, a percent-decoded pass
included, and its token, segment and named passes split words with that
definition now rather than on White_Space, so a space in a target query, a
zero-width space behind a name and the six invisible characters before them
don't put a refused value in the log. A pushback's audit detail names the
cooldown the scanner itself called for beside that, since a late signal may drop
the banner's words whole. So
every named auth scheme with Digest pairs in any order,
a folded Digest whole because both scrubber sites take the call's span, a
shaped descriptive pair included, a shaped word in a trailing comment — a
comma inside it, a flow mapping in front of it, a block comment closing lines
later and thousands of words of comment included, since the scrubber's old cap
is gone — or behind a redaction marker, a GraphQL default feeding a credential
argument, empty
concatenations, `key_string=`, `sid=`, `a[token]=…`, arrows, tables, `.netrc`,
Dockerfile and fish lines, block scalars, anchors, command flags, an XML `<token>`
element however it's printed, a `--preview` value whole, `--json=…` and an encoded
`%40` delimiter included, emails losing their local part, and scrubbing again changes
nothing. It records a parent by pid, program and directory rather than by its
arguments. Free text you typed as free text — a query, a label, a branch, a path, a
caller tag inside its charset — still stands as you spelled it where nothing
names a credential in it, as raw fullwidth keys do, while a literal
`\u0074oken:` travels in a field file and stays in a searched audit and error
labels such as `ValueError:` and `KeyError:` stay there too. Gh's own search
commands never refuse a credential, so a named one or a comment comma there
runs scrubbed while a bare shaped comment and an escaped named credential in a
search query remain in the searched audit in full; don't put secrets there. An api search route is api
data beside that, so a named credential refuses there and the bare comment
runs scrubbed.

Check the budgets at any time. This reads local files only and never contacts
GitHub:

```bash
gh-paced status --account octocat
```

See how a command would be charged, without running it:

```bash
gh-paced classify -- api -X POST repos/o/r/issues/1/comments -f body=hi
```

Both reports answer `--json`, before or after the command, and a failure is a
document rather than prose a script has to parse. Status `--all` keeps the
accounts it could read and names the ones it couldn't, a cooldown on its own
included, while a state directory it can't list is an error rather than an empty
array. A paced call refuses the flag
before `--`, though, because that call's standard output is gh's alone; gh's own
`--json` goes after the separator, where it always did.

## Default budgets

These are per host and per account, sized so that four hosts sharing one account
stay well under GitHub's documented limits:

| Class | Default budget |
| --- | --- |
| READ | 20/min, burst 10, 500/hour |
| SEARCH | 5/min, burst 2, 150/hour |
| WRITE | 1 per 30 s, 30/hour, 1 in flight at a time |
| GIT_CREDENTIAL | 1 per 10 s, 120/hour |

Anything gh-paced does not recognise is charged as a WRITE, `repo deploy-key
view` included, since gh's reference has no such command beside its list, add
and delete. The newer reads carry their own costs: `discussion list -L 1000`
is 10 READ tokens, `skill search x -L 1000` is 10 SEARCH tokens, and
`repo read-file`, `repo read-dir`, `discussion view`, `skill list`,
`skill preview`, `release verify-asset` and `codespace logs` are reads rather
than writes against the smallest bucket. One limit reader serves every read and
search, `browse`, `credits` and `gh status` included, with `auth status` the
one exception because its exact parser refuses a `-L`; a limit nobody can
price — zero, negative, a word, empty, missing or past Go's 64-bit int —
refuses at exit 64 rather than costing one token, beside a valid limit too, and
a missing watch interval answers the same way. The largest limit gh itself can
read prices instead, and admission answers that one at exit 75. Inside a
shorthand group only a letter this priced command is known to give a value may stop
the scan, so `pr list -lLTS`, `issue list -aLinus`, `run list -bLTS`, `browse -bL0`,
`browse -cL0`, `status -eL0/x` and `codespace ports -cL0` run, while `pr list
-bL100000` prices its limit because `pr list` has no `-b`, however well another command
knows it. The body scan asks the broader arity table on purpose, since inspecting what
stands behind that `-b` is the safe direction there; they're two tables, and a test
holds the priced inventory to exactly the commands the classifier prices, with every
listed letter known to the broad table too, without deriving one from the other or
promising the letters match gh. Browse and status were regressions
an earlier round introduced without disclosing them, and a letter the priced inventory
omits can still overprice an attached value holding an `L`.

A `gh api` line is priced by reading rather than by whichever endpoint looks
benign. Each method meets each endpoint on its own, pagination already inside
the cost, and the call takes the tightest bucket (WRITE over SEARCH over READ)
beside the largest cost, because the readings are alternatives for one call
and picking one whole could hide a 10-token search behind a 1-token write.
Only GET and POST read GraphQL, so a DELETE, TRACE, HEAD or OPTIONS carrying a
query writes, as an empty or missing query, stdin, a mutation and a line with
no endpoint do; a bare `search` is SEARCH, and `GET rate_limit` gets its free
reading only as the whole line. An endpoint gets two readings beside the fields and
inputs, because neither can do the other's job. The standard one splits the raw query
and fragment on `&` before decoding each key and value, so a comma between operations
and an escaped separator inside a string don't truncate a document at its mutation. The
decoded superset reads every assignment anywhere on the whole endpoint, a
colon assigning beside an `=` unless it's doing a colon's ordinary job, so a
matrix suffix, a pipe, `%00`, a control character or a double escape can't
hide a parameter from pricing, an admin entry or an override check. That
endpoint rule isn't the whole colon answer, though, since a body string
charges a colon inside an open bracket through its glued value, as the
bracketed-time paragraph below says. A valued parameter answers at any `=`; a valueless
one is narrower, behind `? # & ; , |`, whitespace or the punctuation a suffix hangs off
a segment with, never behind a slash or a dot. One name reader judges a field, an input
key at any depth and an endpoint parameter, so `Query=`, `'query '=`, `a.query=`,
`qu ery=`, `--query=` and `nested[query]=` can't answer two ways on the wire gh moves
fields onto, while `myquery` and `x-query` stay data. A document that reader claims
in the URL therefore doesn't hide behind a benign field, the two exotic spellings
below excepted, a query there alone is a READ, and
`hooks;private:true` answers to an admin entry's `fields=`. Documents pool across
endpoints, since a body can't be assigned to a reading, while admin parameters answer
per endpoint.
The prices are exact, and several turn on where you spelled the thing. The word
`mutation` in the variables or operation name writes only behind a URL query; before it,
in a field either way, and as ordinary input data (`{"s":"mutation"}`, however escaped)
it reads, since the raw `--input` text isn't a document of its own any more. A
query-shaped key in the variables does write, `{"query":123}` as uninspectable beside
`{"query":"mutation{y}"}`, an unreadable name at the top of an input writes where
`{"!!!":1}`, `{"":1}` and `{"é":1}` in the variables stay data, and a typed `@-` or missing file writes under any
name, as a 200-deep clean input writes for depth. A body string isn't a
parameter list, and an assignment in one doesn't inherit the sentence in front
of it as its name, so valueless names there are skipped in every shape and free
text before a qualifier is ordinary data: `q=query.py is:issue`, `q=repo:o/r
slow query`, a version, a bracket tag, a bracketed log time, an `@` mention,
`Fix the query. status: open` and `query.x is:issue` read, and the filename
search paginated and slurped reads at cost 10 and runs at the default budgets
with ten read tokens really charged, a pasted non-breaking space in it
included. A bracketed log time and a bracketed IPv6 literal are ordinary data
too, although they weren't for one round: the name reader joins `query [12`
for the same reason it joins `query [x]`, so `q=query [12:30] is:issue` and
`q=query [::1] is:issue` priced as nested queries and pagination refused both
at 75, where `query 12:30 is:issue` and `query ::1 is:issue` read at ten. A
colon inside a bracket its own word opened hasn't reached the end of a
bracketed name, so it answers through the value glued to it instead, and a
digit colon the name reader joined (`query .12:30`) answers the same way.
`[16:9]`, `[1:2:3]`, `[2020-01-01T00:00:00Z]`, `[fe80::1ff:fe23:4567:890a]`,
`[C:\x]`, `[perf:slow]`, `[bug:123]` and `[src/main.rs:12]` read on every body
route, paginated and slurped at the default budgets included. The colon keeps
its assignment, because `:mutation{y}` needs one to exist, so `[12:mutation]`,
`[::mutation]`, `[perf: mutation]` and `.12:mutation` still write, while a
mutation behind whitespace is another search term and `query [12:30]
a=mutation{y}` reads the way its unbracketed control always did; admin fields
and the override check see exactly the parameters they saw before from the
colon, although the spacing that joined the definition in the same rounds
separates their parameters in the new spellings too, so `hooks?name=x<U+180B>y`
names a valueless `y`.
The prices
are exact too. A bracket closed before the colon names a nested component even
where the component is digits, so `query [x]:1`, `query [12]:1` and `query[
12]:1` write on the routes where the colon assigns, `query[12:30]` with no space
still writes because a word that itself carries `query` didn't move, and `query
]12:30` and `query [a]/12:30` write, since a closing bracket in the word is
what keeps `query [12]:1` nested. `query [12:30]=1` reads now, because the
colon resets the hard segment, while every `=` neighbour, real keys and
endpoints didn't loosen, and an ordinary colon can't supply the query a request
was missing. A digit value stringified twice or more is the exception this page once smoothed over,
since three levels read for the same reason two do: digits ending at a slash or a
backslash are a port, and the escaped quote supplies that backslash, so `query [12]:1`,
`query [x]:1` and `query[ 12]:1` read stringified twice or more where they write
elsewhere, pre-existing and carrying no mutation cheaply.
The mutation fuzz, differential and route counts behind
that are probes rather than shipped tests; the shipped evidence is the
bracketed pair at the default budgets beside the family in classification. Assignments still price, because the assignment carries its
contiguous name, extended across whitespace only inside a name, and the
segment answers wherever the narrow key isn't already nested, so an
unreadable narrow key can't discard a name nobody looked at.
`x=query[ x ]=mutation{y}` paginated refuses at 75 as WRITE 10 where it read
before, `nested[ query]=1` writes because a nested name wins over a narrow
document one, and `x=query=mutation{y}`, `x=a qu ery=mutation{y}`,
`qu ery.x=1`, `query [x]=1`, `query .x=1`, percent and control spellings and
nested `query.x=1` write beside them. A word with no letters or digits can't
disconnect a name, so `query _=`, `query -=`, `query (=`, `query _ .x=` and
`qu - ery=` carry the name a real key would, and a closing bracket carries its
opening one however many words stand between them, while a readable word still
disconnects it: `query a .x=1`, `query a [x]=1` and `query é .x=1` read beside
a benign query, as `query. x=1` and `query/ x=1` do, because a space after the
joining punctuation is a sentence or a path. A colon doesn't assign where it's
doing a colon's ordinary job at a scheme, two slashes or backslashes or digits that
end at a slash or a backslash, bracketed name included, so `query[x]://mutation{y}` and
`query.py:8443/x` read where `query.py:12` writes and a known scheme keeps its
colon even half-spelled. A colon inside an open bracket above is a different
question, since it keeps its assignment and only the charging changes. An
empty name
right behind another assignment character isn't read again, which leaves
`a::mutation` reading where `::mutation` writes. An assignment in a body
string whose segment holds no ASCII letters or digits at all answers through
the value glued to it, so `!!!=mutation{y}`, a bare `=mutation{y}`,
`:mutation{y}`, `..:mutation{y}`, `é=mutation{y}` and a fullwidth
`ｑｕｅｒｙ=mutation{y}` write beside a benign query, while `!!!=1`, `=1` and a
divider of `=` signs stay data. The segment is the boundary rather than the
narrow key, because a readable word in it is a name however little the key
says: `a=1 !!!=mutation{y}`, `is:issue !!!=mutation{y}`, `slow
..=mutation{y}`, `slow _=mutation{y}` and `count -=mutation` all read at cost
1.
An empty or unreadable real key — a field, a key at the top of an input, or a
name on the endpoint — stays uninspectable, while the variables spellings
above stay data, since a request's own keys are the ones whose meaning the
wrapper has to know. An opening bracket joins unconditionally where it ends
the word in front of the assignment, though, so the malformed `query[
is:issue` writes where `query[0] is:issue` and `query[perf is:issue` read.
Whitespace here isn't ASCII whitespace. The Unicode White_Space property, 25
characters from the non-breaking and em spaces to the line and paragraph
separators, separates words exactly as a space does, and so do the zero-width,
bidi and blank characters pasted text carries although Unicode won't call them
whitespace, a byte-order mark, a soft hyphen and the Mongolian vowel separator
and the free variation selectors around it (U+180B–U+180F) included. The reader
names the kin outright now rather than sampling it — every assigned format
character, the full Egyptian range U+13430–U+1343F included, the other assigned
default-ignorables, variation selectors in both planes, and the characters
Unicode names as blanks, fillers or spaces outside those classes, spelled out in
the guide — 544 code points in the union, with a shipped test pinning the count.
Lost signs, viramas, phonetic combining marks, visible separators, blank
symbols and unassigned points
stay outside.
That set isn't pricing's
alone, since the one spacing definition above serves the classifier, the
credential readers, both scrubbers and their word splitting, the loose reader
and both wide decoders.
The byte-level shape reading keeps single-byte controls out on purpose,
because a CJK unit's bytes are controls as readily as `\x01` is, which is why
that control travels in front of a container. A letter or a digit in any alphabet stays itself, and every other
non-ASCII mark reads as soft punctuation, so an em dash or an emoji between
`query` and `x` carries a document the way `query!x` does. Compatibility and
lookalike spellings aren't folded: a fullwidth dot is soft punctuation, a
fullwidth `＝` or `：` isn't an assignment at all, `ｑｕｅｒｙ.x=1` reads although
`ｑｕｅｒｙ=mutation{y}` writes as an assignment nobody can name, and a Cyrillic
letter in the word says something else. A non-breaking space in an endpoint
value separates parameters the way an escaped space always did beside that, so
`hooks?name=x<NBSP>y` names a valueless `y` a restricted entry refuses. A
nested name writes whatever its value says on every route tried, the bracketed
and digit colons above and a digit value stringified twice or more aside, and three
disagreements remain with reasons: punctuation hanging off the word is a
document in a field and a body string where an endpoint and a non-string JSON
value fail closed, an unreadable name with nothing in its value stays data
only in a body string and the variables, and a brace inside the word reads in a
body string and behind `;`. Where the word stands before an unrelated
assignment, the glued value answers only for the first such assignment in the
same hard segment: `q=slow query a=mutation`, `query. x=mutation{y}` and
`query. x=;mutation` write, while `query is:issue mutation`, `query
is:issue a=mutation{y}`, `query, a=mutation{y}` and its `;`, `&`, `|`, `?` and
`#` spellings, `query 12:30 a=mutation{y}`, `query https://example.com
a=mutation{y}` and `query a=1 mutation{y}` read, because an intervening
qualifier, a hard separator or whitespace in front of the mutation is a real
boundary; a time is one, since the colon's own glued value is `30`.
`query is:issue,mutation` still writes. The endpoint didn't
loosen: a valueless `query`
in the middle of a URL document, `graphql?query=query{x}&q=slow+query` and a URL
document holding `search(query:"slow query")` still write, where JSON variables in
the URL and the field spelling read, and a `_method=` behind a comma in a URL string
refuses. A wide segment that doesn't end in the word can't vouch, so a brace no
longer invents a document (`graphql;z=query{a(b:1)}` and `-f 'x=query{mutation
a(b:1)}'` alone write for want of a query), and benign `graphql;query{x}=query{y}`
and `graphql;query x=query{y}` write where their field spellings read. A narrow
assignment in the text does vouch (`z={query:1}`), a mutation in front of a snippet's
colon reads as data beside a benign query while one behind it writes, and
`z=query.x{a:b}` writes either way. Digits are a port only where a path follows them,
so `graphql;query:/mutation{x}` writes while `query:1/mutation{x}` and
`query://mutation{x}` stay reading. An empty `;:x` names no admin field,
because `::1` and `https://[::1]/repos/o/r/hooks` have to run, although
`graphql;:x` writes in pricing beside `graphql;=x` and `hooks;private[ x ]:1`
refuses beside its `=` spelling. Ordinary directives and aliases keep reading
at cost one (`query{x@include(if:true)}`), which is why exotic brace spellings
read where the field writes — `graphql;qu{ery}=mutation{y}`, `x=qu{ery}=mutation{y}` in a body string and a valueless `graphql;query x;`, where the
real `-f qu{ery}=` key writes — and `_me thod=DELETE` still runs. A long endpoint or body grows with its length
and the depth of a binary search rather than its square, in the shapes timed,
although that isn't a claim that it's fast: the 120 KB `a=` case that took
11 s and nearly 7 GB answered in 13 ms at 8 MB in release on a hot machine.
One long unbroken atom behind thousands of `${x:?` openings was the square the
shipped shape list hid one round, with repeated token fields, clean Digest
pairs and four more squares outside the counter beside it — a line with no
spacing, the endpoint scrubber behind `12:30;` or `a=1;` repeated, a container
full of addresses, and a block comment that never closes or closes hugely
later. The index answers a clipped range once — exact ranges only, so queries
clipping different long atoms don't share an answer. The next round hid a hang
in the same gap, and it's worth keeping here because it's the clearest example
of why a counter's scope matters: a closed `[null,` repeated 180 times is
1,266 bytes, and it didn't finish in 20 seconds in the review that found it,
while 200 levels didn't finish in 60 and 4,000 didn't finish in 180; an earlier
version of this page gave the shorter input the longer one's timing, which isn't
the observation on record. A depth bound wouldn't have settled that reader,
since a failed nested attempt would still have been retried level by level and a
deep empty value would have refused where its shallow spelling runs, so the
empty reading finds the container once and judges it in one forward pass with an
explicit stack, asking strict JSON exactly where an escaped double-quoted value
could make the grammars disagree.
Marked UTF-16 token
fields and nested curly quotes were quadratic beside it. The shape reader
decodes a wide spelling only as far as the reading needs now, starting at 128
bytes and growing by fours; the same square in UTF-8, where every assignment
inside a comment label or a block comment searched for the same newline or
closer again, closed with it; and curly quotes match in one stack pass per
line. Two join fixes belong with those, because a cache can be fast and wrong.
The block-closer cache keeps each closer beside the place its search started,
and only a search that started at or before the cursor answers, since
borrowing a far closer swallowed a second document in `a: /* b: [1] /*x*/ [1]
/*y*/`. A long closed block on a wide line is closed rather than priced too:
suffixes of one line share its one decoding, with identity, width, endianness,
alignment and length proved before anything borrows it, and that shape went
from 2.724 s to 0.037 s at 176 KB in release, doubling to 0.064 s at 352 KB. The
hang's own neighbour was quadratic all the same, because its callers didn't
share the answer: `token=` with `{token:` repeated took 0.572 s at 2,000 levels
and 2.263 s at 4,000, with 16,000 timing out at 25 seconds. One container pass
records every container it met now, material and mismatched included, and the
assignments that follow borrow those readings under the same slice end, since
the end is part of the question. A YAML anchor chain was the pre-existing square
beside it (`&a ` repeated timed out at 20 seconds at 64,000 where tags stayed
linear), and it's fixed rather than named: one strip walks a chain and records
where it ended for every anchor and tag in it. The range boundary counts two
dots rather than the whole run, and an address doesn't recount its slash run at
every slash, where `[x,` plus 64,000 dots took 1.539 s as a title.
Caching an exact clipped range still left every assignment inside an excused
container trimming a different length of the same closing braces, so the
index records each shape predicate's trim runs and a search finds the core a
range keeps, which ranges differing only in their furniture then share.

That red work test wasn't a join defect, since the perf slice failed it alone
and cred and content hadn't moved anything under it; the unshared question was
the trim runs. The join audit's real findings were prose `?` and `#` marks
quadratic in the scrubber (one pass took 120 KB of `a?` from 7.37 s to 0.096 s in the timed probe, with a shipped shape at half that size, `a?` and `a#` 30,000 times each, pinning it), glued releases the atom shapes had lost
(`ubuntu2204`, `python312` and `kubectl129` run through a finite runtime family,
`hunter123` and `python123456` refuse), and clippy never having run on the
integrated tree, where it found three errors.

Release timings are the whole wrapper, fake included, and the shapes they name
are what they cover; a shape nobody timed isn't covered by them. That round's
set, at load 48 to 50 on 316 threads, puts the 180-level nested null at 0.022
s and running, 16,000 levels at 112 KB at 0.021 s, pure brackets at 0.014 s
for 32,000 and 0.020 s for 64,000, marked UTF-16 token fields at 0.069 s for
480 KB where they took 6.5 s, the same line in UTF-8 at 0.164 s for 240 KB,
wide benign text at 0.032 s for 160 KB, curly openers with one closer at 0.021
s and curly groups at 0.017 s, and the UTF-8 comment-label and unclosed-block
lines at 0.015 s and 0.018 s. Doubling stayed flat to linear in every row, and
the wrapper's own start-up is most of what's left. The earlier timed set
stands by its own shapes rather than by the readers that changed: at load 48
rising to 65 it put the long atom at 0.060 s for 160 KB and 0.214 s for 900
KB, the `${x:?` body at 0.487 s for 950 KB, prose at 0.779 s, braces at 0.071
s, and credential-dense fields at 0.165, 0.315 and 0.586 s as they grew from
240 to 900 KB, with tight semicolon parameters, blocks between fields and
addresses in brackets each roughly doubling when the body doubled, and
`12:30;` repeated 8,000 times classifying in 18 ms. A long bracketed name
keeps a large constant at 382 ms for 8,000 brackets, so linear isn't a claim
that it's cheap. 0.14.0's shapes ran whole in release, the whole wrapper with the fake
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
way, and the search rows are the ones that show the scrubber. None of those
repetitions is hot-host evidence, that round's included, since load 132 to 140
on 316 threads means the host wasn't above 75% CPU.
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

No shipped test asserts a clock for the readers. The windows a review named are
redesigned rather than named, and so are the four shorter windows in three places that a later census found beside them, which is why no sentence here closes the list. The 100 ms
late-signal loop, the header block, the stopped reader's test window and the
stalled stderr synchronize on events — the reap and the late-signal loop itself,
a reader standing in the pushback hook, seen as the lock file's descriptor in
`/proc/<pid>/fd`, a blocked writer, a write that's in flight — and the lease
child lives until the test kills it. A late signal still bounds its banner's
stderr write to two seconds, since that's the behaviour, but no test needs the
words inside them: the audit's pushback record names the scanner's own cooldown,
which carries more than the banner did, the replay suite pins the wording where
nothing is flushed, and cooldowns are read as each record's own duration, which
drops the hundred seconds of drift the old comparisons allowed. A bucket that
time can't refill replaces the credential knob's single second and the budget
test's ten-second interval, whose comment claimed an immunity moving a window
entry back hadn't bought; the clock tests assert the absolute timer and the
deadline reached, where a measured half second measured scheduling, although
they still sleep 50 ms and 0.6 s with no upper bound to miss and a suspend
during the sleep itself isn't exercised. The unread page's second page doesn't
exist until the first reader stands in the hook, and one clock reading ages a
snapshot's directories and judges them. Simulated deschedules past every old
window still passed in a scratch copy, and disabling the rescan still reddened
the held-reader and stopped-reader tests, the held one on the audit alone.

What stays is a list at the scope of the census that found it, and the user guide carries
that census at fuller length. The slow-consumer test
sleeps four seconds on purpose, since reading late is the behaviour and a late
gh makes its proof weaker rather than red. The cut-delivery tests write a 429 in
three stdout steps a second apart, which is a real fixed window in the terminal
half that nobody redesigned. The identity capture's ten seconds are a production bound no setting moves, and they're a
wall in front of nearly every paced test rather than one interrupt, since every paced cli
call needs the fake's identity read to answer inside them; the interrupt test also has to
land its Ctrl-C inside them, where its refresh capture is given an hour although the first
paced call in most sandboxes still needs the refresh fake inside the default twenty
seconds, and the unknown-403 wait is the longest the configuration allows at 300 s,
because the signal has to land inside it. The stopped reader keeps its three-second hook waits against a two-second
idle cutoff, the held reader holds the lock for at least 2.5 s, a watch keeps
its two-second deadline and five-second kill grace, a late helper writes lines
half a second apart, and production's own polls, five seconds for a write in flight
and a second for a refresh, lengthen a test without changing its answer. The generous walls stand beside those, named
because a wall is still a number somebody chose: test polls run to 300 s throughout — a log line
or a file's text, the reap, the late-signal loop, the pushback hook, a signal
repeated until the call exits, the reader stopping, a cooldown record, a child
exiting or becoming a zombie, a capture's group going away, and the runner's
stale hang-up, descendant and drainer waits — most of the fake's release files expire after ten minutes while `FAKE_GH_LATE_GO` polls
without a bound, a leak shape rather than a window a test can miss, the lease, capture and
descendant children each live 300 s unless killed first, and the lock waits a test
outlasts, the budget and credential bounds behind a frozen bucket and the refresh capture
are an hour. Default bounds stand behind the chosen ones too: thirty seconds for the
account lock and a credential wait and 900 seconds for an ordinary wait, so a process
descheduled while holding the lock past thirty seconds fails a concurrent neighbour at 70
and a cooldown assertion has to run its next call inside the 900-second floor, while the
one-second credential bounds in the lock tests are safe by outcome, since the holder is
indefinite and the first `flock` try always happens.
The late-signal wait reads `/proc/<pid>/wchan` for a sleep beside that, so a
kernel answering `0` there would fail tests loudly after 300 s rather than
flake, and the hook wait reads `/proc/<pid>/fd` for the lock file beside it. A
bucket frozen a week ahead is in that list in its own way, since the identical
sleeps it computes are bounded by the hour the test chose rather than by the week.
"Read once" is one classification rather than a call beside that, since an
ordinary call that reaches its snapshot classifies twice, a local call, a
refused alias or a call refused before its snapshot once, and a line carrying
`git-credential` as its own argument four times where it reaches a snapshot
and three where it's local or refused first. A call refused before the wrapper
exists at all — a bad account or host, nesting past the depth limit, a
non-UTF-8 `GH_PACED_REAL_GH`, `GH_PACED_DEPTH` or `GH_PACED_INFLIGHT_CHAIN`, a
real gh that can't be resolved, or an unreadable config or state directory —
classifies zero times, or once with `git-credential` standing as its own
argument. Shipped tests pin the wrapper's counts and the early credential
check separately, an expanded alias at two and a refused alias at one
included, beside an alias whose expansion can't be made at one and exit 64, an
unreadable configuration at one and exit 78, and a call refused before the
wrapper exists at zero, or once with `git-credential` on the line; a shell
alias isn't pinned, because its count isn't named here. The whole-call sums
follow from those pieces, since no shipped test observes the composition in
one process and pinning it would take production instrumentation. A method override refuses in the spellings
the readers know, in a header, a field, any endpoint parameter or a body file,
XML and colon assignments included, since server support is unverified and
`-X` says it plainly; an empty `X-HTTP-Method-Override:` asks for nothing and
runs, as `_method=` always did. `_method=expired DELETE` travels only in data
— a field's value, a field file, a JSON body string, a GraphQL variable or a
search term — since a direct `-f` or `-F`, an endpoint query, colon or matrix
parameter, an `X-Note:` header carrying the text, raw `--input` and a direct
JSON, TOML or XML key all refuse at 64. `_method="" # DELETE` travels in data,
raw input and a note header, and refuses where a real key carries it: a direct
field, an endpoint in any of those three spellings, or a direct JSON, TOML or
XML key.
`--preview` and `-p` have to name a short hyphenated word — at most 32 characters,
lowercase first, lowercase or a digit last, single hyphens, no control character, no
wholly hex run of 16 or more, no unbroken word of 20 or more, no credential-shaped name,
one space behind a comma the only spacing. `Inertia` refuses, but a shape is all that
proves: `hunter2` and `abcd1234-efgh5678-ijkl9012` have it and read at cost one. Gh
turning one into an `Accept` header is inference nobody here has confirmed against a
real gh, as a front end honouring a matrix parameter is. Every priced flag counts beside that, each
method, `--input`, limit and interval included, and pagination or a watch is
on when any occurrence is on. A script that appends `--paginate=false` to a
caller's `--paginate` therefore still pays 10 tokens — drop the caller's flag
instead — while a single false really is off and `--include` keeps pflag's
last occurrence, since it describes output rather than pricing anything. The
same scan still examines a separate value in its own right, so it reads
`--label -dL --limit 1000` as a limit without a number and
refuses it; `--label=-dL` keeps the label one word. Bundled booleans before a
limit still price it, and a letter this command doesn't have doesn't stop the scan. A wait longer than
`GH_PACED_MAX_WAIT` (default 900 s) is refused with exit status 75, and so is a
single call costing more than its class's burst (a paginated write or search,
or a list `--limit` above 1,000 items), since one gh call makes those requests back
to back. Watch loops (`gh pr checks --watch`, `gh run watch`) are refused with
exit status 64 unless `GH_PACED_ALLOW_WATCH=1` is set; poll with repeated plain
calls instead.

git's credential helper (`gh auth git-credential get`, a GIT_CREDENTIAL call)
never waits long, because git may hold its caller's locks meanwhile: during a
cooldown it is refused at once, otherwise it waits at most
`GH_PACED_GIT_MAX_WAIT` (default 30 s), its waits for the state lock included.
Either refusal exits 75 (70 for a state lock that was not free in time) and
prints `quit=1`, so git stops instead of prompting; so does any other failure
before gh starts, a gh that cannot be executed (exit 127) included.

Run `gh-paced userguide` for the full reference: the classes, the citations
behind each budget, the configuration options, and every message.
