---
title: 'gh-identity: the pacer proves its configured login locally, before any API call'
status: open
priority: 1
issue_type: feature
assignee: mu-shadow
labels:
- gh-paced
- identity
created_at: 2026-12-23T06:47:19+00:00
updated_at: 2026-12-23T06:47:19+00:00
---

# Description

[galaxy-preview mu-shadow] The guides said agents ran as a named account, and
the code didn't make that true on every route. The shared bot the work used to
run under is suspended, so the sanctioned account is the owner's own,
`rrnewton`, and that account is exactly the one nobody can afford to lose.
Three gaps sat under the claim. A direct gh-paced call treated `--account` as
a budget label and let gh use an ambient token or whichever login happened to
be active, admission's `GET /rate_limit` refresh included. The shared
resolver guessed the real gh's active login when nobody configured an account.
And the guide's own wrapper example selected nothing, while `gh-team` put an
Enterprise token in `GH_TOKEN`, the variable gh ignores for that host.

I surveyed the number and the overlap rather than assuming either. Issue
files ever added top out at #3379, #3380 is claimed by an uncommitted
worktree, and #3381 is free in refs and worktrees alike. #3377 gh-paced-cli
is **overlap, not disjoint**: it rewrites the paced parser and help, both
guides, the changelogs and the 0.2.0 version copies, which is most of what an
identity fix has to touch beside the wrapper. This change therefore stacks on
#3377's tip and takes 0.3.0 above it, instead of pretending to be a sibling
that conflicts on arrival. The resolver sources, the root guide and wrkviz are
disjoint across 608 recent local branches, while dagrun's version copies
appear in 50 of them, so that bump needs a replay if dagrun lands first. I
didn't touch the setup skill, which one in-flight branch already holds and
whose account guidance was already explicit.

The proof lives in one place, in gh-paced, because two routes that don't mean
the same thing is how this started. Before a non-local call is admitted,
gh-paced reads the configured account's stored token for the configured host
with `auth token --no-refresh --hostname HOST --user NAME`, after removing
every ambient token variable. `--no-refresh` is what makes the read local,
since gh would otherwise refresh a near-expiry token over the network, and
admission is the deadline because admission itself may call `GET /rate_limit`.
A missing login refuses at exit 78 with no budget charged. Nothing asks GitHub
who the caller is, and local calls still need no login.

What gh receives is that credential and no other real one. Ambient token
variables are removed rather than emptied, because an empty one counts as
unset and sends gh back to a stored login — I checked that against the
installed gh with a fake credential store, along with its `--user` selection
and credential-helper behaviour, without contacting GitHub. The stored token
goes in the variable the configured host uses, and the other host family's
variable holds a plainly fake placeholder. That covers nothing in the
configured family, where one variable holds the real token, so the targets
below are refused by name rather than left to it.

Targets the wrapper can read get a refusal by name first: `$GH_REPO`, every
`--repo` value, a `gh api` hostname or full URL, an attestation hostname, and
the host in a git credential request. `auth status` and `auth token` are
pinned to the configured login, since the bare status tests every host gh
knows and the bare token prints the active one. Shared-state auth commands
refuse on every route now, aliases included. A token read without
`--no-refresh` stops being local, because it can refresh over the network.

A cold review then showed how much of that a fake gh couldn't catch, because
every miss was a wrong model of real gh rather than a bug in the proof. It ran
the installed gh against a fake store with every proxy pointed at a local
logger, so no request left the host, and each fix below keeps a case from that
checking. A hostname doesn't pin `auth status`, since gh tests each known
account on the host unless `--active` stands, and a superset flag scan let a
template value satisfy the pin; both auth commands now go through an exact
parser, and the status gains `--active`. Repository URLs, scp-like values, an
upper-case scheme and a same-family positional URL all reached another host,
while a plain-http api URL and an `Authorization` header carried or replaced
the proved credential; all of those refuse now, with body text and search
queries left alone. And `auth setup-git` wasn't local in any sense that
matters, since it rewires git's helper to the real gh, so it refuses beside a
`config set` that writes identity state. Wrkviz pins github.com in its api
line, the credential read runs inside its wait bound with a terminal included,
and the guides no longer claim the placeholder covers a same-family target,
that account-keyed budgets only err one way, or that an expiring login heals.

A light review of that fix then found the same kind of trouble one layer out.
The command tree was still gh 2.97's, so gh 2.104's `issue artifact` wasn't
modelled at all: it ran opaque, the wrapper returned before judging even
`--repo`, and an artifact URL on a same-family tenant connected to that host
with the configured token. The config fix had also closed only the writing
half of a pair, since `config get oauth_token --host github.com` printed the
active login's token from a fake store, and the positional check reused the
body scan, whose tables didn't know most value flags on read commands.
`--url <url>` therefore refused while `--url=<url>` ran, and an autolink's
external template, a search query, a label and project text all refused
although the guides said they wouldn't. The tree now matches gh 2.104's
reference with the artifact group in it, `--repo` is judged above the opaque
return, identity config reads refuse beside the writes, and the identity
check names its target and text flags outright, with an autolink template and
an artifact link kept as data. `classify --help` names the identity refusals
only a real run makes, and the setup-git refusal lost its runs of spaces.

A further probe of the built wrapper found the positional check still
guessing from shape, which failed in both directions: `repo view
intranet/o/r` ran on a single-label Enterprise host, because a plain
three-part value had to look like a host before it counted, while a skill
path with a version in it, a clone's directory and gh's own documented
gist URL all refused. Positionals count by the place they stand in now,
from gh's usages, so the repository position takes a host of any shape
and the directory, skill path and filename positions aren't read; a gist
name maps back to the host beside it, credential request included. The
same probes showed what stands after a clone's `--` wasn't read at all,
where `--config=url...insteadOf=` sends the fetch to another host and
`--bundle-uri` fetches from a URI of the caller's choosing, so those
flags refuse in every spelling git accepts. Plain http was only checked
on the api line and refuses wherever a target stands now, and a refused
alias shows its expansion redacted, since the banner printed in full
what the audit record kept as `<arg>`. The limits name the targets that
aren't on the command line beside the extensions: an installed
extension's or skill's recorded source, submodule remotes, an
attestation `--tuf-url` or `oci://` image, and ssh flags after a
codespace's `--`.

A cold probe of that version then found the command itself could be hidden.
Cobra strips a flag carrying `=` without looking at its value, while the
walk that finds the command words matched only `--help` outright, so
`--help=false auth setup-git`, `-h=false repo clone <tenant>` and
`--help=0 config get oauth_token` all ran opaque with nothing judged; the
walk strips every help and version spelling now, and a later
`--help=false` cancels an earlier `--help`, as pflag has it. The same
probe showed a clone had more ways out than the two named. A `--template`
rewrites the remote and the helper from its own config before the fetch and
runs its hooks, `--upload-pack` names the transport program, a second
repository can stand where flags belong, and the `GIT_CONFIG` variables
inject the same config for one call without touching the command line at
all, so git's flags get a parser of their own and those variables don't
reach the child. A modelled line's `--repo` also comes from the exact
parser rather than a superset scan, since the scan read a body that looked
like the flag as a repository, and a flag name gh adds later
that no command has yet makes the check judge every positional instead of
trusting places it can't count. No git
flag value reaches the audit record now, either; a refused clone's config
used to sit there in full.

A last review of the whole stack found the same class one layer out again,
plus two things that weren't about spellings at all. A flag nobody knew
standing before the command words left no command to judge, cobra's
`__complete` carried a half-typed line, `auth git-credential -- get` became
an ordinary write with its stdin unread, and a quoted comma-separated
relationship value hid a tenant behind a quote character, so those refuse or
get read the way gh reads them. The host families didn't match gh's reading
either, since the old table handed the fake placeholder to `github.com`,
`github.localhost` and `*.ghe.com` carrying any valid port, `:443` and `:0443`
included, beside unported `*.github.com` and `*.github.localhost`, while other
ported hosts such as `tenant.example:8443` and `api.github.com:8443` were
already correct: any normalized host still carrying a port is Enterprise first, then
`github.com`, any `*.github.com`, `github.localhost`, any
`*.github.localhost` and any `*.ghe.com` read `GH_TOKEN`. Local calls drop
the caller's tokens now, the proof's timeout bounds its descendants, empty
values count as absent, and `gh-team` pins `GH_PATH` to itself so an
extension calling back through gh's documented path is proved again, where a
direct caller has to set that variable. The future-flag protection then
judged every positional one reading produced, which the next review showed
doesn't cover the other readings at all.

The two structural findings mattered more. The resolver still returned a
plain `gh` when gh-paced was missing whatever account stood in the
environment, so an account didn't have to be configured outright in effect,
and the guide's plain-`gh` inventory missed most of the routes. Both are
below. The version copies were stale beside them, planner test pin and
dependency snippets included, and a breaking change had taken a patch where
this repository's policy requires a minor with no batch exception, so the
earning change takes gh-paced 0.4.0, wrkviz 0.3.0, dagrun 0.26.0 and the
planner 0.3.0 and moves every copy. The 0.3.0 changelog entry now describes
what that commit actually did rather than what it claimed, because keeping
the history honest is better than deleting it.

A cold review of that version, with fake stores only and no real gh, found
the proved spellings closed and their classes still open, which is the round
this change finishes. An empty auth flag in last place removed the pin, since
pflag keeps the last scalar while the wrapper counted the empty one as absent
and left it standing. The command walk still wasn't cobra: it didn't skip an
empty token or `-`, it skipped a bare `--version` everywhere, and `codespace
ports --bogus=x forward` ran. The redactor had learned the old spellings while
the target parser learned new ones, so userinfo in a half-spelled URL reached
the audit and a refusal, and `GIT_EXEC_PATH` replaced `git-remote-https`
outright where a named list of git variables couldn't see it. Judging the
positionals one reading of an unknown flag produced didn't cover the others,
either. So an empty or whitespace auth flag is stripped before the pin,
bundled booleans kept, an api or attestation hostname is stripped when empty
and rewritten when it names the configured host, the lead and `codespace
ports` spellings refuse, an unknown flag on a modelled command refuses
outright, and one repository and authority parser judges half-spelled schemes,
userinfo, a single-label bare URL and `--repos` lists. `GIT_*` is
deny-by-default with a small exact allowlist for every spawn, `SSH_ASKPASS`
beside the rest and the traces gone with them, while `HOME` and
`XDG_CONFIG_HOME` still choose the standing configuration and the guide
narrows its claim to say so. The audit redactor shares the target grammar and
scrubs over-approximately, emails losing their local part, a parent is named
by pid, program and directory rather than by its arguments, and free text
still stands as spelled. Ctrl-C during the proof or a refresh kills the child
group before gh-paced dies by the signal, the capture timeout is a hard bound
with its grace inside it, and a direct local call takes the configured
`GH_HOST`.

The resolver's new wrapper branch was the structural half of that review, and
it's the part that would have passed a farm straight over. The branch read
only the account before returning a bare `gh`, while `gh-team` took its host
from `$GH_TEAM_HOST` alone, so a configured tenant ran the same login name on
github.com; wrapper detection wanted a shebang and the bytes `gh-paced`,
which a comment satisfied; and the resolver judged one file and executed a
bare name, so `PATH=:/team/bin` approved the wrapper while the child ran
`./gh`. The command now carries its environment, one rule covers both host
variables in the resolver and in `gh-team`, detection splits into a broad
"don't wrap this again" check and a strict `# gh-paced-wrapper/v1` contract,
and a candidate comes back as the canonical absolute file that was judged.
Requiring the marker breaks an unmarked custom wrapper, and the changelogs
name that as part of the break rather than a footnote.

The sanctioned route for networked work is documented with it, draft pull
requests included. It's the `gh-team` wrapper linked as `gh` and first on the
pane's `PATH`, not `gh-paced` added to herdr-run's allowlist: keeping the
program named `gh` keeps herdr-run's subcommand policy in force, while a
gh-paced line puts its gh arguments after `--` and lets `--real-gh` name the
program. The allowlist itself is a human-only knob, so this change doesn't
touch any host's policy or `PATH`. That leaves an exact follow-up for whoever
owns each host: link the wrapper as `gh` in the team tool directory, put that
directory first on the pane's `PATH`, set `GH_PACED_ACCOUNT=rrnewton` in the
team environment, and confirm the arrangement from the host setup itself. No
bare gh and no identity probe is a way to check it, and until a host says it's
set up that way, agents there stop rather than improvising a draft route.

The resolver moves with the pacer, in dagrun, the planner and wrkviz, since a
pacer that proves a guessed account hasn't fixed anything. With gh-paced
available an account has to be configured outright. Without it, a configured
account isn't dropped either: `gh` answers only when the first one in a
nonempty `PATH` entry declares the v1 wrapper contract, which keeps a linked
`gh-team` working, while a plain binary, a stub, an unreadable file or a
comment refuses naming the account and its remedies. Every configured route
returns `GH_PACED_ACCOUNT`, `GH_HOST` and `GH_TEAM_HOST` beside its argv,
trimmed and normalized under the one host rule, and each caller merges those
pairs over its own environment for the gh child only — the planner through one
helper that owns the prefix, the network wrapper and the environment, so its
git fetch doesn't inherit gh's merged pairs. Choosing the real gh stays
broad, because wrapping an unmarked wrapper is worse than skipping a comment.
`$AGENT_UTILS_GH` still wins outright, and without an account plain `gh` still
answers for a tool installed alone, on a route the guide calls neither paced
nor identity-proved. The tests spawn recorder fakes rather than asserting argv,
the Python and Rust case tables match on purpose, and they show the resolver
never calls gh to discover anybody.
What doesn't resolve is inventoried in the guide, grouped by whether a `PATH`
wrapper can reach it — it wasn't whole at this point, and the delta round below
adds the classes it missed — and Wrkviz's guide and the planner's help, template
and fragments no longer describe the old resolver. Rust
dagrun's artifacts, the Rust planner's default, Python local-ci-hub's remote
provider and the minibeads submodule run `gh` from `PATH`, and local-ci-hub
writes, since the same helper dispatches workflows. Minibeads' `--token`
loses its meaning under a wrapper, which drops it, and the Python planner's
`--gh-cmd` bypasses the resolver completely. Networked git is a class of its
own, the merge queue landing by pushing beside its fetches and `ls-remote`
reads, because anything that fetches, pushes, clones or runs `ls-remote`
authenticates however git's configuration says; a wrapper reaches it only
when the credential helper happens to be the wrapper, and the guide's
fetch-and-push claim carries that condition. The merge queue and wrkslots'
credential helper prefer `$FLEET_REAL_GH`, the real CLI by design, although
an explicit merge-queue command still wins and wrkslots has no override
beyond the variable. Vibe-talk is further out and holds several tokens: one
file, per-owner files or a command, serving documents and pull-request names
alike through its own HTTP client. `AGENTS.md` therefore scopes its guarantee
to the sanctioned resolver and wrapper routes and records the host follow-up:
an explicit wrapper for the merge queue, a decision for wrkslots, and
vibe-talk's token source left to its owners.
Names follow the existing guides. The owner account is named, because it's
the public name of this repository and an operational guide that won't say
the value to configure isn't much use. The suspended bot stays unnamed, here
and in the design note, as it already was.

An adversarial review then found the git allowlist, the flag tables and the
endpoint normaliser each trusting something they shouldn't, and this round
closed those classes rather than its spellings. `GIT_DIR`, `GIT_COMMON_DIR`
and `GIT_WORK_TREE` left the allowlist, because the first two name a
repository whose own `.git/config` git reads, so a prepared directory had
smuggled a credential helper, an ssh command, a git proxy and an `insteadOf`
into every command where gh runs git in a repository; local git read that
config without complaint when the review tried it. `GIT_SSL_CAINFO` and
`GIT_SSL_CAPATH` went too, since a caller-chosen certificate authority beside
the caller's proxy is a man in the middle. What remains is the index, the
prefix, discovery bounds, terminal prompting and commit identity by exact
name. Repository discovery therefore comes from the working directory alone,
and a hook exporting `GIT_DIR`, a bare repository and a separate git
directory named only that way break through the pacer, which the guides, the
help and the changelog say plainly rather than leaving it to be discovered.
An unambiguous target flag is judged wherever it stands on a modelled
command — `--url`, `--hostname`, `--repos` with its list, `--parent`, the
blocking and sub-issue flags in both directions, `--duplicate-of`, the
signers and `--branch-repo` — because the unknown-flag refusal answered by
name while the tables answered by command, so `search issues --hostname
tenant.ghe.com` and `pr view --url <tenant>` had run. An empty hostname
counts as absent and the configured host runs there without a rewrite, so the
placeholder limit covers a non-canonical spelling. `--template` and
`--source` keep their scope, since a Go template and a local path share those
names, and the guide states that limit instead of claiming the tables cover a
third meaning; the shorthands stay scoped for the same reason. One endpoint
normaliser serves the classifier, the admin allowlist and every record now.
It decodes `%2e`, `%2f` and `%5c` in either case before it turns backslashes
into slashes, collapses empty segments and resolves `.` and `..`, stopping at
the root, so `./repos/o/r/hooks`, `repos//o/r/hooks` and
`x/%2e%2e/repos/o/r/hooks` reach the admin check as the call they spell, a
cleaned spelling of a listed call matches it exactly, and the endpoint a
record shows is the cleaned one. Ordinary endpoints keep their classes through
it, GraphQL, search, the free `rate_limit`, placeholders and a branch with a
slash in it included. Whether GitHub's front end resolves dot segments is
exactly the habit the wrapper won't depend on, and nobody here ran real gh to
ask.

The smaller probes closed with them. Every api positional counts as an
endpoint, scheme, host, class and admin check alike, and an empty positional
makes every positional on a target command answer in both readings, which is
what catches `"" pv <tenant URL>` after alias resolution; a search query stays
text. A backslash authority in any mix (`\\tenant\o\r`, `\/tenant/o/r`,
`scheme:\\`) and collapsed bare parts (`intranet/o//r`) name their host, an
unknown scheme with no authority behind it refuses as a transport, and
`other.example.invalid:o/r`, a port and userinfo keep their colons, while a
port with no path gets no exemption. `repo autolink create
--is-alphanumeric` is a known boolean beside `--numeric`, since nobody here
confirmed which spelling gh takes and a boolean can't swallow the word after
it either way. The resolver, its Rust mirror, `gh-team` and both printed
wrappers show only a hostname in a host conflict, so userinfo can't reach an
error, and Python judges a port by its significant digits rather than crashing
in `int()` on thousands of them. The guides also correct what the review
disproved: the identity proof keeps its own 10 s, since reading the credential
store isn't waiting and a git-credential bound doesn't cut it, `codespace ports
-c name forward` is a named break with the child-first spelling as its remedy,
a caller tag inside its charset is recorded as spelled, a direct call's
`GH_PATH` caveat stands beside direct use, and a shell alias's flags moving
after its name makes five exceptions to passing a line through exactly.

A delta review of that tree, hermetic throughout with recorder fakes and no
real gh in any form, found the core proof holding and the classes around it
still open, which is the round this change finishes. One percent-encoded letter
took an admin endpoint out of the admin check, because the normaliser decoded
separators and not letters; the body scan's arity copies contradicted the target
parser's, so `secret set S -u -b <secret>` put the secret in the audit in full;
a same-host target could carry another credential in its userinfo or query,
while a password holding a comma leaked through a redactor that split first;
`SSL_CERT_FILE` reached every spawn beside the caller's proxy; `GH_HOST=.` alone
sent a configured wrapper route to github.com, and gh-paced itself didn't read
`$GH_TEAM_HOST` at all; Rust dropped a non-UTF-8 identity and both resolvers
could still execute `./gh`; extra and dash positionals leaned on gh rejecting
them; and an Enterprise search and the newer discussion and skill commands
missed their costs, while one allowlist entry for `branches/Main/protection`
admitted three branches. None of that needs real gh to be a defect, since the
bargain throughout is that the wrapper won't lean on an unconfirmed gh or
front-end habit.

The shape of the fix is one reader per question rather than a longer spelling
list. Percent decoding covers the unreserved set, the separators and the percent
itself, repeated until nothing changes, and one canonical form — dot and matrix
segments gone, an Enterprise prefix dropped, a structural word read where it
belongs whatever case or suffix it carries, data left exact — serves the admin
check, the allowlist, search, GraphQL and the free rate limit, with several
allowlist entries for one path each getting their turn. One arity source answers
the body scan and the target parser. A target carrying a credential of its own
refuses whatever host it names, `git@`, the configured account and a bare
`x-access-token` excepted, and named credentials answer by their components
rather than by a spelling list. The certificate and TLS variables go by stack
for every spawn, the drainer included, beside `GH_DEBUG` and the browser and
pager programs. Extra, empty and dash positionals answer in both readings — a judgment of the
word rather than an arity refusal, so a benign `pr view 1 2` still goes to gh —
a clone's directory and a skill path keeping their exemptions, `config` takes no
word past its key and a set's value, and a URL-shaped word answers on a modelled
command whose positionals aren't text. Discussion, skill, autolink, deploy-key
and bare codespace-ports reads carry their own `-L` costs. An invalid host
refuses wherever it's read and gh-paced reads both host variables, with the
settled identity rewritten into every child; the resolvers read a whole script,
count a hardlink as the file it is, refuse a non-UTF-8 identity and no candidate
at all, and agree across editions on trimming, override splitting, script lines
and executability, while `gh-team` and the printed wrappers want absolute paths
and pin `GH_PATH` from `BASH_SOURCE`. The test evidence got the same treatment:
the rollup tests fake the resolver as well as `_run`, conformance pins a
nonexistent fake so it's fake-only by construction, and the descendant and
replay timing assertions measure the outcome rather than a hot machine, with no
`setsid` sleeper left behind.

`GH_CONFIG_DIR` deliberately stays, and that's a decision rather than an
oversight. It chooses gh's configuration, aliases included, for one call, but
gh-paced reads that same configuration to resolve the call, so dropping it from
the child alone would judge one config and run another; ignoring it everywhere
was the other coherent choice, and the guides name it as a limit instead.
`SSH_AUTH_SOCK` stays beside it, because dropping it breaks SSH clones outright.

The documentation corrections came with it, because several claims were simply
wrong. The inventory wasn't whole: GitHub Actions writes with its own workflow
token (the nightly notifier's `issues: write` issue and comments, artifact
uploads, the Pages deploy, checked in `.github/workflows/`) and configurable
commands — the planner's `bash -c` priority command, the merge queue's
`land.command`, wrkviz's explicit transport — needed a class of their own. The
design note still said a readable wrapper script was enough where the v1 marker
is the contract, `AGENTS.md` said `gh-team` proves everything that reaches it
although local calls need no login, and dagrun's guide never mentioned the
account its Python artifacts backend needs. The 0.3.0 history now says its
family table stripped the port gh judges first, so the token didn't always go in
the variable the host uses. The changelogs name the Python resolver's return-type
break, `list[str]` to `GhCommand` in dagrun, the planner and wrkviz, and "nothing
about the exit statuses moved" is gone, since lines that ran now refuse at 64, 65,
75 or 78 depending on the refusal. Minibeads is an empty gitlink in an archive, so
its calls and its `--token` claim can't be verified from an archived tree; the
reading here comes from the pinned submodule in a full checkout, and the guides
say so where they make the claim.

This round takes its own breaking minor rather than riding the previous
commit's, because `scripts/check_tool_versions.py` enforces a bump per commit
and the refusals above break callers 0.4.0 let through: gh-paced 0.5.0,
wrkviz 0.4.0, dagrun 0.27.0 and the planner 0.4.0, with every copy moved —
manifests, `__init__` versions, `Cargo.lock`, the planner's test pins and the
dependency snippets in the fragments and their rendered guides. Each tool's
changelog and the root one get a new entry for this round alone. The previous
entries keep only the corrections of claims that were already false when they
were written — the 0.3.0 family table, the resolver's return-type break they
hadn't named, and an exit-status claim the refusals of that commit alone
disproved — since an entry that quietly absorbs a later round stops being
history.

