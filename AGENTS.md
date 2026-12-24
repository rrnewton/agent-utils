# Agent Instructions

**Semver: patch-bump basically every commit that changes tool code, with a changelog line; editions agree. Minor for features. `No-Version-Bump: <tool> <reason>` trailer only for invisible changes.**

## Publication Policy

Routine changes to this repository go directly to `rrnewton/agent-utils:main`.
Do not open a pull request merely out of habit: a PR queue is an unowned wait
state, and this repository must remain linear and current for its consumers.

**Use ordinary git.** There is no wrapper, no publication script, and no
repository-installed hook standing between you and `main`:

```bash
git pull --rebase origin main
git push origin main
```

If the push is rejected as non-fast-forward, someone landed while you were
working: `git pull --rebase` and push again. Never force-push, never rewind,
never amend shared history, and never reach for `--no-verify` to get past a
refusal.

**Agents are authorized to use networked `git` and paced `gh` through Herdr.**
If the current process cannot reach GitHub, run them through herdr-run, where
the allowlisted `gh` has to be the `gh-team` wrapper linked under that name
and first on the pane's `PATH`, with `GH_PACED_ACCOUNT=rrnewton` in the team
environment. That route covers a draft pull request on the occasions a pull
request is warranted, and it keeps herdr-run's gh subcommand policy in force;
allowlisting `gh-paced` itself wouldn't, since its gh arguments stand after
`--` and `--real-gh` names the program it runs. If you don't know the pane's
`gh` is the wrapper, stop and ask whoever owns the host setup. A bare `gh`,
and any probe to see who it would act as, stay refused:

```bash
herdr-run run 'with-proxy git pull --rebase origin main'
herdr-run run 'with-proxy gh pr create --draft --title t --body-file note.md'
```

**Agents act on GitHub as `rrnewton`, the owner's own account, and as nobody
else.** The shared bot account this work used to run under is suspended, and
its issues, pull requests and comments are hidden; the owner's account is what
remains, which is exactly why the calls that go through the pacer are paced.
Configure that identity outright (`GH_PACED_ACCOUNT=rrnewton`, with `GH_HOST`
unset or `github.com`) and let `gh-paced` prove the stored login locally
before it admits a call, the rate-limit refresh included. Don't discover an
identity instead: no `gh api user`, no `gh auth status` probe, no
active-login fallback, and no switching the machine-wide active account to
make a call work. A missing or refused login is a stop, not a reason to try
another account or another route. The bot stays unnamed here, as it is in the
gh-paced design note, while the owner account is already the public name of
this repository.

