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
  everywhere. A number outside the finite range refuses alone, in an
  opening or mismatched container (`[{] 1e999]`, apostrophes and addresses
  beside it included) or bracketed in a JSON string, where a sentence, a
  fence, an example under a heading or `{"a":"1e999"}` mentioning one
  doesn't; marked wide text decodes whole, while unmarked bytes keep their
  pattern, with a route on it —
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
`--gh-cmd ""` prints help in both, and `--repo ""`, `--net-wrapper ""` and
`--gate-check ""` print help in Python and exit 2 in Rust. Rust's flat parser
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
ordinary help moved across the release in Rust's every help and Python's
top-level one, although Python's five subcommand helps were byte-identical.
Shipped tests pin that parser table in both editions now, the
flags the table leaves to its rule included, with a recorder showing what a
live plan actually sent where a flag-shaped word is a value. Rust's own
behaviour didn't move apart from that version string and its embedded guide. Its `--net-wrapper`
in both editions stands in front of live calls and the priority command but never
local git, and Python wrkviz's `GhApiTransport(gh=...)` resolves a bare first word at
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
small print, though: a leading `./` and duplicate slashes drop, and the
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
`which` that reads an empty entry as the working directory. Nothing else about
Rust wrkviz moved, apart from the version string and the embedded guide it
prints, and Rust dagrun and the Rust planner didn't move apart from theirs
either. Python dagrun's git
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
kernels, notebooks, transpilers, linkers and assemblers beside them, while
transcripts and manuscripts aren't scripts. That's beside preload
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
`signing2_name` and `acmevault2_name` — where `vault2_hex` and
`code_signing_hex` still refuse. The price is that
`code_signing2` refuses with the rest, although `code_signing` itself runs. A
benign modifier names its word rather than the
material behind it, so it doesn't keep its word benign with material behind it
except for `public_key_data` and its kin and a plain `status_code_value`. The
benign lists are the only escape, so `hash_key`, `config_key`, `calling_code: 44`,
`seed_value`, `keycode`, `key_value_store`, `id_rsa.pub` and exact metadata across
fourteen stems and thirty-eight metadata words run. That metadata now covers
`oauth`, `jwt`, `signature`, providers, rates and `sessions_per_day`-shaped units,
so `oauth_provider` and `sessions_per_day` run beside `apikey_name` and
`credential_id`. That's not a promise that no unenumerated variant exists, since
the stems and owners are still a vocabulary and raw fullwidth keys and a literal
`\u0074oken=` in plain text run; what closes is the unknown modifier, material
tail, glued tail and glued prefix or index around a known word. An unlisted
benign compound beside one — `promo_code`, `login_redirect_url`, `key_text` —
refuses as the price, and whole ordinary words means the reader's list rather
than English generally, since `certificate_renewal` refuses where
`signing_department` and `identity_team` are listed now and run. One shared reader
finds the key before each `=` and `:`
for the credential scan, the override scan and the scrubber alike, taking spaces, tabs and
quotes off first, because the quote in `"token": "…"` and the space in `token = "…"` used
to empty the key. What stands in a field value then decides the reading rather than whether
it holds whitespace. JSON keeps every duplicate key, so `{"token":"…","token":""}` doesn't
read as a body with no token, while a typed `false` or `null` and `{"token":false}` carry no
material and run and a number can be a PIN, while a raw `-f token=expired` still
refuses by name. Bytes that read as a loose JSON document and don't parse — depth,
NDJSON, JSON5 comments and unquoted keys, UTF-16 or UTF-32 in either endianness,
a mark, a number outside the finite `f64` range — refuse as uninspectable, clean
contents included. `#`, `;`, `--` and `<!-- -->` comments count in front of a
document beside `//` and `/* */`, although a comment alone doesn't turn a
plain container into one, so `# Title` with `[1]` behind it runs without a
blank line, and a `#` line with a blank line behind it is a heading, so clean
JSON under one runs beside it. An integer the parser
can hold runs exactly as written, 30 digits and `1e308` included, while `2e308` and
four hundred nines refuse beside `1e999`; an integer's edge is the parser's range
rather than the mathematical one, so `17976931348623156 * 10^292` runs while
`17976931348623157 * 10^292` and `f64::MAX` as an integer refuse. The reader
matches serde there now, so that sliver answers the same alone, in `[x,…]`,
behind a tail or mismatched bracket and bracketed in a JSON string, where a
new reader had quietly made it depend on the route. A byte-order mark names
the encoding, so marked UTF-16 and UTF-32 in both endiannesses decode whole
however many units don't fit the ASCII pattern, and the decoded text meets
the same questions as UTF-8: a marked payload refuses the way its UTF-8
spelling does, while two CJK characters in front of `[1e999]` travel the way
words in front of a container do. Unmarked bytes keep their pattern, with a
route on it. One unit that doesn't fit doesn't hide an escaped run, and two
zero-width spaces with the first among them hide an escaped run, `{"a":1,}`
or `[1e999]` from an issue body in unmarked UTF-16 in either endianness,
while a field file and `--input` still refuse the same bytes at 64; a single
zero-width space first hid the container and the number from an issue but not
the escaped run. Unmarked UTF-32 with two zero-width spaces hid all three
payloads on both routes tried, so the encodings don't answer alike.
Shape turns on furniture, and punctuation
inside a bracket isn't furniture: `[2024-01-01] ERROR…`, `[10:30] …`, `[1.2.3] …`,
`[::1] …`, `[100%] …`, `[3/4] …`, `[1] First…`, `[true story]`, `{} is what the API
returned`, `{'a': 1} is the dict it printed`, `{3:2} aspect ratio` and a checkbox
stay Markdown, as `[] # no labels came back`, `{} # empty result from the API`
and `[1] /* unterminated` do, with only a comment on either side or both. A
comment around one plain container is a label on it however loose the
container is, so `{'a': 1} # the dict it printed`, `['bug','ui'] # the
labels`, `{3:2} # aspect ratio` and `[NaN]`, `[+1]` or `[01]` with a `#`,
`//`, `/* */` or `<!-- -->` label run as an issue body and on the api routes
alike, while furniture, a second document of any shape and a container
nobody labelled or closed keep refusing. A number behind a label answers at
the content guard rather than the shape reader beside that, so `[1e999] # a
note` refuses at 65 on an api route where it refused at 64 before. Freeing
the label didn't inspect a loose container's strings as strings, either, so
`['[1e999]'] # note` travels where the strict `["[1e999]"] # note` refuses,
although a token in the container or its label still refuses on an api route.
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
example is prose however its lines are introduced, so a fenced `Log:` line
and a fenced Python snippet run everywhere, although a credential in the
fence still refuses on the api routes and an escaped credential key there
travels whether a name introduces it or not. Fences read the way Markdown
writes them — at most three spaces, three or more backticks or tildes, a
closer in the same character at least as long with nothing behind it, and an
unclosed fence running to the end — with one edge worth knowing: a fence
indented four spaces at the very start of a field value or a JSON string
reads as a fence, because those readers trim the value first, where
`--input` keeps the indented reading. An indented block on its own isn't
prose, because four spaces and a tab are JSON spacing, so an indented
`{"a":1,}`, `[1e999]` and whole `{'a':1}` refuse (64 on the api routes, 65
as an issue), while indented text after a paragraph runs. A heading shelters
more than clean JSON beside that: `# t` with a blank line in front of
`[1e999]` or `["[1e999]"]`, and `> ["[1e999]"]` or `- ["[1e999]"]`, travel
as an issue, a field file, `--input` and a JSON body string alike, where the
`//`, `/* */`, `;` and `--` spellings of the same blank line refuse at 65 and
an escaped run under a heading still refuses wherever it stands. A whole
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
fenced example runs. An apostrophe isn't a quote and an address isn't a
comment beside that, so `[don't, 1e999, can't]`, `[https://example.com,
1e999]`, `[//cdn.example.com, 1e999]` and `[a//b, 1e999]` refuse for the
number on every write route, while a number genuinely inside a string or a
real `//` or block comment beside a value still runs. Quotes need the
boundaries a string token is written with — curly quotes nest, a Python
prefix counts as the string it is, and backticks keep their reading across
lines — and the walk reads an address rather than skipping it, so a number
in its path and a marker in a path answer too. The walk asks the shared
comment reader only about `//` and `/* … */`, since those are the comments a
container can hold, so `[1 # 1e999]` refuses in its `;`, `%`, `--`,
`<!-- -->` and `(* *)` spellings as well. Its prices are plain: a string
written tight against letters isn't a string token here, so `['1e999'ms]`
and `['users' 1e999']` refuse for a number somebody meant as text, and the
bare `["/*", /* 1e999 */ 1]` refuses for its content shape rather than the
number, since the walk finds no number in it and the prose spelling runs. A string's contents aren't numbers on their own, so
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
`key_error_data` still refuses. That traceback carries a price worth naming:
`KeyError: 'FAKE-…'` travels and remains in a searched audit, because a
hash-shaped cache key such as `KeyError: 'abc123456'` can't be told from a
secret somebody named one with. Command substitution stays expressly priced
beside it, since `export TOKEN=$(gh auth token)` refuses in a field. The Actions `id-token` permission is
value-aware, so `id-token: write` runs in a field file, a raw body, a JSON
mapping and a JSON string while `id-token: hunter`, a shaped comment beside
`write` and `id_token` refuse. A JSON permission reads its whole string rather
than its first line, so `{"id-token":"write\nFAKE-…"}` refuses through
`--input`, stdin and a field. The scheme reader finishes the curl question in either
direction: `curl -H "Authorization: Bearer $TOKEN" …` runs, `Basic $CREDENTIALS`
and `Token {{ env.TOKEN }}` beside it, while a shaped value behind that scheme
refuses. A reference beside an address runs too, so `Bearer $TOKEN
https://api.example.com/x?sha=abc123456`, a bare `?per_page=100` and
`token: $TOKEN https://example.com/docs#rotation` run in a field, and a
quoted scheme concatenated to a code expression —
`{'Authorization': 'Bearer ' + os.environ['TOKEN']}` — runs everywhere, where
`+ "hunter"` stays material. A raw `--input` body isn't a place for prose,
though, so `token: $TOKEN https://example.com/docs` refuses there although
the field file and inline spellings run, and quoted-key JSONC such as
`{"x":1, /*b*/ "sha":"abc123456"}` remains uninspectable content. Angle brackets, an error message and a template don't excuse a shaped
literal (`token=<FAKE-SYNTH-123456>`, `${TOKEN:?FAKE-SYNTH-123456}`,
`{{ FAKE-SYNTH-123456 }}`), though `<your-token>` and `${TOKEN:?token is required}`
remain the named price, as a password that's really `expired` does. Furniture
doesn't end the value question, because a per-line index reads comment spans
beside the assignments a separator introduces, so a comment hasn't introduced
a field in any marker. One reader draws that boundary for the call, both
scrubbers and the number walk: a block marker (`/*`, `<!--`, `(*`) opens a
comment wherever it stands outside an address, and a line marker (`#`, `//`,
`%`, `--`, `;`) opens one unless the punctuation is plainly doing another job
where it stands. Those jobs are an address, from a scheme's `://` to whatever
ends it, a marker glued to a word character on both sides (`a//b`,
`${TOKEN#prefix}`; `$` isn't a word character), a long flag on a line that
names a known program — curl, git, docker, python3, cargo and their kin, with
the guide naming the list — and a tight `;` that introduces an assignment,
although a spaced `;` is an INI comment whatever follows. A block ends at its
first closer, a line comment at its newline or carriage return, and nothing
knows what a quote is. Tight markers therefore refuse and scrub clean:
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
flags run. A shaped word behind a comma and a colon in a header refuses, and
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
`x: basic checks` run in a field and the audit, because capitalisation is the
line for every scheme in the named set the guide lists whole — bearer, basic,
token, negotiate, ntlm, digest, oauth, jwt, kerberos and their kin: a
lowercase scheme from that set carrying a plain word travels, a shaped or
base64 value or a capitalised scheme refuses however plain, `token\thunter`
keeps refusing, and a real header knows no prose. A Digest realm on its own still doesn't answer,
however it's spelled. An empty `Authorization:` or `X-HTTP-Method-Override:`
runs where a nonempty one refuses. A shaped or quoted
credential doesn't travel for standing in a sentence, although plain words around a
plain word run and an unquoted passphrase on one line can't be told from notes; the same
value continuing on indented lines doesn't travel. An escaped stringified
credential under a heading or a fence travels with the audit clean, although
the plain object there refuses on an api route — clean JSON under a heading is
prose on a body, title, gist, workflow or recover route, so it doesn't refuse
there. Gh's own search commands never refuse a credential at all: the query
travels, a named one runs scrubbed, and a bare shaped comment remains in the
searched audit. The SEARCH class also covers `gh api` on `search/...`,
though, and there the same named credential refuses at 64 in the endpoint, in
a `-f q=` field and in `--input`, as it does in a GraphQL search variable,
while the bare comment on the REST route runs scrubbed. One parameter value
isn't a config line, either, so an endpoint, header or positional value reads
through decoded `%0A`, `%0D` and literal newlines: `user?token=expired%0A…`
and plain `expired%0Ahunter` refuse, a real `&sha=` still ends the value, and
`user?q=hello%0Aworld` runs, although a spaced `;` after a decoded newline is
still a comment and `user?token=expired%0A;sha=abc123456` refuses. Config
lines keep their first line. The strict scans trim a value's opening spacing
and then examine its first 1,024 bytes, beginning with the first byte that
isn't spacing; spaces before the value don't spend the bound, a decoded
newline inside it doesn't end the value, and material whose first byte is the
1,025th or later travels in an endpoint. Config lines and the scrubber have
no such bound any more, since the old 2,048- and 8,192-byte caps are gone.
`_method=expired DELETE` travels only in data and `_method="" # DELETE` in
data, raw `--input` and a note header; a direct field, an endpoint or a
direct JSON, TOML or XML key carrying either refuses, and the pricing
paragraph below states the route matrix. Shipped tests pin the escaped limit
and the shape joins on the title, gist, workflow, recover and stdin routes as
well as on api data — thirteen routes in all — and the credential joins split
there on purpose, refusing where api data stands and travelling where prose
does. A gist edit, a release's notes, a secret or variable value and the
editor route aren't in that table, so those joins rest on probes there. The honest claim is that api data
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
its branch or filter answers only for a credential. Credential `get`, `store` and `erase` read the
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
credentials in URLs, headers and body fields over-approximately, with the call's own
key grammar and readers: every named auth scheme with Digest pairs in any order,
a shaped descriptive pair included, a shaped word in a trailing comment — a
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
names a credential in it, as raw fullwidth keys and a literal `\u0074oken=` do.
Gh's own search commands never refuse a credential, so a named one or a
comment comma there runs scrubbed while a bare shaped comment remains in the
searched audit in full; don't put secrets there. An api search route is api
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
decoded superset reads every assignment anywhere on the whole endpoint, a colon
assigning beside an `=` unless it's doing a colon's ordinary job, so a matrix suffix, a pipe,
`%00`, a control character or a double escape can't hide a parameter from pricing, an
admin entry or an override check. A valued parameter answers at any `=`; a valueless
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
text before a qualifier is ordinary data: `q=query.py is:issue`,
`q=repo:o/r slow query`, a version, a bracket tag, an `@` mention,
`Fix the query. status: open` and `query.x is:issue` read, and the filename
search paginated and slurped reads at cost 10 and runs at the default budgets
with ten read tokens really charged, a pasted non-breaking space in it
included. Assignments still price, because the assignment carries its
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
doing a colon's ordinary job, bracketed name included, so
`query[x]://mutation{y}` and `query.py:8443/x` read where `query.py:12`
writes, a known scheme keeps its colon even half-spelled, and an empty name
right behind another assignment character isn't read again, which leaves
`a::mutation` reading where `::mutation` writes. An assignment with no
readable name answers through the value glued to it, so `!!!=mutation{y}`, a
bare `=mutation{y}`, `:mutation{y}` and `é=mutation{y}` write beside a benign
query, while `!!!=1`, `=1`, a divider of `=` signs and `count -= 1` stay data.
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
whitespace, a byte-order mark and a soft hyphen included; the guide names the
set exactly. A letter or a digit in any alphabet stays itself, and every other
non-ASCII mark reads as soft punctuation, so an em dash or an emoji between
`query` and `x` carries a document the way `query!x` does. Compatibility and
lookalike spellings aren't folded: a fullwidth dot is soft punctuation, a
fullwidth `＝` or `：` isn't an assignment at all, `ｑｕｅｒｙ.x=1` reads although
`ｑｕｅｒｙ=mutation{y}` writes as an assignment nobody can name, and a Cyrillic
letter in the word says something else. A non-breaking space in an endpoint
value separates parameters the way an escaped space always did beside that, so
`hooks?name=x<NBSP>y` names a valueless `y` a restricted entry refuses. A
nested name writes whatever its value says on every route tried, and three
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
shipped shape list hid, and two smaller ones sat beside it in repeated token
fields and clean Digest pairs. The index answers a clipped range once now —
exact ranges only, so queries clipping different long atoms don't share an
answer — and integrating the shapes exposed four more squares outside the
counter, in a line with no spacing, the endpoint scrubber behind `12:30;` or
`a=1;` repeated, a container full of addresses, and a block comment that never
closes or closes hugely later. Release timings on the combined binary, host
load 48 rising to 65 on 316 threads, put the long atom at 0.060 s for 160 KB
and 0.214 s for 900 KB, the `${x:?` body at 0.487 s for 950 KB, prose at
0.779 s, braces at 0.071 s, and credential-dense fields at 0.165, 0.315 and
0.586 s as they grew from 240 to 900 KB, with tight semicolon parameters,
blocks between fields and addresses in brackets each roughly doubling when the
body doubled. An endpoint of `12:30;` repeated 8,000 times classifies in 18 ms
where it had taken about a second, although a long bracketed name keeps a
large constant at about 380 ms for 8,000 brackets, so it isn't cheap. The
shipped tests assert examined work rather than a clock, and a bound rather
than any measured constant: the variable sweep asserts sixteen times the
length and measures 11.00 units per byte for a closed `${x:?` body at 80 KB,
12.60 at 950 KB, and 7.50, 7.90 and 8.30 for the long atom at 10, 40 and
160 KB. One line's index asserts 64 times the length, with token fields,
Digest pairs and comment cuts at about 44.6, 12.0 and 34.5 per byte and
prose, braces, flow, addresses and block comments between 6.50 and 9.91. The
counter covers the index build, its queries and each credential field's
bounded prefix; it doesn't see the value, scheme or spaced-name readers or
the rest of a whole call, which is exactly where those four squares were
hiding, so its numbers aren't a claim about a call's total work and the
timings carry that part. "Read once" is one classification rather than a call
beside that, since an ordinary call that reaches its snapshot classifies
twice, a local call, a refused alias or a call refused before its snapshot
once, and a line carrying `git-credential` as its own argument four times
where it reaches a snapshot and three where it's local or refused first. A
call refused before the wrapper exists at all — a bad account or host, nesting
past the depth limit, a non-UTF-8 `GH_PACED_REAL_GH`, `GH_PACED_DEPTH` or
`GH_PACED_INFLIGHT_CHAIN`, a real gh that can't be resolved, or an unreadable
config or state directory — classifies zero times, or once with
`git-credential` standing as its own argument. Shipped tests pin the wrapper's
counts, the early check and that zero separately; the whole-call sums follow
from those pieces, since no shipped test observes the composition in one
process and pinning it would take production instrumentation. A method override refuses in the spellings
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