The limits are named rather than smoothed over. The proof shows which stored
credential gh receives; it can't show GitHub still accepts it, and a revoked
login fails on the paced call itself, and the login has to be non-expiring
because nothing here refreshes it. An extension's or shell alias's own
arguments aren't read as gh flags beyond `$GH_REPO` and `--repo`, and a
built-in newer than the command tree stands in the same place, so one that
aims itself at a same-family host receives the configured token before
authentication fails; a repository
remote is safer, since `GH_HOST` makes gh refuse a remote that doesn't
correspond to it. An extension that reads the credential store itself
stays outside the proof, as its own HTTP client stays outside the pacing,
although one calling back through `GH_PATH` is covered where `gh-team` pinned
it and gh honours a pre-set value, which nobody here has confirmed against a
real gh. A flag a newer gh adds to a modelled command is unusable until the
tables name it, a name the tables already have and gh reuses with the opposite
arity stays a limit beside the scoped `--template` and `--source` gaining a
repository meaning on a third command, and the wrapper marker declares a
contract rather than proving one. An SSH clone authenticates through a key
rather than the proved token, since `SSH_AUTH_SOCK` stays and ssh owns its keys
and config, so the account it runs as is whichever account the key belongs to.
Configuration already standing isn't checked — `HOME`, `XDG_CONFIG_HOME`,
`XDG_DATA_HOME` and per-call `GH_CONFIG_DIR` choose it, `url...insteadOf` and
`api_host` included, with `PATH` and the proxies beside them — a same-host
target spelled with a port in a positional, a repository value or a
`--hostname` outside `api` and `attestation` reaches for the placeholder and
fails authentication rather than sending the real token, discovery from the
working directory leaves a hook's `GIT_DIR` and a bare repository outside, git
traces don't trace, `codespace ports -c name forward` refuses where the
child-first spelling runs, and shell completion doesn't run through the pacer
at all.

Light verification only, with the farm owed. This round's final focused run,
in an `env -i` wrapper whose PATH held no gh at all, passed the whole gh-paced
suite — 190 library tests, 113 cli, 9 conformance, 9 gh-team and 32 replay —
beside wrkviz's 45 library tests, the Rust planner's 67 and 192 Python tests
across the resolver and its copies, the rollup, the timeline, sync and the
planner CLI, those last under a deliberately hostile ambient
`GH_PACED_ACCOUNT`. Clippy with `-D warnings`, `cargo fmt --check`, the
embedded-guides check and `bash -n gh-team` were clean, and the three resolver
copies match the canonical file exactly. The farm and a full validate still
haven't run, and the host wasn't hot, so this says nothing about behaviour
above 75% CPU. No test here makes a GitHub call and no real gh ran in the delta review or in
this round: the wrapper runs in front of a fake gh, and the checking behind the
earlier findings used gh's own help and a fake credential store behind a local
proxy that answered 502, which is how the spellings above were settled. How real
gh treats an extra api positional, an empty or dash positional, a backslash
authority, an unknown scheme, `--is-alphanumeric`, userinfo it might retain, or
a front end a percent-encoded, upper-case or suffixed endpoint therefore stays
unconfirmed, and the wrapper judges or admits each one in the direction that
doesn't lean on gh rejecting it.

A CHANGES review of 0.5.0 found its core proof, endpoint canonicalization,
host rule and Python/Rust resolver agreement holding up remarkably well, and the
classes around them still unfinished. The sharpest finding was pricing: the
classifier asked whether any endpoint was GraphQL before it looked at method or
search, so a benign query beside a DELETE repriced the call as READ in either
order, search beside a query lost its bucket, and a paginated DELETE fit the
default read burst. Beside that sat api fields bypassing the credential check
entirely, `config --host` judged nowhere, a credential-request reader that knew
four exact keys and skipped `store` and `erase`, two audit leaks, a plainly
shaped bare password, replay tests still measuring a hot machine in one-second
units, and an inventory whose configurable-command class named three seams. One
disclosure belongs with it, as the review put it up front: a resolver probe
accidentally reached the system `gh` once, through the default `PATH` under a
fake `HOME`, where it printed only a login prompt, and no finding depends on it.

Pricing now answers by reading. Each method meets each endpoint on its own,
with pagination already inside that reading's cost, and the call takes the
tightest bucket (WRITE over SEARCH over READ) beside the largest cost. The
maxima are separate because the readings are alternatives for the one call gh
makes: picking one whole could hide a 10-token search behind a 1-token write,
while summing them prices several calls. Only GET and POST read GraphQL, a bare
`search` is SEARCH, `GET rate_limit` is free only as the whole line, and the
shown call is the winning reading. Every priced flag counts — each method,
`--input`, limit and interval — and pagination or a watch is on when any
occurrence is on. We wrote the script cost down rather than smoothing it over,
since `--paginate --paginate=false` costs 10 and a wrapper that means to
override its caller now drops the caller's flag; `--include` keeps pflag's last
occurrence, because it describes output. One limit reader serves every read and
search except `auth status`, `browse`, `credits` and `gh status` included, and
a limit nobody can price refuses at an unbounded cost beside a valid one too.
The admin check judges every reading, so a hooks `GET` entry doesn't cover a
`DELETE` beside it, every `--input` contributes its fields, a branch rename is a
POST alone, and every write on `repos/o/r` is its settings. The tree also lost a
command it had invented, since gh's reference has no `repo deploy-key view`, and
gained `release verify-asset` as a read.

Credentials answer by meaning wherever they stand. A key's components decide,
so `privatekey`, `passphrase`, `clientsecretstring` and `masterkeymaterial`
fail closed without being enumerated, while `author`, `monkey`, `sort_key` and
`public_key` run; parameters get scanned at every `=` and `:` once escapes come
off to a fixed point, and nesting past 32 rounds refuses rather than being read
half-decoded. Api fields in every spelling, nested keys, whole credential
values, JSON bodies and every `--input` get judged, headers by name components
and value shape together, and prose inside a body string stays prose. The costs
are real and the guides name them: a token can't travel as data, so checking or
revoking one and setting a webhook's secret happen by hand, `token_type` beside
a token refuses, an `--input` past 1 MiB refuses with large binary uploads, and
storing a password through git can't run through the pacer, because credential
`get`, `store` and `erase` now read the whole request and replay only a clean
one byte for byte. `--host`, `--hostname` and config's `-h` name only the settled
host, an unknown endpoint scheme refuses however few separators it carries, a
clone flag's URL value is a target while its branch or filter answers only for a
credential, and `--json=…` or an encoded `%40` doesn't leak into the audit.
Free-text labels, templates and bodies still aren't judged beyond redaction.

Every spawn drops TLS weakening, JVM and Node options, netrc files and GitHub
token aliases by meaning, with no generic `*_TOKEN` sweep because that would
take `SSH_AUTH_SOCK` and the session bus. The drainer sees the settled identity
and the editor loses the proved token. `x.example:8443:` is invalid everywhere
now, since a trailing colon goes only when it's an empty port; the resolver,
both planners and the wrappers resolve bare names from nonempty `PATH` entries,
although other tools still spawn bare names in places, so the guide scopes that
claim rather than making it tree-wide. Printed wrappers want regular files, a
configured `$GH_PACED_REAL_GH` that hardlinks gh-paced refuses by name, and a
non-UTF-8 `$XDG_STATE_HOME` refuses when the default state directory is built
from it. The inventory names herdr-run's default `gh` allowlist, Python
wrkviz's `GhApiTransport(gh=...)`, the planner's `--net-wrapper` in both
editions and the configurable seams by tool. That list replaces the three-seam
version above, and the design note no longer credits these rounds with a real-gh
check they never ran. The guides also say that `HOME` and the XDG directories are
per-invocation variables beside `GH_CONFIG_DIR`, since "apart from
`GH_CONFIG_DIR`, a caller can't smuggle config in for one invocation" wasn't
true.

The tests stopped timing the host. Replay runs under a scripted clock, a lock
holder stays until the test releases it, and refusals are checked by the wait the
code computed and the lock loop by its monotonic readings, with no `SLACK` or
elapsed window left; capture splits spawn from collection, so a deadline starts
after the descendant under test exists, and the cli tests check computed waits.
That replaces the outcome-not-timing claim above, which one-second slack units
had made false when it was written.

This round takes gh-paced 0.6.0, wrkviz 0.5.0, dagrun 0.28.0 and the planner
0.5.0. Earlier entries keep only the corrections of claims that were already
false when they were written, and this time that audit went wider: autolink and
deploy-key lists were always READ and only gained `-L`, while `skill list` and
`codespace logs` really moved and had been omitted; the 0.3.0 port bug now names
exactly which hosts met the placeholder, `:443` and `:0443` included, rather
than claiming every ported host did; and the 0.5.0 exit sentence covers the 64s
that went away, 65 and 75 in both directions, 127, nothing at 70, resolver
loosening, and the other tools' exit 2 beside dagrun's unmoved run exit. The new
round's exits moved both ways again, with `release verify-asset` leaving the
content guard for READ beside the new refusals.

Verification is hermetic and focused, against recorder fakes with synthetic
values and no gh on `PATH`. The final run passed 201 gh-paced library tests, 124
cli, 9 conformance, 10 gh-team and 32 replay, beside the Rust planner's 68,
wrkviz's 45 and 154 Python tests under a hostile ambient account, with clippy,
formatting, strict mypy, the embedded guides and the version checker clean. Full
validate and the farm haven't run and the host wasn't hot, so this says nothing
yet about a hot host or about what only the real CLI could confirm.

A CHANGES review of 0.6.0 found the central cross-product pricing holding, and
this delta breaking ordinary Rust planner git calls whenever a net wrapper was
configured. That regression belongs up front rather than in a footnote, because
it's the sharpest thing the round did to a caller who hadn't asked for any of
this: the spawn guessed a wrapped call's inner program from the wrapper's
length, even though local calls never went through `net()`, so an unwrapped
`git rev-parse …` after a fetch looked for `rev-parse` on `PATH`, usually
refusing and otherwise rewriting the subcommand to whatever executable carried
that name. Beside that sat a bare explicit override still trusting an empty
`PATH` entry, a configured real gh meeting no hardlink or wrapper judgment on
direct and `gh-team` routes, typed file fields and duplicated JSON keys
laundering a token sent as data, credential keys failing open on ordinary
variants, endpoint query strings answering to neither GraphQL pricing nor admin
`fields=`, and a fatal limit scan refusing normal attached shorthand values
beginning with `L`. Nobody ran a real gh in the review or in this round.

Each judgment lives in the one place every route meets it now. `net()` is the
one place that knows a host call carries the wrapper — the priority command
still knows its own composition, a network wrapper in front of a resolved `bash
-c` — so local git resolves `git` itself with its subcommands verbatim, and a
missing `gh` at collection time stops a live run at exit 2 while enrichment
alone degrades if `gh` stops resolving after the list. Those aren't the same
claim, and the guides don't merge them. Bare explicit programs resolve through
nonempty entries or refuse by name: `$AGENT_UTILS_GH`'s first word, `--gh-cmd`,
Python wrkviz's `GhApiTransport(gh=...)` with an empty command raising at
construction, a bare `$GH_PACED_REAL_GH` in both resolvers, Rust dagrun's sync
`gh`, `git` and `unzip`, and the Python planner's version-stamp `git`, which
prints `unknown` instead. Only the first word is anyone's to resolve, so `env
FOO=1 gh`, `bash -c` and a caller's own wrapper still search `PATH` on their
own terms, which the guide names as a limit. Python dagrun's git backend, other
tools' bare spawns and Rust dagrun outside sync mean the empty-entry claim
still isn't tree-wide. Gh-paced's `resolve_real_gh` is the choke point in the
same way. Every configured and default real gh is judged by device and inode
against the pacer and scanned as a script, the whole readable `#!` script
naming gh-paced anywhere, comments included, and direct, `gh-team` and
printed-wrapper routes all pass through it, so the scripts needed no second
copy. A fake that merely mentions gh-paced in a comment therefore refuses as
the real gh at 78; a fixed location that fails is skipped for the next one on a
direct call, where the wrappers name the first fixed file outright and meet the
refusal, and a directory or a missing file stays at 127.

Credentials can't launder themselves through a file or an ordinary spelling.
Typed `-F @file` and `@-` content is judged after the snapshot, sharing one
stdin read with `--input -`, and because it's one field value a Markdown body
and a GraphQL document run while JSON, XML, parameter and URL spellings refuse.
JSON keeps every duplicate key for the credential check, the content guard,
admin fields and GraphQL query extraction alike; `{"token":false}`, `[]`,
`null`, `{}` and `""` carry no material and run, and a number can be a PIN. Raw
`--input` text stays stricter than a JSON string on purpose, which the guide
says plainly, since that file is the request itself. The key grammar took its
plurals, `authentication` and `authorisation`, a verifier or an assertion, ssh,
deploy, gpg, host and storage keys, key material or a key file, a connection
string, recovery and device codes, and `pin`, `otp`, `csrf` and `hmac` as exact
components, so `tokens=1` and a public `deploy_key` refuse while
`authenticated`, `keypath`, `pinned`, `private` and `client_id` run, and the
scrubber covers `a[token]=…` and XML elements. Non-JSON bodies answer for a
callback URL's userinfo and `<token>` elements with namespaces and CDATA,
homepage, TUF and OIDC flags meet the target reading, and a bare
`secret@evil.example/o/r` clone target is URL-bearing where `foo@bar/baz`
isn't. The environment sweep answers by component meaning rather than by prefix
— `GH`, `GITHUB`, `GHE`, `GHCR` or `ACTIONS` anywhere, the glued `GITHUBTOKEN`,
any `SSL` or `TLS` component, the whole `LD_`/`DYLD_` family and the startup
files — with `GHOST` and `ACTIONS_CACHE_URL` staying, no generic `*_TOKEN`
sweep, and `LD_LIBRARY_PATH`, a named TLS version and
`ACTIONS_ID_TOKEN_REQUEST_TOKEN` as costs worth stating rather than smoothing
over.

An endpoint's query string is part of the call. One parameter reader, decoded
to a fixed point with `&`, `;`, `,`, `?` and `#` all separating and a fragment
counted, serves GraphQL documents and an admin entry's `fields=` per reading; a
query in the URL alone is a READ, and an innocent `?per_page=100` beside a
restricted entry refuses unless the entry names it, which the guide states
plainly. Method overrides refuse as spellings in a header, a field, a query or
a body file, the collaborator exemption names exactly one segment, and
`--preview` with its `-p` shorthand has to name a plain preview or a comma list
of them, the value redacted whole. That gh turns a preview into an `Accept`
header is inference, because nobody here has confirmed it against a real gh,
and a front end honouring a URL document or an override is inference in the
same way. The limit scan uses the guard's arity tables inside a shorthand
group, so `-lLTS`, `-aLinus`, `-bLTS`, `browse -bL0`, `status -eL0/x` and
`codespace ports -cL0` run again. Browse and status were regressions 0.6.0
introduced when every read met the one limit reader, and that round didn't
disclose them; this entry owns them rather than presenting six restored lines
as a loosening nobody caused. Bundled booleans still price, an unknown letter
doesn't stop the scan, a separate value that looks like the flag keeps the
superset, a limit past Go's 64-bit int refuses at 64 as unreadable, and the
largest readable one prices at the unbounded cost, where admission answers 75.
An admin allow is recorded only after the body and content checks pass,
although admission can still refuse the call for its budget, so the event isn't
proof gh ran it.

The scoping got the same treatment as the code, because several sentences
promised more than any route did. Configured resolver routes validate
`x.example:8443:` in both editions that have a resolver, and gh-paced and the
wrappers do; the Rust planner, Rust dagrun, `$AGENT_UTILS_GH`, which returns
before the account or host are interpreted, the no-account route, Python's
`--gh-cmd`, Python wrkviz's explicit transport and the planners' git fetches
don't read a host at all. Both wrkviz editions pin `--hostname github.com` in
the api line they build, although only Python can be handed a command, and the
ambient variables still travel everywhere, which is how a `gh-team` found by
the Rust planner validates the host itself. Non-UTF-8 `PATH` entries survive in
the Rust planner, whose lossy conversion 0.5.0 had introduced, and in Rust
dagrun. A relative entry counts from the process's directory rather than
`--git-dir` in both planners, and Rust dagrun's git backend moves from its
fresh checkout the same way; the planner half of that break happened in db0479
without a changelog line, so the line now stands in the planner's 0.5.0 entry,
while dagrun's belongs to this round and isn't a correction to an earlier one.
Earlier entries keep only the corrections of claims that were false when they
were written. `release verify-asset` already stood in the parent's READ table,
a directory as the real gh already answered 127, and `gh-team` succeeding under
`PATH=/nope` was a loosening 0.6.0 hadn't named; the hardlink judgment reaching
only the resolvers, a huge parseable limit answering 75, a wait read back from
a refusal message and an admin allow audited before a credential could stop the
call are corrected beside them. The paragraphs above this one therefore
describe what those rounds meant to do in a few places where the changelogs now
describe what they did.

The replay tests stopped reading their evidence out of a message. A
lock-contention observer carries it — the code tells it the wait being offered
the first time another process holds the lock, and the test releases its holder
in answer — with no real-time release and no 300 ms rendezvous left, while the
drainer test hands its environment in instead of mutating the process around
parallel neighbours. The gh-team and conformance suites honour
`GH_PACED_TEST_PATH`, so a hermetic run can point at coreutils with no gh on
it. This round takes gh-paced 0.7.0, wrkviz 0.6.0, dagrun 0.29.0 and the
planner 0.6.0, each its own breaking minor because the checker enforces a bump
per commit and every one of them changed code, with every copy moved:
manifests, `__init__` versions, `Cargo.lock`, the planner's version and guide
test pins, and the dependency snippets in the fragments and their rendered
guides. Dagrun's run exit didn't move in either edition, planner refusals
answer exit 2, and wrkviz records a fetch failure.

Verification is hermetic and focused, against recorder fakes with synthetic
values, under `env -i` with no gh on `PATH`, no gh configuration or
credentials, and no network. The runs I observed passed 203 gh-paced library
tests, 128 cli, 9 conformance, 11 gh-team and 32 replay, beside the Rust
planner's 70, wrkviz's 47, dagrun's 6 sync tests and 177 Python tests across
the resolver, the rollup and the planner CLI under a hostile ambient account;
the doctests, the embedded-guides check, the version checker against HEAD and
`bash -n gh-team` were clean, and the four resolver copies match exactly. One
gh-team run inside the combined suite hit `Text file busy` copying its script
and passed alone afterward, which is a race in the test harness rather than
evidence either way. Full validate and the farm haven't run and the host wasn't
hot, so this says nothing yet about a hot host or about what only the real CLI
could confirm.

A CHANGES review of that round found the plumbing in the right places and the
round's own headline untrue, because the neighbouring spelling often didn't
answer like the one beside it. A comma in an ordinary GraphQL document
truncated the query reader, a quoted or spaced key emptied the credential
fallback, whitespace alone meant prose, bytes that didn't parse as JSON fell
through as clean text, `PYTHONPATH` rode through an environment sweep that
dropped `PYTHONSTARTUP`, deleting a shebang walked past the real-gh scan on
every route, and `-h`, the documented shorthand for the homepage flag the
delta said it fixed, wasn't read as a target at all. Python's planner didn't
degrade when gh vanished after the list, either, although the changelog said
it did. The paragraphs above therefore describe what those rounds meant to do
in several places, and the corrections now sit inside the 0.6.0 and 0.7.0
changelog entries that made the claims, root changelog included, rather than
only in the newest one. This round changes the readers instead of lengthening
their lists, and each construction states the price it charges beside the
hole it closes.

An endpoint gets two readings, because a document and a hidden parameter need
different ones. The standard reading splits the raw query and fragment on `&`
and decodes each key and value on its own, so an insignificant comma and an
escaped separator inside a string don't truncate a document. The decoded
superset reads every `key=value` anywhere on the whole endpoint, valueless
names beside them, so a matrix suffix, a pipe, `%00` or a double escape can't
hide a document, a field or an override from segments that already read that
endpoint as `graphql` or `hooks`. Superset documents stand cut and whole, the
word `mutation` in the variables behind a benign URL query is the price, admin
parameters answer per endpoint while documents pool deliberately, and a branch
name's `=` or an innocent `per_page` is a field to a restricted entry. The
admin example says it restricts every field a reading sends now, since "body
fields" was the claim a matrix suffix disproved. A preview name is a short
hyphenated word rather than a list of headers somebody tried, so `Inertia`, a
control character trimming used to hide refuse, although that shape stops a
long unbroken or wholly hex token rather than every token; `hunter2` has a
preview name's shape and reads, whatever this paragraph first claimed. Front-end acceptance of any of these shapes stays
inference nobody here has confirmed.

One shared reader finds the key before a separator for the credential scan,
the override scan and the scrubber. JSON that starts like JSON and doesn't
parse refuses as uninspectable in the credential check and the content guard
alike, wherever the source stands, with the bytes answering for a float
outside the finite range before the parser sees it, since feature unification
from another crate shouldn't decide whether `1e999` parses. Clean contents
refuse too, while `{owner}/{repo}` stays prose. A long integer didn't run,
whatever this paragraph first said: an integer inside the finite `f64` range
stands exactly as written, and an out-of-range one refuses beside `1e999`, as
the shipped test asserted. Uninspectable JSON also split by route, 64 on api
sources that meet the credential check first and 65 on non-api bodies. What
stands in a field value decides the reading: assignment lines catch canonical
YAML, TOML, INI and a Markdown code block's `TOKEN=…`, XML counts however
it's printed, and GraphQL reads as code with its aliases, variable uses,
comments and body sentences intact. The prose exemption covers sentences
alone, so the guides no longer promise a token can't travel as data in any
spelling — an unquoted passphrase of plain words and a secret in a comment
travel, and a credential standing where data stands refuses. The key grammar
spells out only the benign side, so unknown modifiers fail closed, `promo_code`
and `token_type` are prices, exact `secret_name` and `session_count` run, a
typed `false` or `null` and an empty `Authorization:` run, and a wholly new
credential stem isn't caught by its name. Interpreter families go whole beside
code-path, startup-hook and preload shapes, `PYTHONIOENCODING` with its family
and `CROSSLINE_DIR` staying, and a GitHub word anywhere in any run beside a
credential goes in any case. `-h` answers to `--homepage` on both repo
commands, a bare single-label target counts where the place says a target
belongs, and `--cert-identity` gets a credential check without a host judgment.

Only a plausible ELF header skips the real-gh scan in gh-paced and every
resolver copy, magic alone included in what gets scanned, because the suite
establishes directly that a spawn retries a file with no exec format through
`/bin/sh`. A read that fails counts, a fixed location has to be executable by
this user, and a pacer copy, a symlink alias and a string-built name stay named
limits beside the non-ELF binary the scan can refuse for carrying the word, and a
crafted plausible ELF header in front of a shell script skipped the scan and ran
the inner account on every route without being named at all.
Python's planner wraps every spawn failure into the error enrichment and
retirement permissions already catch, which makes the degradation true only
now; a missing gh at collection still exits 2. An empty `--gh-cmd` stayed empty
in Python, but Rust still refused it while parsing in that round, so the claim
that neither edition refused earlier than the first call wasn't true, and every
Python *GitHub* transport judges its `GhCommand` at the spawn rather than every
Python spawn. Only a letter a priced command
is known to give a value stops the limit scan, so `browse -cL0` runs and
`pr list -bL100000` prices, while the body scan keeps the broader question on
purpose. The process tests plant an executable decoy under the exact spelling
each seam could run and read a marker or a record back, rather than re-deriving
a path from the resolver's return value, and most executables were written by a
child process by then, since a sibling thread's fork inheriting a write
descriptor was the `Text file busy` race the previous round noted. The Rust
planner's `recording_fake` still wrote in process, though, and dagrun's rebuilt
sync test asserted only its child's exit, so each seam wasn't covered yet.

This round takes gh-paced 0.8.0, wrkviz 0.7.0, dagrun 0.30.0 and the planner
0.7.0, each its own breaking minor, with every version copy moved: manifests,
`__init__` versions, a `Cargo.lock` regenerated offline from the manifests, the
planner's version and guide test pins, and the dependency snippets in the
fragments and their rendered guides. Dagrun's Rust code didn't change apart from
its tests.

Verification is hermetic and focused, against recorder fakes with synthetic
values, under `env -i` with no gh on `PATH`, no gh configuration or credentials,
and no network. The Python count names its scope exactly: eight files —
`test_gh_resolve.py`, `test_githubhost_rollup.py`, `test_gh_resolve_copies.py`,
`test_planner_cli.py`, `test_planner_priority.py`,
`test_timeline_github_metadata.py`, `test_timeline_github_enrich.py` and
`test_sync.py` — ran under a hostile ambient account and passed 222 tests, which
isn't the Python suite. On the Rust side, `cargo test -p gh-paced --tests`
passed 217 library, 128 cli, 9 conformance, 11 gh-team and 32 replay tests, and
`cargo test -p dagrun --lib sync::` passed its 6 sync tests; clippy with
warnings refused, the format check and the gh-paced doctests were clean in that
run. The combined `cargo test --locked --offline -p gh-paced -p
pr-landing-planner -p wrkviz --lib` run passed 217 gh-paced, 70 planner and 48
wrkviz library tests, which matters beside the gh-paced-only run because
wrkviz turns on serde's arbitrary precision and a number shouldn't answer two
ways.
Full validate and the farm haven't run and the host wasn't hot, so this says
nothing yet about a hot host or about what only the real CLI could confirm.