That guarantee covers the sanctioned routes, and it's worth knowing where it
stops rather than assuming it doesn't. The shared resolver won't hand a
configured account to a plain `gh`, because it accepts `gh` only when the first
one in a nonempty `PATH` entry declares the `# gh-paced-wrapper/v1` contract,
and it hands the configured account and host to that child in its environment
under one rule for `GH_HOST` and `GH_TEAM_HOST`, which `gh-team` follows for
direct callers too, as gh-paced itself now does. That rule covers the routes
that read a host and no others: the Rust planner, Rust dagrun, an explicit
`$AGENT_UTILS_GH`, the no-account route, Python's `--gh-cmd` and explicit wrkviz
transport and the planners' git fetches don't interpret one, although the
ambient variables still travel to whatever they run. Gh-paced also judges the
real gh itself on every route, since the wrappers hand it the file with
`--real-gh`. A configured file that's a hardlink to the pacer, or a readable
file that isn't a plausible ELF binary and might wrap it — a comment naming
gh-paced is enough, and a missing shebang doesn't help, since gh-paced's
pre-exec spawn retries such a file through a shell — refuses by name at 78. A
direct call doesn't answer that way for a fixed location, whatever this file
first said: it skips a fixed location that fails for the next one, and it
answers 127 when nothing executable stands there. Only a header whose class,
encoding, type and program-header table all agree skips the scan, and that skip
is a heuristic rather than a proof the kernel could load the file. A crafted
header satisfying every checked field — for example a foreign machine, a newline
in the identification bytes, and one zeroed in-file program header — in front of
a shell script skips the scan too; the kernel answers `ENOEXEC`, gh-paced's
pre-exec spawn retries the file through `/bin/sh`, and the script runs under
whatever account it names. It belongs with the hostile-configuration limits
beside a pacer copy and a symlink alias, not with the accidental wrappers the
scan stops, and a name built from strings doesn't name it either. Anyone who can
configure the real gh can configure anything. `gh-team` proves and paces every
non-local call that reaches it, extensions calling back through `GH_PATH`
included where gh honours a pre-set value, and the environment sweep keeps
`GH_PATH` deliberately for that callback although an unlisted code path such as
`FOO_PATH` goes; local calls need no login, so `--version` and help still answer
on a machine where nothing is signed in, with the caller's token variables
dropped all the same, although a credential request still gets judged whole, so
storing a password through git can't run there. What api data can still carry
belongs before the credential claim, because some of it stands in fields too. A
credential in a GraphQL comment travels, in both spellings, and so do an unquoted
passphrase of plain words on one line, a token alone in an array, a plain word in a
comment or under a status, a shaped XML `id=`, a bare comment with no key beside it
— a bare shaped comment also remains in a searched audit in full — and a plain value
after an unlisted wrapper. `_method=expired DELETE` travels only in data, and its
empty-quoted comment spelling in data, raw input and a note header, since `DELETE`
isn't shaped like a credential, where a direct field, an endpoint or a direct JSON,
TOML or XML key refuses either spelling. An endpoint, header or positional value
reads through decoded newlines, since one parameter value isn't a config line, and
only a target carries the strict scans' 1,024-byte bound — every place read
as one, an api endpoint and the clone, homepage, gist and `search/issues`
targets among them, where a header,
a clone branch and a positional don't have it any more. The strict scans trim a
target value's opening spacing and then examine its first 1,024 bytes, beginning
with the first byte that isn't spacing; spaces before the value don't spend the
bound, a decoded newline inside it doesn't end the value, the turn counts bytes so
a character starting inside the bound counts whole, and material whose first byte
is the 1,025th or later travels in a target. One spacing definition serves the
classifier, the credential readers, both scrubbers — their word splitting
included, which knew White_Space alone for one round, so a literal space in a
target query put the value into the refusal record itself — the shape reader and
the wide decoders beside that, 544 code points with the full Egyptian range,
although controls stay out of the shape reader and a control byte before a
container is the price. A zero-width space, a bidi embedding or a Hangul blank
between a scheme or a name and its value refuses where a space would and doesn't
stay in the audit, a target's query or fragment goes whole with the rest of its
text, an authority whose `@` stands behind spacing stays one token, and both
wide decoders judge a surrogate pair as its scalar. The header's scheme readers
see the decoded value, so `Bearer%20…` refuses where a literal newline always
did, and a `+` is a space inside a query alone: `user?x=Bearer+FAKE-…` refuses,
while a path, a matrix parameter, a fragment, a header with no query in it and a
field's `q=Bearer+…` keep theirs, since nothing form-decodes those. Error labels travel and remain in a
searched audit beside those — `KeyError:`, `ValueError:` and `Error:` alike,
because a hash-shaped cache key can't be told from a secret somebody named one
with, where `TokenError:` and `AuthError:` refuse — and a comment marker glued to a
word on both sides belongs to that word,
so `$TOKEN//old, x: FAKE-…` runs under its own later name where a tight `}/*`,
`$TOKEN//` or `}#` refuses with the audit clean. A lowercase
scheme carrying a plain word in a field travels too, for every scheme the reader
knows rather than nine of them, although a shaped or mixed-case base64 value
behind it — as a trailing word beside a status or a comment marker as readily as
a scheme's first word — and a capitalised scheme however plain refuse, a
capitalised `Token` behind a colon or `=` included. Both sides of an atom's
punctuation answer beside that, so `FAKE-…:20` and `FAKE-…=no` beside a
credential refuse where a colon or an equals sign used to shelter them, while
ordinary shapes run rather than a longer vocabulary: `docker run
python:3.12-slim`, `python3 script2.py`, `curl --socks5`, `sqlite3`, `x86_64`,
`ubuntu2204`, `python312`, `kubectl129`, `oauth 2.0 flows` and
`jwt hs256 tokens` are ordinary in a field where a header
stays strict. Base64 that happens to read as a CamelCase name travels all the
same, which is the price of `GitHubActions` running, and `${TOKEN#prefix}`,
`${TOKEN:0:4}` and `${TOKEN:-$OTHER}` aren't references the reader accepts. An escaped stringified credential standing
alone under a heading or inside a fence travels in its escaped spelling, where a
strict container a line opens with answers for its strings wherever the line
stands now and the plain object there refuses on an api route — clean JSON under a
heading is prose on a body, title, gist, workflow or recover route, and a heading
shelters the shape and the number under it rather than a strict container's
strings on an api route — and a comment on a later line after
a named field ended the credential key's wait isn't that key's comment, so its
shaped word travels. A Digest realm alone still doesn't answer, however it's
spelled. Gh's own search commands never refuse a credential, either: the query travels,
and what the audit keeps is the separate question the bare-comment limit above
answers, where the API search routes in the same SEARCH class refuse a named
credential at 64 and scrub the bare comment. An escaped named credential in free
text and a literal `\u0074oken:` also stay in a searched audit, although the
escaped container refuses an api route, and flag values on a command nobody modelled as a
target, such as `pr create --head token=FAKE-…`, `issue list --author`,
`release download --dir` or `run list --branch`, travel with the audit clean,
where a target command's parser answers for the flag values it consumed and
the proper clone branch through `-- --branch` refuses. Tight `;`
cuts don't recognise `;sha->`, `;sha:=`, `;café=` or `;@scope=` beside those, a
fragment assignment refuses where query and matrix spellings run,
`https://[2001:db8::1]/x` refuses on its own shaped atoms beside a token,
`//café.com/x?sha=abc123456` beside a reference refuses, and `f(*args)` with a
shaped field behind it refuses where the bare spelling runs; six-digit build numbers and a mixed `GHSA-…` identifier refuse, unlisted runtime and
family names refuse too, and the cert-manager image refuses under any owner, and `curl --ciphers` runs in a field, a body and a header, refusing in a field only with a URL behind it.
Every authority the text actually has answers rather than the first marker in it, and a bare
list item's username has no one spelling: the head test asks for a quoted key with a quoted
value instead of listing what a name may hold, every shaped colon gets asked, and the scan
asks the gaps between its authorities, so `user+tag:FAKE-…` before, between or after
finished links refuses with a clean record. Context counts anywhere in a tight word (`?#=`,
fullwidth included), a link, bare host, address or endpoint path claims a spaced item
through four plain words between them where five travel and the item in front of its context
answers too, and newlines are spacing in a header and `--input`, where a field file still
reads lines and its spaced item stays prose until a command stands on its own line; an
endpoint scrubs before it's cleaned. An instant, address or UUID answers as an anchored
subspan (a JSON log, an Atom feed, a label, a sentence period), a zone is bounded in a list
and an authority alike, and a two-algorithm `Content-Digest`, a labelled sha beside a link
and a shaped word alone stay prices where `o/r` and `and/or` prose runs, one slash between
two words travelling in either spelling. Spacing ends a fragment in one value while an open
query still reads through it there, the field and `--input` continuation and unspaced pipe,
ampersand and other punctuation priced exactly in the guide. A port in a `,;|&` list and
`,docs` behind one run where shaped material or a sign behind the separator refuses, an
IPvFuture address refuses because its grammar would take `[v1.user:FAKE-…]`, and base64
refuses beside a credential where a bare comment runs. Chunking doesn't launder a value
across an atom's segments, and the canonical groups meet each other, so `server.log.1`,
`libstdc++.so.6`, `libQt5Core.so.5`, `1.0-1~exp1`, `access.log.2024-01-15` in a real
sentence, a cross compiler and Debian and semver spellings run for the shapes they validate,
with their controls refusing, where a real header stays stricter than a field and `k3d5.6`,
`scrypt16384` and `app.9f3a.js` stay prices and the lists stay finite. The decimal edge is
`f64::MAX` itself in either build, and a file's numbers don't stop at range: an exact zero,
the private-number map and float rounding answer the same way in both builds, numbers of at
least `1e308` keep their distinction, and status prints one order with a shipped test
holding the whole report. Clean pairs in a header, nested XML and many addresses in one
token aren't squares — `at_sign` makes one pass, the scan collects signs, boundaries and
closers once and reuses its openings, brackets, shaped-behind, white-gap, scp and bare-item
work answer from lists built once, and datetime assignments skip their suffix — with a
separate authority counter and shipped production shapes, distant context included, beside
the line-index counter's scope. The two adversarial XML shapes keep their exact generators
and numbers in the guide rather than a cap, and those two are the XML shapes, not a claim
about every reader. An accented line isn't a panic — the instant window extends to the end
of a character that starts inside it, and the shared colon search reads the bytes rather
than slicing the text at byte 96, where an ordinary `café` query used to take the pacer
down — and Java's
bracketed zone runs with the tzdb's shape, historical offset seconds, no seconds and
`[GMT+01:00]`, where an offset past fourteen hours refuses in a list. Any escape spelling is
context and answers inside the item, furniture doesn't hide a host, `localhost` is a bare
host, a header keeps its opening `=`, spaced and glued empty colons and a shaped or empty
sign in a list claim in either order, dash-consumed values meet the target reading where
text keeps its exemption by meaning, and a backslash-continued known command answers whole
in every seat, a fold at the colon included, where a plain newline and ordinary folds don't
join; refusal records for those spellings are clean. `@<hex>` pins run in prose (lowercase
hex, seven behind a path, twelve behind one name, 64 at most, a literal single sign, regex
classes beside them), with `,user@3cda9943ff3f`, the `Pin …` credential name, ports,
scp-like and tight `uses:` priced in the guide. The labelled-sha price covers any escape,
`fish &amp; chips` and `report.pdf` outside prose only, an instant is spaced context, and
lookalike colons, `docs,@FAKE-…`, `ctx = FAKE-…`, a named `sha:` record, five words,
cross-argument items and a bare `user@FAKE-…` stay residues, beside over-refusals nobody fixed in the api
data seats: digest images (a body, title, gist or workflow runs one), CORS
names, raw TOML, curl lines and a named placeholder (the bare ones run), standalone URLs
(a Wikipedia sentence helps a field, not an input or a header) and a search range, whose
ship-anyway call belongs to the owner or the lead. Clock chains, sign runs and dense
`:@` aren't squares or seconds of constant — a suffix index with a shipped differential,
spans built once per word, charged shapes for each — where api keeps a linear constant, an
escaped-comma clock chain isn't in the 64-times table, and the first XML shape takes 23.076
s at 56 KB in api.
One joint reading holds decoded structure beside what each raw word was, so an escape
context and an escaped unnamed colon meet in the call, the span rescan, the cross-argument
redaction and the record (`a%3Ab %3A FAKE-…`, `hello%20world`, nested and entity spellings,
glued and tight), while a bare escaped colon, a name in front of its colon, five plain words
and field prose keep their prices; a compatibility colon is machinery where literal `a:b`
and the other widths aren't, and `curl%20…` is still the command it spells. Assigning an
issue, dispatching with `client_payload` and bounding a commits query at both ends run in
their documented places, with nested tokens, `client_secret`, an impossible second bound,
`&sha=abc123456` and a search range still refusing, because `assignees` was a missing
plural, the payload is a container boundary whose contents still answer, and a labelled
instant validates in the full text.
An unseparated tail behind a zone or a labelled UUID isn't a square either: the signs in one
item share its finished atoms, a bounded joined-window stretch, one colon search and the
item's own end, the pin loop below them answers from the item's atoms and windows built once
while a character class's outside is its block's direct text in front of that block's fixed
tail — a kept witness refused a plain name a bracket split and rescanned a common plain tail
behind many blocks, so no state travels from one class to the next, and an atom summary
carries its decoded prefix with at most one pending escape per round, so a long unfinished
atom in front of a `25` chain isn't a square or a wide-letter panic — shipped differentials
hold those readings to the predicate itself, split names and atom splits included, and the
query, pin, class, block-tail, percent and unfinished-atom tails stand in the same charged
table as the separated chain that hid them.
The guide names that stay
list at fuller length, and this file carries the ones an agent reading only it needs.
Don't put a secret in any of those places and expect the pacer to have stopped
it.