A CHANGES review of that round reran every exact case from the round before and
watched them all answer the safe way. The resolver and Python planner work held
outright and the counts reproduced exactly, which is worth saying because the
previous round's couldn't. What stopped the commit was neighbours of the new
readers themselves, starting with ordinary work: an issue body opening "[1]
First, we tried the cache…" refused as uninspectable JSON, a legal 120 KB
endpoint took a release build about 11 seconds and nearly 7 GB, `token=""FAKE-…`
landed in the audit in full, and the endpoint folded `Query=` while the field
beside it wanted the exact word. The embedded `--help` still carried the previous
round's disproved claims. The corrections sit in the changelog entries that made
those claims, and in the paragraphs above where this issue repeated them.

JSON shape needs document furniture now rather than one character behind a
brace. Some plain containers closing into prose ran, footnotes, checkboxes,
years and `[[1]] nested…` included, although punctuation inside a bracket still
read as broken JSON — a log date opening an issue body refused — and a prose
answer could shelter an escaped payload behind one trailing word, while `{"a":1}
is what came back` was uninspectable wherever the text went afterward. Comments
and unquoted keys count as JSON5 furniture, UTF-16 and UTF-32 answer in both
endiannesses provided the first unit is ASCII, the credential check recurses at
any depth, and the content guard's sixteen-level bound wasn't reachable through
any route, since the 8,192-byte size limit answered first and the test proved
the constant only with a raised limit. A numeric YAML flow mapping paid for that
reach beside a bare-word one that could read as config, with the first value
deciding whether the whole mapping got inspected; a lone `1e999`, a `#` comment
in front of a payload and a payload in the first of two inputs also ran, and an
unmarked wide spelling whose first unit wasn't ASCII wasn't recognised as a
document. An empty value can't hide the real one, and each assignment answers
for itself, so a second shell assignment, flat YAML flow, block scalars, anchors
and multiline values, the other comment markers, `.netrc`, Dockerfile `ENV`,
Negotiate, NTLM and Digest with `username=` first, and a token inside an XML
comment refuse. Canonical flow with an email or a nested `labels:` mapping, a
variable default feeding a credential argument through a short name, a shaped
trailing comment or a shaped word indented under a status, and a Digest in the
other parameter order still travelled, audit included in several of those
spellings. Key material failed closed for the closed compounds the way modifiers
already did, many invented tails and unknown joinings included, although the
owners beside them still answered from a list, so `signing_hex`,
`capability_url` and their kin ran and the benign lists weren't the only escape;
a wholly new stem is still outside the vocabulary. `${{ secrets.… }}`, status
reports, YAML booleans and `calling_code: 44` run again, while `id-token:
write`, a curl `Bearer $TOKEN` reference, `Designer:` and `sessions_per_day:`
still refused and shaped placeholders such as `token=<FAKE-…>`,
`${TOKEN:?FAKE-…}`, `{{ FAKE-… }}` and a value behind a pending quote travelled;
a password that's really `expired` travelling is the plain price. An unlisted
`FOO_PATH` and `SHELL` go with the code paths while `GH_PATH` is deliberately
kept, Go's unused-word limit stays named and `FOO_PATHS`, `CABUNDLE` and
`GOAUTH` still stayed, and an email `--cert-identity` runs again beside a judged
regex, with `FAKE-SYNTH-123456@intranet` running as an identity because nothing
can tell a local part from a token. A GraphQL comment, a plain-words passphrase
on one line still travel, issue and pull-request body files meet only the
content guard rather than the credential check, and the guides name them where a
reader meets them.

One `query_key` reads endpoints, fields and inputs at any depth, so `Query=`,
quoted, spaced, dotted and bracketed spellings answer the same way in a field as
on the endpoint while ordinary directives still read, although a search variable
ending in the word "query" wasn't ordinary data — paginated, it priced write
cost 10 and exited 75 — a brace could invent a document where no query key
stood, and digits ending the text counted as a port, so `hooks;private:1` was
admitted. Two exotic spellings don't agree and are named rather than left for
the next review: `graphql;qu{ery}=mutation` reads while the field writes, and a
valueless `graphql;query x;` reads because the segment doesn't end in the word.
Colon assignments charge `priority:high` as a field, a valueless `query` in the
middle of a URL document writes, and the mutation word in the variables writes
only behind a URL query. A branch's `=` still names a field, and a preview name
is a shape rather than a proof, so `hunter2` reads. The endpoint scan stores
ranges into text that stands once, and the named 120 KB case went to 13 ms at 8
MB in release on a hot machine; matrix cases are linear rather than fast, and
the shipped test touches no clock. "Read once" described one classification
rather than a call, though, since the wrapper classified three times and a 118
KB `a[` endpoint was linear with a large constant, and two new body scans beside
the endpoint scan were quadratic on legal bodies. "One table of facts" is two
tables with a cross-check now, and the documents say exactly what that check
holds and what it doesn't.

Only an ELF header whose class, encoding, type and program-header table all
agree skips the real-gh scan, and that skip is a heuristic rather than a proof
the kernel could load the file. A crafted header satisfying every checked field
— for example a foreign machine, a newline in the identification bytes, and one
zeroed in-file program header — in front of a shell script skips the scan too;
the kernel answers `ENOEXEC`, gh-paced's pre-exec spawn retries the file through
`/bin/sh`, and the script runs under whatever account it names. It belongs with
the hostile-configuration limits beside a pacer copy and a symlink alias, not
with the accidental wrappers the scan stops, and tests pin it because the
reading itself didn't get stronger. Python dagrun's git backend resolves git in
the parent to the first executable in a nonempty entry — the canonical file in
that round, and the file as spelled since 0.11.0, so a dispatching shim keeps
its name — and refuses by
name, so a checkout-planted `./git` can't answer and a relative entry counts
from the parent's directory. Rust dagrun and the Rust planner don't use the
resolver, so their programs get nonempty-entry resolution without the identity
judgment. An empty `--gh-cmd` refuses at the first call in both planner editions
now: Rust's flat parser prints help, quickstart and the guide and accepts a
fixture plan, Python's subcommand-shaped parser refuses `quickstart --gh-cmd ""`
as unrecognized whatever its value, a missing value refuses while parsing in
Rust, although Python's help fired first there, so `plan --help --gh-cmd` exited
0 in Python and 2 in Rust; whitespace isn't trimmed, an executable literally
named a space runs in both editions, and a slash name stands as spelled only
where a caller can supply one, because both git backends hardcode `"git"`. The
Rust planner writes its executable fakes through a child in `test_fakes.rs`, and
dagrun's sync test asserts the child's own output, so the child-writer claim
finally covers the seams it named. The planner changelog's invented `_run`
clauses are corrected where they stood: status 2, a wrapped argument list that's
too long, and no timeout in `_run` at all.

This round takes gh-paced 0.9.0, wrkviz 0.7.1, dagrun 0.31.0 and the planner
0.8.0 — minors below 1.0 where refusals or prices moved, and a patch for wrkviz,
whose behaviour didn't move in that round, although its version stamp still ran
a planted `./git` while one document said other Python spawns in the area
resolved through the same nonempty-entry reading — with every version copy
moved: manifests, `__init__` versions, `Cargo.lock`, the planner's version and
guide test pins, and the dependency snippets in the fragments and their rendered
guides. Dagrun's Rust production behaviour didn't change apart from its tests
and the version string, wrkviz's didn't change apart from the version string
either, and Python's planner timing was already the one the documents described.
Saying the behaviour didn't change at all would have excepted the one line every
caller can see.

Verification is hermetic and focused, against recorder fakes with synthetic
values under `env -i`, with no gh on `PATH`, no gh configuration or credentials,
and no network; Cargo ran locked and offline. The Python count names its scope
exactly: eight files — `test_gh_resolve.py`, `test_githubhost_rollup.py`,
`test_gh_resolve_copies.py`, `test_planner_cli.py`, `test_planner_priority.py`,
`test_timeline_github_metadata.py`, `test_timeline_github_enrich.py` and
`test_sync.py` — ran under a hostile ambient account
(`GH_PACED_ACCOUNT=hostile-ambient`) and passed 223 tests, which isn't the
Python suite. On the Rust side, the combined
`cargo test --locked --offline -p gh-paced -p pr-landing-planner -p wrkviz
--lib` passed 233 gh-paced, 71 planner and 48 wrkviz library tests, which
matters beside the gh-paced-only run because wrkviz turns on serde's arbitrary
precision and a number shouldn't answer two ways. `cargo test -p gh-paced
--tests` passed 233 library, 128 cli, 9 conformance, 11 gh-team and 32 replay
tests, `cargo test -p dagrun --lib sync::` passed its 6 sync tests with 546
filtered out, and the gh-paced doctests held none. Clippy with warnings refused
across the four packages, the format check, strict mypy on the eight touched
Python files, and the embedded-guide, editions, documented-defaults, site,
confidential-name, client-name, issue-number, issue-parse, tool-version and
standalone-document spot checks were all clean; the full standalone subset
check, which builds wheels and searches system directories, didn't run. The
host carried a load of about 50 to 57 through that run, so it wasn't hot,
although the endpoint measurement beside it was taken on a hot machine at a
load around 80. Full validate and the farm haven't run, so this says nothing
yet about what they'd find. Front-end acceptance also stays inference: whether
GitHub or a front end would honour a matrix parameter, a `Query=` field, JSON5,
UTF-16 bytes, a colon assignment or an override spelling isn't something a fake
can confirm, and what the observations cover is what the fake received, the
exit, the cost and the audit record.


A CHANGES review of 0.9.0 reran every exact case from the round before it and
watched them all answer the safe way, and the endpoint scan really was linear
and the counts reproduced exactly. The neighbours still didn't cooperate,
though, and the round broke ordinary work in three separate readers. A log date
opening an issue body refused as broken JSON, `id-token: write` refused in an
api body although the guide itself lists it as a workflow permission, and a
GraphQL search variable ending in the word "query" wrote, refused outright at 75
once it was paginated. Beside those, one trailing word sheltered the escaped
payload the content guard exists to catch, canonical YAML flow reached the
GraphQL alias rule, and a shaped value in a trailing comment landed in the audit
in full. A pacing wrapper can't refuse ordinary issue prose, so the review
earned another round and the corrections above sit in the paragraphs that made
the claims.

There's no "malformed" answer in the shape reader any more, because punctuation
inside a bracket isn't document furniture. Either every token fits the loose
grammar or the container is prose, whatever order its entries stand in, so log
dates, times, versions, addresses, percentages, fractions and `[?]` run again
beside `{'a': 1} is the dict it printed` and `{3:2} aspect ratio…`. The price is
paid only where a double-quoted key and its separator, a comment inside the
container, a trailing comma, a missing comma, or a quoted key with its separator
or value missing say somebody meant JSON. `{"a":1} is what came back`,
`[{"a":1}] is what came back`, `[1,2,] in the docs` and `[1 2] is what the
parser accepted` all pay it, clean contents included. A whole input that's one
container is a document however its keys are joined, so `{count: 2}`, `{data-x:
1}`, `{'a': 1}` and `{3:2}` refuse, while the same containers closing into prose
run, and NDJSON and an unclosed container still count. A prose answer doesn't
stop the guard inspecting beside it. The escapes decode wherever they stand, in
a prose container, a table, a fence or behind a heading included, so only a
decoded run past the limit counts and clean prose doesn't pay for the
inspection. Every copy of an api input or field answers as an alternate, with
the size limit measuring the largest copy under each key, while a scalar flag
elsewhere keeps pflag's last-occurrence rule. A run split across two strings or
joined with a `+` isn't one run, which is the same limit the raw scan has always
had. A number outside the finite range refuses when it stands alone as the whole
source or inside the container a source opens with, whatever else that container
holds — a claim later reviews kept finding neighbours for, a mismatched bracket
first and then two apostrophes or one URL — while a number in a sentence or a fenced example is prose and a string's
contents aren't numbers. `#`, `;`, `--` and `<!-- -->` comments count in front
of a document beside `//` and `/* */`, although a `#` line or an HTML comment
with a blank line behind it is a heading or a template, so clean JSON under a
heading runs. Sixteen stringified levels aren't reachable through any route,
because the 8,192-byte size limit answers first: a clean `{"body":"plain
words"}` nest runs at nine levels (4,173 bytes) and refuses for its size at ten
(8,276), and the smallest chain there is, `[]` in arrays, runs at eleven (4,118)
and is too big at twelve (8,216). The bound stays as defence in depth and fails
closed. An integer's edge is the parser's range rather than the mathematical one
— `17976931348623156 * 10^292` runs, while `17976931348623157 * 10^292` and
`f64::MAX` written out as an integer refuse — and an unmarked wide spelling
whose first unit isn't ASCII or a non-breaking space isn't recognised as a
document, although the guard still decodes escapes where the units behind the
first carry the pattern. The review of this round showed several of those
sentences describing what it meant to do: `[] # no labels came back` and
`# Title\n[1]` refused although no furniture stood in them, a quoted Actions
flow step refused, `[{] 1e999]` travelled, a bracketed number in a JSON string
refused, the integer sliver depended on the route into the number, and two wide
units hid a payload in all four encodings, marked included.

Mapping furniture is structure rather than characters now. A bare brace meets
GraphQL's own grammar, so an email address, a nested `labels:` mapping, a
variable, an ellipsis, a shell brace group and quoted keys in any position meet
the config reading, and the scan tracks which variables feed a credential
argument through lists, input objects, directives and fragments. An anonymous
alias-only document written with commas, or with no furniture at all, meets the
config reading under a key that doesn't say `query`; the code reading still gets
it wherever the key does say it. One shared trailing reader catches a shaped
word in a comment in any marker, behind a comma or its kin when no assignment
follows, tight against a reference, and indented under a status, while
`Authorization: failed with 401`, a date, a runbook URL and an indented sentence
stay reports. Headers read a Digest whole, so parameter order can't decide, and
a redaction marker doesn't shelter what follows it in the audit. Only a word
shaped like the credential counts in a comment or under a status, so a plain
word there travels, and a commit hash typed beside a credential key refuses
because it can't be told from one; a shaped word under its own later name stays
that field's data. A value-aware `id-token` permission and a curl `Bearer
$TOKEN` reference run again, beside designers, signage, rates, keyframes and
`oauth_provider`, while `id-token: hunter` and `id_token` refuse. Key owners
fail closed on invented tails, joined and separated, with only the benign side
spelled out as whole ordinary words, and a benign modifier names its word rather
than the material behind it, apart from the stated `public_key_data` and plain
`status_code_value` bargains. The stems and owners are still a vocabulary, and
an unlisted benign compound beside one — `login_redirect_url`, `key_text` —
refuses until somebody can say why it's benign. Shaped placeholders, an error
message, a template and a value behind a pending quote don't excuse a literal,
the environment sweep takes paths and hooks in either number and the Go words it
was missing, and a Go stem nobody has used yet would still stay, with `FOO_HOME`
not a code directory on its own. The strict scans' 1,024-byte bound still lets
an endpoint with 1,100 spaces before the value run, `_method=expired DELETE` and
`_method="" # DELETE` travel because `DELETE` isn't shaped, and a shaped XML
`id=`, a plain value after an unlisted wrapper, a bare comment with no key, a
token alone in an array, a GraphQL comment, a plain-words passphrase on one line
and a token in a body file stay named limits. Much of this paragraph overshot
in the same review. A comma inside a comment invented the next field and leaked
the shaped value into the audit, the trailing reader stopped at 2,048 bytes and
the scrubber at 8,192, a fragment use matched every operation, the alias price
was wider than its exact sentence, a JSON `id-token` stopped at its newline, a
status in an unclosed quote cancelled the pending key, glued owners and indexes
and a Digest descriptive pair sheltered values, plural `PLUGINS_DIR` and
`CA_BUNDLES` stayed in the child, and `basic checks` refused in a field;
`_method` needed its route, the 1,100-spaces wording wasn't exact, and a bare
shaped comment remained in a searched audit unnamed.

A body string isn't a parameter list, so valueless names there are skipped in
every shape while assignments still contribute their tails. The paginated search
variable runs at the default budgets in either word order, and assignments in a
body string still price: `x=query=mutation{y}`, its spaced and percent-escaped
spellings, `q=query: mutation mentioned`, `q=slow query a=mutation`, and nested
`query.x=1` or `nested[query]=1` all write, while an empty real key stays
uninspectable. The endpoint didn't loosen. `graphql?query=query{x}&q=slow+query`
and a URL document holding `search(query:"slow query")` still write for their
valueless query, JSON variables in the URL read, and the documented spelling is
the field or the input. A wide segment that doesn't end in the word can't vouch,
so a brace can't invent a missing document and benign
`graphql;query{x}=query{y}` writes where its field spelling reads; a narrow
query assignment in the text does vouch, a mutation in front of a snippet's
colon reads as data beside a benign query while one behind it writes, and the
two older exotic disagreements didn't move. Digits count as a port only where a
path follows them, so `hooks;private:1` assigns. Colon shapes that look like
authorities still pass — `?private:1/x`, `?private://true`,
`query:1/mutation{x}`, `query://mutation{x}` and an unread `;:x`, because `::1`
has to keep running — while a host and port with no path, a one-slash scheme and
a bare `T00:00` now name fields a restricted entry must list. The two quadratic
body scans and a third square beside them are linear, and the shipped work test
asserts examined bytes rather than a clock. An ordinary call classifies twice
now rather than three times, and an expanded alias does too, because the
pre-snapshot and snapshot readings both stay and guard and audit scrubbing sit
beside them; a line carrying `git-credential` as its own argument still pays the
early checks. So "read once" describes one classification, and a 118 KB `a[`
endpoint is still linear with a large constant in the scrubber. The route split
was narrower than this paragraph said, since `q=query.py is:issue` wrote on all
twelve routes tried and exited 75 paginated at the default budgets, an empty
override header refused, an admin entry listing `api.example.com` also needed
`com`, and the work counter didn't count the trailing check that took 20.712s at
950 KB. Twice describes a call that reaches its snapshot rather than every call,
too, because a local call classified once and a `git-credential` argument made
it four.

Every Python spawn wrkviz makes itself now resolves its first word through the
same nonempty-entry reading — the version stamp, the workspace initializers, the
zstd decoder and the model backends, whose defaults are bare `codex`, `claude`
and `muse` — and only the browser opener isn't wrkviz's to resolve, since
`webbrowser` picks that program from `$BROWSER` or its own search. Rust wrkviz
didn't move with it: its stamp is compiled in, but it still spawns bare `zstd`,
`xdg-open` and `kill`, runs its backends and `git init` as spelled, and finds hg
or sl with a `which` that reads an empty entry as the working directory. Python
dagrun's git stamps resolve the same way its git backend does, and Python dagrun
outside sync and those stamps still spawns bare names — `systemctl`,
`systemd-run` and `ps`, `bash` for an unboxed step, and `sudo`, `b3sum`, `perf`
and `wprof` through `shutil.which` or a bare prefix. Rust dagrun didn't move
with it either: its version stamps are compiled in, but the git that labels a
perf row still spawns bare, beside `systemctl` and `systemd-run`, `bash`,
`getconf`, and a bare `b3sum` beside `perf` and `wprof` canonicalized in both
forms, whatever this sentence first said about them being as spelled, with `sudo`
as a bare
prefix, while the pid-namespace wrapper searches absolute entries only in either
edition. Other tools keep bare-`git` version stamps altogether: agent-scratch,
tick-hub, herdr-run, local-ci-hub, run-agent-prompt, parallel-experiment-runner
and wrkslots. A slash name stands as spelled wherever a caller can supply one,
which the git backend isn't, since both editions hardcode `"git"` there.
Whitespace isn't trimmed or split, so an executable literally named a space runs
in both planner editions because that's the bare-name reading working as
designed. Help waits for the whole line in both editions now, so `plan --help
--gh-cmd` refuses the missing value at exit 2 and an unknown flag, an extra word
and a refused value answer the same way in either order. Python still accepts an
explicitly empty value for every flag and its subcommands don't recognise a
top-level `--gh-cmd`, Rust's flat parser does, and `--version` is immediate in
both. Those planner absolutes and the resolver scope above them weren't true as
written: canonicalizing a generic spawn broke a shim-style symlink on an
ordinary absolute `PATH`, a shebangless first candidate shadowed a working
backend, Python didn't accept an explicitly empty value for every flag, a
refused value only answers beside help where its type or choices govern it,
`--version` is immediate only where a parser recognizes it, a flag-shaped value
isn't missing in Rust, ordinary top-level help moved by its version line, and
Python's `--help --version` flipped.

This round takes gh-paced 0.10.0, dagrun 0.32.0, the planner 0.9.0 and wrkviz
0.8.0, all minors below 1.0 because user-visible behaviour changes and refusals
break callers. Wrkviz isn't a patch on the old reasoning, since an empty,
relative or unset `PATH` now names a different program, or none, for its stamp,
initializers, zstd decoder and backends, and dagrun's stamps and the planner's
help exits changed the same way. Nothing else about wrkviz moved, apart from the
version string itself, was the overshoot in that reasoning, because Python
wrkviz was the behaviour change and every Rust binary's rewritten `--userguide`
moved beside its version string. The issue stays open, because full
validate and the farm aren't claimed here.

Verification on the integrated tree was hermetic and fake-only: recorder fakes
with synthetic values under `env -i`, a fake HOME, no gh on `PATH`, no gh
configuration or credentials, and no network, with Cargo locked and offline.
The combined `cargo test --locked --offline -p gh-paced -p pr-landing-planner
-p wrkviz --lib` passed 246 gh-paced, 71 planner and 48 wrkviz library tests,
`cargo test -p gh-paced --tests` passed 246 library, 129 cli, 9 conformance, 11
gh-team and 32 replay, and dagrun's 6 sync tests passed with 546 filtered out.
The eight named Python files passed 226 tests under a hostile ambient account,
which isn't the Python suite, and the eight didn't include
`test_timeline_codex_workspace.py`, the file carrying the new wrkviz spawn tests
(226 stays as this round's count, and that file passed its 8 tests when the
review ran it). One snapshot test,
`copies_replace_the_paths_and_vanish_on_drop`, failed in the first combined run
and passed in both library runs after it, and this paragraph first called that
load beside the pricing lane's snapshot lock failure. It wasn't load, and it
wasn't one test: the review also failed
`sweep_removes_only_abandoned_snapshot_directories`, and the mechanism and its
fix are recorded with the next round below rather than as a clean single run
this round didn't have. The
combined run also exposed one real integration break in a test expectation: the
linearity test wanted `{{ a… }}` with 4,000 a's to read as a reference, while
the credential reader refuses one segment past a name's length so a template
can't excuse a shaped literal. The test reads a long dotted name now and pins
the 4,000-a spelling as no reference. Clippy with denied warnings across the
four packages, formatting, strict mypy on the 13 touched Python files, and the
embedded-guide, editions, documented-defaults, site, confidential-name,
client-name, issue-number, issue-parse (the pinned minibeads is present here),
tool-version and standalone Rust crate spot checks for dagrun and the planner
were clean, although this paragraph didn't name the check base, which is a
reproducibility hole the next round closes by stating its own. The standalone
Python package check couldn't run as this round recorded it, since the hermetic
interpreter has no pip — true of a bare `env -i` python3, although pip was
present in the site-packages that supplied pytest and mypy, so the check was
probably reachable with `--no-index` — and the full standalone subset didn't run
either. The review's decisive cases reran against the integrated binary with no
mismatches and no synthetic value in any audit, wrkviz's planted `./git`
included, which was true of the cases reran and not of their neighbours. The host load ran about 54 to 114 through the run. Full validate and
the farm haven't run. Front-end acceptance stays inference: whether GitHub or
a front end would honour a matrix parameter, JSON5, UTF-16 bytes or a colon
assignment isn't something a fake can confirm, and what the observations cover
is what the fake received, the exit, the cost, the timing and the audit record.

A CHANGES review of 0.10.0 reran every exact case from the round before it and
watched them all answer the safe way. The core moves held — escapes decoded
wherever they stood, both quadratics were gone, the spawn audit was clean, and
no hostile pricing neighbour read cheap — but the neighbours still didn't
cooperate, and ordinary work paid in four separate readers. A plain container
with only a comment after it refused, `q=query.py is:issue` refused at 75
paginated, a quoted Actions flow step refused, and the guide's own
`basic checks` wouldn't run in a field. Beside those, a comma inside a comment
invented the next field and leaked the shaped value into the audit, several
readers decided from the first line or component they saw, a shim-style symlink
broke on an ordinary `PATH`, and the snapshot flake turned out to be a measured
race rather than load. The corrections above sit in the paragraphs that made the
claims, and this round fixes the joins.