Outside those named places, the honest claim is narrower than this paragraph first
made it. A credential standing where api data stands in a place the reader knows — a
field, a field file or input, a JSON key, a config line, an XML element, a GraphQL
argument or a default that actually feeds one, or a shaped word in a trailing
comment beside a credential key — refuses, while prose stays prose and carries
whatever somebody typed into a sentence. Issue and pull-request body files meet only
the content guard beside that check, so a token in an otherwise clean body file
isn't refused for being a token. Ordinary prose doesn't pay for the JSON check in
the way it briefly did, either: punctuation inside a bracket isn't document
furniture, so a log date opening an issue body runs, and a plain container with only
a comment around it runs too however loose it is, `[] # no labels came back`,
`{'a': 1} # the dict it printed` and a title comment over `[1]` included, although
a loose array's strings aren't inspected as strings, although a quoted value
behind a name in a loose mapping is a value the line reader introduces and
refuses on an api route, while `{"a":1} is what came
back`, furniture a document really carries, and an escaped run wherever it stands
still pay their stated prices. A fenced example is prose however its lines are
introduced, in a blockquote or a list item as readily as at the start of a line,
so a fenced `Log:` line runs with a credential in the fence still refusing on the
api routes; unfenced, `Log:` and a pasted Python snippet pay api prices an issue
doesn't. Ranges, dollar amounts, an elision in front of a plural possessive and an
international, emoji or bare intranet protocol-relative address don't shelter an
out-of-range number either, a hex float and underscores where Rust allows them
belong to the one number scan both readers share, and the shape reader knows the
whole comment marker list in front of a document, carriage returns included.
Block comments nest where Rust and OCaml nest them beside that, an unbalanced
block ends at its first closer and HTML doesn't nest, so a leftover or stray
closer is prose that shelters what's behind it, although a control byte
such as `\x01` before a container still travels, a tight `//note,` reads as the
address it looks like, `_1e999` isn't a number, and an elision the reader's list
doesn't know can still pair with a possessive. Unmarked wide bytes are text when
at least half their units carry the pattern, spacing units included, so spacing
in any quantity won't shelter a container in any route, while bytes whose units
mostly don't fit — a mostly CJK document or sparse binary — aren't read as wide
text, and a marked wide nested-null field file refuses at 64 where its UTF-8
spelling runs. Wide reading covers containers and shape rather than
credentials in prose, since wide prose carrying a plain `token:` still runs.
Quoted
YAML flow isn't all readable as config, though. A quoted variable reference standing
whole as a mapping value reads as config, canonical Actions steps included, while
clean flow without a reference, a reference in an array, a complex expression and
one nested under a credential-named container keep refusing on api routes. A search
string belongs in a field or an input, since a body string isn't a parameter list:
free text before a qualifier is ordinary data in Unicode whitespace as well as
ASCII, so `q=query.py is:issue` reads paginated and slurped at the default budgets
with a pasted non-breaking space in it, although compatibility and lookalike
spellings aren't folded, a space before `]` doesn't hide a nested mutation,
`{"!!!":1}` in the variables stays data, `query.py:12` still writes and a valueless
`query` on the endpoint writes beside it. A bracketed log time reads the same way,
so `query [12:30] is:issue` and `query [::1] is:issue` run paginated at the
default budgets, while `query[12:30]` with no space is a bracketed name and
still writes; `query [12]:1`, `query [x]:1` and `query[ 12]:1` stringified twice or more read as a
backslash port beside that, since three levels read for the same reason two do,
pre-existing and carrying no mutation cheaply. The child environment takes directories
of scripts, binaries, runtimes, compilers, packages, vendors, code, tools, trust
anchors, apps, programs, software, services, installs, venvs, classes, jars,
functions, macros, keys, secrets and credentials in either number beside that,
indexed and bare suffix shapes included, where `SOURCE_DIR`, `BUILD_DIR` and
`TARGET_DIR` stay, because choosing where a checkout sits doesn't choose what code
runs. A tool an agent invokes
can still get there another way, though. Rust dagrun's sync backends and the Rust
planner's host still resolve the bare programs on those routes to the canonical
first executable in a nonempty `PATH`
entry or refuse by name, reading no account or host of their own, because neither
uses the resolver: dagrun's `git`, `gh` and `unzip` and the planner's `gh`, `git`,
wrapper and `bash` get the nonempty-entry resolution without the identity judgment,
`unzip` belonging to dagrun alone, and a symlink to a dispatching shim there still
loses the name it dispatches on, since canonicalizing turns `git` into the one binary
behind it. Python's generic resolver doesn't do that any more. It keeps the entry's
file as spelled, anchoring a relative entry to the parent's directory without
resolving symlinks or folding `..` away — pathlib drops any `.` component and
collapses repeated slashes apart from exactly two at the front of an absolute
entry, and the parent's directory is the kernel's physical one, although the file
and its basename don't move — so dagrun's stamps, `_git_sha` and sync
git, the planner's stamp, the wrapper and git its host spawns, the git inside its
network wrapper and its priority wrapper and `bash`, and wrkviz's stamp,
initializers, zstd decoder and backends all start a shim under the tool's own name.
The planner's gh prefix reaches those seats already slashed, so it doesn't move.
The gh-judgment seats are the deliberate exception:
a `GhCommand` at construction and at the spawn, the override, a configured or
discovered real gh, gh-paced, and the wrapper or plain gh all ask for the canonical
file explicitly, because the spawn has to run the file that was judged, and an
explicit wrapper that dispatches on its own name pays that price there. Choosing
the file before the spawn leaves one limit beside it in Python. The first executable regular file
wins whether or not the kernel can run it, so a shebangless copy answers `ENOEXEC`
and one whose interpreter is missing answers `ENOENT`, shadowing a working copy
behind it where a bare `execvp` search moved on, while a directory, a non-executable
file, a dangling symlink, a loop or a fifo still yields.

Python dagrun's git backend resolves git in the parent process that spelled way, so
a `./git` the fetched checkout planted can't answer behind an empty entry and a
relative entry counts from the parent's directory, while every Python *GitHub*
transport — dagrun's artifacts backend, the planner's host and wrkviz's metadata
transport — judges its `GhCommand` again at the spawn seat. The other Python spawns
in this area carry no `GhCommand`, although carrying none no longer means spawning
bare. Every Python spawn wrkviz makes itself resolves its first word through the
same nonempty-entry reading — the version stamp, the workspace initializers, the
zstd decoder and the model backends, whose defaults are bare `codex`, `claude` and
`muse` — and only the browser opener isn't wrkviz's to resolve, since the standard
library's `webbrowser` picks that program from `$BROWSER` or its own search. Rust
wrkviz didn't move with it apart from its version string and the guide it embeds:
its stamp is compiled in, but it still spawns bare `zstd`, `xdg-open` and `kill`,
runs its backends and `git init` as spelled, and finds hg or sl with a `which` that
reads an empty entry as the working directory. Python dagrun's git stamps resolve
the same spelled way its git backend does. Rust dagrun's production behaviour didn't
move with that apart from its version string and embedded guide either, since its
version stamps are compiled in while the git that labels a perf row still spawns
bare and its sync resolver still canonicalizes, as above. Python
local-ci-hub's remote provider (which dispatches workflows, so it writes) and
the minibeads submodule still run bare `gh` from `PATH`. The wrapper therefore
covers Rust dagrun and the Rust planner where its directory stands before
any other nonempty entry holding `gh`, and the rest only where a host put it
there — and minibeads'
`--token` loses its meaning there, since the wrapper drops it and a
bot-attributed call goes out as the configured account, a reading that comes
from the pinned submodule and can't be checked from an archive where
`ext/minibeads` is an empty gitlink. The Python planner's `--gh-cmd` bypasses
the resolver's choice and identity, although a bare program still becomes
the canonical `GhCommand` file in a nonempty entry or refuses, shim name
included. Only the first word of an explicit command is anyone's to
resolve, so the `gh` inside `env FOO=1 gh`, a `bash -c` command or a caller's
own wrapper searches `PATH` on its own terms. A slash name stands as spelled
wherever a caller can supply one, which the git backend isn't: both editions
hardcode `"git"` there, so no caller can name `./git` or `/opt/tools/git` for a
publish; choosing that file means putting its directory before any other
nonempty `PATH` entry holding an executable `git`. Whitespace isn't trimmed or
split beside that, so an
executable literally named a space runs in both planner editions. Dagrun outside
sync and Python's stamps still spawns bare names — Python's `systemctl`,
`systemd-run` and `ps`, `bash` for an unboxed step, and `sudo`, `b3sum`, `perf`
and `wprof`, where Python returns `shutil.which` as spelled for a bare name and a
resolved path for a slash one; Rust's `systemctl` and `systemd-run`, `bash` and
`getconf` spawn bare beside a bare `b3sum`, while Rust `perf` and `wprof` are
canonicalized in both the slash and `PATH` forms before their preflights, with
`sudo` as a bare prefix — and the pid-namespace wrapper searches absolute
entries only in either edition. Other tools keep bare-`git` version stamps
altogether: agent-scratch, tick-hub, herdr-run, local-ci-hub, run-agent-prompt,
parallel-experiment-runner and wrkslots, so an empty entry can still let a
planted `./git` answer there. Networked git is a class of its own: the merge
queue lands by pushing beside its fetches and `ls-remote` reads, and anything
that fetches, pushes, clones or runs `ls-remote` authenticates however git's
configuration says, so a wrapper reaches it only when the credential helper
happens to be the wrapper, and an SSH clone authenticates through a key rather
than the proved token. Herdr-run's default allowlist is `git` and `gh`, so the
pane's own `PATH` decides what that `gh` is; the planner's `--net-wrapper` in
both editions, the merge queue's network wrapper and Python wrkviz's
`GhApiTransport(gh=...)` are explicit seams beside it. Configurable commands are
another class, and it's wide: dagrun's step commands, tick-hub's gates,
wrkslots' hooks, local-ci-hub's validate and digest commands and probes,
agentctl's profile argv, progress commands and plugins, most of the merge
queue's shell seams beside `land.command`, the planner's priority command and
wrkviz's explicit transport. GitHub Actions writes with its own workflow token,
the nightly notifier's issues, artifact uploads and the Pages deploy included.
The merge queue and wrkslots' credential helper prefer `FLEET_REAL_GH`, the real
CLI by design, and vibe-talk makes its own bearer-authenticated HTTP requests
for documents and pull-request names, with one token file, per-owner token files
or a token command, so no arrangement of `PATH` covers those; the gh-paced user
guide has the inventory. Closing them is host work, not something an agent
improvises mid-task: configure the merge queue with an explicit wrapper command,
decide what wrkslots should use instead of that variable, and leave vibe-talk's
token source to its owners. Until a host says it's set up, an agent that needs
one of those routes stops and asks.