A comment doesn't turn a plain container into a document any more, whichever
side it stands on and whatever marker spells it. `[] # no labels came back`,
`[1,2,3] # the shard ids`, `[1] /* unterminated`, `# Title\n[1]` and
`<!-- t -->\n[ ]` run on the body, input, field, stdin, title, gist, workflow,
recover and JSON-string routes alike, while furniture, NDJSON and a scalar
second document refuse in either position and escapes, numbers and stringified
levels inside a plain container answer through their own guards. One loose price
moves with that, and it's narrow: a loose container with no furniture and a
quoted reference standing whole as a mapping value reads as config through the
credential check's own reference reader, so the quoted flow step runs beside
`env: {TOKEN: "$TOKEN", CI: "true"}`. A reference in an array, a complex
expression, a credential-named container, furniture beside the reference and
clean flow without one keep refusing on api routes, and
`Log: {"a":1,} was in the middle.` keeps paying the furniture price wherever it
stands. A Python traceback runs again, an indented code block refuses where a
fence runs, and numbers answer the same everywhere, mismatched brackets and the
integer sliver included. Two refusals get wider than the tip made them — an
out-of-range number behind a mismatched container, and the strings of a plain
container closing into prose — beside a bracketed number in a JSON string
refusing, marked wide text decoding whole, and two nonfitting unmarked units
with the first among them hiding a payload in that release, with a route and an
encoding on that limit and the route split later shown to belong to zero-width
spaces rather than to nonfitting units generally, since two CJK characters or
two emoji hid it on the api routes too. An escaped stringified credential under
a heading or
inside a fence still travels, although the plain object there refuses on an api
route. Corrections from the review of this round belong beside those sentences:
only a strict container got the label, so a loose Python repr with a comment
kept refusing, two apostrophes or one URL hid a number, a heading sheltered
numbers and strings, `Log:` needed its route and a fenced `Log:` line refused,
a pasted snippet paid an unnamed api price, and a comment inside a
quoted-reference flow and a shaped literal under a later name ran where the
documents said they refused.

One per-line index reads each text once for its shaped atoms, comment spans and
the assignments a separator introduces, so a comment hasn't introduced a field
in any marker and no bound cuts a config line short. The 2,048-byte trailing
caps and the scrubber's 8,192-byte pending cap are gone, the comment comma
refuses in the call and the audit alike, and integration fixed the join neither
slice could see on its own: a trailing comment after a flow mapping belonged to
nobody, because a real later field rightly ends the token's segment. Every
trailing question now asks what a comment opening on the value's own line holds,
and a pending key or a clean scheme value watches across a block comment it left
open. The prices stay named. `NOTE: "# abc123456"` beside a token in a flow
refuses because the comment reader doesn't know quotes, a comment after a named
field ended the wait still travels, a spaced `;` reads as an INI comment, a
shaped word under its own later name outside a comment runs with the audit
keeping it, and the strict endpoint bound is the one bound left, counting its
1,024 bytes from the first byte that isn't spacing. A search never refuses a
credential, and a bare shaped comment remains in a searched audit. A JSON
`id-token` reads its whole string, an unclosed quote stays open whatever it
opened with, glued owners and indexes answer with `code_signing2` and
`signing_department` as the word list's prices, and plural code directories and
CA bundles leave the child. A fragment belongs only to the operations that
spread it, the invalid two-hop default is fixed rather than named,
capitalisation draws the scheme line so a lowercase scheme's plain word travels
as the price, and a Digest descriptive pair answers in any order although the
realm alone still doesn't. Corrections: a tight marker wasn't a comment at
all and leaked into the audit, `%0A` ended an endpoint value well inside the
1,024-byte bound, a closed block behind the comma refused, capitalisation drew
the scheme line for nine names rather than generally, `KeyError: 'FAKE-…'`
travelled unnamed, the code owners stopped at nine words, and gh's search
commands are the ones that never refuse a credential, where the API search
routes refuse a named one.

An assignment in a body string doesn't inherit the sentence in front of it as
its name. Free text before a qualifier — a filename, a version, a bracket tag,
an `@` mention, `Fix the query. status: open` — reads, and `q=query.py is:issue`
runs paginated and slurped at the default budgets with ten read tokens really
charged. The assignment carries its contiguous name, extended across whitespace
only inside a name, so `qu ery=`, `query [x]=` and `query .x=1` still write where
`query. x=1` reads, the glued value answers where the word stands before an
unrelated assignment, and `query.py:12` and a 200-deep input keep writing beside
an endpoint that didn't loosen. An empty override header asks for nothing,
`_method` gets its route matrix rather than a sentence, and an admin refusal
names `api.example.com,com` together. The work counter includes the index build
and its queries inside a bound nobody raised, at 5.20 examined bytes per byte,
so the `${x:?` body that took 20.712s at 950 KB takes about half a second. An
ordinary call that reaches its snapshot classifies twice, a local call once, and
a line carrying `git-credential` as its own argument pays two early checks more:
four with a snapshot and three without one, store and erase included. Python's
generic resolver keeps the entry's file as spelled, anchoring a relative entry
to the parent's directory without resolving symlinks, while the gh judgment asks
for the canonical file explicitly. Rust dagrun's sync resolver and the Rust
planner's host resolver still canonicalize, though, and a shebangless first
candidate still shadows a working copy. The planner's parser didn't change at
all, and only the wording did: `--version` is immediate only where a parser
recognizes it, typed empty values exit 2 in both editions, a flag-shaped value
isn't missing in Rust, ordinary help moved by its version line,
`--help --version` flipped in Python, and the flat parser, `--userguide` against
help and ungoverned values are named by their shape. Corrections: a
space before `]` hid a nested mutation on every body route beside the unreadable
family and `nested[ query]=1`, whitespace meant ASCII so a pasted non-breaking
space brought the filename refusal back, `{"!!!":1}` in the variables was data
although an input key at any depth was claimed uninspectable, the glued value
answered only in its hard segment, listing both admin fields admitted the
classification rather than the call, and `_method="" # DELETE` refused on direct
TOML and XML keys. One long atom also made the sweep quadratic again at 504.70
to 2,004.70 examined bytes per byte, the tests asserted a six-times bound rather
than 5.20, a call refused before the wrapper exists classifies zero times, Rust
`perf` and `wprof` weren't as spelled, and the cross-tool shim sentence dropped
the planner's wrapper and `bash`. `--help` carried neither the shim nor the
shebangless limit, so the eight-item list was the true one.

The snapshot race deserves its mechanism here, because the earlier paragraph
called it load. Tests are threads of one process, and a child another test
spawns holds a copy of every descriptor from fork until exec, close-on-exec ones
included, so a lock one test just released can still read as held.
`state::child_guard` serializes spawners against observers, but its inventory
missed the runner tests that arrived beside it: the descendant and drainer tests
spawning `/bin/sh` children never took it. Snapshot, state and those runner tests
together at 16 threads failed `copies_replace_the_paths_and_vanish_on_drop` 2
times in 15, the snapshot tests alone passed 15 of 15, and a full run also
failed `sweep_removes_only_abandoned_snapshot_directories`, which is the same
mechanism wearing two assertions. The wider audit found more than the two named
tests, in both directions. The descendant, drainer and capture-that-claims-not-
to-spawn hold the guard throughout now, as do the failed snapshot's drop probes,
state recovery probing a dead lease, and the descent test under the contract's
literal wording; nothing else in the library reaches a spawn. In the integration
suites the cli sweep was the one one-shot observer, so it waits for the released
lock to read free under a shared probe, while replay forks nothing and
conformance and gh-team hold no lock in the test process and need nothing.
Correction, because that audit claim wasn't true: it missed a background helper
that writes `bg-end` before it exits and then asks a single sweep to remove the
directory, and starting from production's five one-shot lock probes found a
third family, in which a probe races an expiry rather than a release, and a
fourth shape, five late-signal sites carrying six tests, with the stopped-reader late test a seventh neighbour; four fixed windows and a 100 ms loop remained beside them until 0.13.0.
Bounded polling wasn't needing nothing either, since gh-paced polls an account
lock only within the bound a test chose. The next round synchronizes on the exit
and the reap and gives lock holders a child of their own; the counts above stay
as this round observed them.
Snapshot, state and runner together passed 30 of 30 at 16 threads, and the
integrated run repeated the sweep beside the filename search 15 times at 16
threads without a failure. The mutex is the proof rather than the repetitions.
Production isn't affected, because a later sweep takes the directory.

This round takes gh-paced 0.11.0, dagrun 0.33.0, the planner 0.10.0 and wrkviz
0.9.0, all minors below 1.0. Gh-paced's is plain, because refusals moved both
ways, and the other three earn theirs because Python's spelled resolver changes
which tool a dispatching shim runs, although the planner's parser didn't change
and its parser sentences are wording only. Rust production behaviour didn't move
apart from the version strings and the embedded guides, so `--userguide` changes
in each. The issue stays open, because full validate and the farm aren't claimed
here.

Verification on the integrated tree was hermetic and fake-only: recorder fakes
with synthetic values, a clean environment, a fake HOME, no gh on `PATH`, no gh
configuration or credentials, and no network, with Cargo locked and offline.
Gh-paced passed 257 library, 129 cli, 9 conformance, 11 gh-team and 32 replay
tests, the planner and wrkviz libraries passed 71 and 48, and dagrun's `sync::`
filter passed 6 with 546 filtered out. Nine Python files passed 238 tests under
a hostile ambient account, `test_timeline_codex_workspace.py` included this
time, which still isn't the Python suite. Formatting, clippy with denied warnings across the four packages and all
targets, and strict mypy on the eleven touched Python files were clean. The
document checks were clean too, with 4c1bbc66, the commit this round sits on,
as their check base: embedded guides, editions, documented defaults, site,
confidential and client names, issue numbers, issue parse against the pinned
minibeads, and tool versions, self-tests included where a check has one, and
rerunning the renderer refreshed 0 files. The standalone spot checks ran
offline this time. The Rust dagrun job and planner job passed, and the Python
package check passed for dagrun, the planner and wrkviz, since pip 25.0.1 is
present in the site-packages that supply pytest and mypy and the script
disables the index itself; the full standalone subset still didn't run. The review's decisive cases reran against the combined
binary and answered the safe way, with the two search lines in one probe turning
out to be the probe's expectations rather than the code, since a search never
refuses a credential and the audit was clean in both; the content slice's 216-case
probe had exactly one mismatch, the `$TOKEN` flow it had left for the credential
slice, which now runs. Full validate and the farm haven't run. Front-end
acceptance stays inference: whether GitHub or a front end would honour a matrix
parameter, JSON5, wide bytes or a colon assignment isn't something a fake can
confirm, and the observations cover what the fake received, the exit, the cost,
the timing and the audit record.

The review of 0.11.0 reran the joins that round named and watched them answer,
then found their neighbours one character away rather than one reader away. Most
of the remaining holes were in what the shared pieces got told: an unreadable
narrow key discarded a wide segment nobody looked at, a tight marker never
reached the index, the number walk didn't use the index's boundaries, and the
separator set stopped at ASCII. Beside those, ordinary work paid for a block
comment between fields, lowercase scheme prose outside nine names and a labelled
Python repr, one long atom made the sweep quadratic again, and the snapshot
audit had missed more than the background helper it was sent to find.

Content answers through one comment reader and one label rule now. A comment
around one plain container is a label however loose the container is, so `{'a':
1} # the dict it printed`, `['bug','ui'] # the labels`, `{3:2} # aspect ratio`
and `[NaN]`, `[+1]`, `[.5]`, `[0x10]`, `[01]` or `[Infinity]` with a label run
as an issue and on the api routes, while furniture, NDJSON, scalar seconds, a
second document behind a comment, an unclosed or whole loose container and a
credential in the comment keep refusing. A loose array's strings aren't
inspected as strings (the review of 0.12.0 narrowed that sentence, since a
quoted value behind a name in a loose mapping meets the line reader) — `['[1e999]'] # note` travels where the strict spelling refuses, as a
prose tail already answered — and a number behind a label refuses at 65 on an
api route where it refused at 64, because the content guard owns it now. An
apostrophe isn't a quote and an address isn't a comment, so `[don't, 1e999,
can't]`, `[https://example.com, 1e999]`, `[//cdn.example.com, 1e999]` and
`[a//b, 1e999]` refuse for the number on every write route, while a number
genuinely inside a string or a real `//` or block comment runs; the bare `["/*",
/* 1e999 */ 1]` refuses for the content shape rather than the number, and its
prose spelling runs. Quotes need string-token boundaries, curly quotes nest and
Python prefixes count, which leaves honest edges: `['1e999'ms]` and `['users'
1e999']` refuse, the walk reads an address rather than skipping it so a number
in its path refuses, and `#`, `;`, `%`, `--`, `<!-- -->` and `(* *)` inside a
bracket aren't comments. A fenced example is prose however its lines are
introduced, so a fenced `Log:` line and a fenced Python snippet run everywhere
while a credential in the fence still refuses on the api routes in its
container, under its own name and in a scheme — a bare plain container's
stringified token still travelled in 0.12.0, and blockquote and list fences
kept the api price, whatever this paragraph first implied; an
escaped credential key in a fence travels, and a fence indented four spaces at
the very start of a field value or JSON string reads as a fence where `--input`
keeps the indented reading. An example under a heading shelters numbers and
strings as well as clean JSON, in blockquotes and lists too, while `//`, `/*
*/`, `;` and `--` spellings of the same blank line refuse at 65 and an escaped
run refuses wherever it stands. `Log:` and a pasted snippet such as `x = {'a':
1}` pay api prices an issue doesn't, a label or sentence behind the loose
snippet runs, and four spaces are still JSON spacing beside an indented loose
container with a label running. Marked wide text meets the same questions as
UTF-8, so two CJK characters in front of `[1e999]` travel the way words do and a
marked payload that opens as one refuses; unmarked, two zero-width spaces with
the first among them hid an escaped run, `{"a":1,}` or `[1e999]` from an issue
in UTF-16 in 0.12.0, and that route split belonged to zero-width spaces rather
than to two nonfitting units generally, since two CJK characters or two emoji
hid the payload on the api routes too. Since 0.13.0 the pattern counts units
and gives the first no vote of its own.

The credential index and the number walk share `CommentReader`, which is why a
tight marker can't leak in one place and refuse in another. A block marker opens
a comment wherever it stands outside an address, and a line marker opens one
unless the punctuation is plainly doing another job: an address from a scheme's
`://` to whatever ends it, a word with the marker glued on both sides, a known
program's long flag, or a tight `;` introducing an assignment. A block ended at
its first closer in that release — since 0.14.0 `/* */` and `(* *)` nest as Rust
and OCaml write them, an unbalanced block ends at its first closer and HTML
still doesn't nest — a line comment ends at its newline or carriage return, and
the line markers don't know quotes, although an OCaml string inside a comment is
a string now, so `NOTE: "# abc123456"` keeps its price while `}/*`, `$TOKEN//`,
`}#`, `%%` and `--- old,` refuse with searched audits clean. The boundary
charges ordinary text too, and the prices stay named: `$TOKEN//old, x: FAKE-…`
runs under its own name, and a percent sign, a glob, an unlisted program's long
flag and a YAML document marker on a credential's line read as comments. One
parameter value reads through decoded `%0A`, `%0D`, literal newlines and
carriage returns, `id-token=write%0A…` included, while config lines keep their
first line; the strict scans trim opening spacing and examine the first 1,024
bytes from the first byte that isn't spacing, so material whose first byte is
the 1,025th or later travelled wherever the strict named scan answered alone —
a header, a clone branch and `search/issues` included, although the guide
called the bound the endpoint's, and a character straddling the turn dropped
out whole. Since 0.13.0 only a target carries the bound and its turn counts
bytes. A spaced `;` after a decoded newline is still a comment. A closed block between fields runs in every
separator and closing lines later, a shaped word inside the block still refuses,
quoted-key JSONC remains uninspectable, and own-name bargains reach a URL query
and a plain word behind a closed block. Capitalisation drew most of the scheme line for
the whole scheme set rather than nine names, although a digit still decided
the rest in 0.12.0, so `oauth 2.0 flows` and `python3 --version` refused, the bearer scrubber takes the same
list minus `token`, and a scheme inside a reference, a quoted scheme
concatenated to code and indexed benign names run, `signing_department` and `identity_team` with them where `certificate_renewal` still carries the word list's price, although raw `--input` isn't
a place for prose and command substitution stays priced. Three safe-direction
sentences were corrected rather than defended: a line or HTML comment inside a
quoted-reference flow runs (a `/* … */` block there still refuses at 64 as a field file, since a comment inside the container is furniture), a bare `${TOKEN:?required, x: FAKE-…}` runs with a
clean audit where the `token:` spelling refuses, and a shaped literal under a
later name of its own runs and remains in the audit. Error labels travel and remain in a searched audit as a named price —
`KeyError:` was the only one this paragraph named, and `ValueError:` and
`Error:` do the same — since a hash-shaped cache key can't be told from one. The child environment takes scripts, binaries,
runtimes, compilers, packages, vendors, code, tools, trust anchors and their kin
in either number, glued as readily as separated, where `SOURCE_DIR`, `BUILD_DIR`
and `TARGET_DIR` stay because choosing where a checkout sits doesn't choose what
code runs.

Pricing consults the segment wherever the narrow key isn't already nested, which
closes the bracket family and `nested[ query]=1` beside it. `query[ x
]=mutation{y}` writes on all thirteen body routes and exits 75 paginated,
punctuation-only words stand transparent in a name, a closing bracket carries
its opening one however many words stand between them, and a colon assigns
unless it's a scheme, `//` or digits ending at a slash, while admin fields
remain a separate question so times, `hooks;:x` and an IPv6 literal stay
ordinary. An assignment in a segment with no ASCII letters or digits answers through its
glued value ("no readable name" was the narrow key's wording, and the segment
is the boundary),
so `!!!=mutation{y}` and a bare `=mutation{y}` write where `!!!=1` and `count -=
1` stay data; `{"!!!":1}`, `{"":1}` and `{"é":1}` in the variables stay data
too, since a request's own keys are the ones whose meaning the wrapper has to
know, and “at any depth” wasn't true of the empty key before this round. Three
route disagreements remain — punctuation hanging off a word, an unreadable name
with nothing in its value, and a brace inside the word — the glued value answers
only for the first assignment in its hard segment, `x=qu{ery}=mutation{y}` reads
beside the matrix spelling, and `query[ is:issue` writes because an opening
bracket joins unconditionally where it ends the word or stands alone. Whitespace
isn't ASCII: Unicode White_Space and the zero-width, bidi and blank characters
pasted text carries separate words exactly as a space does, after percent
escapes and inside `query_key`, so the filename search with a non-breaking space
runs paginated and every hostile join kept its answer. Letters and digits stay
themselves, other non-ASCII marks read as soft punctuation, and compatibility
and lookalike spellings aren't folded, so a fullwidth `＝` isn't an assignment
and a Cyrillic letter says something else. Gh's search commands never refuse a
credential, audit bare comment included, where the API search routes and a
GraphQL search variable refuse a named one at 64. Listing both admin fields
admits the classification rather than the call, because
`?name=api.example.com:8443` still refuses as a credential in the query and a
`T00` refusal names `"<field>"`; `_method="" # DELETE` refuses on direct TOML
and XML keys beside the routes already named, and `_method=expired DELETE` still
travels only in data.

Performance is recorded with its scope, because the counter doesn't see the
value readers and four squares were hiding there. The index answers a clipped
range once, decides field cuts and the first tight assignment in its build, and
charges the sweep, comments and bounded prefixes it used to cover with a fiat;
integrating the shapes then exposed a line with no spacing, the endpoint colon
shape, a container of addresses and an unclosed block, each now held by a
shipped shape. The tests assert examined work rather than a clock and no
measured constant: the sweep asserts sixteen times the length and measured 11.00
units per byte at 80 KB in that release, remeasured to 11.02 at the time, where the guide and the code comment beside the test now
say 11.62 at 80 KB and 13.20 at 950 KB, since charging the trim moved the constants again, where 12.60 at 950 KB and 7.50, 7.90 and 8.30 for the long atom are 0.12.0's numbers beside the current 7.80, 8.20 and 8.60 for the long
atom at 10, 40 and 160 KB, where it measured 504.70 to 2,004.70 before, and 5.20
is gone since boundary searches are charged. One line's index asserts 64, with
credential-dense fields at 44.59, comment cuts at 34.46, blocks between fields
at 22.44, tight semicolon parameters at 27.11, Digest pairs at 12.00 and
one set of ordinary shapes between 6.67
and 9.91, where the guide's 6.50 covered a different set; neither measurement
was shown false, and nothing told a reader the sets differed. A 1,266-byte
nested-null value also hung the api reader in this release, beside wide and
curly-quote squares, since the timed set held no empty nested value. In release at host load 48 rising to 65
on 316 threads the long atom took 0.060s at 160 KB and 0.214s at 900 KB, the
shipped body 0.487s at 950 KB, credential-dense fields 0.586s at 900 KB, and
`12:30;` repeated 8,000 times 18 ms; a long bracketed name still costs about 382
ms at 8,000 brackets, linear with a large constant. A call refused before the
wrapper exists classifies zero times, or once with `git-credential` on the line,
and shipped tests pin the wrapper's counts and the early check separately rather
than the composition in one process, which would take production
instrumentation. The snapshot audit started from production's five one-shot lock
probes and found the background helper, an expiry family and five late-signal
sites carrying six tests, with the stopped-reader late test a seventh neighbour
that still sends a single signal; observers synchronize on the exit and the reap
now and lock holders live in a child of their own for bounded waits, although
four fixed windows and a 100 ms loop remained beside the slow consumer and
stdout steps until 0.13.0 redesigned them. Shipped tests pin the
planner parser table in both editions, the resolver loop and `..`, the escaped
limit and one set of shape and credential joins on thirteen routes — the table
held the previous round's joins, and the Python planner's parser table ran in
no validation lane at all — where a gist edit,
release notes, a secret or variable value, alias and extension positionals and
the editor remain probe-only, a gist edit refusing at 65 for every case probed.

No resolver code moved, and its inventories got exact instead. Rust dagrun's
sync resolver canonicalizes dagrun's `git`, `gh` and `unzip`, the Rust planner's
host resolver canonicalizes its `gh`, `git`, wrapper and `bash`, Rust `perf` and
`wprof` are canonicalized in both forms beside a bare `b3sum` where Python
splits the other way, and “as spelled” carries pathlib's small print: pathlib
drops any `.` component and collapses repeated slashes apart from exactly two
at the front of an absolute entry (the condensed sentence here was wrong at
both edges), and the parent's directory is the kernel's physical one. The planner's parser didn't change, only its shipped evidence did,
and a few units were wrong beside it — the embedded guide grew from 20,903 to
22,136 bytes rather than the character counts, and Python's top-level help is
1,603 bytes from `COLUMNS=92` onwards, 1,620 between 86 and 91 and 1,635 at
the default 80, so the width this paragraph first gave overshot again. This round takes
gh-paced 0.12.0 beside dagrun 0.33.1, the planner 0.10.1 and wrkviz 0.9.1.
Gh-paced's minor is plain because refusals moved both ways; the other three are
patches because production behaviour didn't move apart from embedded guides and
shipped tests, and although the tool-versions check excludes documents and tests
so no bump was forced, a patch carries the corrected guide rather than leaving
new text under the old number. Editions agree. The limits this round names stand
in gh-paced's guide, quickstart, embedded `--help`, gh-paced's changelog, the
design doc and the issue, with the root changelog carrying a dense version; the
dagrun, planner and wrkviz changelogs carry their own corrections rather than
the whole list, and the planner parser wording stands in gh-paced's guide and
quickstart, both planner fragments, the gh-paced and planner changelogs, the
design doc and the issue.

The issue stays open, because full validate and the farm aren't claimed here.
Verification on the integrated tree was hermetic and fake-only: recorder fakes
with synthetic values, a clean environment, a fake HOME, no gh on `PATH`, no gh
configuration or credentials, and no network, with Cargo locked and offline.
Gh-paced passed 267 library, 133 cli, 9 conformance, 11 gh-team and 32 replay
tests, the planner passed 71 library tests plus 4 parser-table tests, wrkviz
passed 48, and dagrun's `sync::` filter passed 6 with 546 filtered out. Nine
Python files passed 243 tests under a hostile ambient account, which still isn't
the Python suite. Formatting, clippy with denied warnings across the four packages and all targets and strict mypy on the touched Python files were clean. Each slice's
probes reran against the combined binary and their verdicts were diffed against
what the slices recorded, which is what exposed the four integration squares;
host load ran about 48 to 65 on 316 threads through the timings, so the
repetitions shouldn't be read as a hot-host result and the synchronization is
the proof to lean on. The document checks were clean with the previous commit as their base and the
renderer refreshed 0 files, the standalone spot checks ran offline (the Rust
planner and dagrun jobs and the Python dagrun, planner and wrkviz packages,
versions asserted), and the 135-check decisive probe reran against the final
binary with no mismatch, at host load about 40 to 46; the full standalone
subset, full validate and the farm haven't run. Front-end acceptance stays
inference: whether GitHub would honour a nested name with spaces, a non-breaking
space as a word break, JSON5, wide bytes, a matrix parameter or a colon
assignment isn't something a fake can confirm, and the observations cover what
the fake received, the exit, the cost, the timing and the audit record.

The review of 0.12.0 watched the shared boundary that round turned on really
hold, and then found the neighbours one character away in the readers beside it.
One of them wasn't a refusal at all: a nested-null value hung the api reader, at
180 levels and 1,266 bytes not finishing in 20 seconds, 200 levels not finishing
in 60 and 4,000 levels not finishing in 180. An earlier version of this
paragraph gave the 1,266 bytes the three minutes, which conflated two of the
review's inputs. Beside the hang, invisible and encoded spacing let a
scheme travel or stay in the audit, the 1,024-byte bound belonged to more than
endpoints and its turn wasn't byte-exact, a bracketed log time priced as a
nested query, and ranges, dollar amounts, elisions and international addresses
sheltered a number the guide said refuses. This round fixes those readers and
names the prices that stay, and integrating the slices exposed five joins no
slice could see on its own.

Ordinary work gets its cases back first. `oauth 2.0 flows` is a more canonical
spelling than the `oauth flows` the last round set out to free, so
capitalisation draws most of the scheme line and the word behind a lowercase
scheme draws the rest: a word in any script, a number of at most four digits, a
dotted release, `v2` and `sha-256` all read as prose, while a shaped or base64
value, a capitalised scheme however plain — `Token` behind a colon or `=`
included — and any scheme in a header keep refusing. Listed programs keep their
ordinary arguments beside that, since `python3 --version`, `curl --http1.1`,
`docker run python:3.12`, `ubuntu22`, `ssh -o StrictHostKeyChecking=no` and a
keyserver address run, and neither percent of a Windows `%TOKEN%` is a comment
any more. A fence in a blockquote or a list item is still a fence, with its
closer at the same quote depth and within the list's indent, and a pasted margin
of other spacing counts where spaces would. A bracketed log time and a bracketed
IPv6 literal read at the default budgets, although they weren't ordinary data
for one round: the name reader joins `query [12` for the same reason it joins
`query [x]`, so a colon inside a bracket its own word opened answers through the
value glued to it instead, and a digit colon the name reader joined answers the
same way. The colon keeps its assignment, because `:mutation{y}` needs one to
exist, so `[12:mutation]` still writes, a bracket closed before the colon names
a nested component even where the component is digits — with `query [12]:1`, `query [x]:1` and `query[ 12]:1` stringified twice or more reading as
a backslash port beside that, pre-existing,
and admin fields seeing exactly the parameters they saw before only from the
colon, since the spacing set grew in the same commit — and `query[12:30]` with
no space, `query ]12:30` and `query [a]/12:30` keep writing as the prices they
are.

The hang sets the round's size, and a depth bound wouldn't have settled it. When
a nested attempt failed, the old reader read `[null` as a nonmaterial word and
tried the next level, whose own failure retried every level under it, so the
empty-value reader now finds the container once, gives strict JSON its say once,
and judges the whole container in one forward pass with an explicit stack. A
material token settles it where it stands at any depth, the closed spelling that
crosses 1,024 bytes costs its length, and emptiness in the spellings strict JSON
wouldn't read — `[null,]`, `{x: false}`, `{x=null}`, `['expired',]` — runs
beside its strict neighbours. Integrating that pass exposed its caller throwing
the answer away, though, since a plain token nested in `[null,[null,hunter]]`
ran in a header and on a target; a container the empty reading didn't excuse is
material now, with a reference asked first, so `token=(null]` refuses on the api
routes and `[null /*x*/,null]` refuses everywhere. The two squares beside the
hang went the same way rather than getting names. The shape reader decodes a
wide spelling only as far as the reading needs and suffixes of one wide line
share the line's one decoding where identity, width, endianness and alignment
all prove it, the walk matches a line's curly quotes in one stack pass, and a
cached block closer keeps the place its search started, because borrowing a far
closer swallowed a second document. In release at load 48 to 50, the 180-level
hang took 0.022s, pure brackets at 64,000 took 0.020s, marked UTF-16 token
fields at 480 KB took 0.069s where they took 6.5, and 32,000 curly openers with
one closer took 0.021s. Shipped tests assert work bounds for those shapes and
never a clock.

Spacing became one predicate in that round, which is the fix I'd weight most
after the hang, although the scrubbers still split words on White_Space until
0.14.0, controls stay out of the shape reader beside the definition, and both
wide decoders judged one unit at a time so astral spacing never reached the
predicate. The classifier, the credential readers, both scrubbers' own spacing
questions, the loose reader and both wide decoders share the pasted-text set, the Mongolian vowel separator and
the free variation selectors around it (U+180B–U+180F) included, so a spelling
the call refuses doesn't land in the log for being spelled with a zero-width
space. The header's scheme readers see the decoded value the named scans see, an
unnamed scheme in an endpoint query is scanned, and the whole-text scheme
question stops at the value's line — a backslash continues that line and a comma
continues a paired value, so a folded Digest answers whole in the call and the
audit alike, while a bare shaped word on the line under a finished scheme
travels the way a bare shaped word anywhere in prose does. The bound got its
routes in the same pass. Only a target carries it, every place read as one,
an api endpoint and the clone, homepage, gist and `search/issues` targets
among them, where a
header, a clone branch and a positional lost it; the turn counts bytes, so an
`é` whose first byte is the 1,024th refuses where the plain shaped word in that
position does, and material whose first byte is the 1,025th or later still
travels in a target.

The number walk and the shape reader learned the same boundaries beside that.
Two dots are a range rather than a fraction and a dollar sign is money, hex,
binary, octal and underscore-separated literals answer beside decimal, and a
word character in any script makes a number part of that word. An elision in
front of a plural possessive isn't a string, although neither end decides alone,
so `'tis 1e999 today'` stays a quotation and a quotation that really does open
with an elision and close on a plural pays for that. An authority answers as an
authority in every spelling one takes, a run of slashes is one marker or one
path however long it is, and a balanced bracket pair belongs to an address's
path. The markers in front of a document and between documents are the shared
boundary's whole list now, a carriage return ends a line comment in every
marker, and only `#` and an HTML comment keep the heading bargain. A strict
container a line opens with answers for its strings wherever the line stands,
which is what the fenced bare container needed, and unmarked wide bytes are text
when at least half their units carry the pattern, with no unit getting a vote of
its own. What stays is named rather than smoothed over: a loose mapping's quoted
value meets the line reader where a loose array's strings aren't inspected, `--`
is a flag only behind a known program already on the line, a tight `//note,`
reads as the address it looks like, a control byte before a container travels,
error labels travel and remain in a searched audit — `KeyError:`, `ValueError:`
and `Error:` alike, where `TokenError:` and `AuthError:` refuse as data — an
escaped named credential in free text and a literal `\u0074oken:` stay in one
too, and flag values nobody modelled as a target travel with the audit clean.
`${TOKEN#prefix}`, `${TOKEN:0:4}` and `${TOKEN:-$OTHER}` aren't references the
reader accepts, tight `;` cuts don't recognise `;sha->`, `;sha:=`, `;café=` or
`;@scope=`, a fragment assignment refuses where query and matrix spellings run,
`https://[2001:db8::1]/x` refuses on its own shaped atoms beside a token,
`//café.com/x?sha=abc123456` beside a reference refuses, `f(*args)` with a
shaped field behind it refuses where the bare spelling runs, an elision the list
doesn't know can still pair with a possessive, and a marked wide nested-null
field file refuses at 64 where its UTF-8 spelling runs. An earlier version of
this list was shorter than the guide's, the references included, while the
commit around it claimed the whole one stood here.

The evidence sentences moved as much as the readers did, because several of them
read wider than the suite. Every fixed test window the review named is gone
rather than named — the 100 ms loop, the header block, the stopped reader's
window and the stalled stderr synchronize on events, and the lease child lives
until the test kills it — and a mutant that disables the rescan still turns the
stopped reader and unread page red, so the redesigns didn't buy robustness by
passing for the wrong reason. The slow consumer and the stdout steps weren't the
real-time shapes left, whatever this paragraph first said, and the guide's own
list was longer all along: the late banner's two seconds, the credential test's
one-second refill, the clock's measured half second and a ten-second budget
interval stood beside the stopped reader's three-second hook waits, the capture
interrupts at ten and twenty seconds, the unknown-403 wait at thirty, the
ten-second zombie poll, the 120-second reader-stopped poll, a hundred seconds of
cooldown drift, release files at ten minutes against 300-second polls, lease and
descendant children at 300 seconds and the `/proc/<pid>/wchan` dependency. Both
parser tables gained `--priority-label-pattern` and `status --format` in both
spellings. The thirteen-route table gained the previous round's neighbours
rather than this round's joins — a loose label, a fenced `Log:` line, a closed
block, `[don't, 1e999, can't]`, the unfenced `Log:` and a tight marker — so
ranges, elisions, hosts, markers, quoted fences, scheme spacing and the bound's
routes weren't in it, and this round's newest neighbours answered through unit
tests plus probes that crossed the routes. Search routes beyond `search issues`
rested on probes beside those, and the error-label spellings rested on probes in
every route, since no shipped test named `ValueError:` or `TokenError:` at all
and the shipped search cases were named keys and bearer spellings. The planner's
Python suite runs in the validation graph now as `python.planner.test`: the
edition stays archived, but a farm run used to build and package it while
running none of its 157 tests, and a gate runs those 157 only where its
selection selects the planner, which is the right design rather than a gap.
Nothing shipped pinned the step in that round, either. That wiring exposed a
join of its own, since taking the planner out of the Rust-only list made the
previous commit's manifest unloadable, so the historical loader allows any
component of another tree to hold no tests while today's component names and
schema still apply and the inventory still has to classify every test that tree
carried. Another tree isn't judged by that tree, then; the leniency only reaches
planning, since running a commit needs it checked out cleanly where its own
loader refuses, so a bad manifest can get an honest-looking plan from another
tree but it can't ride that plan into a green gate.

This is #3381 gh-identity, taking gh-paced 0.13.0 beside the planner 0.10.2.
Gh-paced's minor below 1.0 is plain because refusals moved both ways again. The
planner takes a patch because its production behaviour didn't move apart from
the version string, the guide it embeds and the tests it ships, and a patch
carries the corrected guide rather than leaving new text under the old number.
Dagrun 0.33.1 and wrkviz 0.9.1 stay where they are, because nothing here touches
their code, their embedded guides or their tests — only a corrections paragraph
in each changelog — and neither the version rule nor the check asks for a bump
over a changelog correction.

The issue stays open, because full validate and the farm aren't claimed here.
Verification of the integrated tree was hermetic and fake-only, reran after the
document and version edits rather than carried forward: recorder fakes with
synthetic values, a clean environment, a fake HOME, no gh on `PATH`, no gh
configuration or credentials and no network, with Cargo locked and offline.
Gh-paced passed 273 library, 135 cli, 9 conformance, 11 gh-team and 32 replay
tests, the planner passed 71 library tests plus 4 parser-table tests, wrkviz
passed 48, and dagrun's `sync::` filter passed 6 with 546 filtered out. Nine
Python files passed 243 tests under a hostile ambient account, which still isn't
the Python suite, and the planner component passed its 157 through the component
runner. Formatting, clippy with denied warnings across the four packages and all
targets, and strict mypy on the touched Python files were clean. The document
checks were clean with ef07641e5d0b, the commit this sits on, as their base and
the round squashed the way it lands, rerunning the renderer refreshed 0 files,
and the standalone spot checks ran offline, although the cross differentials
still cover dagrun alone and the full standalone subset didn't run. The combined
decisive probe gave 102 checks with no mismatch. Host load ran about 36 to 56 on
316 threads through the final run and up to about 103 earlier, so
repetitions shouldn't be read as hot-host evidence and the widened-window probes
carry that argument instead. Full validate and the farm haven't run, and nothing
here claims them. Front-end acceptance stays inference: whether GitHub would
honour a nested name with spaces, a non-breaking space as a word break, JSON5,
wide bytes, a matrix parameter, a colon assignment or an international
protocol-relative host isn't something a fake can confirm, and the observations
cover what the fake received, the exit, the cost, the timing and the audit
record.

The review of 0.13.0 watched the hang stay gone and pricing hold where it was
attacked hardest, and then found the leaks one character away in the places that
split text into words. A literal space in a target query put the value into the
refusal record itself, which is the finding I'd weight most in the round, since
a record holding what it refused isn't a pricing bargain. Beside it, an ordinary
atom judged only one side of its punctuation, an empty container whose keys name
a credential was quadratic, listed programs lost ordinary arguments one
character away, and the real-time inventory stopped short again. This round
fixes those readers and those sentences, and nobody in it ran a real gh.

Spacing is one definition at the word splitting now as well as at the predicate.
The named pass, the token and segment scrubbers and the prefix readers ask the
shared predicate, because they're one habit in several places and asking it
closes both leaks at once. A target's query or fragment goes whole with the rest
of its text, an authority whose `@` stands behind spacing stays one token —
splitting there is what left half a password standing — and any spacing
introduces a named value rather than a space or tab alone, the bare name,
`machine … password`, `ENV token` and `curl -u` included. Ordinary text keeps
its spacing exactly as spelled beside that, invisible marks, controls, bidi
embeddings and Hangul blanks included, since a separator this pass doesn't claim
is copied rather than normalised; controls still stay out of the shape reader,
which belongs beside the definition rather than several paragraphs later. A `+`
counts as a space inside a query alone, because a query ordinarily spells one
that way and `user?x=Bearer+FAKE-…` was a more canonical gap than the `%09`
spellings the readers already knew. One target or header value reads through its
spacing, a line of text ends a query at the spacing that ends its token, and a
scheme's `://` opens a fresh target, which is what lets a list carry a fragment
and a query in one token.

Ordinary work and the shaped literal were the same test too loose and too strict
at once, so both sides of every punctuation mark answer now. The key and the
value, the name and the tag and every segment of a dotted or hyphenated name
meet the same plain-component test, a shaped key behind a comma hasn't
introduced a field, and mixed-case base64 answers as a trailing word behind
every lowercase scheme, a status and a comment marker rather than only as a
scheme's first word, with `token flows FAKE-…` scrubbing clean beside the call
that refuses it. The neighbours are shapes rather than a longer vocabulary list.
A release carrying a plain suffix, a filename with a digit in its stem, an
architecture, a family with its number hyphenated or not and a runtime with its
release glued on all run, so `python:3.12-slim`, `postgres:16.2-alpine3.19`,
`script2.py`, `curl --socks5`, `sqlite3`, `x86_64` and `jwt hs256 tokens` are
ordinary, while letters and three digits in general stay shaped because that's
exactly what `abc123` is. Prose joins a release to a word as readily as a word
to a word, every part answering on its own, and a capitalised scheme or a real
header never asks the prose question at all.

The content readers learned the same boundaries beside that. One block scan
serves the shape reader, the credential index, the number walk and the
tight-semicolon lookahead, each opener keeping its own cached answer, because
borrowing a nested block's matching closer for its inner opener would swallow
the second document the inner closer leaves standing. A block whose nesting
never balances ends at its first closer instead of running to the end of the
text, since the text behind an unclosed nested comment is exactly what a guard
shouldn't wave past, HTML comments don't nest in HTML, and an OCaml string
inside a comment is a string while a quote inside `/* */` decides nothing. The
shape reader and the walk share one number scan, so a hex float isn't a number
in one reader and punctuation in the other: a fraction and a binary exponent
belong to a base literal, its bits say exactly where it stands beside
`f64::MAX`, and underscores go where Rust allows them. An emoji domain is an
authority with its sequences kept whole, although a symbol with words behind it
still comments, because the authority test decides rather than the pictographic
class alone. The spacing set holds every assigned format character and the other
blanks and fillers Unicode names, 544 code points with the full Egyptian range
where 0.13.0 held 523 and stopped at U+13438, and both wide decoders judge a
surrogate pair as the scalar it spells, with spacing units fitting the unmarked
pattern so the route doesn't decide whether anyone saw a container.

What stays is named rather than smoothed over, because several of these are one
character from a fix. Error labels travel and remain in a searched audit —
`KeyError:`, `ValueError:` and `Error:` alike, where `TokenError:` and
`AuthError:` refuse as data — an escaped named credential in free text and a
literal `\u0074oken:` stay in one too, and flag values nobody modelled as a
target, such as `pr create --head token=…`, travel with the audit clean.
`${TOKEN#prefix}`, `${TOKEN:0:4}` and `${TOKEN:-$OTHER}` aren't references the
reader accepts, tight `;` cuts don't recognise `;sha->`, `;sha:=`, `;café=` or
`;@scope=`, a fragment assignment refuses where query and matrix spellings run,
`https://[2001:db8::1]/x` refuses on its own shaped atoms beside a token,
`//café.com/x?sha=abc123456` beside a reference refuses, and `f(*args)` with a
shaped field behind it refuses where the bare spelling runs. A loose array's
strings aren't inspected as strings, although a quoted value behind a name in a
loose mapping meets the line reader; `--` is a flag only behind a known program
already on the line, a tight `//note,` reads as the address it looks like, a
control byte before a container travels — controls stay out of the shape reader,
which is the exception beside the one spacing definition — an elision the list
doesn't know can still pair with a possessive, and a marked wide nested-null
field file refuses at 64 where its UTF-8 spelling runs. A bare shaped word on
the line under a finished scheme travels the way a bare shaped word anywhere in
prose does, and material whose first byte is a target's 1,025th or later still
travels in that target. This round's own prices stand beside those. Taking a
query or fragment whole costs the rest of its own text in the record, although
arguments beside it keep their words because each one is scrubbed on its own
first, and a plain spaced password with no authority marker beside it isn't
userinfo anyone can name. A `+` is a space inside a query alone, so a path, a
matrix parameter, a fragment, a `?` inside a fragment, a header with no query in
it and a field's `q=Bearer+…` keep theirs, while `%2B` in a query answers as the
`+` it decoded to and `?q=C%2B%2B` runs because no scheme stands beside it.
Base64 that happens to read as a CamelCase name travels, which is the stated
price of `GitHubActions` running, `abc123` standing bare and a long word
carrying a digit stay shaped, and `elasticsearch8.11` isn't a version flag the
atom test frees. HTML comments don't nest, a stray or mismatched closer is
prose, a block with no closer holds the rest of the text, and a C comment
written as a nested one, with a field behind its first closer and a stray closer
behind the field, pays for Rust's and OCaml's nesting. `_1e999` and `1._5`
aren't numbers in any language this reader follows, a trigram, a chess king or a
black square in a pictographic block reads as a host where it stands as one
while currency, mathematics, a plain arrow and punctuation don't, and bytes
whose units mostly don't fit — a mostly CJK document, sparse binary, zero units
included — still aren't read as wide text, with a CJK prefix staying words in
front of a container. Unassigned points, visible blank symbols, lost Egyptian
signs and phonetic combining marks stay outside the spacing set. Two pricing
sentences also get their qualifiers rather than a code change: `query [12]:1`, `query [x]:1` and `query[ 12]:1` stringified twice or more read as a
backslash port, since three levels read for the same reason two do, pre-existing and
carrying no mutation cheaply, and admin fields saw exactly the parameters they saw before
only from the colon, since the spacing set grew in the same commit.

The three squares are closed rather than named, and sharing an answer is the fix
in two of them. The empty reader was already one forward pass when every
credential key inside an excused container asked it about the levels under that
key — 2.263 seconds at 4,000 levels as a field file in the review's rerun,
16,000 timing out at 25 seconds — so one pass records every container it met,
material and mismatched ones included, because the scrubber visits every
assignment however the first one answered. One YAML strip records where its
chain ended for every anchor in it, answers stay keyed by where a slice starts
and where it ends, and strict JSON still gets its say where an escaped value
could make the two grammars disagree, at any depth. The range boundary stops
after two dots, an address doesn't recount its slash run, and lines with no
spacing in them and a scheme standing behind thousands of another's repeats came
out with those. The work tests replay the shapes the way the callers meet them
rather than calling a reader once per shape, and the counter charges the passes
it actually makes where it used to charge a flat multiple of the length, which
made the old test close to a tautology and left the callers' square outside it
entirely. What the counter still doesn't see is worth saying beside that: the rest of the scheme and
spaced-name line readers, the value questions beside their trailing queries and shared
passes, the anchor reader's own cache, wide decoding, the number walk's string cache, and
anything a whole call does around one line's index. No shipped test asserts a clock for the readers, and a
long bracketed name keeps its large constant.
The replay exposed a square of its own beside those, since each assignment
inside an excused container asks about a different length of the same closing
braces and the shape predicate trimmed every one before it could say there was
nothing there; the index records where each trim set's runs stand now, so a
clipped range finds the core its predicate judges by search and ranges that
differ only in the furniture at their ends share that core's answer. Charging
the trim moved the measured constants without moving a bound: the closed `${x:?`
body measures 11.62 units per byte at 80 KB and 13.20 at 950 KB, and the long
atom 7.80, 8.20 and 8.60 at 10, 40 and 160 KB, against assertions of sixteen and
64.
That red work test wasn't a join defect, since the perf slice failed it alone,
at 8,604,346 examined against the integrated tree's 8,624,351, and cred and
content hadn't moved slice ends, indexes or cache keys under it. The join
audit's real findings were prose `?` and `#` marks quadratic in the scrubber,
where one pass took 120 KB of `a?` from 7.37 s to 0.096 s in the timed probe, with a
shipped shape at half that size, `a?` and `a#` 30,000 times each, pinning it, glued releases the atom shapes had lost (`ubuntu2204`, `python312`
and `kubectl129` run through a finite runtime family while `hunter123` and
`python123456` refuse), and clippy never having run on the integrated tree,
where it found three errors, two of them the perf slice's. This round's shapes
ran whole in release, the whole wrapper with the fake included, at load 132 to
140 on 316 threads, three runs each and the fastest named: `token=` with
`{token:` repeated took 0.031 s at 2,000 levels (16 KB), 0.054 at 4,000, 0.098
at 8,000 and 0.199 at 16,000 (128 KB) as a field file, where `value:` keys at
16,000 took 0.023 and a material centre 0.024, and the same excused container as
a search took 0.118, its mismatch 0.057. Anchors took 0.014 s at 4,000, 0.028 at
16,000 and 0.087 at 64,000 (192 KB) beside tags at 0.055, 120,000 dots took
0.020 s as a title beside commas at 0.020, and 64,000 slashes in an address took
0.014 beside a glued run at 0.015. Anchors in front of that container took 0.351
s at 176 KB, 16,000 nested nulls 0.065 and a 16,000-deep nested comment 0.030.
The field-file and title shapes exit 65 for size at these sizes, since the
credential reader pays for the text first either way, and the search rows are
the ones that show the scrubber. None of it is hot-host evidence, since load 132
to 140 on 316 threads is well under 75% CPU. The line-index shapes measure, on
this tree, token fields at 44.73 units per byte (120 KB), tight tokens at 47.19
(56 KB), a late tight `=` at 37.32 (76 KB), Digest pairs at 13.00 (176 KB),
comment cuts at 34.65 and block comment cuts at 34.80 (84 KB each), blocks
between fields at 22.49 (180 KB), tight semicolons at 27.10 (288 KB), a comment
chain before a key at 10.00 (96 KB), many addresses at 7.79 (156 KB) and a long
atom line at 14.60 (80 KB), with the shapes that already held — braces, prose,
flow mappings, assignments, shaped atoms, quotes, brackets, block comments, many
comment spans, URLs, deep nesting and token-comment lines — between 6.50 and
14.60. The container replay measures 9.99 to 22.24 against its bound of 32, the
excused container itself at 21.83 and anchors in front of one at 22.24, and the
anchor chains measure 2.00 to 4.54 against 16.