**Keep `main` linear.** Rebase; do not merge. `git pull --rebase` (not a bare
`git pull`) is the habit that makes this automatic — a merge commit on `main`
is rejected by the server, so a bare pull will simply waste your time.

### Protection lives on GitHub, not in this checkout

`main` is protected by a repository **ruleset** — `main history protection`,
active on the default branch with no bypass actors — enforcing:

| Rule | Effect |
|---|---|
| `deletion` | `main` cannot be deleted |
| `non_fast_forward` | no force-push, no rewind |
| `required_linear_history` | no merge commits |

That is server-side, so it holds on **every** path — every clone, every host,
every agent, the web UI, and the REST API alike. This is deliberately different
from the client-side guard that used to live here: a hook only binds checkouts
that installed it, so it gave the appearance of enforcement while leaving the
web UI, the API, a fresh clone, and `--no-verify` wide open. Real protection
belongs where it cannot be opted out of.

There is deliberately **no** `required_status_checks` rule, because that would
block the direct-to-main workflow this repository is built around. CI is a
signal for a human, not a gate.

### Validate before you push

Direct-to-main does not mean unvalidated-to-main. Before every push:

```bash
make validate
```

**Do not pipe it.** `make validate | tail` reports *tail's* exit status, not the
validator's, so a red run reads as green. That has happened twice, and the
second time it put an unformatted commit on `main`. Run it bare, or redirect to
a file and check `$?` — never through a pipe.