The tests stop needing the host on time in the three places the review measured.
A late signal bounds its banner's stderr write to two seconds from when the
runner returns, so needing the words inside them was a test choice: the audit's
pushback record names the cooldown gh-paced's own scanner called for instead,
which carries more than the banner did, since a reader's hook can write a longer
cooldown just before the process ends and only the process that took the scanner
writes that record. The replay suite pins the warning and banner wording where
nothing is flushed, a consuming half without a late signal still sees the banner
in place, and cooldowns are read as each record's own duration. A bucket that
time can't refill replaces the two refills the budget tests raced, one of them a
single second and the other claiming an immunity it hadn't got, because moving a
window entry back never moved the bucket's `updated` or its level. The clock
tests assert the absolute timer and the deadline reached, where a measured half
second and its five-second neighbours measured scheduling. Nothing proved a
stdout reader read the first page or the open header block before the signal,
either, so a deschedule could change what those tests proved without reddening
them; the tests wait for the reader standing in the pushback hook now, and the
second page doesn't exist until the first reader stands there. A snapshot
stamped half a grace period old gets one reading, and configuration took the
unknown-403 wait and the refresh capture out of the host's hands where it could.
Simulated deschedules past every old window still pass in a scratch copy,
disabling the rescan still reddens the held-reader and stopped-reader tests, and
a late scan wait that ignores the hook's bound reddens the held-reader test on
the audit alone, which is what the banner used to carry.

What that census found is a list rather than a summary, at the census's own scope, because a summary is what let these
go unnamed twice. The slow consumer still sleeps four seconds on purpose, since
reading late is the behaviour and a late gh weakens its proof rather than
reddening it. The cut-delivery stdout steps still write chunks a second apart,
and that one is a real fixed window: a test thread that reads two seconds late
can get all three steps in one read and lose the cut, where the unread-page
steps now wait on a release file instead. The stopped reader's three-second hook
waits and the late banner's two-second stderr bound are the behaviour under
test, and no test has to arrive inside either any more, although a descheduled
main thread can still drop the banner's words whole. The identity capture's ten seconds are a production bound no setting moves, and they're a
wall in front of nearly every paced test rather than one interrupt, since every paced cli
call needs the fake's identity read to answer inside them; the interrupt test also has to
land its Ctrl-C there, where its refresh capture is given an hour although the first paced
call in most sandboxes still needs the refresh fake inside the default twenty seconds, and
the unknown-403 signal has 300 seconds. The budget and credential sleeping halves have hour-long bounds and a
deschedule only costs the call another identical sleep, the held caller keeps
the lock 2.5 seconds after TERM in a spell a deschedule only lengthens, the
zombie and reader-stopped polls are 300 seconds, the lease, capture and descendant
children live 300 seconds unless killed, the lock, budget, credential and
refresh bounds are an hour, and a bucket frozen a week ahead computes sleeps
bounded by that hour rather than by the week, most release files expire after ten minutes against 300-second polls in front of them
while `FAKE_GH_LATE_GO` polls without a bound, a leak shape rather than a window a test
can miss, and the late-signal wait reads
`/proc/<pid>/wchan` for a sleep, so a kernel that answers `0` there would fail two tests loudly after 300 seconds rather
than flake. Default bounds stand behind the chosen hours too: thirty seconds for the
account lock and a credential wait and 900 seconds for an ordinary wait, so a process
descheduled while holding the lock past thirty seconds fails a concurrent neighbour at 70
and a cooldown assertion has to run its next call inside the 900-second floor, while the
one-second credential bounds in the lock tests are safe by outcome, since the holder is
indefinite and the first `flock` try always happens whatever the deadline says. The clock
tests still
sleep for real, 50 ms and 0.6 s, but they assert the deadline reached and a monotonic reading
moved by at least the sleep, with no ceiling for the host to spend; a suspend
during the sleep itself isn't exercised, since nothing here can suspend the
machine.
A watch's two-second deadline and the five-second grace before SIGKILL are the
behaviour under test, with the fake standing on a release file nothing creates;
a late helper writes its lines half a second apart, since keeping writing past
the elapsed cutoff is the shape; and production's own polls, five seconds for a
write in flight and a second for a refresh, lengthen a test without changing its
answer. Test polls run to 300 seconds throughout beside the walls already named
— a log line or a file's text, the reap, the late-signal loop, the pushback
hook, a signal repeated until the call exits, a cooldown record, a child
exiting, a capture's group going away and the runner's stale hang-up, descendant
and drainer waits — and the hook wait reads `/proc/<pid>/fd` for the lock file
beside the `wchan` dependency. That's a statement about the shapes this census
found rather than a promise that no other window stands in the suite.

The evidence sentences keep their routes, which is where the condensed copies
went wrong last round. What 0.13.0 added to the thirteen-route table was the previous round's
neighbours rather than its own newest ones — a loose label, a fenced `Log:`
line, a closed block, `[don't, 1e999, can't]`, the unfenced `Log:` and a tight
marker — and that correction stays. This round's content joins stand in the
table itself, though, and only in the exact cases the table carries: a hex
float, a nested block comment in both markers, an emoji host and a Hangul blank
inside a loose container refuse at 65 on all thirteen routes (five api — input
file and stdin, field file, inline field, JSON string — and eight prose — body
file and stdin, title, gist file and stdin, workflow JSON and field, recover),
`[x, 0x1.8p1]` and `(* (* c *) *) [1]` run everywhere as the only ordinary
neighbours there, and a second document behind a nested comment keeps the api 64
and the prose 65 apart, so the table still shouldn't be read as covering every
join the guide names. Shipped unit tests carry the spacing sweep of all 543 spellings that aren't NUL behind a
name in a field file and the scrubber, behind a scheme in the scrubber, and in a target
query in the scrubber and the target reader, with the same test's atom, base64 and query
cases in the field, header, target and scrubber seats it names rather than each case in
each seat, beside unit tests that carry different cases in different readers: the walk carries the
nested blocks, hex floats, emoji hosts and Hangul blank, the shape reader nested blocks in
both markers, a hex float and astral spacing, and both wide decoders astral spacing, one
nested block and one hex float, with no emoji host or Hangul blank there. Dot and slash
runs are charged in the walk alone beside those, unbalanced block chains and deep balanced
blocks in the shape and comment readers, and one unbalanced block chain in the walk, where
no deep balanced block stands.
Shipped cli tests name their seats exactly rather than distributing behaviours over
routes: only a clone gets both a literal space in its query and a `+`, a homepage, an
issue URL and `-R` get the space alone, a gist clone, a run URL, an api endpoint,
`search/issues` and a header carrying a link's query get the `+` alone, and a search audit
gets a spaced query; ten shaped atom and base64 cases run as a field file, inline and in a
search audit, `--input` gets one, a header gets two plus a strict `jwt hs256` that refuses
there, and the eighteen ordinary and scheme-prose neighbours run as a field file only.
Title, gist, workflow and recover content rests on probes only for the scrubbers' word
splitting and the atom shapes, beside the cli route cross of astral spacing in wide text —
the wide unit test itself ships in both widths and both endiannesses, marked and unmarked,
over body and input sources — wide credential reading beyond containers and shape (wide
prose carrying a plain `token:` still runs), a query's `+` seats beyond the cli and unit
seats named, and the route crosses of an HTML leftover or stray closer, a trigram host, a
ZWJ or flag emoji sequence and the exact `f64` maximum in hex, whose readers the unit
tests price; that isn't a closing list, since the search seats, gist edit, release notes
and editor named next rest on probes too. Search routes rest on probes beyond what the shipped table
now holds, although that table is new: the error labels, an escaped named
credential, a literal `\u0074oken:`, a bare comment, a value alone and a named control stand in `search issues`, an api search
field and a field file, with two ordinary tracebacks beside them more narrowly, an exit in
the search and an exit plus a start as a field file, without the api search seat or a
check that the fake held their text, where
the other search commands, an api search endpoint or `--input`, a GraphQL search
variable and the rest of the api routes still answer through probes. A gist
edit, release notes, a secret or variable value, alias and extension positionals
and the editor stay probe-only beside those. The planner's step has tick-hub's
pin now, since deleting `python.planner.test` left the graph contract green and
the shared test derives its component steps from the graph itself. The contract
names the step, its command and the paths that select it — both editions'
sources and parser tables, the component runner and `conftest.py` — and a
tick-hub path doesn't buy it, so deleting the step turns the new test red. That
selection is also the qualifier the 157 needed: a gate that selects the planner
runs its 157 tests, and a path-selected gate that doesn't select it won't, which
is the right design rather than a gap. The historical loader's sentence gets
narrower in the same pass. Another tree isn't judged by that tree: the loader
allows any component of another tree to hold no tests, not only where that
tree's own Rust-only list allowed one, while today's component names and schema
still apply and the inventory still has to classify every test that tree
carried. The leniency only reaches planning, since running a commit needs it
checked out cleanly where its own loader refuses, so a bad manifest can get an
honest-looking plan from another tree but it can't ride that plan into a green
gate.

This is #3381 gh-identity, taking gh-paced 0.14.0 beside the planner 0.10.3.
Gh-paced's minor below 1.0 is plain because refusals moved both ways again: a
shaped atom behind a colon, a query's `+` and a nested comment's document refuse
where they travelled, while suffixed image tags, digit filename stems and
unhyphenated scheme families run where they refused, and the audit's pushback
record gained the scanner's cooldown beside those. The planner takes a patch
because its production behaviour didn't move apart from the version string and
the guide it embeds — the only test that touches it stands in the graph
contract, and the tool-versions check excludes documents and tests, so no bump
was forced — and a patch carries the corrected embedded guide rather than
leaving the new text under the old number. Dagrun 0.33.1 and wrkviz 0.9.1 stay
where they are, because nothing here touches their code, their embedded guides,
their tests or their changelogs, so there's no correction for either changelog
to carry and no bump for the rule to ask for. What stays is named in gh-paced's
guide, quickstart, embedded `--help`, gh-paced's changelog, the design doc and
the issue, the references and their kin included in each of those this time,
with the root changelog carrying a dense version and the planner's changelog its
own corrections rather than the whole list. The help isn't a byte-for-byte copy
of that list, and saying so matters more than the examples do: it names a trigram host without the chess king and black square beside it and without
punctuation among the hosts that don't read as one, lost signs and viramas without
phonetic combining marks, and a fragment's `+` without the `?` inside one.

The issue stays open, because full validate and the farm aren't claimed here. Verification
of the integrated tree was hermetic and fake-only, and its scope is worth stating exactly
rather than letting one clause cover the whole paragraph: the test counts and document
checks below were reran after the document and version edits, while the deschedule and
mutant evidence at the end was relied on from the tests slice's logs and wasn't reran on
the integrated tree. The runs used recorder fakes with
synthetic values, a clean environment, a fake HOME, no gh on `PATH`, no gh
configuration or credentials and no network, with Cargo locked and offline.
Gh-paced passed 275 library, 138 cli, 9 conformance, 11 gh-team and 33
replay tests, with no main or doc tests, reran whole after the help's table,
scrubber and timing sentences changed, the planner passed 71 library tests
plus 4 parser-table tests, wrkviz passed 48 library tests, and dagrun's
`sync::` filter passed 6 with 546 filtered out. Nine Python files passed 243
tests under a hostile ambient account, which still isn't the Python suite, the
planner component passed its 157 tests over 10 files through the component
runner, and the graph contract passed 135. Formatting across the workspace,
clippy with denied warnings across the four packages and all targets, and
strict mypy on five Python files — the planner's package, the graph contract,
the planner cli test, the component runner and validate — were clean. The
document checks were clean with eee9c19a7196, the commit this sits on, as
their base and the round standing as one staged worktree unit on that commit,
which is the shape it lands in: embedded guides, editions, documented
defaults, site, confidential and client names over 7,655 files, issue
numbers, tool versions, and issue parse against the pinned minibeads,
self-tests included where a check has one, beside validate's self-test and
the component runner's (521 component tests, 9 in the separate suite), and
rerunning the renderer refreshed 0 files. The name checks scanned no commit
message, since the round wasn't a commit yet, so they haven't judged the
landing message, and the standalone spot checks and the full standalone
subset didn't run this round. The credential probe gave 210 checks plus
corrected reruns, where the first mismatches were probe spellings rather than
code, the content probe gave 96, where its six first mismatches were the
probe's expectations — an api 64 asked for as 65, and a negative hex exponent
that runs — the wide probe gave 216 rows with no route split left in them, and
the pricing probe crossed the bracketed colon, astral spacing and the admin
parameters. Deschedule and mutant evidence was relied on from the tests
slice's logs rather than reran on the integrated tree: simulated deschedules
past every old window still passed five library and seven cli tests there,
disabling the rescan reddened the held-reader and stopped-reader tests, a
late scan wait ignoring the hook's bound reddened the held reader on the audit
alone, and deleting `python.planner.test` reddened the graph contract's pin;
the integrated cli and graph suites passing is what says the joins didn't break
those tests, which isn't the same as rerunning the mutants. Host load ran 132
to 140 on 316 threads through the release timings, about 38 to 58 through the
verify phase and about 35 to 55 through the final counts and documents, so
none of it is hot-host evidence, since even the timings stayed well under 75%
CPU, and the deschedule probes carry that argument instead. Full validate and
the farm haven't run, and nothing here claims them. Front-end acceptance stays inference:
whether GitHub would decode a `+` in a query, honour JSON5, wide bytes, a matrix
parameter, a colon assignment, an international or emoji protocol-relative host
or a non-breaking space as a word break isn't something a fake can confirm, and
the observations cover what the fake received, the exit, the cost, the timing
and the audit record.

Corrections from the CHANGES review of 0.14.0 sit in the paragraphs above rather than only
in a later round. Those paragraphs first gave the identity capture's ten seconds to one
interrupt rather than to nearly every paced test, didn't name the default lock, credential
and ordinary waits behind the chosen hours, said release files expire after ten minutes
although `FAKE_GH_LATE_GO` polls without a bound, compressed the counter's scope,
distributed a query's space and `+` and an atom's shaped, base64 and scheme-prose cases
over routes the tests only visit between them, and put astral spacing in wide text on
probes although the wide unit test ships, with only the cli route cross there. The charged
readers, pricing wording, shipped `a?` size, help qualifier and verification scope are
corrected where they stand beside those.

0.15.0 answers that review. A CHANGES review of 0.14.0 reran every exact case from that
round and watched them answer, then found a password's punctuation, an open query, base64
in brackets and a chunked value one character away, ordinary logs and invoices refused
beside them, and a chain of prose nouns hiding a square the counter was honest about — it
just wasn't charged. The decimal edge also depended on which crates the workspace build
brought with it.

A password colon under an authority marker says what the span is, whatever punctuation the
password holds. `?`, `#`, `/` and `\` inside it no longer stop the join, so the span takes
every following word up to the `@` or `%40` word, and to the end of the text when there's
no `@` at all; five plain words and seventeen invisible pieces answer the same way,
because no bound decides how long a marked password may be before the record keeps it. An
authority with no colon yet joins invisible spacing without a bound, while a dotted host,
a port closed by the end of its word, a path, query or fragment mark, sentence punctuation
or a list separator, and a bare `//TODO:` comment keep their records, and an undotted host
beside an address keeps its host. Bare, with no marker, a plain White_Space password still
stops at four plain words, which is the bound that remains.

A `://` doesn't end a query that's already open, and it only opens a fresh target where a
valid scheme stands in front of it. The nested link therefore stays in the outer query, in
an endpoint, a field and a header alike, while a list's second link still refuses for its
own query and a fragment keeps its `+`. A query or a lone fragment with no `=` scrubs too,
because the record asks the call's own readers about its spaced reading rather than
claiming every mark: `user?token+FAKE-…` and `user#token+FAKE-…` scrub clean where
`really?basic+checks` and `user#basic+checks` stand. A mark at the very end of a word with
no authority marker in it is the sentence's punctuation beside that, so `is v1.2? broken
please fix it` and `time 10:30? really please check` kept their sentences back, although a
shaped word right behind that spacing is still a query's continuation and a real target's
tail still goes whole.

GraphQL and the curl pair ask the shared spacing predicate now, the two readers that still
trimmed and split on their own. `token<U+200B>:` and `token<U+202A>:` answer in a document
the way a config line does, defaults and the spacing behind a `$` included. One helper
reads the curl pair for the call and the named scrubber both, so an empty password claims
the following word — `--proxy-user`, `-U` and `wget` included, a quoted flag or pair as
readily as the bare one — without taking the command's own next piece, a URL, a following
flag, a reference or a status word. A dash or an angle bracket in front of a shaped word
is furniture rather than a flag, which closes `x password<U+200B>-FAKE-…` while `x
password --help` stays prose.

Mixed-case base64 answers in the runs of its own alphabet the text actually has, so
brackets, parens, braces, quotes, tildes, operators and wide letters are boundaries by
construction rather than by list. A version tail, a distribution extra and a family tail
all answer in the case the text wrote them, since judging a lowercased copy is what let
`1.2-dXNlcjpw`, `1.2+dXNlcjpw-1ubuntu1` and `sha256-dXNlcjpw` travel as words. A version
head is bounded beside its tail too, at two to five parts and sixteen digits in all, with
one part allowed eight digits for a vendor build number, and a dated exemption asks a real
calendar and clock.

Nothing bounds how an atom's segments add up was the other half, and a budget across them
answers it. The count takes alphanumeric runs, so a colon, an equals sign, a bracket or a
`+` can't reset it, assignments and tags count their two sides together, and a name the
reader knows costs one share while the digits those names carry add up to fourteen at
most. A family beside a word carrying three or more unvouched digits doesn't fit at any
share, and the family test takes the same 64 bytes and the same budget as every other
path, scheme prose included. Chunking therefore doesn't launder a value any more, in a
dotted, `.json`, tag, comment, scheme-prose or program seat, while `node20-alpine319` and
`python312-slim1` keep room left over.

Ordinary shapes came back by validating what makes them that thing, rather than by
loosening the general shapes around them. A rotated log and a soname (`server.log.1`,
`nginx.access.log.1`, `libc.so.6`, `app.log.20240115`), a glued port flag (`-p8080:80`,
`-p8080:80/tcp`, `-p127.0.0.1:8080:80`), units behind at most six digits (`1000ms`,
`1024Mi`, `100Mbps`, `3000MHz`), a CVE with a calendar year, C++ packages, distribution
versions with their epochs and revisions, timestamped files that validate a real time, and
five pure digits where a name puts a number of its own (`invoice-12345.pdf`,
`myapp:12345`, `nmap -p1-65535`) all run. `ssh -oStrictHostKeyChecking=no` runs beside
them, with its value still meeting the shaped test, and the vocabulary holes are filled,
`elasticsearch8.11` and `timescaledb2.14` among them. A real header stays stricter than a
field all the same, so `Accept: token expired server.log.1` refuses there.

Six-digit build and invoice numbers still refuse, and so does a five-digit stem glued to a
word (`myapp:build-123456`, `test12345.py`), because letters and five digits are a short
secret's own shape. A chain of one- and two-digit numbers reads as a version or an address
and travels, and four single-digit segments fit the same share. A mixed `GHSA-…`
identifier refuses for the same reason a chunked value does, however canonical its prefix
is, where a shouting `GHSA-ABCD-1234-EFGH` runs through the plain shapes, and an unlisted
runtime or family name refuses too: those lists stay finite, and they stay incomplete. A
value written as four quantities or four releases with four digits each doesn't fit the
vouched share, and neither does an hour or a day in milliseconds, since seven digits
aren't ordinary for ending in `ms`. One four-digit stem in a filename is ordinary wherever
the filename puts it, rotated log and soname included, so `abcd1234.log.1` and
`server.log.1-synth1234` travel for the same reason `test1234.py` does; a second chunk, a
five-digit stem, or a chunk beside a canonical shape doesn't. Only a timestamped file
keeps 96 bytes, because a long Rails name is words around a stamp, a C++ tail counts its
segments, and `issuecomment-` is a fixed anchor whose number stops at sixteen digits.
`1.2-abcd1234` still runs, since a four-digit prerelease stem is a plain name.

Records have their own reaches, and they're worth naming exactly. A real target's query or
fragment still costs the rest of its own text, and so does a word with content behind its
mark — `what?x=1 and details` records `what` — where only a mark at the end of a word,
with ordinary words behind it, kept its sentence back. An invalid port is a claimed
password, so `https://e.com:abc and details` records `https://`, and six or more digits
aren't a port anyone writes, where five digits before a `?` stay the ambiguity a reader
can't resolve. Bare, with no marker, a plain White_Space password past four plain words
still keeps its value, and a bare `user:FAKE-…` standing alone in a search does too, the
way any bare token in free text does; an escaped named credential in free text stays in
the searched audit beside them, in its stringified spellings as readily as the bare one.
`curl -u user: please check the deployment today` refuses, because the following word is
the password unless it's the command's own next piece, and spacing answering as a space
does is the whole design. `cert` as an owner still takes
`quay.io/jetstack/cert-manager-controller:v1.14.2-amd64`, and `curl --ciphers
ECDHE-RSA-AES128-GCM-SHA256` still refuses where the cipher alone runs.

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

Every JSON entry point judges numbers from their digits, so a config, state file,
cooldown, rate-limit snapshot or audit line loads or refuses the same way in either build.
Numbers of at least `1e308` lose their distinction there, which no legitimate value in
those files needs, a known field still refuses them for standing outside its own range,
and ordinary floats can still move by an ulp, which no comparison in those files rests on.
Output order doesn't depend on the workspace either: status prints its classes in paced
order — read, search, write, git_credential, the order production already printed — and
every JSON document prints one key order, with the text and JSON outputs matching byte for
byte between the builds.

A chain of prose nouns isn't a square any more, and neither is a chain of pairs. `token`
is both a noun the strip takes off and the name every scheme caller asks about, so each
occurrence used to strip every noun behind it, several times per ask, and the named
scrubber had joined that square when it learned the call's span. One strip records where
its chain ended for every place it stood, by offset and end, as the anchor strip does; the
value behind the nouns shares one scheme answer; and one reading folds a pairs chain from
the end and records what the pairs from every pair-start said together. Nothing caps
either chain, so a shaped value or pair at the very end still belongs to its scheme, and
thousands of pairs cost no stack. In release, 16,000 `token` nouns took 18.9 s in a field
file, 19.7 s in a header and 3.3 s in a search query, and they take 0.06, 0.09 and 0.09 s
now, at host load about 33–42 on 316 threads; `token=token` repeated 16,000 times took
10.3 s in a field file and takes 0.06 s, at load about 35–36. Neither side is hot-host
evidence, and the exits didn't move in any row. The shipped tests replay fourteen noun
shapes and sixteen pairs shapes through the call's index and a scrubber-style second
index, both inside 32 units per byte, and each sharing mutant went red by orders of
magnitude rather than by a margin. The counter sees the index build, its queries, each
credential field's bounded prefix and the shared passes asked through the index, a
scheme's prose-noun strips and pairs among them; it doesn't see the scheme name search,
the spaced-name and value readers beyond those shared passes, a strip or a pairs reading
asked about a slice no index holds, the anchor reader's own cache, wide decoding, the
number walk's string cache, any scrubber pass, since each scrubber builds indexes of its
own that no test reads, or anything a whole call does around one line's index. The
line-index shapes that moved did so for that sharing: token fields at 44.86 units per byte
where they were 44.73, tight tokens at 47.33 where they were 47.19, and Digest pairs at
14.18 where they were 13.00.

The shipped seats are narrower than the probes, and they say so in their own comments.
Unit tests carry the scrubber for every authority spelling, with the authority `?` case at
all 543 spacing spellings in the sweep, the target reader, a field file and a header for
the open query, a field file and the scrubber for GraphQL and curl, and wide field-file
tables for base64, the segment bound and each canonical group beside its laundering
neighbours. The cli tests carry `repo clone` for every authority spelling and `search
issues` for the standalone, ordinary and priced records; every endpoint spelling, the
nested link also in a field file and a header, an inline field's own three cases, and
GraphQL through `api graphql` with its invisible-blank, bidi and variable spellings also
in a field file; and a field file for every atom shape they name, an inline field and a
searched audit for the bracketed base64, the chunked value and a distribution extra, a
header for those and the tilde and a huge version head, and a searched audit for the
twenty-segment spelling and the comment seats. Those wide tables don't claim those routes,
and the other 543-spelling positions — an authority slash, a curl pair, a fragment — stay
probe evidence, as a searched audit for every atom or endpoint case does. A shipped test
also can't turn another crate's features on from inside one package, so the combined
workspace run stands in the verification list by name rather than leaving the number
shapes to imply it. That isn't a closing list either, since the search seats, gist edit,
release notes and editor named around it rest on probes too.

Verification was hermetic and fake-only throughout: recorder fakes with synthetic values,
a clean environment, a fake HOME, no gh on `PATH`, no gh configuration or credentials and
no network, with Cargo locked and offline. On the integrated tree, gh-paced alone passed
283 library, 141 cli, 9 conformance, 11 gh-team and 33 replay tests, and the full combined
run — `cargo test -p gh-paced -p pr-landing-planner -p wrkviz`, not just the libraries —
passed those same counts plus the planner's 71 library and 4 parser-table tests and
wrkviz's 48, which is the run the number edge needs and the one that was red at the base.
Dagrun's `sync::` filter passed 6 with 546 filtered out, nine Python files passed 243
under a hostile ambient account, which still isn't the Python suite, the planner component passed its 157 over 10 files — a gate runs them where its selection
selects the planner, and a path-selected gate that doesn't won't — and the graph contract
passed 135. Formatting, clippy with
denied warnings across the four packages and all targets, strict mypy on five Python
files, and validate's and the component runner's self-tests were clean. The probes are the
other half of it and they aren't shipped tests: 5,430 spacing checks over 543 spellings
and ten positions with no misses, authority, query and reader probes at 149, 79 and 79
cases, 635 atom cases and 289 more for the audit's defects, and a 649-entry ordinary
corpus that read 585 ran and 64 refused in both builds, with five chunked scheme-prose
lines flipping to refusing and nothing flipping the wrong way. An independent audit found
five defects at the seams; four are fixed above, and the fifth is the escaped named
credential the guide already names as a price. It also put credential material and
ordinary shapes at the centre and end of noun and pairs chains in both orders, and no
cached strip or pairs summary excused or invented a refusal. The counts ran at about 36 to 64 on 316 threads, the graph contract pushing load to the
top of that range, where the slice timings ran nearer 32 to 50, so none of it is hot-host
evidence, and the deschedule and
mutant evidence for the redesigned timing windows still belongs to the previous round's
paragraph rather than to this one. The standalone spot checks didn't run this round, so nothing here claims them. The
document checks did, with 2e2e8053 as their base where a check takes one: the renderer
refreshed 0 files, and editions, documented defaults, site, confidential names, issue
numbers, issue parse, validate's self-test and rustfmt were clean, where client names was
red only on a test hostname that's now fixed and tool versions only because the slice
commits precede the bump. The name checks hadn't judged a landing message at writing time,
because the round wasn't one commit yet, and integration reruns the whole list against the
squashed commit, name checks included, rather than this paragraph claiming a rerun that
hasn't happened. Full validate and the farm haven't run, and front-end acceptance stays
inference: whether GitHub would decode a `+` in a nested query, honour
JSON5 or wide bytes, or take a port nobody writes isn't something a fake can confirm.

Corrections from the CHANGES review of 0.15.0 sit here rather than only in a later round,
because four sentences above weren't true when they were written. No bound decided how long
a marked password could be only where it stood alone: a finished link in front of one put
the password back into the refusal record for all 543 spacing spellings, the only misses in
4,887 checks, and a list's second link refused for its own query only where it was spelled
`scheme://`. A chain of pairs was still a square where the pairs were clean and stood in a
header — 27.3 s at 56 KB for a call that then ran — since fourteen noun shapes and sixteen
pairs shapes through two indexes a test builds itself say nothing about a caller that holds
no index. Text and JSON outputs didn't match byte for byte between the builds either,
because `parse_json` stopped at range and `-0`, a private-number map and float rounding
still let the workspace decide whether a snapshot or config loaded, and the combined run
couldn't prove a number shape no test contained. An ulp did rest on comparisons, eight bound
candidates flipping acceptance outright. Two prices were stale beside those: `curl --ciphers
ECDHE-RSA-AES128-GCM-SHA256` ran in every seat tried and refuses in a field only with a URL
behind it, and the cert-manager image refuses under any owner, so `cert` isn't what takes
it.

0.16.0 answers that review. A CHANGES review of 0.15.0 watched every exact case from that
round answer and found the joins beside them: the first authority marker won, a list's
second link had one spelling, clean pairs in a header were still quadratic, one build didn't
answer a file's numbers yet, and the canonical atom groups didn't meet each other, so
`libstdc++.so.6` and `access.log.2024-01-15` still refused. An independent audit of the
integrated tree then found four more defects at the seams — a bare password losing its claim
to a colon tail, a command glued to a separator, a known scheme inside an ordinary word, and
a dated access log refusing in a real sentence — and they're fixed below rather than named.
The farm stays held until a successor delta review says otherwise, and nobody in this round
ran a real gh.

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
slash behind the sign — so `//TODO: fix the deployment @mention today` keeps its sentence whole while a shaped word behind a mention or an email still claims the span, since the join looks through both rather than stopping at the first sign (a comment with a commit hash behind its mention refuses for the same reason), and plain spacing inside a username no longer drops the marker. A known scheme needs
a boundary in front of its name beside that, since the `file` in `profile:` and the `git` in
`digit:` aren't authorities. A bare password answers at every colon rather than the last
one, so `user:FAKE-…:xx @github.com/o/r` and a punctuation word between the password and its
`@` refuse with clean records where a time or a ratio stays digits in each segment it has.
Bare, with no marker, four plain words are still the bound that remains, a punctuation word
counting as one of them, so five plain words keep the value in a searched audit and a bare
shaped colon standing alone stays the price it was.

An open query isn't ended by a nested link, and a list's second link refuses for its own
query in every host spelling the target grammar reads. The query reader takes the same
openings the authority reading does, so it leaves a fragment at any fresh spelling —
`//b.com?x=Bearer+…`, `https:/`, `https:` and `custom:\\` behind a fragment alike, in a
field file, a header and an api endpoint — while it never leaves a query that's already
open. A comma or a semicolon opens the next list item behind a fragment however it's
spelled, so `custom:/b.com?x=Bearer+…`, `custom:b.com…`, `/b.com…` and a bare `b.com…`
refuse for their own queries too; one fragment with a pipe or an ampersand in it keeps its
`+` and travels with a clean record, since neither opens a list item. A `+` is a space
inside a query alone beside that, where a path, a matrix parameter, a fragment with a `?`
inside it, a header with no query in it and a field's own `q=Bearer+…` keep theirs, since
nothing form-decodes those. A query or a lone fragment with no `=` scrubs too, because the
record asks the call's own readers about its spaced reading rather than claiming every mark:
`user?token+FAKE-…` and `user#token+FAKE-…` scrub clean where `really?basic+checks` and
`user#basic+checks` stand. A mark at the very end of a word with no authority marker in it
is the sentence's punctuation beside that, so `is v1.2? broken please fix it` and `time
10:30? really please check` kept their sentences back, although a shaped word right behind
that spacing is still a query's continuation and a real target's tail still goes whole.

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
value doesn't shelter it any more: `dXNlcj/wYXNz` and its kin refuse in a comment, a field
and a header. Consecutive slashes and a slash beside a digit are ordinary base64 rather than
chunking, so `dXNlcj//pwYXNz`, `dXNlcjr///8=` and `YWJjZG/VmZ2hp/amts` refuse beside them.
That joined reading has an exact line all the same. Ordinary base64 answers where a digit, a
run of marks or canonical padding says it's the alphabet rather than a path, up to
twenty-four alphabet characters with capitals in two pieces; `HTTPServer/HTTPSClient` keeps
running on that line, while `v2/MySQLClient/OpenSSL` refuses beside a credential. A version
tail, a distribution extra and a family tail all answer in the case the text wrote them,
since judging a lowercased copy is what let `1.2-dXNlcjpw`, `1.2+dXNlcjpw-1ubuntu1` and
`sha256-dXNlcjpw` travel as words. A version head is bounded beside its tail too, at two to
five parts and sixteen digits in all, with one part allowed eight digits for a vendor build
number, and a dated exemption asks a real calendar and clock.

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
XML, override, scrubber and header answer stayed put. A closed comment, CDATA section or processing instruction goes whole for matching beside that, with its interior read where it stands, so a token inside an instruction refuses and scrubs and a close tag in a comment can't end the element around it; a bare shaped word in an instruction runs with the word in its record, since nothing beside it names it a credential. Two adversarial shapes still aren't
flat, and neither is the XML scan re-reading its text. Nested elements whose texts share a
start but each add a tail make the pairs fold walk the pairs once per distinct end — 172
units per byte at depth 100 through a field file, 621 at depth 400 — and many unclosed
tokens inside instructions behave similarly, at 89 and then 284. A correct fix would
redesign the pairs cache so a step's boundary doesn't carry its end with it, and that scope
is better named than capped.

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
against a bound of 96. What the counter still can't see is a reader that examines text
without charging an index or a scan at all, the scheme name search, the spaced-name and
value readers beyond their shared passes, the anchor reader's own cache, wide decoding, the
number walk's string cache, scrubber passes a test doesn't read, and anything a whole call
does around one line's index. No shipped test asserts a clock for these readers.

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
verification list by name. Containers and XML don't take one clean pair beside that — `<x token="Digest response=expired"/>` and a lone pair in JSON, GraphQL, an anchor or a plain `token:` line refuse where five repetitions run — which is an old strictness bargain rather than a join this round made, and clean pairs with an atom behind them in a query refuse where the same pairs and atom run in a header. That isn't a closing list either, since the search seats, gist
edit, release notes and editor named around it rest on probes too.

Verification was hermetic and fake-only throughout: recorder fakes with synthetic values, a
clean environment, a fake HOME, no gh on `PATH`, no gh configuration or credentials and no
network, with Cargo locked and offline. On the integrated tree, gh-paced alone passed 294
library, 142 cli, 9 conformance, 11 gh-team and 33 replay tests, and the full combined run —
`cargo test -p gh-paced -p pr-landing-planner -p wrkviz`, not just the libraries — passed
those same counts plus the planner's 71 library and 4 parser-table tests and wrkviz's 48,
which is the run the number shapes need and the one their shipped tests now stand in.
Dagrun's `sync::` filter passed 6 with 546 filtered out, nine Python files passed 243 under
a hostile ambient account, which still isn't the Python suite, the planner component passed
its 157 where a gate's selection selects the planner, and the graph contract passed 135.
Formatting, clippy with denied warnings across the four packages and all targets, strict
mypy on five Python files and validate's self-test were clean. The probes are the other half
of it and they aren't shipped tests: the audit ran about 9,500 recorder cases in its first pass and 9,600 in its second, with the empty-colon leak that pass found fixed and pinned,, roughly 520
timing rows and 532 number comparisons, with all 543 spacing spellings through eight
positions for 4,344 checks and no leaked record, while the lanes beside it probed 5,911 XML
neighbours before and after, the review's 312-case atom corpus with nothing flipping the
wrong way, and the review's own number probes with no differential at all, a raw-value build
included. The document checks ran with 0ea8073031fe as their base where a check takes one: the renderer refreshed 0 files, and editions, documented defaults, site, issue parse, issue numbers and both name checks were clean, with tool versions judged against the squashed commit rather than the slice commits that precede the bump. Load ran about 31 to 52 on 316 threads through the counts, so none of it is
hot-host evidence, the deschedule and mutant evidence for the redesigned timing windows
still belongs to an earlier round's paragraph, and the standalone spot checks, full validate
and the farm haven't run. What only a front end could confirm — a decoded `+` in a nested
query, JSON5, wide bytes, a port nobody writes — stays inference.

Corrections from the CHANGES review of 0.16.0 sit here rather than only in a later round,
because the sentences above weren't true when they were written. Every authority the text
actually has didn't answer, and a bare password didn't answer at every colon: the bare-item
guard listed the characters a username may hold, so `https://e.com/a,user+tag:FAKE-…` put
its password back into the refusal record, `~user` ran as a homepage with the value in a
searched audit, `user!x:…:xx`, `user:x:…:xx` and a bracketed plain name travelled the same
way, and every head outside `[A-Za-z0-9._-]` did it, `üser` and `user%x` included. A list's
second link didn't refuse for its own query in every spelling either, since spacing was the
gap: `https://a.com#frag b.com?x=Bearer+FAKE-…` refused in a field file and ran in a header
and as a homepage, a tab, a newline, `/b.com…` and `custom:b.com…` behind the space
included, because one value read through its spacing and a fragment only ended at a fresh
opening or a comma or semicolon. The timing scope was the larger overshoot. Two adversarial
XML shapes weren't the ones that still weren't flat, because the authority scan charged no
index and no scan and wasn't in the counter's list of what it can't see, which is exactly
why twenty-two production-reader shapes stayed green beside it: `a@b` repeated 100,000 times
took 25.595 s at 300 KB in a field file, `a%40b` took 56.703 s, a comma-joined mailing list
of 30,000 addresses took 13.398 s and a search paid 2.350 s at 90 KB on a call that ran, at
load about 33 to 37 on 316 threads, so it wasn't hot-host evidence. The two XML shapes
weren't reproducible from the description given here, either, so a reader couldn't check the
numbers this entry quotes for them. Three smaller sentences want their qualifiers beside
those. `dXNlcj/wYXNz` refused beside a credential rather than in a comment on its own, since
`# dXNlcj/wYXNz` and `a comment dXNlcj/wYXNz here` ran and kept the value in a searched
record. A valid port in a pipe or ampersand list and `https://e.com:8080,docs` refused as
claimed passwords where the comma list ran, `https://[v1.fe80::a+en1]/x` refused in every
seat without anybody naming it, and `libQt5Core.so.5` and `1.0-1~exp1` refused beside a
token where their neighbours ran. Strict mypy ran on five paths covering 21 source files,
where the paragraph above says five Python files; the check was clean either way. This
copy's verification paragraph also says gh-paced alone passed 294 library tests where the
run passed 295, and the changelog's copy of the same paragraph had it right. 0.17.0 changes
those readers and names the limits that stay.

0.17.0 answers that review. A CHANGES review of 0.16.0 watched the five blockers from the
round before settle in the shapes that named them — the numbers in particular came back
clean in every comparison — and found two defects the new scanner brought with it, a bare
list item whose username had one spelling and a token full of `@` signs that was quadratic,
beside a spaced bare second link that kept its query in a header and a homepage. Independent
audits of the fix then found the joins beside those fixes rather than the fixes themselves:
a finished link behind the item, plain items between the context and the password, a stray
quote, a zone with a password in it in a list and then in a real authority, a bare host and
an endpoint path that weren't spaced context, the item in front of its context, newlines,
the endpoint's own record, and two squares in the bare-item loop itself where the context
sat far away or didn't exist. They're fixed below rather than named. The farm stays held
until a successor delta review says otherwise, and nobody in this round ran a real gh.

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
`hello, host:buildhost030 is up` run, because prose punctuation isn't a link; `and/or
user:FAKE-…` and `Results, user:FAKE-…` travelling is the other half of that bargain. A
shaped word with no colon at all stands as a price of its own: `https://e.com/a,FAKE-…`, a
shaped path, a shaped host and `docs FAKE-…` travel and stay in a searched record, since a
commit sha in a path is the honest version of the same word, although shaped material behind
an instant's separator or in front of one is still the segment's and refuses the way a
single colon's segment always held it.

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
those lists stay finite and incomplete. Mixed-case base64 wants its qualifier in the same
breath: `dXNlcj/wYXNz` refuses beside a credential, in `token: expired # …`, a field and a
header alike, but `# dXNlcj/wYXNz` and `a comment dXNlcj/wYXNz here` run and keep the value
in a searched record, since a comment on its own names nothing and claiming it would refuse
ordinary paths in prose.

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

Verification ran hermetically in an empty environment with a fake HOME and a PATH that holds
no gh, and the counts below are the ones those runs printed. The combined Rust suite passed
gh-paced alone and beside its neighbours: 296 library tests, 142 cli tests, 9, 11 and 33 in
its other test binaries, and 71, 4 and 48 beside them, with dagrun's 6 focused
synchronization tests in the same run. The graph suite passed 135 tests, the planner's
Python suite 157, and the nine Python suites 243. Formatting passed, clippy passed with
warnings denied across the four packages' targets after three lints in this round's own code
were fixed rather than allowed, and strict mypy reported no issues in 21 source files across
five paths. The validate self-check and the document checks passed too — the renderer's
check, editions, documented defaults, the site, issue parsing, confidential and client
names, issue numbers and tool versions — after the client-name check caught a host name in
this round's own examples, which now use a neutral one. Host load ran about 27 to 38 on 316
threads while those suites ran, so none of it is hot-host evidence. Independent audits drove
the real release binary through recorder fakes beside the suites: 5,590 leak cases and a
208-case smoke, 4,252 new join cases in the re-audit, 2,383 ordinary cases, and a final
rerun of 10,050 cases, with the timing rows above taken the same way and the distant-context
shapes timed again after their fix at 15, 60 and 240 KB, where they came back linear. That
final rerun is why the remaining prices are stated as exactly as they are: one slash between
two words, a bare item in furniture, five plain words between a context and an item, a
shaped word with no colon, prose in a field file or a JSON body string, and a query
continuation in a field or `--input` line still travel, and this paragraph doesn't claim
otherwise. The farm stays held until a successor delta review of this tree, nobody ran a
real gh, and the full gate, farm and any landing wait for that review.

Corrections from the CHANGES review of 0.17.0 sit here rather than only in a later round,
because the sentences above weren't true when they were written. Java's bracketed zone
didn't run in any seat that can refuse, alone, behind a link, with a fraction or with an
offset, because the furniture trim took the closing bracket off before the branch written
for that spelling looked for one, the slash inside the zone cut the core in half beside it,
and no shipped test carried it. The instant reader brought two defects nobody could price:
it sliced a fixed 96-byte window with no boundary check, so an ordinary accented or emoji
line in a field file or an `--input` body panicked before any record was written, and it
judged everything behind each candidate before the candidate itself, so a 40 KB dotted token
took 31.741 s in a field file although the shaped question charges those suffixes whole and
a shipped shape against the 64-times bound would have caught it at once — that charged shape
was missing, which is the scope gap rather than an excuse. Percent-encoded context didn't
answer whole either. An encoded colon (`a%3Ab user:FAKE-…`, `%3A` alone) ran with the value
in records while an encoded slash refused, furniture in front of a host hid it where
furniture behind one didn't, `localhost` needed a port before it counted as the host it is,
a backslash-continued command in a field was one shell command the reader split anyway, and
small seat holes stood unnamed beside those: `=user:FAKE-…` in a header alone, `-b.com
user:FAKE-…` in a clone and a gist, `https://e.com/a : FAKE-…` keeping the value in refusal
records, and `user@FAKE-…` in a list running with clean records. One slash between two words
was named only in the verification paragraph, with `and/or` as its example, where a guide
and help reader couldn't find `o/r` at all. The evidence had a gap of the same kind. The
logged combined and alone runs predated the final edits, one library log showed 295 passed
with an over-refusal the author reverted before committing, and the client-name failure
named examples that weren't in the tree any more, so the commit's counts weren't all
exact-tree evidence when they were written; the reviewer closed part of it by rerunning the
exact tree's library suite at 296 and its CLI suite at 142 in release, the focused tests
beside them, while the neighbours, formatting, clippy and document checks remained the
author's pre-revert logs. 0.18.0 changes those readers, names the standing over-refusals an
ordinary audit confirmed, and logs one run of the tree it actually commits.

0.18.0 answers that review, and the audits beside it found as much as the review did. A
CHANGES review of 0.17.0 kept the four-word line and settled the blockers before it, but the
new instant reader panicked on ordinary accented text and took half a minute over a 40 KB
dotted token, an encoded colon still leaked, and Java's bracketed zone refused everywhere
the documents said it ran. Independent audits of the fix then found two clean squares it
didn't cover, a pin behind an item shielding it in the record, escapes that counted as
context but not inside the item, and a set of standing over-refusals nobody had named. The
fixes and the joins beside them are below rather than priced where they could be closed, and
what stays stays in words. The farm stays held until a successor delta review says
otherwise, and nobody in this round ran a real gh.

An accented line isn't a panic, a dotted suffix isn't a hang, and Java's bracketed zone runs
where these documents say it does. The instant reader extends its 96-byte window to the end
of a character that starts inside it, the way the 1,024-byte bound already reads one, so `x:
üü…` in a field file or an `--input` body stops taking the pacer down before it writes any
record; the other fixed-byte slices in the crate were audited beside it and were already
guarded by an ASCII prefix, a digit or ASCII check, a byte slice, `get`, or a boundary walk
of their own, so that window was the only reachable one. The same reader judges a candidate
before anything behind it and answers the shaped question about a suffix once per trimmed
range, since hundreds of candidates nobody had judged each re-read the same long suffix, and
a valid clock in front of a run of parens would have kept much of the constant through the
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
percent's ordinary work (`100%`, `50%off`, `%TOKEN%`) and a regex's `\d` stay prose. A word
also answers for the pieces its furniture and list marks cut it into and for a host behind a
colon in one of them, so `(b.com)`, `[b.com]`, `"b.com"`, `<b.com>`, `**[::1]**` and
`[link](example.com)` refuse the way `b.com)` already did, where `(docs)`, `[1]` and `(o/r)`
cut into pieces that are still prose. `localhost` is the one single label that's a bare
host, in any case and with a trailing dot, a port or a path behind it, because no reader
tells `myhost` from a plain word without refusing prose. Non-percent escapes don't stop at
context either. One decoded reading answers wherever percent did, so a colon or a sign
inside the item — `user\u003aFAKE-…`, `user\x3a…`, `user&#58;…`, `user&colon;…`, a fullwidth
colon or sign, `token\u003d…` — refuses or scrubs the way `token%3D…` always did, nested
however the families mix. Only structure decodes in it, so a letter stays in its escape and
a literal `\u0074oken:` and a raw fullwidth key keep their prices, while ordinary entities
in a field's prose meet the same readers the punctuation would have met, which is what keeps
a docs sentence with `&amp;`, `&mdash;`, `&#39;` and `%20` running. Compatibility marks
answer for the punctuation they spell whole, so a fullwidth `＆` isn't a list somebody has to
remember beside `，` and `；`.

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

An ordinary audit also confirmed standing over-refusals this round didn't fix, and they're
named here rather than left for a reviewer to rediscover. The exact keys `assignees` and
`client_payload` refuse with any value in `--input`, stdin and a field file, as fields and
even fenced in a body, so `{"assignees": ["alice"]}` and a real dispatch payload don't go
through, where singular `assignee`, `inputs[version]`, `reviewers` and `issue create
--assignee alice` run. Two ISO timestamps in an api query
(`repos/o/r/commits?since=2024-01-01T10:30:00Z&until=2024-12-31T23:59:59Z`) refuse plain and
percent-encoded, where either bound alone runs. Digest-pinned images refuse in Kubernetes
and compose YAML fenced or not (`image: ghcr.io/o/r@sha256:…`, `ubuntu@sha256:…`, `The
digest sha256:… matches.`, `- uses: docker://alpine:3.19`), every `Access-Control-Allow-*`
header refuses by name, `Access-Control-Allow-Origin: *` included, and a raw TOML inline
table refuses as a file (`x = { a = 1, b = 2 }` and a real `Cargo.toml` alike) although the
same text fenced or in a sentence runs. Curl placeholders and env examples (`Bearer
<YOUR-TOKEN>`, `YOUR_TOKEN_HERE`, `-u user:xxxxxxxx`, `-u ${USER}:${TOKEN}`) refuse where
`Bearer $TOKEN` and `<redacted>` run, and ordinary URLs standing alone refuse with them,
`https://en.wikipedia.org/wiki/Special:Search?search=hello%20world` as a homepage and in a
field among them, where the same link in a sentence runs, which doesn't help a homepage.
None of these is this round's doing — base and successor answer identically where the audit
compared them — and no sentence in this round claims any of them fixed. A search always runs
and passes its query intact to gh beside them, but its record scrubs ordinary text: email
local parts, whole query strings, `assignees alice` and long arguments truncated, where
ordinary search syntax stays intact.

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
continuation lists are linear, at loads well under the host's 316 threads and with no
hot-host claim. The charged table grew with each shape rather than after it: the dotted
suffix, clock and paren shapes, clock, IPv6, fraction, bang and datetime chains with a comma
in front, behind and escaped, spaced and escaped sign runs, the api seat itself, and dense
colons and signs in embedded, header and record readings, all against 64 times the length.
Its scope still has an edge worth stating. An escaped-comma clock chain in a field file
timed linear in the audits and isn't a shape in the 64-times table, and api keeps a linear
constant of its own — about 1.2 s at 40 KB on an IPv6-zone list and roughly 1 to 2.5 s at 80
KB on ordinary dense shapes — because the guard's endpoint and the classifier's winning
endpoint can differ, so no single duplicate scan was safe to drop and the endpoint still
meets more than one reading by design. Three scans that were genuinely the same question are
gone beside that, which is why the api rows roughly halved. The two adversarial XML shapes
above are unchanged in a field file, 3.620 s and 1.264 s at n=1600 with the same exits and
intermediate sizes confirming the square, and the api seat makes the first one much worse:
23.076 s at 56 KB, already 1.475 s at 14 KB, on a call that runs, with the second at 2.526 s
there. Those were the only ratios above five in the final timing run, and they're named
rather than capped for the reason the XML paragraph gives.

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