That runs **only the checks your change can actually affect**, and prints the
rest as skipped, by name, with the reason. A change confined to `vibe-talk/`
runs the vibe-talk suite plus the always-on repository hygiene; it skips the
unrelated workspace build, cross-language differential, and packaging smoke
tests because those checks cannot observe that edit.

Broad path routing lives in `scripts/validate.py`; tool ownership and reverse
dependencies live in `validation/components.json`. Both are checked by
`make check`, including fail-closed inventory tests:

- **An unclassified path selects everything.** A new top-level directory cannot
  silently opt out of validation.
- **A change spanning two areas is the union**, never the cheaper of the two.

Use `make validate-all` for the entire portable, current-toolchain contract
regardless of what changed. That is what a release path should use, and what to
fall back on the moment you are unsure the selection is right — selection is a
convenience for the edit-run loop, not a new definition of "validated".

Compatibility checks that inherently require a different compiler version, and
artifact checks that inherently require a container runtime or deployment
environment, remain focused CI jobs. They supplement this portable contract;
they must not duplicate its ordinary build, test, or smoke commands.

Both selected and full validation load `validation.dag.yaml`. Its strict
compile-time includes flatten the component fragments into one graph, so one
scheduler can overlap independent Python, Rust, cross-language, packaging,
browser, and vibe-talk work while enforcing shared resource caps. The graph is
the source of truth for portable checks; do not recreate its command list in
this document or in a second CI workflow.

Inspect the plan without running it with:

```bash
python3 scripts/validate.py --list
common/bin/dagrun list --dag validation.dag.yaml
```

### When a PR is warranted

A PR is allowed only for one of these explicit reasons:

1. a genuinely high-risk change needs pre-main review
   (`Exception-Reason: high-risk-preland-review`); or
2. the change must be reviewed atomically with an in-flight consumer change
   (`Exception-Reason: atomic-consumer-change`).

Record that reason on the PR **as its own line** in the description, using the
exact slug above — prose that merely mentions the reason is not a recorded
reason, because nothing can read it. Keep at most one exceptional PR open, and
land or close it before opening another.

### No branch backlog on GitHub

`main` should be the only live branch on GitHub. Push a branch there only while
you need it (an exceptional PR, or handing work to another machine), and when
its work has landed or been abandoned, **move it under `archived/`** instead of
leaving it at the top level:

```bash
git push --atomic origin --force-with-lease=refs/heads/NAME:SHA \
  SHA:refs/heads/archived/NAME :refs/heads/NAME
```

Unlanded work that is still wanted gets an issue naming the archived branch, so
moving the branch loses nothing. Preservation snapshots belong outside
`refs/heads/` entirely (wrkslots writes them under `refs/rescue/`). The
2026-10-14 cleanup is recorded in
`ai_docs/reports/research/2026-10-14-branch-triage/REPORT.md`.

Unlanded work — WIP commits, rescue and salvage refs, stash snapshots — is
preserved only in a verified local bundle or on a private remote, never on a
public one (#2728 no-rescue-refs-to-public-remote). This repository's GitHub
remote is public: do not push rescue, salvage, or archived-rescue refs to it
by hand, and let tools push salvage only to a destination listed by exact
normalized URL in `salvage_push_remotes` (judged on the URL the push will
use, resolved under wrkslots' own environment). Archive a landed branch
under `archived/` on the private mirror,
not on the public remote.

## Repository Boundary

Everything above describes **this repository** and nothing else.

Other repositories have their own rules, and several of them are stricter than
this one — a protected branch, a required review, a required check, a merge
queue. Do not carry this repository's direct-to-main habit across a boundary
into one of those. Read that repository's own guide and follow it, and never
use an admin bypass, a force-push, or a direct push to reinterpret a policy you
found here as permission to skip one you found there.

The converse holds too: a stricter policy encountered elsewhere is not a reason
to start opening pull requests here.

### Never name a consuming project

`agent-utils` is a reusable collection of libraries. Other repositories
submodule it and use it — they are its **clients**, not its subject. Their names
do not belong anywhere in this tree, including comments, tests, fixtures, and
dated records in `ai_docs/` and `reviews/`.

`make validate` enforces this on every change, whatever the paths, via
`scripts/check_client_names.py`.

When you need to explain *why* code behaves the way it does, describe the
behaviour rather than naming the client — "the originating validator", "the
fully-censored case". The reason is the useful part; the name is the part a
reader cannot resolve. Where a record genuinely needs to distinguish two
consumers, use neutral labels (`consumer-a`, `consumer-b`) and say in the
document that they are redactions.

Do not resolve this by rewriting history silently. If you redact a dated record,
**change any note that claims the record is unmodified** — a provenance note
that promises "kept as written" beside text you have edited is worse than either
the name or the edit.

## Naming: every feature gets a slug

Every issue and pull request names its subject with a **slug**: lowercase
letters, digits, and hyphens, nothing else. No spaces, no underscores, no
capitals, typically two to four words.

    voice-page-safe-area
    elevenlabs-mock
    container-lifecycle
    launcher-preflight

**Put the slug first in the title**, then a plain sentence saying what is
wanted:

    voice-page-safe-area: honour the notch inset on a physical phone
    elevenlabs-mock: a local agent that really calls the MCP tools

**One slug per feature, and it does not change.** The issue, the branch, the
pull request, and any follow-up issue all reuse the slug it was given first.
That is the whole point: the slug, not the number, is what a human recognises
months later, and it is what makes two references to the same work visibly the
same work.

### Always say the number AND the slug

When writing to the owner, in a comment, or in a commit body, refer to work as
`#<number> <slug>` — both, every time:

    #123 voice-page-safe-area

Not `#123` on its own, not `PR 123`, not `pr123`, and not "the hover issue".
A bare number is unreadable without opening it, and a bare description cannot
be looked up. The pair is short enough that there is no reason to abbreviate
it, and it survives being quoted out of context — which is exactly where the
reference is most needed and least recoverable.

This applies to chat with the owner as much as to anything written down. An
agent that reports "landed the fix for 123" has told the reader nothing they
can act on without a round trip.

### What this does not change

Commit **titles** keep the existing `<project>: <sentence>` form —
`vibe-talk: make /voice read as an application`. They are not slugged, because
the project prefix already does that job and commit titles should stay
readable as prose. When a commit closes or advances an issue, name it in the
**body** as `#<number> <slug>`, alongside the agent identifier required by
"Say who is speaking" below.

## Say who is speaking

**Prefix every message you publish externally with an identifier saying it came
from an agent**, and which one:

    [opus 5] the assistant is reading the channel again; the tool list was stale

"Publish externally" means anything that leaves this conversation and is read
later by someone who was not in it:

- GitHub issue and pull-request comments
- pull-request descriptions
- **commit message bodies**

It does **not** apply to commit or pull-request titles, which should stay clean.
Put the identifier in the commit body or pull-request description instead. It
also does not apply to what you say to the owner in conversation — he knows who
he is talking to.

The owner sometimes prefixes his own messages with `[human]`. The point is that
anyone reading a thread later can tell at a glance which voices are people and
which are agents, without inferring it from tone. That distinction matters most
in exactly the places it is easiest to lose — a long issue thread months later,
or a commit body quoted out of context.

Use the model you actually are, not a generic label.

## Message agents through agentctl

An agent sends another agent (a coordinator, a worker, a reviewer) a message
only with `agentctl send NAME TEXT`, never by typing into its pane with
`herdr pane send-text` or `herdr pane run`. `agentctl send` opens every prompt
with a sender header, `[from NAME via agentctl · reply: agentctl send NAME]`,
and nothing turns it off; a raw line reaches its reader with no sign of who
wrote it (#609 sender-header-mandatory). Briefs for subagents say the same.
Messages to a coordinator on another host or in another harness go through
`agent-teams`, whose tag uses the same grammar.

## Close what you finish

If work is delivered, **close the issue**. Do not leave it open with a comment
saying it is done, waiting for someone to notice.

If part of it is delivered, say precisely what remains and leave it open for
that reason — not as a way of avoiding the decision. "Substantially complete"
on an open issue is not a status; it is a deferral.

If something is delivered but unverified in some respect, close it and say what
is unverified. A new problem found later is a new issue, not evidence that the
old one should have stayed open.

## Design rules

### A growing collection gets its own directory

Never put a collection that grows with use (one entry per agent, slot, run,
message, receipt, log, or lock) in the same directory as fixed items:
configuration, state files, registry-wide locks. Give the collection a
subdirectory of its own, such as `agents/<name>/`, `locks/<name>.lock`, or
`runs/<id>/`. Mixed together, a few hundred entries bury the handful of files a
person came to find, and every program that scans the directory has to tell the
two kinds apart. A directory that holds only one collection is fine however
large it grows, and so is one collection nested inside another's entries.

This applies to every tool here, including state directories outside the
repository that a tool creates for its users. When an existing layout breaks
the rule, move it with a migration: new writes use the new layout at once,
readers accept both for a stated deprecation period, an explicit command
migrates (dry run by default), and an issue with a due date removes the old
layout's support. `agentctl migrate-layout` (#593 registry-agents-subdir) is
the worked example.

## Versions and changelogs

Every tool (the components in `validation/components.json` other than
repository infrastructure and validation adapters; folded binaries use their
component's changelog (a plugin's effects, each consuming tool's);
same-crate binaries — including the paused `herdr-subagents`, which shares
the agentctl crate version, entries naming the live edition — and
`wrkslotsd`/`wrkvizd` share their tool's version; plugin and separate-crate
paused binaries keep independent crate versions) keeps a semantic version
and a per-tool `CHANGELOG.md`
beside its settled docs. Live parity editions agree; archived editions stay
at their equivalent version, and separate-crate paused editions bump only on catch-up,
with entries naming the live edition meanwhile. Below 1.0, minor is a
user-visible feature or behaviour change and patch is a fix; breaking
changes are named as such, bump minor below 1.0 and major at or above 1.0.
The bump and entry ride in the earning change, under the new version, not
Unreleased; No batch exception.
A bump moves every copy: manifests, runtime constants, lockfiles, path
dependency constraints and test pins. Internal and shared libraries keep
independent crate versions and no changelog of their own; user-visible
effects are entered in each consuming tool's changelog. The root weekly
`CHANGELOG.md` stays as the repository index.

## Documentation

`common/docs/` is for settled, user-facing documentation. Working documents
live under `ai_docs/` in dated files or dated directories, in one of two places:

- `ai_docs/plans/` holds **living plans**: maintained, current plans that open
  issues and active lanes cite as their governing plan. A plan here is kept up
  to date as the work it describes changes; when part of it lands, the plan is
  updated or the landed part is marked, not left to go stale.
- `ai_docs/reports/` holds **owner-requested studies, audits and surveys**
  (`reports/research/` for investigations, `reports/measurements/` for
  benchmark and timing results), `ai_docs/reference/` holds durable recipes
  and how-it-works notes, and `ai_docs/archived/` (including
  `archived/transient/`) holds finished episodes that are not maintained.

File a new document directly into its cluster (see `ai_docs/AGENTS.md` for the
full layout). Move it to `ai_docs/plans/` (keeping its name, with a one-line
redirect stub left at the old path) when it becomes the plan that live issues
or lanes work from; `ai_docs/transient/` now holds only such redirect stubs.
When a plan is fully implemented
and verified, write the settled user-facing explanation in `common/docs/` and
remove or clearly supersede the plan. Do not present an unimplemented interface
as a shipped tool.

Every top-level tool needs a `RELATED_WORK.md` comparing relevant public
open-source systems. Keep private organizational sources and deployment details
out of that comparison.

### Harness support matrix

`common/docs/agentctl/harness-support-matrix.md` records, per capability,
what agentctl actually does for each harness (Claude Code, Codex, Muse,
an unrecognised TUI, and headless). **Any change that adds or removes
support for one harness updates the matrix in the same commit** — a new
per-harness branch, adapter method, or list entry changes a cell, and a
commit that changes the code without the cell is incomplete. The same
rule is stated in the matrix itself and in the agentctl skill.

Introduce tools by explaining the user's problem, the useful outcome, and the
dependencies. The primary operator documentation belongs in CLI `quickstart` and
`userguide` commands, plus top-level and per-subcommand help. CLI help must describe
every argument, including relevant defaults, units, and command applicability,
and include useful examples. Generated implementation/API documentation is a
separate reference.