Verification ran hermetically in an empty environment with a fake HOME and a PATH that holds
no gh, and this time the logged run is the tree that got committed rather than one a few
edits behind it, since the same script ran again after the commit and printed the same
counts. The combined Rust suite passed gh-paced beside its neighbours: 303 library tests,
145 cli tests, 9, 11 and 33 in its other test binaries, and 71, 4 and 48 beside them, with
dagrun's 6 focused synchronization tests in the same run. The graph suite passed 135 tests,
the planner's Python suite 157, and the nine Python suites 243. Formatting passed, clippy
passed with warnings denied across the four packages' targets, and strict mypy reported no
issues in 21 source files across five paths. The validate self-check and the document checks
passed too — the renderer's check, editions, documented defaults, the site, issue parsing,
confidential and client names, issue numbers and tool versions, the last of those once the
round stood as one commit with its bump. Host load ran about 31 to 47 on 316 threads while
those suites ran, so none of it is hot-host evidence. Independent audits drove the real
release binary through recorder fakes beside the suites, in two waves, because the first
wave's fixes had joins of their own: 26,461 leak and join cases, 3,311 ordinary cases run
against the base as well, about 5,700 timing rows and 108,180 non-ASCII cases in the first
wave, and then a final rerun of the 10,050-case sweep and the review's 1,172 probes beside
every earlier batch and 1,820 targeted cases for the second wave's joins. That final rerun
left the sweep identical to the merged binary before it in all 10,050 cases, took the
targeted credential leaks from 36 to none, and found no panic anywhere, which is why the
remaining prices above are stated as exactly as they are — five plain words, one slash, a
named assignment's record, lookalike colons, the standing over-refusals, the two XML shapes
and an api seat that reads its endpoint several times all still cost what the paragraphs say
they cost. The farm stays held until a successor delta review of this tree, nobody ran a
real gh, and the full gate, farm and any landing wait for that review.

Corrections from the CHANGES review of 0.18.0 sit here rather than only in a later round,
because two claims above weren't true when they were written and two scopes weren't stated
at the size the code had. An escape wasn't context in any spelling once the colon was
escaped too: the spaced reader read the spelling, one decoded reading answered for a colon
inside the item, and the record merged the raw join with the decoded one, but the halves
never met, so `a%3Ab %3A FAKE-…` ran with the value in records and `a%2Fb %3A FAKE-…` ran in
every seat the reviewer tried although `b.com %3A FAKE-…` refused. Spaced and glued empty
colons therefore didn't claim in either order, their refusal records weren't clean for those
spellings, and fullwidth and small forms didn't refuse clean either, since `a：b user:FAKE-…`
ran everywhere with the value in target records while the documents said compatibility marks
answer for the punctuation they spell whole; no shipped test crossed an escape context
against a colon spelling, and the 10,050-case sweep didn't find what the reviewer's crosses
did, which is the scope gap rather than an excuse. Naming the over-refusals also did less
work than the paragraph implied. They were standing against the tip before it, but the
identity guard doesn't exist at the stack's base, so landing the stack is what would have
taken assigning an issue, dispatching a workflow with a payload and bounding a commits query
at both ends away from gh-paced users, and the documents could price a labelled sha beside a
link without pricing exact GitHub keys and two valid timestamps in their documented places.
The flag-inventory sentence had fallen behind its own round beside those: a target command's
parser already answered for the flag values it consumed, so `pr create --head token=FAKE-…`
and its kin were the scope, not a reading nobody had widened, and a regex's `\d` didn't stay
prose standing alone, since `\d user:FAKE-…` refuses outside prose and only `x\d` ran.
0.19.0 joins the readings, runs the core calls, and states the remaining over-refusals at
the seats a probe confirmed, with the ship-anyway call left where it belongs.

0.19.0 answers that review, and it's smaller than the last few because the review drew the
line where it belongs. A CHANGES review of 0.18.0 settled the panic, the dotted suffix, the
clock and sign squares, Java's zone, furniture, pins and target flag values, and none of
those reopened. What stayed was an escape on both sides of an unnamed colon leaking with the
value in the record, and the core GitHub calls among the over-refusals this stack had only
named, which naming couldn't carry because the stack introduces the identity guard itself.
One joint reading now holds the decoded structure and what each raw word was, assigning an
issue and dispatching a workflow with a payload run again, a commits query can be bounded at
both ends, and two document sentences state their real scope. The farm stays hard-held until
a successor delta review says otherwise, and nobody in this round ran a real gh.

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

Verification ran hermetically in one pass with a fake HOME and a PATH that holds no gh,
Cargo locked and offline, and the logged run is the committed tree's own, since the same
script ran again after the commit. The combined Rust suite passed 305 library and 146 cli
tests for gh-paced beside its neighbours and dagrun's focused synchronization tests, the
graph suite 135, the planner's Python suite 157, and the nine Python suites 243; formatting,
clippy with warnings denied, strict mypy, the validate self-check and the document checks,
tool versions included, all passed. The shipped cross and the charged chains stand in those
suites rather than in a probe beside them, and a probe of every seat confirmed where the
remaining over-refusals actually refuse before the documents stated it. Load ran about 28 to 48 on 316 threads, so none of that is hot-host evidence. The farm stays hard-held until a
successor delta review of this tree, nobody ran a real gh, and full validate, the gate and
any landing wait for that review.

Corrections from the CHANGES review of 0.19.0 sit here rather than only in a later round,
because the round's own loop brought a clean square with it and two sentences above
overstated their seats. The joint reading, the core calls and the residual pricing all held
— the reviewer couldn't leak the joint reading or find an endpoint special case in the core
calls, and the ship-anyway call stays with the owner or the lead — but a labelled instant
validating in the full text meant asking whether the prefix in front of every plain key was
shaped, and the loop asked it from the item's head at every sign. One unseparated tail
behind a bracketed zone therefore cost a minute past 51 KB in a header, where the charged
chain this round shipped joins its instants with `&`, so every item in it stays short and
the shape never showed. The placeholder sentence claimed more than the probe had, too:
`Bearer <YOUR-TOKEN>` refuses where api data stands, while bare `YOUR_TOKEN_HERE`, `-u
user:xxxxxxxx` and `-u ${USER}:${TOKEN}` run in the api seats and refuse once a name or a
curl line puts them in context. The Wikipedia link in a sentence runs in a field, but a
sentence still refuses in an `--input` body and a header. 0.19.1 takes the square out,
charges the shape that found it, and states both sentences at the seats they describe.

0.19.1 answers that review, and the review drew it as one small round. Both blockers from
the round before it were genuinely closed, and nobody needs the joint reading, the core
calls or the residual pricing reopened; what stayed was the quadratic the labelled-instant
loop brought with it, which kept the farm hard-held on its own, beside two document
sentences that overstated their seats. It's a patch because no refusal moves in either
direction — the same calls run, the same material refuses, and a differential holds the
faster prefix reading to the predicate it replaces. The farm stays hard-held until a
successor delta review says otherwise, and nobody in this round ran a real gh.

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

The shipped seats carry the shape rather than a probe of it. The charged table that held the
separated datetime chain now holds the zone and UUID tails beside it — query, path, fragment
and backslash spellings, the separated control, a real instant and shaped material at the
end, signs no boundary separates, shaped keys, and valid instants joined the unseparated way
— through an embedded reading, a header, an input and the record, with each seat's answer
asserted beside its work, since a fast wrong answer wouldn't be one. A second test is the
differential the reading needs and a long item whose every sign asks, because a colonless
production tail now turns away at the shared colon search and shouldn't be the only evidence
the prefix question itself costs its length. The cli test takes the tail on the routes the
review timed and states the corrected seats as calls: bare placeholders running in an input,
a field file, an inline field and a JSON string where a name or a curl line refuses them,
and the Wikipedia sentence running in the field seats where the input, the header and the
homepage refuse.

Verification ran hermetically in one pass with a fake HOME and a PATH that holds no gh,
Cargo locked and offline, and the logged run is the committed tree's own, since the same
script ran again after the commit. The combined Rust suite passed 306 library and 147 cli
tests for gh-paced beside its neighbours and dagrun's focused synchronization tests, the
graph suite 135, the planner's Python suite 157, and the nine Python suites 243; formatting,
clippy with warnings denied, strict mypy, the validate self-check and the document checks,
tool versions included, all passed. Load stayed well under the host's 316 threads, so none
of that is hot-host evidence. The farm stays hard-held until a successor delta review of
this tree, nobody ran a real gh, and full validate, the gate and any landing wait for that
review.

Corrections from the CHANGES review of 0.19.1 sit here rather than only in a later round,
because the shared colon search brought the accented panic back and the pin loop directly
below the signs still made an unseparated tail a square. The labelled-instant square itself
was genuinely gone — the reviewer's own differential against the old loop couldn't move an
answer on 23,758 spans, and the placeholder and Wikipedia seats were exact — but no exotic
text was needed for the panic: an ordinary query ending in `café` took the pacer down at 101
in a header, an input and a search once a plain key stood the right distance in front of it,
for two-, three- and four-byte letters behind a bracketed zone or a labelled UUID and after
a valid instant alike, where a field file ran the same text. The search sliced the text at
byte 96 of its window with no boundary check, which is exactly the cut the instant reader
already knew about, and the documents calling that window the only reachable fixed-byte
slice weren't true any more. The pins were the same shape as the blocker the round answered,
a few lines below it: each pin in `?o/r@3cda9943ff3f` repeated behind a zone is valid and
the call runs, but the loop asked whether the whole remaining segment was shaped before it
explained each one, so the review timed 12.2 s at 109 KB and charged 1,603 times the item's
length at 54 KB, against four times for the `&` control. That loop wasn't introduced by
0.19.1, but the round's documents claimed the general thing about unseparated tails and its
charged table didn't carry a pin tail, so the claim needed the pin question to share what it
learns. 0.19.2 searches the bytes for its colon, shares the pin and class questions the way
the signs already share theirs, and charges the tails that found it.

0.19.2 answers that review, and it's one small round in the same function again. The shared
prefix reading, the document seats and everything from the rounds before don't need
reopening; what stayed was a panic on ordinary accented text and a pin tail the general
claim hadn't earned. It's a patch because no refusal that answered moves in either
direction, and saying that plainly needs the other half beside it: a call that panicked at
101 now gets the answer it should have had, so the café query runs and a long plain run
refuses for its length the way it always did where a name stands. The farm stays hard-held
until a successor delta review says otherwise, and nobody in this round ran a real gh.

An ordinary query ending in `café` isn't a panic, and a pin or class tail behind a zone
costs its length. The colon search reads the bytes now rather than slicing the text, since a
colon can't stand inside a multibyte character, which keeps the shared search and its
charging as they were and leaves the instant window — the one that extends to the end of a
character starting inside it — as the only fixed-byte text slice a character can stand
astride. The pin loop answers from the item rather than from the segment in front of each
pin: the atoms a mark finished and the joined-base64 windows build once with their suffix
answers beside them, only the atom a cut clips meets the predicate itself, and the one
window a cut can invent starts at the cut and stands whole in a bounded stretch. A character
class needed the same treatment beside the pins, which a class tail that runs doesn't show,
because the first class there explains the rest of the expression and the loop stops; shaped
classes with shaped material or valid pins behind them each re-read everything outside their
brackets. The first included character behind every position answers from a list built once,
so an outside costs the characters it holds rather than the item behind the class, and a
shaped outside leaves its last shaped atom — or a joined window where no atom was shaped —
for the classes behind it, since a character in one class's outside stands in every later
one too until the loop passes it. What can change is only what stands in front of that
witness, where a later class sits inside brackets an earlier one skipped, so a mark the loop
hasn't passed settles most classes outright, the atom's suffix index answers a cut into the
atom itself, and a witness the loop passed sends the query back to a scan of its own
outside. Material behind pins or classes still refuses with a clean record, and nothing caps
the tail.

The shipped seats carry the shapes rather than a probe of them. The charged table that held
the query tail now holds the pin tail beside it — the separated control, a labelled pin at
every sign, signs behind the pins, a labelled UUID in front, and shaped material at the end
— with shaped classes, classes and pins together, bracketed classes and pins, and shaped
material behind classes in the same table, through an embedded reading, a header, an input
and the record, with each seat's answer asserted beside its work. A differential asks the
predicate itself at every position of hundreds of generated items, pins and classes beside
stray and nested brackets, joined windows a cut clips or invents, wide letters, percent
escapes and long atoms the loop cuts into included, and it asks the class outside in growing
order against the naive depth walk, because the witness that reading keeps is exactly the
state a fresh reading per query wouldn't test. Wide letters stand astride the colon window
itself rather than only at the joined cut: two-, three- and four-byte letters with the limit
one byte inside the letter, behind a bracketed zone, a labelled UUID and a valid instant,
since the search persists across items and a fix that only repaired the first search in a
text wouldn't pass the last of those. The cli test takes the café query and those letters on
a header, an input and a search with a field file as the control, and then the tails the
review timed, with shaped material behind pins and classes refusing clean in the header and
the input and staying out of the searched record.

Verification ran hermetically in one pass with a fake HOME and a PATH that holds no gh,
Cargo locked and offline, and the logged run is the committed tree's own, since the same
script ran again after the commit. The combined Rust suite passed 308 library and 148 cli
tests for gh-paced beside its neighbours and dagrun's focused synchronization tests, the
graph suite 135, the planner's Python suite 157, and the nine Python suites 243; formatting,
clippy with warnings denied, strict mypy, the validate self-check and the document checks,
tool versions included, all passed. Load stayed well under the host's 316 threads, so none
of that is hot-host evidence. The farm stays hard-held until a successor delta review of
this tree, nobody ran a real gh, and full validate, the gate and any landing wait for that
review.

Corrections from the CHANGES review of 0.19.2 sit here rather than only in a later round,
because the character-class witness beside the pin fix wasn't safe to ship. The café panic
and the pin tail were both genuinely fixed — the reviewer's own differentials couldn't move
either reading, and the original pin tail ran flat beside its separated control — but the
witness refused a call the previous tree ran and it still cost the square in front of an
ordinary plain tail. It kept the last shaped atom a scan found and, where a mark stood in
the new prefix, it never looked at the characters behind that mark, so `?e]lasticsearch8.11`
behind a zone refused in a header and an input where the predicate runs it; every
runtime-name template the review tried moved the same way, which means the sentence above
calling 0.19.2 a patch because no refusal that answered moves wasn't true of that tree.
Bracketed class-and-pin blocks in front of a long plain `?a=1` tail also ran as a clean
square, 10.5 s at 58.4 KB and 444 times the length charged, because each scan kept its own
block's pin and passing that pin rescanned the common tail, and joined material behind the
tail didn't save it. A percent escape anywhere in a long atom took that atom out of its
suffix index beside that, in the part the loop already passed included. The document
sentence about fixed-byte slices overstated its case too, since a target's bound and a
bounded joined stretch also start from a fixed byte before they extend; no unguarded one
remains is the claim the code supports. 0.19.3 replaces the witness with what the brackets
actually share, and the farm stayed hard-held through both trees.

0.19.3 answers that review, and it's one round in the class outside alone. The colon search,
the pin index and everything from the rounds before don't need reopening; what stayed was a
witness that kept too little of a scan to settle either a plain name a bracket split or a
common tail behind many blocks. It's a patch because the only answers that move are the ones
that witness itself moved: the split name runs again the way it ran before the witness, and
nothing that answered before it changes in either direction, which a differential against
the naive depth walk is there to say. The farm stays hard-held until a successor delta
review says otherwise, and nobody in this round ran a real gh.

A character class's outside is what its brackets say it is now, rather than what an earlier
scan happened to keep. A character stands in the outside starting at a position exactly
where its innermost opener stands in front of that position, so an outside is the direct
characters of the block the position sits in, from there to the block's end, followed by one
fixed tail for that block — its parent's direct characters behind the block, then the
parent's own tail. Each block keeps its direct text indexed once and its tail as a summary
it shares with every class inside it, however many blocks stand in front of the same tail
and whether that tail is plain, joined or shaped, and no state travels from one class to the
next. A summary answers for a string nobody builds, so atoms and outsides both carry one
that concatenates in bounded work: an atom summary holds what the long-atom predicate reads,
the assignment keys and final value, the last colon's name and tag, the segment budget's
runs, the bracket chain a plain name needs and the trimmed core included, while a short core
still meets the predicate itself and its own helpers decide every bounded piece. Percent
escapes are part of that summary rather than a reason to leave it, since a direct atom's
suffixes decode together round by round and an escape one piece leaves unfinished settles
against a bounded stretch behind the join, with the tail's own suffixes answering for the
rest. Joined-base64 windows are bounded beside that, so a summary keeps which of its windows
stand far enough from either end to survive a concatenation and re-reads only the stretch
around a join, where a window can appear, move or stop being one. Suffix and tail summaries
chain as deep as the text or the brackets, so dropping one doesn't recurse along that chain
either. Material behind pins or classes still refuses with a clean record, and nothing caps
the tail.

The shipped seats carry the shapes the review found missing rather than a probe of them. The
charged table now holds bracketed class-and-pin blocks in front of a long plain tail beside
the shaped-end control it already carried, with joined material behind that tail and nested
blocks sharing theirs the same way, and classes cutting into a long atom whose escape stands
in the part already passed, at the end, and repeated through it, an escape one block leaves
unfinished in front of a common long tail included, through an embedded reading, a header,
an input and the record. The differential puts a plain name a bracket split in two by name,
since random pieces almost never put its completion behind a mark inside skipped brackets: a
long runtime name, a short one and one carrying a digit itself answer at every cut and
behind every mark a query, path, fragment or backslash writes, at every position and in both
query orders, because an answer shouldn't depend on which class asked first. Atom summaries
meet the predicate at every split of their atoms beside that, assignments, ports, bracketed
keys an escape spelled and escapes a join leaves unfinished included, since a summary that
only answers whole atoms hasn't been asked what a join does to any of them. The cli test
takes the split name on a header, an input and a search, then the plain tail behind many
blocks running on those routes, with joined or shaped material behind that same tail
refusing clean and classes in a long escaped atom answering the same way.

Verification ran hermetically in one pass with a fake HOME and a PATH that holds no gh,
Cargo locked and offline, and the logged run is the committed tree's own, since the same
script ran again after the commit. The combined Rust suite passed 308 library and 149 cli
tests for gh-paced beside its neighbours and dagrun's six synchronization tests, the graph
suite 135, the planner's Python suite 157, and the nine Python suites 243; formatting,
clippy with warnings denied, strict mypy, the validate self-check and the document checks,
tool versions included, all passed. Load stayed well under the host's 316 threads, so none
of that is hot-host evidence. The farm stays hard-held until a successor delta review of
this tree, nobody ran a real gh, and full validate, the gate and any landing wait for that
review.

Corrections from the CHANGES review of 0.19.3 sit here rather than only in a later round,
because the unfinished-escape join beside the block tails wasn't bounded. The block model
itself was exact — the reviewer couldn't move an answer across 1.90 million outside
positions, every listed name split at every cut, 587k atom splits and 4.27 million joined
concatenations, and the plain, joined, nested and percent tails were flat — but the join
panicked where a wide letter stood astride its fixed 1,024-byte stretch, at 101 in a header,
an input and a search for two-, three- and four-byte letters alike, so the corrected
sentence saying no unguarded fixed-byte slice remained had a counterexample in the new code
itself. Many classes in front of a long unfinished atom also cost a clean square: 8.92 s at
13.8 KB in a header with a `25` chain behind the join and 34.6 s internally at 27.4 KB,
because every query re-joined the shared last atom with the tail, materialised the whole
front atom again, and re-decoded that front once per character the chain added behind the
join. Classes cutting into the atom paid it too, and nesting past the round bound
materialised the atom for every class in front of it in the embedded seat. The shipped
unfinished shape had a small front, which is why it stayed flat. One latent answer sat in
the same state, which this round's own differential found rather than the review: a front
leaving escapes unfinished at several rounds at once read as permanently invalid, so an atom
summary shaped `elasticsearch8.1%25%|331` where the predicate decodes a plain name. 0.19.4
keeps the decoded prefix and the pending escapes in the summary, and the farm stayed
hard-held through both trees.

0.19.4 answers that review, and it's one round in the unfinished-escape join alone. The
block tails, the summaries, the colon search, the pin index and everything from the rounds
before don't need reopening. It's a patch because the answers move only where the join
panicked or didn't answer like the predicate — a call that took the pacer down at 101 now
gets its answer, and escapes unfinished at several rounds decode the way the predicate
decodes them — while the square itself changes no answer at all. The farm stays hard-held
until a successor delta review says otherwise, and nobody in this round ran a real gh.

An atom's summary now carries what its percent escapes actually leave behind, read with the
right end open. Each decoding round can leave at most one trailing escape unfinished, so an
atom is its decoded prefix in front of at most one pending escape per round, and that's the
whole state a join needs however long the front is. The front's summary settles once and
stays on it, so each suffix a class cuts into already knows its decoded prefix; at a join,
the pending escape of each round stands in front of a bounded handful of characters, and
decoding that handful pulls only the characters an escape really consumes from the piece
behind it. The piece behind the join answers for those characters round by round and keeps
the answers, since every block in front of a common tail asks that tail the same questions,
and no fixed byte count appears anywhere in that walk — offsets are where characters
actually stand, however wide they are, which removes the wide-letter panic rather than
guarding the stretch that caused it. A `%` one round produces stays in the handful for the
next, so a `25` chain costs its rounds instead of its square, and an escape the material
behind it can't finish stays pending at its own round in front of whatever that material
leaves pending itself. Nesting past the round bound answers as written from the summary in
every seat, long plain runs don't get copied through every round of a deep cluster beside
them, and a direct atom's suffixes answer from its leaf index wherever a boundary cut into
it. Material behind pins or classes still refuses with a clean record, and nothing caps the
tail.

The shipped seats carry the shapes the review found missing rather than a probe of them. The
charged table now holds many classes in one block in front of a long unfinished atom with a
`25` chain behind the join and in the plainer `%25]41` spelling beside it, classes cutting
into that atom in both spellings, since a different front each means caching one shared join
wouldn't settle them, nesting past the round bound behind the join and inside the atom
itself through the embedded reading as readily as a header, an input and the record, and a
wide letter where the fixed stretch used to cut. The differential adds escapes left
unfinished at several rounds at once — the plain name the old state shaped included — a
cluster whose hex characters are themselves escaped, nesting at and past the bound, and wide
letters around a join, each at every split against the predicate. The cli test takes the
many classes, the cutting classes and the wide letter on a header, an input and a search,
where the wide letter used to answer 101 on all three.

Verification ran hermetically in one pass with a fake HOME and a PATH that holds no gh,
Cargo locked and offline, and the logged run is the committed tree's own, since the same
script ran again after the commit. The combined Rust suite passed 308 library and 149 cli
tests for gh-paced beside its neighbours and dagrun's six synchronization tests, the graph
suite 135, the planner's Python suite 157, and the nine Python suites 243; formatting,
clippy with warnings denied, strict mypy, the validate self-check and the document checks,
tool versions included, all passed. Load stayed well under the host's 316 threads, so none
of that is hot-host evidence. The farm stays hard-held until a successor delta review of
this tree, nobody ran a real gh, and full validate, the gate and any landing wait for that
review.

The issue stays open, because full validate and the farm aren't claimed here.

## Terms

- **Configured identity**: an account named outright, with the GitHub host its
  login is stored for. The active gh login isn't one, and neither is an ambient
  token.
- **Local proof**: gh-paced reads that login's stored token from gh's
  credential store with `--no-refresh`, before admission, and refuses when
  there isn't one. It proves which credential gh gets, not that GitHub accepts
  it.
- **Other host family**: the table answers for the normalized configured
  host, so a trailing dot and a default `:443` are already gone. Any host
  still carrying a port reads `GH_ENTERPRISE_TOKEN` first, then `github.com`,
  any `*.github.com`, `github.localhost`, any `*.github.localhost` and any
  `*.ghe.com` read `GH_TOKEN`, and everything else is Enterprise again. A
  paced child gets the real token in one and a fake placeholder in the other.
- **Declared wrapper**: a shell script carrying the exact marker line
  `# gh-paced-wrapper/v1` and an exec line that hands gh-paced the account and
  host from the environment, pins `GH_PATH` to itself and doesn't dispatch on
  `argv[0]`. It declares a contract; it doesn't prove one.
- **Explicit target**: a hostname, repository, api URL or git credential
  request gh-paced can read from the line, the environment or stdin. Targets gh
  infers itself aren't explicit, and the guide names what covers them.
