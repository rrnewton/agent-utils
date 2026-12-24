# gh-paced: design note (2026-10-05)

Working design record for `rs/gh-paced`. The settled user documentation is in
`common/docs/gh-paced/` (`QUICKSTART.md`, `USER_GUIDE.md`, `RELATED_WORK.md`),
and the binary prints it with `gh-paced quickstart` and `gh-paced userguide`.
This note records why the design looks the way it does, the evidence behind the
default budgets, the incident replay, and where the implementation departs from
the original request.

## Background and terms

- **gh** is the GitHub CLI. Each `gh` invocation makes one or more HTTPS
  requests to GitHub's REST or GraphQL API. gh has no client-side pacing: a loop
  over `gh` runs as fast as GitHub answers.
- **Primary rate limit**: GitHub's per-account hourly allowance, 5,000 REST
  requests and 5,000 GraphQL points per hour for a user token. `GET /rate_limit`
  reports how much of it is left.
- **Secondary rate limits**: further limits GitHub applies to bursts, such as
  concurrent requests, points per minute, and "content-generating" requests
  (anything that creates content: comments, issues, reviews). Some of these are
  undisclosed.
- **Token bucket**: a counter that refills at a fixed rate up to a maximum (the
  burst). A call spends tokens; when the bucket is empty, the next call waits.
- **Cooldown**: a period in which gh-paced runs no calls at all for an account
  on a host, started when GitHub refuses or throttles a call.
- **Snapshot**: the last `GET /rate_limit` result, cached in the state file.

## Why it exists

On 2026-10-04 a publishing script, using the shared bot account, posted 22
comments to one pull request: a 4,048-byte summary and 21 request bodies that
each carried a chunk of a base64-encoded archive. It read each comment back
immediately after posting it. Its own logs show 44 calls (22 POSTs and 22 GETs)
starting within 38.5 s, from 11:04:12.356 to 11:04:50.841 ET; the 22 POSTs
themselves took 37.49 s. The final read-back failed with GitHub's account-wide
"API rate limit exceeded" error, because other polling on the same account had
already used the hour's allowance. GitHub suspended the bot account shortly
afterwards. A suspended account's issues, pull requests and comments are hidden.

The owner's personal, long-term account is what remains, and losing it is not
recoverable. The owner asked for a wrapper that paces gh on the client side,
prints loud warnings when it does, and keeps two to four machines sharing one
account under GitHub's limits.

Corrections to earlier informal accounts of the incident: it was 44 calls, not
43; it lasted 38.5 s, not about 60 s; and the part request files were 60,601 to
60,602 bytes (60,000-character base64 lines), with a last part of 30,982 bytes
(a 30,380-character line), not "60.5 KB each".

## Design summary

**Placement.** gh-paced is a release-optimised Rust binary in the `rs/`
workspace. An account shim replaces its final `exec <real gh> "$@"` with
`exec gh-paced --account <name> --hostname <host> --real-gh <real gh> -- "$@"`.
The shim used to select the account's credentials itself, and that was the
weak point #3381 gh-identity closed: a direct gh-paced call trusted whatever
token or active login the environment held, the shared resolver guessed the
active login when nobody configured an account, and the guide's own wrapper
example selected nothing at all. Gh-paced now makes the one proof, locally and
before admission, because admission may refresh `GET /rate_limit` and that
refresh has to run as the configured account too. It reads the stored token
with `auth token --no-refresh --hostname HOST --user NAME`, refuses a missing
login instead of falling back, removes every ambient token variable, and
gives gh that credential beside a fake placeholder for the other host family.
Targets it can read — hostnames, repositories in every spelling gh accepts,
api, positional and named flag URLs, git credential requests — refuse when
they name another host, because the placeholder covers nothing in the
configured family. A cold review of the first cut found the narrower reading,
and a light review of that fix found what a stale model still missed: the
command tree was gh 2.97's, so `issue artifact` ran opaque and unjudged,
`config get oauth_token` printed the active login's token, and a body scan
reused for targets made refusals depend on flag spelling. The tree now
matches gh 2.104's reference, `--repo` is judged even on an opaque line,
identity config reads refuse beside the writes, and the identity check names
its target and text flags outright. A further probe showed positionals
still guessed from shape — a single-label host ran, a skill path and a
clone's directory refused, and so did gh's documented gist URL — while a
clone's git `--config` could retarget the fetch outright, so positionals
count by place, a gist name maps to its host, those git flags refuse, and
the guide names the targets that aren't on the command line. A last review
of the whole stack then found a flag nobody knew before the command words,
cobra's completion commands, `auth git-credential -- get` and quoted list
values still getting through, host families that stripped the port gh judges
first, and an extension receiving the real gh's absolute path in `GH_PATH`;
those refuse or get read the way gh reads them now, local calls drop the
caller's tokens, and `gh-team` pins `GH_PATH` to itself where a direct caller
has to set it. It also found the resolver handing back a plain `gh` for a
configured account when gh-paced was missing, which now refuses unless the
first `gh` in a nonempty `PATH` entry declares the `# gh-paced-wrapper/v1`
contract — a shell shebang, that exact marker, gh-paced named in code and an
exec line handing over the account and host, which a readable script on its own
never was, since a comment naming gh-paced satisfied that check — and a
plain-`gh` inventory that missed the `$FLEET_REAL_GH` callers and vibe-talk's
own HTTP client, later widened again to networked git as a class, configurable
commands and GitHub Actions' own workflow token. Later cold reviews kept finding
the neighbouring reader rather than the proved spelling, and the current shape
is one reader per question: one arity source for the body scan and the target
parser, one endpoint normaliser and canonical form for the classifier, the
admin check, the allowlist and every record (percent escapes for letters
included, an Enterprise prefix and a structural word's case or suffix read
where the word belongs, data left exact), one repository and authority parser
that also refuses a same-host target carrying another credential, and one host
rule across both resolvers, `gh-team`, the printed wrappers and gh-paced itself,
where an invalid host refuses before normalization can launder it into
github.com. Extra, empty and dash positionals answer in both readings instead of
leaning on gh rejecting them, the newer discussion and skill reads carry their
own `-L` costs, and the named families and shaped names take the certificate
authorities, header logging and output programs the sweep knows — not every
per-call variable anybody might invent, whatever this sentence first promised, while `GH_CONFIG_DIR`, `HOME`
and the XDG directories stay as named per-invocation limits beside
`SSH_AUTH_SOCK`. A CHANGES review of that round found those readers still
answering for one reading where a line could carry several, and the current
shape judges them all: each api method meets each endpoint, api fields, JSON bodies and every `--input` answer for credentials as the endpoint does — the content guard beside that check kept only the last source per key until 0.10.0, so an escaped payload in the first of two inputs ran —
credential `get`, `store` and `erase` read the whole request, config's `--host`
names only the settled host, and every spawn drops TLS weakening and GitHub
token aliases by meaning. The inventory also stopped naming three configurable
seams where the tree has them by the dozen, herdr-run's default `gh` allowlist,
the planner's `--net-wrapper` and Python wrkviz's `GhApiTransport(gh=...)`
included. The review of that round found the central pricing holding and the
neighbouring spellings still carrying credentials or another identity past the
proof, beside a plain regression of its own: the Rust planner guessed a wrapped
call's inner program from the wrapper's length, so any `--net-wrapper` made an
unwrapped `git rev-parse …` look for `rev-parse` on `PATH`. `net()` is the one
place that knows a host call carries a wrapper now, local git never meets one,
and a bare explicit program — `$AGENT_UTILS_GH`'s first word, `--gh-cmd`,
Python wrkviz's transport, a bare `$GH_PACED_REAL_GH`, Rust dagrun's sync
`gh`, `git` and `unzip` — resolves to the canonical first executable in a
nonempty entry or refuses by name. Only the first word is anyone's to resolve,
so `env FOO=1 gh`, a `bash -c` command and a caller's own wrapper still search
`PATH` on their own terms. Python dagrun's git backend still spawned bare git
in that round, and a `./git` the fetched checkout planted ran for the add, commit
and push behind an empty entry; it resolves git in the parent process now, as Python dagrun's stamps and every Python spawn wrkviz makes itself do in 0.10.0 — canonically in that round, so a dispatching shim on an ordinary `PATH` lost its name until 0.11.0 kept Python's generic file as spelled — while Rust dagrun's perf-row git, other tools' bare spawns and dagrun outside sync and those stamps mean the empty-entry claim still isn't tree-wide, as the resolver paragraphs below spell out. The real gh meets one judgment in gh-paced itself, since `gh-team`
and the printed wrappers exec it with `--real-gh` and a direct caller arrives
there too; the scripts needed no second copy, and a fake that merely mentions
gh-paced in a comment now refuses as the real gh. That round scanned only a readable
`#!` script, though, which the next review walked past by deleting the shebang. A
typed field file's content answers like the inline spelling, JSON keeps every
duplicate key for the credential check, the content guard, admin fields and query
extraction alike, and credential keys, non-JSON bodies and the environment sweep
moved away from the prefixes a review had walked past, without reaching a
construction yet: the key grammar and the sweep were still enumerations, and
whitespace still meant prose. The host
claim got its scope at the same time, because `x.example:8443:` is invalid
wherever a route reads a host — the configured resolver routes, gh-paced and
the wrappers — while the Rust planner, Rust dagrun, the override and no-account
routes, Python's `--gh-cmd` and explicit transport and the planners' git
fetches don't read one, although the ambient variables still travel. Two breaks
the earlier round made without saying so are named where they happened: a
relative `PATH` entry in both planners started counting from the process's
directory rather than `--git-dir`, and `browse -bL0` and `status -eL0/x`
refused once every read met the one limit reader. The review of that round found the
plumbing in the right places and its own headline untrue, because the neighbouring
spelling often didn't answer like the one beside it. A comma in an ordinary GraphQL
document truncated the query reader, a quoted or spaced key emptied the credential
fallback, and `-h` — the documented shorthand for the homepage flag that delta said it
fixed — wasn't read as a target at all. The current shape therefore changes the
readers rather than lengthening their lists. One shared reader finds the key before a
separator for the credential scan, the override scan and the scrubber, taking spaces,
tabs and quotes off first. Bytes that start like JSON and don't parse refuse as
uninspectable in the credential check and the content guard alike, since depth, NDJSON,
trailing text, a mark, invalid UTF-8 and `1e999` had all read as clean text beside the
token or the escaped string they carried; `{owner}/{repo}` stays prose. A long
integer didn't run, whatever this plan first said: every number is judged against the finite `f64` range, so most integers inside that range stand exactly as written and an out-of-range one refuses beside `1e999`, and the shipped test asserted exactly that. The edge is the parser's range rather than the mathematical one — `17976931348623156 * 10^292` runs, while `17976931348623157 * 10^292` and `f64::MAX` written out as an integer refuse where serde read them, although a new reader in 0.10.0 quietly let that sliver run alone, in `[…] tail` and in `[x,…]` until 0.11.0 made it answer the same everywhere — and a lone `1e999` still ran until 0.10.0. What stands in a field value decides the reading, so each line answers for
the assignment it opens with, XML counts however it's printed, and a GraphQL document reads as code with its aliases, variable uses, comments and body sentences intact, although a variable default feeding a credential argument through a short name still ran until 0.10.0 tracked which variables feed one, and that tracker still matched a fragment use against every operation and let the invalid two-hop `$y:String=$x` travel until 0.11.0 scoped fragments to the operations that spread them. The
prose exemption covers sentences alone, which leaves an unquoted passphrase of plain
words and a secret in a comment as stated limits, and a Markdown code block's `TOKEN=…`
refuses. The key grammar spells out only the benign side: a `key`, `code`, `phrase` or
`seed` with any modifier that isn't known-benign fails closed, the short words carry
ordinary glue, exact metadata such as `secret_name` runs, and `promo_code`, `token_type`
and a public `deploy_key` are prices, while a wholly new credential stem isn't caught by
its name. The environment sweep takes each named interpreter family whole beside code-path,
startup-hook and preload shapes, so `PYTHONPATH` and a harmless `PYTHONIOENCODING` go
together and `CROSSLINE_DIR` survives, and a GitHub word anywhere in any run beside a
credential goes in any case. Only a plausible ELF header skips the real-gh scan now, magic
alone included in what gets scanned, a read that fails counts, a fixed location has to be
executable by this user, and a copy of the pacer, a symlink alias and a string-built name
stay named limits. The homepage shorthand answers to its long name on both repo commands, a
bare single-label target counts where the place says a target belongs, and
`--cert-identity` gets a credential check without a host judgment. Python's planner wraps
every spawn failure into the error enrichment already catches, which makes a degradation
claim true that the previous release shipped false, an explicitly empty `--gh-cmd` stayed
empty in Python while Rust still refused it while parsing, whatever that round
claimed about both editions, and every Python *GitHub* transport judges its
`GhCommand` again at the spawn seat rather than every Python spawn. The review of that round reran its exact cases and watched them answer the safe
way, then found the neighbours of the new readers, starting with ordinary prose.
JSON shape asked only what stood behind a brace, so "[1] First, we tried the
cache…" refused as uninspectable JSON while a comment or an unquoted key wasn't
furniture and JSON5, a double-nested string and unmarked UTF-16 travelled. The reader needed document furniture after that round: some plain containers closing into prose ran, footnotes, checkboxes and years included, although punctuation inside a bracket still read as broken JSON and a prose answer could shelter an escaped payload behind one trailing word, while `{"a":1} is what came back` refused wherever the text went afterward. The loose reader sees through comments
and unquoted keys, UTF-16 and UTF-32 answer in both endiannesses marked or not
provided the first unit is ASCII, the credential check recurses through JSON-shaped strings at any depth, and the content guard's sixteen-level bound wasn't reachable through any route, since the 8,192-byte size limit answered first. A bare-word YAML flow mapping could read as config, with the first value deciding whether the whole mapping got inspected, while a numeric or quoted one refused as uninspectable JSON5; a lone `1e999`, a `#` comment in front of a payload and an unmarked wide spelling whose first unit wasn't ASCII also fell outside what that round claimed. Uninspectable JSON also split by route all along — 64 where an api source
meets the credential check first and the shared reader claims the shape, 65 for
a non-api body and for a guard-only shape — and the documents say that now. An empty value can't hide the real one in the shared material reader,
so `token=""FAKE-…` and `_method=""DELETE` refuse and don't reach the audit, and
each assignment answers for itself rather than only the one opening its line. A second shell assignment, flat YAML flow, block scalars, anchors and multiline values, a TOML multiline string, the other comment markers, `.netrc`, Dockerfile `ENV`, Negotiate, NTLM and Digest with `username=` first, and a token inside an XML comment therefore refuse, although canonical flow with an email or nested `labels:`, a shaped trailing comment and a Digest in the other order still travelled, audit included,
while a credential in a GraphQL comment, an unquoted passphrase of plain words on
one line and a token in an issue or PR body file stay named travelling limits.
Key material failed closed for the closed compounds the way modifiers already did, many invented tails and unknown glued joinings included, although the owners beside them still answered from a list, so `signing_hex` and `capability_url` ran and the benign lists weren't the only escape, with a wholly new stem still outside the vocabulary. Exact metadata turned out wider
than three names and is wider still now — eleven stems against name, count, total
and the wider report words, plurals included — while anything beside that exact
shape refuses. Many references and statuses ran in config, JSON and typed fields, `${{ secrets.… }}`, YAML booleans and `Token: expired` among them, beside `calling_code: 44`, while `id-token: write`, a curl `Bearer $TOKEN` reference, `Designer:` and `sessions_per_day:` refused and `token=<FAKE-…>`, `${TOKEN:?FAKE-…}`, `{{ FAKE-… }}` and a value behind a pending quote travelled; a literal default and a command substitution refuse, and a password that's really `expired` travels as the plain price. The environment
sweep answers by component, so an unlisted `FOO_PATH`, `AWKPATH`, `GOPATH` and
`SHELL` go with the code paths and `GH_PATH` is deliberately kept for extension
callbacks. Go is `GO_`, a digit, `CGO` or a known Go word, so a future Go variable built from an unused word would still stay — `FOO_PATHS`, `CABUNDLE` and `GOAUTH` stayed in that round too — and the shaped names cover the shapes the code knows rather than every stack. An email `--cert-identity`
runs again and the regex has its own arm, while `FAKE-SYNTH-123456@intranet` runs
as an identity and a token-only authority runs inside a pattern nobody fetches.
Only an ELF header whose class, encoding, type and program-header table all agree
skips the real-gh scan, and that skip is a heuristic rather than a proof the
kernel could load the file. A crafted header satisfying every checked field —
for example a foreign machine, a newline in the identification bytes, and one
zeroed in-file program header — in front of a shell script skips the scan too;
the kernel answers `ENOEXEC`, gh-paced's pre-exec spawn retries the file through
`/bin/sh`, and the script runs under whatever account it names. It belongs with
the hostile-configuration limits beside a pacer copy and a symlink alias, not
with the accidental wrappers the scan stops. Python dagrun's git backend resolves
git in the parent to the first executable in a nonempty entry — the canonical
file in that round, and the file as spelled since 0.11.0, so a dispatching
shim keeps the name it dispatches on — and
refuses by name, a relative entry counting from the parent's directory, while
Rust dagrun and the Rust planner don't use the resolver and get nonempty-entry
resolution without the identity judgment. An empty `--gh-cmd` refuses at the
first call in both planner editions now — help and a fixture plan answer in
Rust's flat parser, while Python's subcommand-shaped parser refuses
`quickstart --gh-cmd ""` as unrecognized whatever its value — and the planner's
child-written fakes and dagrun's child-output assertion close the test races the
documents had claimed closed a round early. The embedded `--help` came along with
the guide this time.

The review of that round broke ordinary work first, which is why 0.10.0 aims its
shape reader at punctuation rather than at more furniture. A log date opening an
issue body refused as broken JSON, `id-token: write` refused in an api body, and
a search variable ending in the word "query" refused at 75 once paginated,
beside a trailing word sheltering an escaped payload and canonical YAML flow
reaching the GraphQL alias rule. There's no "malformed" answer any more: either
every token fits the loose grammar or the container is prose, whatever order its
entries stand in. The price is paid only where a double-quoted key and its
separator, a comment inside the container, a trailing comma, a missing comma, or
a quoted key with its separator or value missing say somebody meant JSON, so
`{"a":1} is what came back` and `[1 2] is what the parser accepted` pay it while
log dates, versions, fractions and `[?]` run. A whole input that's one container
is a document however its keys are joined, and the same containers closing into
prose run. Loosening the shape doesn't shelter what stands inside it, because
the escapes decode wherever they stand, in a prose container, a table, a fence
or behind a heading included, and every copy of an api input or field answers as
an alternate while a scalar flag elsewhere keeps pflag's rule. A run split
across two strings or joined with a `+` isn't one run. A number outside the
finite range refuses alone or inside an opening container, a number in a
sentence or a fenced example stays prose, config comments in front of a document
count beside the JSON5 ones, and clean JSON under a Markdown heading runs.
Sixteen stringified levels aren't reachable through any route, because the
8,192-byte size limit answers first: a clean `{"body":"plain words"}` nest runs
at nine levels (4,173 bytes) and refuses for its size at ten (8,276), and the
smallest chain there is, `[]` in arrays, runs at eleven (4,118) and is too big
at twelve (8,216). An unmarked wide spelling whose first unit isn't ASCII or a
non-breaking space isn't recognised as a document, although the guard still
decodes escapes where the units behind the first carry the pattern. The review
of that round showed the furniture sentence wasn't true as written, though:
`[] # no labels came back` and `# Title\n[1]` refused although no furniture
stood in them, a quoted Actions flow step refused because the shape reader
claimed values that were all quoted or numeric, `[{] 1e999]` travelled, a
bracketed number in a JSON string refused, the integer sliver depended on the
route, and two wide units hid a payload in all four encodings, marked
included. The next round below changes those readers and names the indented
code block, the unmarked pattern and the escaped stringified credential under
a heading or a fence.

Mapping furniture is structure rather than characters in the same round. A bare
brace meets GraphQL's own grammar, so an email, a nested `labels:` mapping, an
ellipsis, a shell brace group and quoted keys in any position meet the config
reading, and the scan tracks which variables feed a credential argument. An
anonymous alias-only document written with commas, or with no furniture at all,
meets the config reading under a key that doesn't say `query`; the code reading
still gets it wherever the key does say it. One shared trailing reader catches a
shaped word in a comment in any marker, behind a comma when no assignment
follows, tight against a reference, and indented under a status, while a date, a
runbook URL and an indented sentence stay reports, and headers read a Digest
whole so parameter order can't decide. Only a word shaped like the credential
counts in a comment or under a status, so a plain word there travels and a
commit hash beside a credential key refuses. A value-aware `id-token`
permission, a curl `Bearer $TOKEN` reference, designers and rates run again; key
owners fail closed on invented tails with only whole ordinary words on the
benign side, apart from the stated `public_key_data` and plain
`status_code_value` bargains, and an unlisted benign compound such as
`login_redirect_url` or `key_text` refuses until somebody can say why it's
benign. Shaped placeholders and a value behind a pending quote don't excuse a
literal, the environment sweep takes paths and hooks in either number, and the
strict scans' 1,024-byte bound, `_method=expired DELETE`, a shaped XML `id=`, a
token alone in an array, a GraphQL comment and a token in a body file stay named
limits rather than implied away. Much of that paragraph described what the
round meant to do. A comma inside a comment invented the next field and leaked
the shaped value into the audit, the trailing reader stopped at 2,048 bytes
and the scrubber at 8,192, a fragment use matched every operation, the alias
price was wider than its exact sentence (`{a: b c}`), a JSON `id-token`
stopped at its newline, a status in an unclosed quote cancelled the pending
key, glued owners and indexes and a Digest descriptive pair sheltered values,
plural `PLUGINS_DIR` and `CA_BUNDLES` stayed in the child, and the guide's own
`basic checks` refused in a field; `_method` also needed its route, and a bare
shaped comment remained in a searched audit unnamed. The next round fixes the
joins rather than lengthening a list again.

Every Python spawn wrkviz makes itself resolves its first word through the same
nonempty-entry reading now — the version stamp, the workspace initializers, the
zstd decoder and the model backends — and only the browser opener isn't wrkviz's
to resolve, since `webbrowser` picks it from `$BROWSER` or its own search. Rust
wrkviz didn't move with it: its stamp is compiled in, but it still spawns bare
`zstd`, `xdg-open` and `kill`, runs its backends and `git init` as spelled, and
finds hg or sl with a `which` that reads an empty entry as the working
directory. Python dagrun's git stamps resolve the same way its git backend does,
and Python dagrun outside sync and those stamps still spawns bare names,
`systemctl`, `systemd-run` and `ps`, `bash` for an unboxed step, and `sudo`,
`b3sum`, `perf` and `wprof` through `shutil.which` or a bare prefix among them.
Rust dagrun's version stamps are compiled in, but the git that labels a perf row
still spawns bare, beside `systemctl` and `systemd-run`, `bash`, `getconf`, and
`b3sum` bare, while `perf` and `wprof` are canonicalized in both the slash and
`PATH` forms before their preflights — they weren't as spelled, whatever this
sentence first said, and Python splits the other way — with `sudo` as a bare prefix; the
pid-namespace wrapper searches absolute entries only in either edition. Other
tools keep bare-`git` version stamps altogether: agent-scratch, tick-hub,
herdr-run, local-ci-hub, run-agent-prompt, parallel-experiment-runner and
wrkslots. A slash name stands as spelled wherever a caller can supply one, which
the git backend isn't, since both editions hardcode `"git"` there and the only
way to choose that file is a nonempty `PATH` entry. Whitespace isn't trimmed or
split, so an executable literally named a space runs in both planner editions.
Help waits for the whole line in both editions, so `plan --help --gh-cmd`
refuses the missing value at exit 2, while Python accepts an explicitly empty
value for every flag, Rust's flat parser takes `--gh-cmd` where Python's
subcommands don't recognise it, and `--version` is immediate in both. This round
takes gh-paced 0.10.0, dagrun 0.32.0, the planner 0.9.0 and wrkviz 0.8.0, all
minors below 1.0, because wrkviz's production behaviour changes — an empty,
relative or unset `PATH` names a different program, or none, for its stamp,
initializers, zstd and backends — and nothing else about wrkviz moved apart from
the version string itself. The last two sentences overshot in particular.
Canonicalizing a generic spawn broke a shim-style symlink on an ordinary
absolute `PATH`, so the break wasn't the empty, relative or unset shapes, a
shebangless first candidate shadowed a working backend unnamed, Python didn't
accept an explicitly empty value for every flag, `--version` was immediate
only where a parser recognizes it, a flag-shaped value wasn't missing in Rust,
ordinary top-level help moved by its version line, and “nothing else about
wrkviz moved” excepted both Python's behaviour change and every Rust binary's
rewritten `--userguide`.

The review of 0.10.0 reran every exact case from the round before it and
watched them all answer the safe way, and the core moves were real: escapes
decoded wherever they stood, both quadratics were gone, the spawn audit was
clean, and no hostile pricing neighbour read cheap. Several readers still
decided from the first segment, line, component or operation they saw, though,
and two of them let punctuation do work that meaning should do. A comma in a
comment isn't a field, and a qualifier in a search string doesn't carry the
filename in front of it. The 0.11.0 round therefore fixes joins rather than
lists, and refusals move both ways in it. A comment doesn't turn a plain
container into a document in any marker or position, so `[] # no labels came
back`, `[1] /* unterminated` and `# Title\n[1]` run, while furniture, NDJSON
and a scalar second document refuse either way round and escapes, numbers and
stringified levels inside a plain container answer through their own guards;
credential entry points ask for the parsed container beside that, since an
escaped key inside a string leaves the assignment reader nothing to find. A
loose container with no furniture and a quoted reference standing whole as a
mapping value reads as config through the credential check's own reference
reader, which is the whole of the loosening. An array, a complex expression, a
credential-named container, furniture beside the reference and clean flow
without one keep refusing on api routes, `Log: {"a":1,} was in the middle.`
keeps paying the furniture price on the api routes — the same body ran as an
issue, and a fenced `Log:` line refused too — and a Python traceback runs again,
although `KeyError: 'FAKE-…'` travelled unnamed. An indented code block refuses
where a fence runs, because four spaces are JSON spacing on every route.
Mismatched brackets and the integer sliver answer the same everywhere, although
two apostrophes or one URL still hid a number, a heading sheltered numbers and
strings, and a loose container with a comment label kept refusing where only the
strict cases had been freed. A bracketed number in a JSON string refuses, marked
wide text decodes whole while unmarked bytes keep their pattern and two
nonfitting unmarked units with the first among them hiding a payload in that
release, with a route and an encoding on that limit and the route split later
shown to belong to zero-width spaces rather than to nonfitting units generally,
since two CJK characters or two emoji hid it on the api routes too, and an escaped stringified credential under a heading
or inside a fence still travels although the plain object there refuses on an api
route. A comment inside a quoted-reference flow ran, too, and a shaped literal
under a later name of its own ran under the own-name bargain.

One per-line index carries the credential joins. It reads each text once for
its shaped atoms, its comment spans and the assignments a separator introduces,
so the 2,048-byte trailing caps and the scrubber's 8,192-byte pending cap are
gone and a spaced comment hasn't introduced a field in any marker, in the call
and in the audit alike; a tight marker wasn't a comment at all, `%0A` ended an
endpoint value, and a closed block behind the comma refused. Integration found the join neither slice could see on its own:
a trailing comment after a flow mapping belonged to nobody, because a real
later field rightly ends the token's segment, so every trailing question also
asks what a comment opening on the value's own line holds and a pending key or
a clean scheme value watches across a block comment it left open. Line breaks
are indexed too, since scanning the suffix behind each value would have brought
back the square the index exists to remove. The prices stay named beside the
fix. `NOTE: "# abc123456"` beside a token in a flow refuses because the comment
reader doesn't know quotes, a comment after a named field ended the wait isn't
the credential line's comment and still travels, a spaced `;` reads as an INI
comment, and a shaped word under its own later name outside a comment runs with
the audit keeping it. The strict endpoint bound is the one bound left and counts
its 1,024 bytes from the first byte that isn't spacing, material whose first
byte is the 1,025th or later travelling; gh's search commands never refuse a
credential, where the API search routes refuse a named one, and a bare shaped
comment remains in a command route's audit. A JSON
`id-token` reads its whole string, an unclosed quote stays open whatever it
opened with, glued owners and indexes answer, and plural code directories and
CA bundles leave the child. `code_signing2` refuses with its kin, and
`signing_department` shows that whole ordinary words means the reader's word
list. A fragment belongs only to the operations that spread it, transitive
spreads and cycles included, the invalid two-hop default is fixed rather than
named, and the alias price covers `{a: b c}`. Capitalisation drew the scheme
line for nine schemes, so `basic checks` runs where `oauth flows` refused, while a lowercase scheme's plain word travels as
the price, and a Digest descriptive pair answers for a shaped value in any
order although the realm alone still doesn't.

Pricing and performance are recorded with the classification paragraphs below,
since that's where their readers belong, and the short version is that an
assignment in a body string carries its contiguous name rather than the
sentence in front of it, in ASCII at first: a pasted non-breaking space brought
the filename refusal back, and a space before `]` hid a nested mutation on every
body route. The filename search runs paginated and slurped at the default
budgets, `query. x=1` reads where `query .x=1` writes, `query.py:12` and a
200-deep input keep writing, the endpoint didn't loosen, an empty override
header asks for nothing, `_method` needs its route matrix — direct TOML and XML
keys included — and an admin refusal names `api.example.com,com` together,
which admits the classification rather than a call the target check refuses. The
work counter includes the index build and its queries inside a bound nobody
raised, although one long atom made the sweep quadratic again and the tests
asserted the bound rather than 5.20, and a `git-credential` argument costs four
classifications with a snapshot and three without one where a local call costs
one and a call refused before the wrapper exists costs none. Python's generic resolver keeps the
entry's file as spelled in the same round, anchoring a relative entry to the
parent's directory without resolving symlinks or folding `..`, while the gh
judgment asks for the canonical file explicitly and still runs what it judged.
Rust dagrun's sync resolver canonicalizes dagrun's `git`, `gh` and `unzip` and
the Rust planner's host resolver its `gh`, `git`, wrapper and `bash`, so those
still lose a shim's name — “as spelled” also needed pathlib's small print — and a
shebangless first candidate still shadows a working copy because the first
executable regular file wins whether the kernel can run it. The planner's
parser didn't change: only its wording did, and `--version` is immediate only
where a parser recognizes it, typed empty values exit 2 in both editions, a
flag-shaped value isn't missing in Rust, ordinary help moved by its version
line, `--help --version` flipped in Python, and the flat parser, `--userguide`
against help and ungoverned values are named by their shape. This round takes
gh-paced 0.11.0, dagrun 0.33.0, the planner 0.10.0 and wrkviz 0.9.0, all minors
below 1.0. Gh-paced's is plain, because refusals moved both ways; the other
three earn theirs because Python's spelled resolver changes which tool a
dispatching shim runs. Rust production behaviour didn't move apart from the
version strings and the embedded guides, so `--userguide` changes in each.

Verification of that round was hermetic and fake-only, with recorder fakes,
synthetic values, a fake HOME, no gh on `PATH`, no gh configuration or
credentials and no network, and Cargo locked and offline. Gh-paced passed 257
library, 129 cli, 9 conformance, 11 gh-team and 32 replay tests, the planner
and wrkviz libraries passed 71 and 48, and dagrun's `sync::` filter passed 6
with 546 filtered out. Nine Python files passed 238 tests under a hostile
ambient account, `test_timeline_codex_workspace.py` included this time, since
the earlier eight-file count left out the file carrying the wrkviz spawn tests.
Formatting, clippy with denied warnings across the four packages and all
targets, and strict mypy on the eleven touched Python files were clean. The
document checks were clean too, with 4c1bbc66, the commit this round sits on,
as their check base: embedded guides, editions, documented defaults, site,
confidential and client names, issue numbers, issue parse against the pinned
minibeads, and tool versions, self-tests included where a check has one, and
rerunning the renderer refreshed 0 files. The standalone spot checks ran
offline this time. The Rust dagrun job and planner job passed, and the Python
package check passed for dagrun, the planner and wrkviz, since pip 25.0.1 is
present in the site-packages that supply pytest and mypy and the script
disables the index itself; the full standalone subset still didn't run. Snapshot, state and runner together passed 30 of 30 at 16 threads
and the sweep repeated 15 times beside the filename search, although the mutex
is the proof rather than the repetitions, as the guard inventory in round 3
says. Full validate and the farm haven't run. Front-end acceptance stays
inference: whether GitHub or a front end would honour JSON5, wide bytes, a
matrix parameter or a colon assignment isn't something a fake can confirm, and
the observations cover what the fake received, the exit, the cost, the timing
and the audit record.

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

Verification of the integrated tree was hermetic and fake-only, with recorder
fakes, synthetic values, fake homes, no gh on `PATH`, no gh configuration or
credentials and no network, and Cargo locked and offline. Gh-paced passed 267
library, 133 cli, 9 conformance, 11 gh-team and 32 replay tests, the planner
passed 71 library tests plus 4 parser-table tests, wrkviz passed 48, and
dagrun's `sync::` filter passed 6 with 546 filtered out. Nine Python files
passed 243 tests under a hostile ambient account, which still isn't the Python
suite, and formatting, clippy with denied warnings across the four packages and all targets and
strict mypy on the touched Python files were clean. Each slice's probes reran
against the combined binary and their verdicts were diffed against what the
slices recorded, which is what exposed the four integration squares; a combined
probe's audits came back clean for the tight spellings, and the crosses the
slices couldn't test — a tight comment beside a GraphQL query, a pasted space in
front of a credential value, a bare shaped word in search — answered as named.
The document checks were clean with the previous commit as their base and the
renderer refreshed 0 files, the standalone spot checks ran offline, and the
135-check decisive probe reran against the final binary with no mismatch; the
full standalone subset, full validate and the farm haven't run, and nothing
here claims them. Front-end
acceptance stays inference: whether GitHub would honour a nested name with
spaces, a non-breaking space as a word break, JSON5, wide bytes, a matrix
parameter or a colon assignment isn't something a fake can confirm, and the
observations cover what the fake received, the exit, the cost, the timing and
the audit record.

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
phonetic combining marks, and a fragment's `+` without the `?` \1Verification of the integrated tree was hermetic and fake-only, and its scope is worth
stating exactly rather than letting one clause cover the whole paragraph: the test counts
and document checks below were reran after the document and version edits, while the
deschedule and mutant evidence at the end was relied on from the tests slice's logs and
wasn't reran on the integrated tree. The runs used recorder fakes with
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

The endpoint's two readings and the priced scan's per-command inventory are
below, since they belong to classification rather than identity. The identity rounds were checked
hermetically, against recorder fakes with synthetic values and no gh on
`PATH`; no real gh, credential store or network stood behind them, so what
only the real CLI could confirm stays named as unconfirmed rather than
leaned on. The process tests plant an executable decoy under the exact spelling
each seam could run — `./gh`, `./git`, `./rev-parse`, `./api`, a non-UTF-8 entry's
replacement character, a cleared transport command — each case either requiring the
decoy's marker to stay absent or reading a record a process that wasn't the decoy
wrote, rather than re-deriving a path string from the resolver's own return value. A gate compares the resolver
copies byte for byte, since four copies drifting would be the next round's finding. Two
process facts the suite establishes directly are worth keeping here: gh-paced's pre-exec Rust spawn retries
a file with no exec format through `/bin/sh`, tested on the same bytes a refusal is
tested on, and a gh that deletes a copy of itself after the list leaves a plan that
finishes with that pull request held. An omission can still cost identity protection for a command's own
URL, which the guide now says plainly; a WRITE charge doesn't cover it. Identity is never discovered
from GitHub. The sanctioned account for this repository is the owner's own,
`rrnewton`; the suspended bot stays unnamed, here as everywhere else. gh-paced runs the
real gh as a child and returns its exit status (or dies by its signal). stdin,
stdout and stderr pass through; if stderr is a terminal the child gets a
pseudo-terminal for stderr, so gh still sees a TTY while gh-paced scans it.
A teed stream (stderr, and stdout for `api --include`) is scanned before it is
queued for the consumer, and every byte read is delivered however slowly the
consumer reads; only an INT, TERM, HUP or QUIT after gh has exited (sent, or
typed at the terminal) abandons undelivered output, and gh-paced then dies by
that signal within about 2 s even if the consumer has stopped reading. A
pushback signal is recorded as soon as the reader sees it, before the chunk
that carried it is queued.

**Classification.** Each command line is classified without touching the
network:

| Class | Examples | Cost |
| --- | --- | --- |
| LOCAL | `--help` after a known gh command, `version`, `completion`, gh's own `config` and `alias` subcommands, `auth git-credential store/erase` | not paced, not audited |
| READ | `pr view`, `issue list`, `run view`, `discussion list/view`, `repo read-file/read-dir`, `skill list/preview`, `api` GET, GraphQL `query`, `status` | 1; `--paginate` 10; `--limit N` ceil(N/100); `status` 10 |
| SEARCH | `search ...`, `api search/...` (an Enterprise `api/v3/` prefix included), `extension search`, `skill search` | 1; `--limit N` ceil(N/100) |
| WRITE | `pr create`, `issue comment`, `api -X POST`, GraphQL `mutation`, anything unknown (even with `--help`), an unknown word beneath a group, `extension exec`, `copilot` | 1; `--paginate` 10 |
| GIT_CREDENTIAL | `auth git-credential get` | 1 |

A call costing more than its class's burst is refused before gh runs (exit 75),
except a watch, because one gh call makes its requests back to back.

An api line is priced by reading, because asking whether any endpoint was
GraphQL before looking at the method let a benign query reprice a DELETE as a
READ in either order. Each method meets each endpoint on its own, pagination
already inside the cost, and the call takes the tightest bucket (WRITE over
SEARCH over READ) beside the largest cost. The maxima are separate on purpose:
the readings are alternatives for the one call gh makes, so summing them prices
several calls, while picking one whole could hide a 10-token search behind a
1-token write. The shown call is the winning reading, a bare `search` is
SEARCH, `GET rate_limit` is free only as the whole line, and only GET and POST
read GraphQL — a DELETE, TRACE, HEAD or OPTIONS carrying a query, an empty or missing query, stdin, a mutation and a missing endpoint all write, although a brace could invent a document where no query key stood until 0.10.0 separated charging from vouching, so `graphql;z=query{a(b:1)}` read at cost 1 in between. The admin
check answers for every reading rather than that winner, so a hooks `GET`
entry doesn't cover a `DELETE` beside it, every `--input` contributes its fields to that check — the content guard kept only the last source per key until 0.10.0 — a branch rename is a POST alone, and every write on `repos/o/r` is its
settings. An admitted hooks `GET` stays a READ, since admission never repriced
anything. The endpoint's own query string joined those readings in the following
round, since collecting GraphQL documents from fields and inputs alone priced
`graphql?query=mutation{x}` beside a benign field as a read, and an admin
entry's `fields=` ignored `repos/o/r?private=true` beside an allowed
`default_branch`. That round used one parameter reader for both questions, decoding
to a fixed point before anything split, and its review showed why one reading can't do
both jobs. Commas are insignificant in GraphQL, so splitting on one truncated an
ordinary document at its mutation, while anchoring on a query mark returned nothing for
a matrix suffix that the canonical segments beside it already read as the endpoint. An
endpoint therefore gets two readings, and neither may replace the other. The standard
one splits the raw query and fragment on `&` alone and decodes each key and value on its
own, which is the reading a document needs. The decoded superset reads every `key=value`
anywhere on the whole endpoint, valueless names beside them, which is what hidden
parameters need; its documents stand twice, cut at the next separator and as everything
behind the `=`, since nobody knows which separator a front end would have stopped at.
Admin parameters answer per endpoint, because readings are alternatives for one call,
while GraphQL documents pool deliberately, since a body can't be assigned to a reading —
the design and guide said per reading for both, which was never what the code did. The
superset's prices are stated where callers meet them: the word `mutation` in the variables or the operation name
behind a benign URL query prices a write, while the same word before the query
reads and a field reads either way, so that price depends on the order the caller
spelled, an innocent `?per_page=100` beside a restricted
entry refuses unless the entry names it, and a `=` inside a branch name is a field there,
although an unrestricted entry still admits it. A query in the URL alone is a READ, a
method override refuses as a spelling in a header, a field, any endpoint parameter or a
body file, XML and TOML included, and the collaborator exemption names exactly one
segment. A preview name is judged by what a preview is rather than by a list of headers
somebody tried: at most 32 characters, a lowercase letter first, single hyphens, one space
behind a comma and no long hex or unbroken run, so `Inertia`, a control character that
trimming used to hide, refuse. That shape isn't a proof, though, and it stops a
long unbroken or wholly hex token rather than every token: `hunter2` and
`abcd1234-efgh5678-ijkl9012` have a preview name's shape and read at cost one,
because a short hyphenated word can't be told from a name. One `query_key` reads every route
now — endpoint parameters, fields and typed files, and a key at any depth of an
input — because gh moves fields into the URL for a read and `Query=mutation{y}`
had written in a URL while reading in a field. Neighbouring pieces spell the word
between them, so quoted, spaced, dotted and bracketed spellings are one question
rather than a list, while ordinary directives such as `query{x@include(if:true)}` still read at cost one. A body string isn't a parameter list, which that round hadn't yet said: valueless names there are skipped in every shape while assignments still contribute their tails, so a search variable ending in the word "query" reads in either word order and the paginated spelling runs at the default budgets instead of exiting 75. Assignments in a body string still price — `x=query=mutation{y}`, its spaced and percent-escaped spellings, `q=query: mutation mentioned`, `q=slow query a=mutation`, and nested `query.x=1` or `nested[query]=1` all write — and an empty field, top-of-input or endpoint key stays uninspectable, where `{"":1}` in the variables is data. The endpoint didn't loosen beside it, since `graphql?query=query{x}&q=slow+query` and a URL document holding `search(query:"slow query")` still write for their valueless query while JSON variables in the URL read; the documented spelling is the field or the input. A wide segment that doesn't end in the word can't vouch either, so benign `graphql;query{x}=query{y}` and `graphql;query x=query{y}` write where their field spellings read, a narrow query assignment in the text does vouch (`z={query:1}`), a mutation in front of a snippet's colon reads as data beside a benign query while one behind it writes, and `z=query.x{a:b}` writes either way. That route split was narrower than this paragraph first said, since anything with an assignment behind it still went through the endpoint's wide reading: `q=query.py is:issue` wrote on all twelve routes tried and exited 75 paginated at the default budgets, and `q=query is:issue mutation` wrote as a mutation. Since 0.11.0 an assignment in a body string carries only its contiguous name, extended across whitespace only inside a name (`qu ery=`, `query [x]=`, `query .x=1`), while a space after the joining punctuation is a sentence (`query. x=1` reads), the glued value answers for the first assignment in the same hard segment (`slow query a=mutation` writes, `query is:issue mutation` and `query, a=mutation{y}` read), and `query.py:12` and a 200-deep input keep writing beside an endpoint that didn't loosen at all. That guard consulted the wide segment only for an `Other` narrow key, though, so `query[ x ]=mutation{y}` and the unreadable family read in 0.11.0 and `nested[ query]=1` discarded in the other direction; since 0.12.0 the segment answers wherever the narrow key isn't already nested, punctuation-only words stand transparent, a closing bracket carries its opening one, a colon assigns unless it's doing a colon's ordinary job, `{"!!!":1}` in the variables stays data, `query[ is:issue` writes, and whitespace means Unicode White_Space plus the zero-width, bidi and blank characters pasted text carries, with compatibility and lookalike spellings not folded. That colon also took a bracketed log time and a bracketed IPv6 literal in 0.12.0, so `q=query [12:30] is:issue` exited 75 paginated; since 0.13.0 a colon inside a bracket its own word opened answers through its glued value, and one spacing definition serves pricing, the credential readers and the scrubbers rather than pricing alone. An empty override header asks for nothing in that round too, and `_method` gets its route matrix: the expired spelling travels only in data, while the empty-string comment spelling also travels in raw input and a note header and refuses where a real key carries it, direct JSON, TOML and XML keys included. That
agreement isn't total, and the exceptions are named: `graphql;qu{ery}=mutation` and `x=qu{ery}=mutation{y}` in a body string
read while the field writes, because a brace ends the wide name so directives
keep reading, and a valueless `graphql;query x;` reads because the segment
doesn't end in the word. A query-shaped key in the variables writes, the raw
`--input` text isn't a document of its own any more, and an unreadable name at the
top of an input writes while `{"é":1}` inside the variables stays data. Colon
assignments and control characters behind a slash joined the superset, charging a label like `priority:high` as a field a restricted entry lists. Digits count as a port only where a path follows them, so `hooks;private:1` assigns where digits ending the text used to admit it under an entry naming `name` alone. Colon shapes that look like authorities still pass — `?private:1/x`, `?private://true`, `query:1/mutation{x}` and `query://mutation{x}`, with an empty `;:x` unread because `::1` has to keep running — while a host and port with no path, a one-slash scheme and a bare `T00:00` now name fields a restricted entry must list, and a fuller IPv6 literal's inner pieces can still name a field. The host example needed its second name joined to it, because each endpoint name stands whole and under its last dotted piece, so `?name=api.example.com:8443` needs `api.example.com` and `com` alike; the refusal now names every name the entry would need that the reader will show — a `T00` refusal names `"<field>"` — and listing both admits the classification rather than the call, since the target check still refuses `?name=api.example.com:8443` as a credential in the query. A valueless
`query` in the middle of a URL document prices an uninspectable write, in a string
as much as in the selection set, while the same name at the end reads and the field document spelling reads anywhere. The scan stores ranges into text that stands once rather than copying everything behind every `=`, reads each endpoint once in one classification, and judges overlapping suffixes together. An ordinary call classifies twice rather than three times, and an expanded alias does too, because the pre-snapshot and snapshot readings both stay and guard and audit scrubbing sit beside them, while a line carrying `git-credential` as its own argument still pays the early checks; so "read once" describes one classification, and a 118 KB `a[` endpoint is still linear with a large constant in the scrubber. The two body scans beside the endpoint scan weren't linear at first either — 160k braces took 15.2s and a 289 KB long line 4.81s in release — and they're linear now beside a third square the neighbours exposed, with the shipped work test asserting examined bytes rather than a clock. The counter didn't count the trailing check in that round, though, so each five-byte `${x:?` opening paid for a 2,048-byte segment and the body took 2.245s at 100 KB and 20.712s at 950 KB; 0.11.0's per-line index stood inside the counter at a measured 5.20 examined bytes per byte, inside the shipped six-times bound nobody raised, although the tests asserted the bound rather than the constant and one long atom measured 504.70 to 2,004.70; 0.12.0 asserts sixteen for the sweep and 64 for one line's index, with the counter's scope named because four squares were hiding in value readers it doesn't see, the endpoint colon shape among them. Classification counts are the wrapper's: twice only where a call reaches its snapshot, once for a local call or a refused alias, two early checks more where `git-credential` stands as its own argument, and zero where a call is refused before the wrapper exists, with shipped tests pinning the pieces rather than the composition. The named 120 KB case went from about 11
seconds and 6,874 MB in release to 13 ms at 8 MB on a hot machine, and doubling
the input doubles the time. Matrix and colon cases grow with their
length on the combined binary — `12:30;` repeated 8,000 times took 18 ms where
it had taken 1,070 ms — although a long bracketed name keeps a large constant
at about 382 ms for 8,000 brackets, and the shipped tests assert bounds, ranges
and classes rather than touching a clock. A branch's `=` names `feat` for `branches/feat=x/protection`, a valueless
suffix or a colon changes the path itself, and a colon can't stand in an entry's
path at all because the parser reads it as a scheme. Whether GitHub honours
a URL document beside a field, an override, or a preview turned into an `Accept`
header is inference in each case; nobody here has confirmed any of it against a
real gh, and the wrapper doesn't lean on a front end rejecting the shape. An
admin allow is recorded only after the body and content checks pass, although
admission can still refuse the call for its budget, so the event isn't proof gh
ran it. One limit reader serves every read and search except `auth status`,
whose exact parser refuses a `-L`; a zero, negative, non-numeric, empty,
missing or past-Go's-64-bit-int limit refuses at an unbounded cost (exit 64)
beside a valid one too, and a missing watch interval answers the same way,
because charging one token leaned on gh rejecting a shape nobody had confirmed
on every list. The largest limit gh can read prices at that cost instead and
admission answers 75, which is the exit the code always gave a huge parseable
limit, whatever the guide once promised. Inside a shorthand group only a letter this
priced command is known to give a value may stop the scan, so `-lLTS`, `-aLinus`, `-bLTS`,
`browse -bL0`, `browse -cL0`, `status -eL0/x` and `codespace ports -cL0` run, while
`pr list -bL100000` prices its limit because `pr list` has no `-b`. Asking the general
arity table had been wrong in both directions at once, since browse's optional `-c` wasn't
in it and a letter known elsewhere stopped a scan it had no business stopping. There are two tables rather than
the one set of facts this plan first claimed, because the readers fail closed in
opposite directions: the body scan still reads a `-b` on a read as a body, and the
target parser still lets it take its token. A cross-check now holds the priced
inventory in `PRICED_SHORT_VALUES` to exactly the commands the classifier itself
prices — the hand-named reads beside every `read_subs` entry — requires every
listed letter to take a value in the broader `short_takes_value` too, and pins
search answering as a family and a write having no inventory. It doesn't derive
one table from the other or check either against gh, so the drift it closes is a
priced command without a line and a letter the broad table reads as a boolean. Omitting a priced letter can overprice an attached
value holding an `L`, which is the refusal a caller can see, while bundled booleans still
price and a separate value that looks like the flag keeps the superset. Every priced flag counts — each method, `--input`, limit and interval —
and pagination or a watch is on when any occurrence is on. That's honest about
scripts rather than convenient for them: `--paginate --paginate=false` costs
10, so a wrapper that means to override its caller drops the caller's flag,
while a single false is off and `--include` keeps pflag's last occurrence
because it only describes output. `pr list --label -dL --limit 1000` refuses
for the same reason, and `--label=-dL` is the remedy. The tree comes from gh's
reference, which has no `repo deploy-key view`, so that word stays opaque WRITE
beside a READ list, while `release verify-asset` reads beside `verify`, as it
already did in the parent commit; only the guide's tree caught up there, and the
changelog's exit sentence shouldn't have claimed a move.

gh's own aliases are expanded first, the way gh 2.97 expands them, and the
expansion is what is classified, guarded and passed to gh (see round 5).
Unknown commands, extensions, `!` shell aliases and unreadable GraphQL queries
are WRITE.
`pr checks --watch` and `run watch` are refused (exit 64) unless
`GH_PACED_ALLOW_WATCH=1` is set; with it they cost 20 READ tokens. Every `--interval`
value must be a plain positive whole number of seconds, at least 30, or the call
is refused (exit 64). A watch is stopped (TERM, then KILL 5 s later; exit 75)
at `floor((cost - 2) / requests per poll) x interval` seconds: 2 tokens pay for
startup, and a poll is estimated at 4 requests for `run watch` and 2 for
`pr checks --watch`, so 120 s and 270 s at a 30 s interval. A cost above the
class's hourly cap is refused at once.

**State.** One JSON state file per account on each host
(`~/.local/state/gh-paced/<account>.json`), updated under an `flock` on a
separate `<account>.lock` and replaced atomically. The lock is never held across
a sleep or a network call, and the clock is read only after it is taken. A
write's in-flight slot is a lease: a file `<account>.lease-<nonce>` with an
exclusive `flock` whose open file gh inherits, so the slot lasts until gh and
everything holding that file exit, even if the wrapper is SIGKILLed. If the
wrapper finishes while a process gh started still holds the lease, the slot and
the file stay until that process exits. A nested gh-paced proves that it
descends from a holder only by holding the holder's locked open file, which
`/proc/self/fdinfo` shows (Linux lists a `flock` only for the open file that
took it), so reopening the lease file proves nothing. A process counts as alive
only while its PID and start time match and it is not a zombie. A state file
that cannot be parsed is hard-linked aside and replaced, by one atomic rename,
with a recovery state: every class blocked for 3,600 s (`blocked_until`, which
does not depend on the configured limits, so raising a limit afterwards does not
reopen the hour), a 900 s cooldown, and the still-locked leases restored. The
latest pushback cooldown is also kept in `<account>.cooldown` and merged on
every load, so a damaged state file cannot shorten a long `Retry-After` pause; a
damaged cooldown file triggers the same recovery.

**Admission.** A call is admitted when its bucket holds enough tokens (or is
full, for a call that costs more than the burst) and the cost fits the
class's sliding one-hour cap. The full cost is charged, so an expensive call
leaves the bucket in debt. Otherwise gh-paced computes the wait (the longest of
cooldown, account-wide block, free write slot, refill, and hourly cap), prints
one `GH-PACED WARNING` line on stderr with the next slot in US Eastern time, and
sleeps. If the time already slept plus the next wait exceeds
`GH_PACED_MAX_WAIT` (default 900 s), it refuses with exit 75 and runs nothing.

**Account-wide feedback.** gh-paced refreshes the snapshot when none exists,
when it is at least 300 s old, or after 50 admitted calls, at most once per 60 s
and by one process at a time, never during a cooldown. The refresh costs one
READ token, charged under the lock before the request is sent. When a refresh
is due and READ has no room for it, the call waits for room (and is refused past
`GH_PACED_MAX_WAIT`) rather than run without current account numbers. The
numbers are re-checked on every admission pass, so after any sleep. At 50% or
less
remaining (on `core`/`graphql`, plus `search` for SEARCH) the READ, SEARCH and
WRITE budgets are halved; at 20% or less those calls block until the resource
resets.

**Pushback.** gh's stderr is scanned with a 4 KiB overlap for `secondary rate
limit`, `rate limit`, `HTTP 429`, `abuse`, `submitted too quickly`,
`Retry-After: N`, and plain `HTTP 403`. For `api -i/--include`, stdout header
blocks are also read (status 403/429, `Retry-After`, `X-RateLimit-Remaining:
0`). A header block is acted on only in the shape gh prints it: a status line,
header lines ending in CRLF, and a CRLF blank line; a response body that merely
looks like headers (printed through `--jq`, say, with plain LF line ends) is
never matched. Without `--paginate` only the first stdout block is read (gh
prints exactly one, first), so no body can start a cooldown; with `--paginate`
every block is read. Any of them starts a cooldown of
max(Retry-After, 900 s), printed as a banner, and discards the snapshot. A plain
403 also gets 900 s, and neither cooldown can be configured lower.

**Content guard.** Before a WRITE runs, every body source is read: inline
flags, `--body-file`, `-F field=@file`, `--input FILE`, stdin, gist files,
release notes files. A JSON request body counts at its full size, and every
string inside it is also decoded and scanned. The call is refused (exit 65)
when the total exceeds 8,192 bytes or any source has a base64-looking run
longer than 1,000 characters. Any unbroken base64-alphabet run counts, hex
and rulers included, and the detector joins every block of consecutive lines
that are each at least 20 base64-alphabet characters, whatever they contain, so
line-wrapped encodings are caught; 26 or more bare 40-character SHAs, one per
line, therefore count as a run over 1,000. Every argument of an alias,
extension or unknown command, flag-shaped or not, is inspected as text. Body
files are first copied to a private directory,
`snap-<pid>-<start ticks>-<nonce>/`, holding a `.lock` file locked by the
invocation and inherited by gh; both the guard and gh read the copy, so a file
cannot change between the check and the send. The directory is removed when the
invocation ends, unless a process gh started still holds the lock. Every paced
invocation also sweeps directories whose lock is free, whose creator process
has exited, and that are at least 60 s old (any other `snap-*` name after 24 h).
Forms where gh composes the body itself after the guard (editor, template,
`--fill`, `release create --notes-from-tag`, interactive prompt, `gist edit`
without `--add`/`--remove`) are refused with exit 65; boolean flags are read for
their value, so `--web=false` is not the web form. The limits can only be
lowered by configuration. `GH_PACED_ALLOW_LARGE_BODY=1` skips the guard for one
call.

**Audit and status.** Each paced call appends a JSON line (time in UTC and ET,
host, PID, event, class, cost, command, redacted argv, waited seconds, detail)
to `<account>.audit.jsonl`. No bodies, tokens or environment are written; an
endpoint loses its host, userinfo, query string and fragment, an unknown
command keeps only its flag names, and an unknown flag of a known command keeps
its name but loses its value. `gh-paced status` prints the buckets,
in-flight writes, cooldown, snapshot and last 5 records from local files only,
without taking the lock or creating files.

## Budgets and the GitHub limits behind them

Defaults per host, per account:

| Class | Per minute | Burst | Per hour | Other |
| --- | --- | --- | --- | --- |
| READ | 20 | 10 | 500 | |
| SEARCH | 5 | 2 | 150 | |
| WRITE | 2 (1 per 30 s) | 1 | 30 | 1 in flight per host |
| GIT_CREDENTIAL | 6 (1 per 10 s) | 1 | 120 | |

GitHub's documented limits, quoted verbatim:

- [Rate limits for the REST API](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api):
  "All of these requests count towards your personal rate limit of 5,000
  requests per hour." "No more than 100 concurrent requests are allowed."
  "No more than 900 points per minute are allowed for REST API endpoints, and
  no more than 2,000 points per minute are allowed for the GraphQL API
  endpoint." "In general, no more than 80 content-generating requests per minute and no
  more than 500 content-generating requests per hour are allowed. Some
  endpoints have lower content creation limits." "These secondary rate limits
  are subject to change without notice." "If the retry-after response header is
  present, you should not retry your request until after that many seconds has
  elapsed. ... Otherwise, wait for at least one minute before retrying."
  "Continuing to make requests while you are rate limited may result in the
  banning of your integration."
- [Search](https://docs.github.com/en/rest/search/search): "30 requests per
  minute for all search endpoints except for the Search code endpoint."
- [GraphQL rate limits](https://docs.github.com/en/graphql/overview/rate-limits-and-query-limits-for-the-graphql-api):
  "For users: 5,000 points per hour per user."
- [Rate limit endpoint](https://docs.github.com/en/rest/rate-limit/rate-limit):
  "Accessing this endpoint does not count against your REST API rate limit."

### Fleet arithmetic: four hosts on one account

| Budget | Four hosts at the default | GitHub's limit | Share |
| --- | --- | --- | --- |
| READ per hour | 4 x 500 = 2,000 calls | 5,000 requests | 40% |
| READ per minute | 4 x 20 = 80 | 900 points | 9% |
| SEARCH per minute | 4 x 5 = 20 | 30 | 67% |
| WRITE per minute | 4 x 2 = 8 | 80 content-generating | 10% |
| WRITE per hour | 4 x 30 = 120 | 500 content-generating | 24% |
| Writes in flight | 4 x 1 = 4 | 100 concurrent (all kinds) | 4% |

Caveats. A gh call can make more than one HTTP request; at two per call, four
hosts at their full READ budget make 4,000 requests an hour, 80% of the primary
limit. Calls that do not go through gh-paced (the web UI, Actions running as the
user, a script's own HTTP client) are invisible to the local budgets; the
snapshot is the only feedback that covers them. Between two refreshes, four
hosts can spend at most about 4 x 20 x 5 = 400 READ tokens (8% of 5,000), or
200 when halved, which is why the blocking floor is 20% rather than lower.

SEARCH is the tightest share (67%). It is still under the limit, and the
snapshot halves it when the search pool drops to 50%.

## Incident replay

All of these run in `cargo test -p gh-paced` (`tests/replay.rs`) with a fake gh
and a scripted clock, so no network is used and nothing measures the host. The
clock moves only when a test moves it, and the assertions are outcomes: the lock
loop's monotonic readings, who ran and who didn't. A lock-contention observer
carries the waiting evidence now. The code tells it the wait being offered the
first time another process turns out to hold the lock, so a test asserts the
number the code computed and releases its holder in answer, instead of reading
a wait back out of a refusal message, letting a 500 ms real-time release race the
call to the lock, or sleeping 300 ms and hoping the worker arrived. No `SLACK`
and no elapsed window remain, after a review found one-second units governing
refusal and bound assertions under a claim that the tests didn't time a hot
machine. Capture got the same treatment beside them, since its spawn and
collection now split and a deadline starts only after the descendant under test
exists, while the cli tests check computed waits rather than elapsed ones. The
drainer test hands its ambient environment in rather than mutating the whole test
process around parallel neighbours, and the gh-team and conformance suites honour
`GH_PACED_TEST_PATH`, so a hermetic run can point at coreutils with no gh on it.
Numbers below are the test's own `eprintln!` output from one run.

### (a) The content guard refuses the archive parts

`incident_parts_are_refused_and_the_summary_is_allowed` replays the original
sequence (summary, read-back, part, read-back, ...) with request files shaped
like the originals: a JSON object whose `body` holds one long base64 line. The
summary is allowed; all 21 parts are refused with exit 65 before gh runs:

```text
GH-PACED REFUSED [replay] content guard: write body is 60074 bytes across 1 source(s), over the 8192-byte limit; --input contains a base64-looking run of at least 8127 characters (limit 1000); never store encoded data in GitHub text
GH-PACED REFUSED [replay] not running `api POST repos/o/r/issues/1/comments` (exit 65)
```

The "at least" is because files are read only up to the limit plus one byte.
The run finished at fake time +39.6 s. gh ran 23 times (1 POST, the summary,
and 22 GETs) plus 1 rate-limit refresh. The READ window held 23 tokens (22 GETs
and the refresh) and the WRITE window 1.

The real incident request files were also run through the release binary,
read-only, with a fake gh and a scratch state directory:

| Binary | Configuration | Summary (4,048 B) | Parts 01-21 | Example refusal |
| --- | --- | --- | --- | --- |
| round 1 (uncommitted on `c06243e7`) | defaults | exit 0 | all 21 exit 65 | part 01: 60,601 bytes over 8,192, base64 run of at least 7,603 |
| round 1 | `max_body_bytes` 65,536 | | part 01 exit 78 | `max_body_bytes must be in 256..=8192, got 65536` |
| round 1 | `max_base64_run` 100,000 | | part 01 exit 78 | `max_base64_run must be in 100..=1000, got 100000` |
| `c06243e7` | `max_body_bytes` 65,536 | | 01 and 21 exit 65 | base64 runs of 60,001 and 30,381 |
| `c06243e7` | `max_base64_run` 100,000 | | 01 and 21 exit 65 | 60,601 and 30,982 bytes over 8,192 |

In the defaults row the fake gh's log shows one rate-limit refresh and one POST,
the summary, sent from the private copy
(`<state dir>/snap-<nonce>/0/SUMMARY.request.json`; since round 2 the directory
is named `snap-<pid>-<start ticks>-<nonce>`); no part reached it, and no copy
was left behind. The audit log of that run holds no base64-alphabet run of
100 characters or more. The round-1 binary refuses the two loosened
configurations outright (exit 78, the configuration floors), so the last two
rows, which show that each check alone refuses the parts, were measured with
the earlier binary, which accepted them. In those runs the fake gh's log file
was never created: a refused call reaches neither gh nor the rate-limit
refresh. The `guard` unit tests cover each check separately in the current
code.

### (b) Prose bodies are paced

`prose_bodies_are_spaced_30_seconds_apart_and_gets_use_the_read_bucket` replays
the same 44-call sequence with 4,096-byte prose bodies, which pass the guard:

- 22 POSTs ran from +0.3 s to +630.9 s: a span of 630.6 s, minimum gap
  30.000 s (the test requires at least 30 s less 1 microsecond). The requirement was at least 21 x 30 s = 630 s (10.5 min). The
  original sequence took 37.49 s for the same 22 POSTs.
- The first wait printed
  `GH-PACED WARNING [replay] write budget 1 per 30 s (burst 1) per host reached; sleeping 29 s`.
- Total sleep: 604.8 s. The 22 GETs ran from the READ bucket between the
  writes and were never charged as writes: the WRITE window held 22 tokens and
  the READ window 22 plus the 3 rate-limit refreshes.

`hourly_write_cap_holds` posts 31 writes in sequence. The first 30 run (one per
30 s). The 31st is refused under the default 900 s bound with
`write budget 30/hour per host reached (30 used in the last hour)`; with a
4,000 s bound it is admitted at +3,600.3 s, and no hour ever holds more than 30.

### (c) A depleted account blocks every API call

`low_account_budget_blocks_every_api_call_loudly` sets the snapshot to 900 of
5,000 core requests left (18%) with the reset 1,800 s away. A POST, a GET,
`pr view`, `search issues` and a GraphQL query are each refused with exit 75, and
gh is never started:

```text
GH-PACED WARNING [replay] account-wide core budget at 18% (900/5000 left until 11:34 AM ET); local read rates halved to 10/min and 250/hour
GH-PACED REFUSED [replay] account-wide core budget at 18% (900/5000 left), at or below the 20% floor; blocking until it resets
GH-PACED REFUSED [replay] the next slot is in 1800 s (at 11:34 AM ET), beyond GH_PACED_MAX_WAIT=900 s
GH-PACED REFUSED [replay] not running `api GET repos/o/r/issues/comments/1009` (exit 75)
```

A caller that allows a 3,600 s wait sleeps to the reset and then runs.
`half_account_budget_halves_local_rates` checks the 50% step: the READ budget
becomes 10/min and 250/hour, and the halved burst forces a wait.

Fleet read volume: four hosts at the default READ budget can make 4 x 500 =
2,000 paced gh calls an hour, 40% of the 5,000-request primary limit (80% if
every call made two requests). The incident's exhaustion came from traffic
outside any pacing; under gh-paced, the snapshot would have reported the low
remaining count and blocked these calls before the read-back that failed.

### (d) Where this lives

This section is the record. The tests above are part of `make validate`: the
step `gh-paced` / `test` in `validation/rust.dag.yaml` (reported as
`rust.gh-paced.test`) runs them, and two path rules in `scripts/validate.py`
select it. `rs/gh-paced/` selects the Rust gate and the Rust workspace tests;
`common/docs/gh-paced/` selects those plus the docs checks, because the binary
compiles its guides in with `include_str!`. gh-paced is deliberately not a
component in `validation/components.json`: every component there must name at
least one Python test file, and gh-paced has no Python side.

## The cooldown and the wait bound

After a pushback the cooldown is 900 s, and `GH_PACED_MAX_WAIT` also defaults to
900 s. A call made at the start of a fresh cooldown therefore needs a 900 s wait,
which is not more than the bound, so it **sleeps the full 15 minutes** and then
runs. It is refused only once the time already slept plus the remaining wait
exceeds the bound. This is by design: the request was "issue sleeps", and a
caller that would rather fail fast sets a smaller `GH_PACED_MAX_WAIT`. It does
mean an agent can appear to hang for 15 minutes after a pushback; the warning
line it prints first says so and gives the end time.

## Live smoke test

Run on 2026-10-05 against GitHub with the owner's personal account, through the
release binary, with a scratch state directory and a two-line `--real-gh` script
that calls the existing account shim. The shim itself was not modified.

| Time (ET) | Call | Result |
| --- | --- | --- |
| 03:49:23 | `api rate_limit` (no proxy) | exit 1: TCP connect failed ("network is unreachable"); nothing reached GitHub |
| 03:49:40 | `api rate_limit` | exit 0; core 5000/5000, graphql 5000/5000, search 30/30 |
| 03:49:56 | rate-limit refresh (`api rate_limit`, made by gh-paced) | parsed: core 5000/5000 left (100%) |
| 03:50:08 | `api repos/<owner>/agent-utils --jq .full_name` | exit 0, printed the repository name |

Three requests reached GitHub, 16 s and 12 s apart. The second call was run with
`GH_PACED_READ_PER_MINUTE=5 GH_PACED_READ_BURST=1`, so after the refresh took
the only READ token the GET had to wait. gh-paced printed
`GH-PACED WARNING [<account>] read budget 1 per 12 s (burst 1) per host reached; sleeping 12 s (next slot 3:50 AM ET)`
and the call took 12.8 s. `gh-paced status` afterwards showed the snapshot
(19 s old, core and graphql resetting at 4:49 AM ET) and the audit records
`exit`, `refresh`, `throttle`, `admit`, `exit`. The account had used none of its
primary allowance in that hour.

## Departures from the request, with reasons

1. **stdout is scanned only for `api --include` header blocks.** GitHub's
   errors arrive on gh's stderr; stdout carries the caller's data (`--json`,
   `gh api` bodies) that may legitimately contain "rate limit" or "abuse". For
   `api -i/--include`, whose status line and headers are on stdout, header
   blocks are read (403/429, `Retry-After`, `X-RateLimit-Remaining: 0`) and
   bodies are not. (Round 1 found that a `Retry-After: 3600` there was missed.)
   A header block counts only in the shape gh prints it: header lines and the
   closing blank line end in CRLF, while jq output uses LF. (Round 2 found that a
   `--jq .body` output holding a status line and `Retry-After: 99999` started a
   false cooldown.) Without `--paginate` only the first block is read, and a
   block cut off by the end of the output still counts. (Round 3 found that a
   body with CRLF header lines started a false cooldown, and that a cut-off
   block lost its `Retry-After`.)
2. **GraphQL is classified by its query.** `api graphql` with a readable
   `query` is READ; a `mutation`, or a query that cannot be read (from a file
   gh-paced cannot open, say), is WRITE. Treating every GraphQL call as WRITE
   would make read-only tooling unusable at one call per 30 s.
3. **List and view subcommands are split from writes** per command family
   (`label list` READ, `label create` WRITE; `gist view` READ, `gist create`
   WRITE; `extension list` READ, `extension install` WRITE).
4. **`auth git-credential store` and `erase` are LOCAL.** Only `get` returns a
   credential for a network operation; git calls `store`/`erase` after it, and
   they do not contact GitHub.
5. **Update notifiers are disabled for the child.** gh-paced sets
   `GH_NO_UPDATE_NOTIFIER=1` and `GH_NO_EXTENSION_UPDATE_NOTIFIER=1` unless the
   caller set them, because the release check is an unpaced request.
6. **Watch loops are charged, bounded, and fast ones refused.** `pr checks
   --watch` and `run watch` cost 20 tokens and are refused (exit 64) below a
   30 s interval unless `GH_PACED_ALLOW_FAST_WATCH=1`. Every `--interval`
   value must be a plain positive decimal integer; zero, a negative value, or a
   form such as `0x1e` is refused even with the override, because gh treats
   zero or a negative interval as no sleep at all. A watch is stopped at
   `floor((cost - 2) / requests per poll) x interval` seconds (TERM, KILL
   after 5 s, exit 75), with 2 tokens for startup and an estimated 4 requests
   per `run watch` poll (run, workflow, jobs, and a margin) and 2 per
   `pr checks --watch` poll: 120 s and 270 s at 30 s. (Round 1 found the
   earlier unbounded watch; round 2 found that `--interval -1` after a valid
   value was ignored by gh-paced but honoured by gh, and that 2 requests per
   `run watch` poll was too few.)
7. **`--limit N` costs ceil(N/100) tokens** on list and search commands, the
   number of 100-item pages it may fetch.
8. **`gh status` is READ with cost 10.** It makes several GraphQL and REST
   read requests; its GraphQL search draws on GraphQL points, not the REST
   search limit. (It was SEARCH with cost 3 until round 4's burst refusal made
   it unrunnable at the SEARCH burst of 2; see round 4.)
9. **Environment variables only tighten** a budget; a looser value is ignored
   with a warning. `GH_PACED_MAX_WAIT` and `GH_PACED_LOCK_WAIT` are the
   exceptions: they set how long the caller will wait, not how fast GitHub is
   called. Config-file values are
   clamped to GitHub's documented ceilings.
10. **stderr goes through a pseudo-terminal when it is a terminal**, so gh keeps
    its interactive behaviour while gh-paced scans the stream.
11. **A plain HTTP 403 has its own cooldown setting**
    (`plain_403_cooldown_secs`, default 900 s, as requested), but it has the
    same 900 s floor as the rate-limit cooldown. (Round 1 found it could be set
    to zero.)
12. **Exit statuses** beyond 75: 65 for the content guard, 64 for usage errors,
    70 for state errors, 78 for configuration errors (including a `--real-gh`
    that resolves to gh-paced), 127 when the real gh is missing.
13. **A corrupt state file is quarantined** to `<account>.json.corrupt-<secs>`
    (a hard link, with `-1`, `-2`, ... appended if that name exists) and
    replaced, by one atomic rename, with a recovery state: every class blocked
    for 3,600 s, a `cooldown_secs` pause, and every still-locked write lease
    restored. The block is a time (`blocked_until`), not a full window, so it
    does not shrink when a limit is raised later. The account is paused on that
    host for an hour. (Round 1 showed that the earlier empty buckets could
    reopen an exhausted hourly budget or erase a cooldown; round 2 showed that a
    crash between moving the file and saving the recovery state, or removing a
    tightened `GH_PACED_WRITE_PER_HOUR` after recovery, reopened the account
    early.)
14. **LOCAL calls are not audited**, to keep the log about GitHub traffic.
15. **GIT_CREDENTIAL is not blocked by the snapshot.** git operations do not use
    the API pools the snapshot reports; they keep their own bucket and the
    pushback cooldown still applies.
16. **Nested gh-paced** (an extension calling gh) skips its own parent's write
    slot only when it proves descent twice: the parent's nonce is in
    `GH_PACED_INFLIGHT_CHAIN`, and it holds the parent's locked open file, shown
    by a `flock` line with `WRITE` access in `/proc/self/fdinfo/<fd>`. Linux
    lists that line only for the open file description that took the lock. It
    refuses past 8 levels (exit 75). (Round 1 found the chain variable alone
    could be forged; round 2 found that redirecting stdin from the lease file
    could too.)
17. **Configuration cannot weaken the safety floors.** Cooldowns are at least
    900 s, blocking starts at 20% or higher, halving at 50% or higher, the body
    limit is at most 8,192 bytes and the base64 limit at most 1,000 characters,
    and the snapshot is refreshed at least every 300 s and 50 calls. A value
    outside its range exits 78. Only `GH_PACED_ALLOW_LARGE_BODY=1`, per call,
    loosens the guard.
18. **Writes whose body gh composes later are refused** (exit 65): editor,
    template, `--fill`, interactive prompts on a terminal, and `gist edit`
    without `--add`/`--remove`. The guard cannot see those bodies.
19. **Bare SHA lists count as base64.** Every block of consecutive lines that
    are each at least 20 base64-alphabet characters is counted as one run,
    whatever it contains, so 26 or more bare 40-character SHAs, one per line,
    exceed the 1,000-character limit. The request named only base64, but the
    detector cannot tell a digest list from a hex or lower-case encoding (round
    2 showed `aaaa` repeated 300 times, wrapped at 76 columns, passing). The
    same SHAs with a subject on each line are prose and count 40.
20. **`release create --notes-from-tag` is refused** (exit 65), like the other
    forms whose body gh composes: gh reads the tag annotation or commit message
    after the guard and sends it as the release body.
21. **Boolean flags are read for their value.** `--web=false`, `--editor=false`
    and `--fill=false` mean what they mean to gh, both for the refusals and for
    the web exemption.
22. **Every argument of an alias, extension or unknown command is inspected as
    body text**, flag-shaped or not (`--payload=<text>`, `--repo <text>`,
    `-- <text>`), and every occurrence of a repeated flag rather than only the
    last, because the expansion may pass any of them to a body flag. (Round 3
    found the last-occurrence pruning still applied to aliases.)
23. **The audit log drops the values of unknown flags.** `api repos/o/r
    --token=X` is recorded as `api <arg> --token`; the request asked for no
    secrets in the log, and gh-paced cannot know what an unrecognised flag
    carries. For the same reason a `gh api` call with an unrecognised flag has
    the command `api <unparsed>`, since its endpoint cannot be told apart from
    the flag's value. (Round 3 found `api GET CANARY` recorded for
    `api --token CANARY repos/o/r`.)
24. **A due refresh waits for READ room.** When the snapshot is due and READ
    has no token for the refresh, READ, SEARCH and WRITE calls wait (or are
    refused past `GH_PACED_MAX_WAIT`). Before round 2 the refresh was skipped
    and, after a pushback had discarded the snapshot, a WRITE or SEARCH could
    run with no account-wide numbers at all.
25. **The cooldown is also kept in its own file** (`<account>.cooldown`), merged
    on every load, so a damaged state file cannot shorten a long `Retry-After`
    pause. The request named one state file.
26. **A finished write keeps its slot while a descendant holds the lease.** gh
    may leave a background process holding the inherited lease. The wrapper
    then closes its own copy and leaves the holder record and lease file in
    place; a later caller reaps them once the lock is free. Before round 2 the
    slot was released while that process could still be writing.
27. **Zombie processes count as dead.** A process whose PID and start time match
    but whose state is `Z` or `X` no longer holds a refresh claim or a holder
    record, so a killed, unreaped refresher cannot block callers indefinitely.
28. **Every byte read from gh is delivered; reading after gh exits is
    bounded.** After gh exits, the reader stops at end of file, after 2 s of
    silence, 5 s after the exit, or after 64 MiB more (a background process may
    hold the stream open), and the writer is then waited for without a time
    limit. Output a background process writes after that cutoff is lost (a
    round-3 known gap). Before round 2 a slow consumer lost
    everything not delivered within 2 s (a mutant with the old cutoff delivered
    65,536 of 122,935 bytes).
29. **Snapshot directories are swept by ownership, not age alone.** See the
    content-guard summary above. Before round 2 the sweep ran only for calls
    that copied files, and could delete a live copy after 24 h.

## Review round 1 and the fixes

Codex (gpt-6.1-sol, reasoning effort ultra, read-only sandbox) reviewed
`fb96152e..c06243e7` and requested changes: 1 blocker, 15 major, 2 minor. Each
finding, its fix, and the test that fails without the fix:

| # | Finding | Fix | Test |
| --- | --- | --- | --- |
| 1 | GraphQL `-f query=` preferred over `--input` | every candidate document is inspected; `--input -` is WRITE and its stdin is buffered and replayed | `classify::graphql_*`, `cli::stdin_reaches_gh_untouched` |
| 2 | unknown command with `--help` was LOCAL | `--help` is LOCAL only after a known gh command | `classify` unit tests (`my-alias --help` is WRITE) |
| 3 | bodies gh composes later escaped the guard | `guard::uninspectable` refuses them (exit 65); implicit `gist create` stdin is a source | `guard` unit tests |
| 4 | files re-read by gh after the guard | private file copy (`snapshot.rs`); gh gets the copy | `snapshot` unit tests |
| 5 | first occurrence of a repeated flag used | costs take the most conservative value; the guard keeps the last occurrence, as gh does | `classify`, `guard` unit tests |
| 6 | base64 detection required a digit | any unbroken base64-alphabet run counts; multi-line blocks need upper case, `+` or `/` | `guard::base64_detection` |
| 7 | paginated write cost 1 | costs `paginate_cost` (10) | `classify::paginate_and_limit_costs` |
| 8 | unbounded watch | deadline from the purchased polls | `cli::watch_past_its_deadline_is_stopped` |
| 9 | cost above the hourly cap admitted | refused at once (infinite wait) | `budget` unit test |
| 10 | clock read before the lock | clock read after `flock` | `replay::time_is_read_after_the_lock_is_taken` |
| 11 | in-flight slot tied to the wrapper PID | lease file lock inherited by gh; nested exclusion needs the inherited fd | `cli::killed_wrapper_leaves_its_orphaned_gh_holding_the_write_slot`, `cli::nesting_needs_the_inherited_lease_not_just_the_chain` |
| 12 | corrupt state reset to empty buckets | full hourly windows, cooldown, restored leases | `state` unit test, `replay::corrupt_state_pauses_the_account_for_an_hour` |
| 13 | refresh charged after it ran; not rechecked after sleeps | claimed and charged inside the admission loop | `replay::refresh_requests_are_charged_before_they_are_sent`, `replay::feedback_is_rechecked_after_a_sleep` |
| 14 | `--include` headers on stdout ignored | stdout header blocks scanned for `api -i` | `cli::include_headers_on_stdout_set_the_cooldown`, `pushback` unit tests |
| 15 | configuration could weaken protections | floors in `config::floors`, out-of-range is exit 78 | `config` unit tests |
| 16 | audit kept query strings and alias arguments | endpoint normalised; unknown commands keep flag names only | `cli::query_string_secrets_stay_out_of_the_records`, `guard` unit tests |
| 17 | in-flight wait warned every 30 s | polls every 5 s and warns on every poll | `replay::in_flight_wait_warns_on_every_poll`, `cli::only_one_write_in_flight_per_account` |
| 18 | `status` took the lock and created files | reads the atomically replaced file without locking | `cli::status_takes_no_lock_and_creates_nothing` |

Seven of these tests were also checked by mutation: re-introducing the old
behaviour (nested exclusion on the chain alone, clock before the lock, no stdout
scan, no deadline, the orphan check by PID only, `status` taking the lock, and a
warning only on the first in-flight check) makes the named test fail.

## Review round 2 and the fixes

Codex (same model and settings) reviewed `fb96152e..671d4ceb`: 93 tests passed,
and it requested changes with 1 blocker, 13 major and 3 minor findings, plus
three goalpost items. Of the 18 round-1 findings it rated 8 fixed and 10 partly
fixed; every "partly" gap is one of the findings below, except two test-coverage
gaps (rows 18 and 19). Each finding, its fix, and the test that fails without
the fix:

| # | Severity | Finding | Fix | Test |
| --- | --- | --- | --- | --- |
| 1 | blocker | `run watch --interval 30 --interval -1` accepted at 30 s; gh honours `-1` and never sleeps | every `--interval` value must be a plain positive integer, else exit 64 | `classify::non_positive_or_unreadable_intervals_are_refused` |
| 2 | major | grouped shorthands (`pr list -dL1000`) hid the limit | pflag-compatible short-group parsing | `classify::grouped_shorthands_are_read` |
| 3 | major | boolean flags judged by presence (`--web=false`) | effective boolean values | `guard::uninspectable_reads_boolean_values` |
| 4 | major | `release create --notes-from-tag` passed uninspected | refused (exit 65) | `guard::notes_from_tag_is_refused` |
| 5 | major | flag-shaped alias arguments escaped inspection | every alias argument is body text | `guard::alias_flag_shaped_arguments_are_inspected` |
| 6 | major | an unknown `api` flag skipped pagination charging | pagination charged on every path | `classify::api_parser_follows_pflag_rules` and the paginate tests |
| 7 | major | wrapped lower-case base64 exempt | exemption removed (departure 19) | `guard::base64_detection` |
| 8 | major | lease descent forged by an independent open | `fdinfo` proof of the locked open file | `state::only_the_locked_open_file_proves_descent`, `cli::reopening_the_lease_file_does_not_prove_descent` |
| 9 | major | finish freed a slot a descendant still held | holder and file kept while locked | `cli::background_helper_keeps_the_write_slot` |
| 10 | major | recovery reopened early (crash mid-quarantine; limits raised later) | hard-link quarantine plus atomic save; `blocked_until`; cooldown file | `state::repeated_quarantine_keeps_every_damaged_file`, `state::cooldown_record_survives_a_damaged_state_file`, `state::damaged_cooldown_record_recovers_conservatively`, `budget::saturated_bucket_blocks_for_an_hour`, `replay::recovery_block_survives_raised_limits` |
| 11 | major | no READ room skipped overdue feedback for WRITE and SEARCH | wait for READ room | `replay::exhausted_read_budget_does_not_skip_overdue_feedback` |
| 12 | major | `run watch` makes at least 3 requests per poll, not 2 | 4 per poll plus 2 startup; `pr checks` 2 per poll | `classify::watch_loops_are_charged_and_fast_ones_refused` |
| 13 | major | stdout drained for only 2 s; scanning after forwarding | scan before queueing; complete delivery; late-signal abandon | `cli::slow_consumer_receives_every_byte` |
| 14 | major | unknown `api` flag values in the audit log | values redacted | `guard::unknown_flag_values_are_redacted` |
| 15 | minor | body lines that look like headers reopened header parsing | CRLF header-block rule | `pushback::jq_body_that_looks_like_headers_is_not_a_header` |
| 16 | minor | zombies counted as alive | `Z`/`X` are dead | `state::zombies_are_not_alive` |
| 17 | minor | sweep skipped file-free calls and judged by age alone | sweep on every paced call; lock, creator and age rules | `snapshot::sweep_removes_only_abandoned_snapshot_directories`, `snapshot::inherited_lock_outlives_the_wrapper_copy`, `cli::every_paced_call_sweeps_abandoned_snapshots`, `cli::background_helper_keeps_the_snapshot` |
| 18 | round-1 #8 gap | the watch test could not show the KILL escalation | fake gh that ignores TERM | `cli::watch_that_ignores_term_is_killed` |
| 19 | round-1 #13 gap | the refresh test checked totals, not the order | the fake gh records the saved READ window when the refresh is sent | `replay::refresh_requests_are_charged_before_they_are_sent` |

Goalpost items: the attached-shorthand guard case has full `BodySource`
equality again; the "no READ room, skip the refresh" exemption is gone (row 11);
and the wrapped-base64 exemption is gone (row 7).

Mutation checks for round 2: re-introducing the old behaviour makes the named
test fail for the `fdinfo` proof (row 8), the descendant-held slot (row 9), the
limits-independent block (row 10), the refresh wait (row 11), the 2 s drain
cutoff (row 13), three sweep mutants (no sweep in `run`, gh not inheriting the
snapshot lock, the sweep ignoring the lock; row 17), and the KILL escalation
(row 18: without it the test waited the fake gh's full 30 s).

After these fixes `cargo test -p gh-paced` runs 113 tests, all passing: 75
library, 24 CLI and 14 replay tests, against 93 at the round-2 head. The run
takes about 12.5 s of wall time, most of it the CLI tests' real child
processes (9.2 s).

## Review round 3 and the follow-up commit

Codex (same model and settings) reviewed `fb96152e..670eed40` and ran the
tests: 113 passed (75 library, 24 CLI, 14 replay). It requested changes with 1
blocker, 10 major and 2 minor findings. Of round 2's 17 findings it rated 10
fixed and 7 partly fixed, and all three goalpost items fixed. Of the 10 round-1
findings still open after round 2 it rated 4 fixed and 6 partly fixed.

Its goalpost assessment found no weakened assertion, no failure relabelled as a
pass and no deleted check. It answered "yes" on tolerances and exemptions for
four things: the watch documentation admitting requests beyond the charge, the
complete-header-block rule dropping interrupted signals, the 20-character
minimum line length for wrapped base64 (which has an accepting test), and the
post-exit output cutoffs. All four are in the known gaps below.

That was the last of the three review rounds. The commit after `670eed40` fixes
six findings and has **not** been reviewed by Codex:

| Severity | Finding | Fix | Test that fails with the old behaviour restored |
| --- | --- | --- | --- |
| blocker | `extension exec foo --help` was LOCAL, so it ran unpaced, unchecked and unaudited; gh passes `--help` on to the extension, which may ignore it | `--help` is free only on a known command path that does not run an extension | `classify::help_detection_is_not_fooled_by_a_flag_value` |
| major | `pr list --label -dL --limit 1000` cost 1: the value `-dL` was read as a group that swallowed the real `--limit` | recording a value no longer skips the token after it, so every token is still examined as a flag (current correction: that line now refuses outright, since the `-dL` reading leaves a limit without a number and an unpriceable limit is unbounded; `--label=-dL` keeps the label one word) | `classify::grouped_shorthands_are_read` (two mutants) |
| major | `pr list --limit=0x3e8` cost 1, but pflag parses Go base-0 integers (1000) | limits are parsed with Go's integer syntax: sign, `0x`/`0o`/`0b`, leading-zero octal, underscores | `classify::limit_values_are_read_as_gh_reads_them` (new) |
| major | an alias's repeated flag was pruned to its last occurrence (`my-alias --body=<10 KiB> --body=small`) | no last-wins pruning for an alias, extension or unknown command | `guard::alias_flag_shaped_arguments_are_inspected` |
| major | an unknown `gh api` flag's value became the audit `command` (`api GET CANARY` for `api --token CANARY repos/o/r`) | such a call is recorded as `api <unparsed>` with method and endpoint `<unparsed>`; refusal reasons keep only the flag name | `classify::paginate_and_limit_costs` (two mutants) |
| minor | `pr checks 1 --watch=false` was charged 20 and refused as a watch | the effective boolean value is used; the last occurrence wins (current correction: a watch now prices like every other priced flag, so any occurrence that's on keeps it on and only a single false is off) | `classify::watch_loops_are_charged_and_fast_ones_refused` |

Mutation checks: each fix was reverted on its own (8 mutants; two rows have
two) and its named test failed every time.

The same commit fixes a test flake. `snapshot::sweep_removes_only_abandoned_snapshot_directories`
failed in 1 of 8 parallel runs of the library tests on a host at a load average
of about 190, and never when run alone (0 of 25) or single-threaded (0 of 6).
Tests are threads of one process. A child that another test spawns
(`state::lease_lifetime_follows_the_open_file` spawns `sleep 2`,
`state::zombies_are_not_alive` spawns `true`) holds a copy of every descriptor,
close-on-exec ones included, until its exec, so a lock that the sweep test has
just released can still read as held. The fix is a test-only mutex,
`state::child_guard`, held by the two spawning tests until their child is
reaped and by the three tests that observe a release: the sweep test,
`snapshot::inherited_lock_outlives_the_wrapper_copy` and
`snapshot::copies_replace_the_paths_and_vanish_on_drop`. No assertion changed.
With the fix: 0 failures in 30 parallel runs. Production needs no change: a
directory kept because of such a transient holder is removed by a later sweep.

That inventory was accurate when it landed, and the runner tests arrived
beside it without joining it, which is why the same mechanism came back as a
measured race rather than load. A mutex only serializes the tests that hold
it, so the guard protected the snapshot tests against each other and against
state, and not against the descendant and drainer tests spawning `/bin/sh`
children, which are the spawns most likely to be mid-fork. Snapshot, state and
those runner tests together at 16 threads failed
`copies_replace_the_paths_and_vanish_on_drop` 2 times in 15, while the snapshot
tests alone passed 15 of 15; a full run also failed
`sweep_removes_only_abandoned_snapshot_directories`, because both assertions
are one fork descriptor copy wearing two shapes and neither release probe
waits on the condition. The wider audit in 0.11.0 found more than the two named
runner spawners, in both directions. The descendant and drainer tests hold
`child_guard` throughout now, as does the capture that claims not to spawn,
since its marker should report a regression rather than a lock test flaking
first. Two observers weren't covered either: a failed snapshot's drop probes
the lock it just released, with both error cases naming one directory, and
state recovery probes the dead lease the corrupt-state test dropped and could
restore it as a second running write. The descent test takes it too under the
contract's literal wording, and nothing else in the library reaches a spawn,
because the editor guard, the wrapper and the interactive runner have no
library tests. Integration threads matter in the same way, but only one test
needed work there. Replay forks nothing and conformance and gh-team hold no
lock in the test process, while the cli sweep was the one one-shot observer the audit
found, so it waits for the released lock to read free under a shared probe before
asking a call to sweep, since the guard isn't reachable there and guarding every
spawn would serialize the file. That claim wasn't whole, and the correction
belongs here: the audit missed `background_helper_keeps_the_snapshot` two tests
below the sweep, a third family in which a one-shot probe races an expiry rather
than a release, and five late-signal sites carrying six tests, with the
stopped-reader late test a seventh neighbour. Four fixed windows and a 100 ms
loop remained beside them until 0.13.0 redesigned those too. Account-lock tests didn't need nothing either, because gh-paced polls
those locks only within a bound the test chose. The 0.12.0 round in the summary
synchronizes on the exit and the reap and gives lock holders a child of their
own. Snapshot, state and runner together at 16 threads passed
30 of 30 after the fix, and the integrated run repeated the sweep beside the
filename search 15 times at 16 threads without a failure. The mutex is the
proof rather than the repetitions, though, since a race that failed 2 in 15
can't be proved gone by counting clean runs. Production still isn't affected,
because a later sweep takes the directory.

Known gaps from round 3, not fixed, all listed in the user guide's
Limitations. Line numbers refer to `670eed40`.

- Watch per-poll charges are estimates with no enforced request bound
  (major, `classify.rs:709`).
- A detected pushback is recorded only after gh's output has been delivered,
  so a consumer that stops reading delays the cooldown for other calls (major,
  `runner.rs:670`).
- A late signal waits for a blocked write: the writer thread holds Rust's
  stderr lock inside `write_all`, and the warning needs the same lock. Codex
  reproduced this; KILL still works (major, `runner.rs:452`).
- After gh exits, reading stops after 2 s of silence, 5 s, or 64 MiB, so a
  descendant that writes later loses that output and any pushback text in it
  (major, `runner.rs:394`).
- Base64 wrapped at fewer than 20 columns is not detected: `"aaaa"` repeated
  300 times and wrapped at 16 columns passes (major, `guard.rs:932`).
- A genuine header block cut off before its blank line loses its
  `Retry-After`; gh's stderr text usually still gives the 900 s floor (major,
  `pushback.rs:193`).
- A response body containing a CRLF header block can start an unneeded
  cooldown, which errs on the safe side (minor, `pushback.rs:199`).
- No test injects a crash between quarantine and the recovery save (round 2,
  row 10); that path was checked by tracing the operations only.

## Round-3 known gaps: what changed before round 4

The commit for round 4 fixes four of the six documented-gap majors and the
CRLF-body minor, and keeps two majors as documented gaps. Each fix has a test
that fails on the code before the fix (`6a37760b`, run from an export with the
new test copied in) and passes after it.

| Round-3 gap | Now | Test that fails before the fix |
| --- | --- | --- |
| Watch charges are estimates | kept: gh-paced sees the command line and output, not the requests gh makes per poll; only GitHub can count them. The guide says so | none |
| Pushback recorded only after delivery | fixed: the reader calls a hook as soon as the scanner's signals change, before queueing the chunk; the hook extends the `<account>.cooldown` sidecar under the state lock, and every load takes the later of the sidecar and the state file | `cli::pushback_is_recorded_before_output_is_delivered` (stderr text with 1 MiB unread after it; `--include` header with 1 MiB body unread) |
| Late signal waits for a blocked write | fixed: the tee writers use `write(2)` on descriptors 1 and 2 directly, without the standard library's stream locks, and after a late signal gh-paced's own messages get a 2 s deadline. A terminal's INT after gh exits now also ends gh-paced (it used to be ignored, being terminal-generated) | `cli::late_signal_ends_gh_paced_while_the_consumer_is_stalled`, `cli::terminal_interrupt_after_gh_exits_ends_gh_paced` |
| Post-exit cutoffs lose a descendant's later output | kept: gh-paced cannot know whether a process gh started will write again, and waiting for end of file would hold gh's exit status until, for example, a `--web` browser closes. Relaying it would need a drainer process that outlives gh-paced, which is not a small change | none |
| Base64 wrapped under 20 columns | fixed: consecutive base64-alphabet lines of one width (the last may be shorter) form a block at any width | `guard::base64_detection` (16- and 8-column wrapping) |
| Cut-off header block loses `Retry-After` | fixed: without `--paginate` the first block counts however it ends; with `--paginate` a block holding at least one CRLF header line counts at the end of the output | `pushback` unit tests (`single_response_reads_only_the_first_block`, the cut-short case) |
| CRLF body starts an unneeded cooldown (minor) | fixed without `--paginate` (only the first block is read); still possible with `--paginate`, where page boundaries look the same | `cli::include_body_with_crlf_headers_starts_no_cooldown` |

Correction after round 4: three of the "fixed" labels above were overstated.
The cut-off header fix still dropped a last status or header line that the
stream ended without a line ending; the late-signal fix still let the final
messages block when gh itself had died by a signal; and the under-20-column
base64 fix covered one fixed width only, so alternating 16- and 12-column
wrapping still hid an encoding. Round 4 found all three; each is fixed below.

Remaining caveats, in the guide: a signal sent while gh runs goes to gh, so if
gh exits with the consumer stalled gh-paced waits for a second signal; a signal
in the milliseconds between gh's exit and gh-paced noticing it has no effect;
the equal-width rule also refuses long lists of equal-width tokens (143 or
more 7-character short SHAs, or 251 or more 4-digit numbers, one per line).

After the follow-up commit (`6a37760b`) `cargo test -p gh-paced` ran 114
tests, all passing: 76 library, 24 CLI and 14 replay, in 12.6 s of wall time,
9.2 s of it the CLI tests. After the commit for round 4 it runs 119 tests, all
passing: 77 library, 28 CLI and 14 replay, in 12.5 s of wall time. The five new
tests are `pushback::single_response_reads_only_the_first_block` and the four
`cli` tests named in the table above.

## Round 4 and what changed before landing

Round 4 reviewed `b7f65483` (rebased onto agent-utils main `abc75c70`) and
returned CHANGES REQUESTED: 1 blocker, 13 majors and 1 minor. Its goalpost
assessment found no weakened assertion; it rejected the requirement-level
exemptions the earlier commit had documented instead of fixing (burst debt,
watch estimates, descendant cutoffs, varying-width base64). The landing commit
fixes every finding except one half of a major, which stays a documented gap.
(Round 5 disagreed: it judged findings 5, 6, 11, 12 and 13 only partly fixed.
See round 5.)
Each fix has a test that fails on the code before the fix (an export of
`b7f65483`, or the tree just before that fix, with the new test copied in) and
passes after it.

| Round-4 finding | Now | Test that fails before the fix |
| --- | --- | --- |
| blocker: an alias beneath a group (`issue publish --help`) was LOCAL, so its body escaped | an unknown word beneath one of gh's groups, `extension exec` and `copilot` are opaque WRITE, `--help` included, with every argument inspected and redacted | `classify::compound_aliases_and_passthrough_commands_are_opaque`, `guard::opaque_commands_beneath_known_families_are_inspected_and_redacted` |
| major: a cost above the burst was admitted on a full bucket | refused before gh runs (exit 75) unless it is a watch; the halved burst applies when the account-wide budget is low | `cli::a_call_costing_more_than_the_burst_is_refused_before_gh_runs` |
| major: a `--` taken as a flag value hid later cost flags; `--label -L50001` charged 501 | half fixed: classification reads past every `--`. Kept: a value shaped like `-L<n>` is still read as a limit and refused, since gh-paced does not model which flags take values; the guide gives the `--label=-L50001` workaround | `classify::a_double_dash_flag_value_does_not_hide_later_flags` |
| major: opaque commands beneath known families were scanned with the family's flag table | they use the generic table (every argument is body text, no last-wins) and the audit keeps flag names only | `guard::opaque_commands_beneath_known_families_are_inspected_and_redacted` |
| major: an alias expansion's `--input -` body was never seen | gh's `config.yml` aliases are expanded as gh does and the expansion's body sources are checked, stdin included | `cli::an_alias_expansion_has_its_body_inspected`, `alias` unit tests |
| major: base64 wrapped at varying narrow widths was missed | a block of lines of 4 or more characters that each mix upper and lower case counts together | `guard::varying_narrow_wrapping_is_detected` |
| major: a last status or header line without a line ending was dropped | single-response mode reads an unterminated last line | `pushback::single_response_reads_an_unterminated_last_line` |
| major: a late signal still blocked when gh had died by a signal | every message after a late signal has the 2 s stderr deadline, however gh ended | `cli::late_signal_after_gh_died_by_a_signal_still_bounds_the_pushback_banner` |
| major: a stalled stderr consumer held the account lock | messages decided under the lock are queued and printed after it is released; the lock wait is bounded by `GH_PACED_LOCK_WAIT` (default 30 s, then exit 70) | `cli::a_stalled_stderr_consumer_never_holds_the_account_lock`, `cli::a_lock_held_too_long_fails_instead_of_hanging` |
| major: a consumer that went away was hidden from gh | the copy stops and gh's end is closed, so gh's next write gets EPIPE/SIGPIPE as without gh-paced | `cli::a_consumer_that_goes_away_is_passed_on_to_gh` |
| major: interactive `issue create` and `pr merge` were refused | allowed; gh's editor is pointed at `gh-paced --edit-guard`, which runs the user's editor and checks the saved text | `cli::interactive_issue_create_and_pr_merge_run_on_a_terminal`, `cli::text_written_in_the_editor_is_checked` |
| major: watch requests were unbounded by their charge | watches are refused (exit 64) unless `GH_PACED_ALLOW_WATCH=1`; the refusal points at polling with plain paced calls | `cli::a_watch_without_the_opt_in_is_refused_before_gh_runs`, `classify::watches_need_an_explicit_opt_in` |
| major: descendant cutoffs discarded later output and pushback | a stream still open after the cutoffs is handed to a `gh-paced --drain` process that copies it to EOF and scans stderr for pushback, recording the cooldown | `cli::late_output_after_a_quiet_spell_is_delivered_and_scanned`, `cli::late_output_past_the_elapsed_cutoff_is_delivered` |
| major: `--paginate=false` and `--include=false` were read as true | API booleans follow pflag's value parsing and last-wins (current correction: that reading didn't survive the priced-flag rule — `--paginate` and `--slurp` are on when any occurrence is on, so `--paginate --paginate=false` costs 10, while `--include` alone keeps pflag's last occurrence because it describes output rather than pricing the call) | `classify::api_booleans_honour_explicit_false_values` |
| minor: help said gh-paced never reads or prints a token | help rewritten to say that output, including credentials gh prints, passes through, and what the audit holds | none (text only) |

Found while fixing these, not by the review: the burst refusal made `gh status`
(SEARCH, cost 3, burst 2) exit 75 on every call. It is now READ with cost 10,
the READ burst (`cli::gh_status_runs_at_the_default_budgets`, which exits 75
before the fix).

Gaps kept, each stated in the guide's Limitations: the `-L<n>` flag-value case
above; extensions that call the API through a library; the base64 shapes'
blind spots; aliases charged one WRITE token whatever they expand to, with no
extra charge for a `--paginate` inside (fixed in round 5); prompt-typed titles and template
defaults the editor guard never sees; the write slot held while the user edits;
watch estimates under the opt-in; `gh status` request counts growing with
notifications; and the drainer's limits (a phrase split across the handoff, no
stdout scan after it, no audit record, interleaving with gh-paced's final
messages, and lost output with a warning when the drainer cannot start).

## Round 5 and what changed

Round 5 reviewed `0db8f2a6` and returned CHANGES REQUESTED: 1 blocker and 18
majors. Three of them (the blocker and two majors) came from one cause:
gh-paced classified and guarded the command line the caller typed, while gh
ran whatever its alias expanded to. They are fixed by changing the design, not
by patching each case.

**gh-paced now resolves gh's aliases itself and runs gh with the expansion.**
It reads gh's `config.yml` (`GH_CONFIG_DIR`, else `$XDG_CONFIG_HOME/gh`, else
`~/.config/gh`), finds the command word the way cobra does (skipping flags and
the values they consume), applies gh 2.97's rules for which names can be
aliases (not a built-in command, extensions win over aliases, `co` defaults to
`pr checkout` when no alias is set), and expands nested aliases up to 5 deep.
The fully expanded argv is what is classified, snapshotted, guarded, audited
and passed to gh (gh still reads its configuration again when it runs; round 6
declares a change in between out of scope, see below). A `!` shell alias is passed to gh as typed and stays opaque WRITE, with
every argument inspected, because gh runs it with `sh -c`.

Doubt refuses. The YAML reader is a subset of libyaml: any construct it does
not handle (tags, anchors, a key spanning lines, a file over 1 MiB, invalid
UTF-8) makes the whole file unreadable, and then any command whose first word
could be an alias is refused with exit 78; commands whose first word is one of
gh's built-in commands still run. (Round 7 showed that built-in words can be
aliases too in a file gh-paced cannot read; every command is now refused then,
see round 7.) A loop, nesting deeper than 5, or a command
word gh-paced cannot place with certainty is refused (exit 64). A wrong guess
in the other direction (reading a name as an alias that gh would not) changes
only what runs, and that is what was classified.

| Round-5 finding | Now | Test that fails before the fix |
| --- | --- | --- |
| blocker: an alias to a watch (`w: run watch 99`) bypassed the watch opt-in | the expansion is classified, so it is refused (exit 64) without `GH_PACED_ALLOW_WATCH=1`, and with it gh receives `run watch 99 ...` | `cli::an_alias_to_a_watch_loop_is_refused_like_the_watch` |
| major: valid YAML (flow mappings) and aliases after flags (`issue -R o/r upload`) hid write bodies | flow mappings, block scalars and quoted folding are read; the command word is found past flags; unreadable YAML refuses possible aliases | `cli::flow_mapping_aliases_and_aliases_after_flags_are_found`, `cli::an_unreadable_gh_configuration_refuses_only_possible_aliases` (renamed in round 7, see there), `alias` unit tests |
| major: an alias's body file could change after the check | gh receives the expansion with the body file replaced by its snapshot, like a typed command | `cli::an_alias_expansion_has_its_body_inspected` (rewritten, below) |

The other 16 majors are not fixed in this commit and stay open: pagination
whose real request count exceeds its charge; the editor resetting the size
allowance; single-case base64 such as 1,200 `A`s wrapped at varying widths; a
lock timeout dropping an observed cooldown; drainers inheriting descriptors;
the drainer losing a pushback phrase split across the handoff; unbounded pipe
readers in the rate-limit refresh; a failed refresh keeping a stale healthy
snapshot; wall-clock steps refilling budgets; `GH_PACED_MAX_WAIT` counting
requested sleeps rather than elapsed waiting; a 1e308 duration in the config
panicking; `--label -L50001` charged as a limit; `--json --json=false`
leaving a stdin source; `--editor` forms refused; a refused edit copied
without a size bound; and terminal window size not passed on.

Test changes: `cli::an_alias_expansion_has_its_body_inspected` was rewritten.
It used to assert that gh-paced checked the expansion's body while gh received
the alias name. It now asserts what gh receives: the expanded argv
(`api -X POST repos/o/r/issues/7/comments --input -`), and for a `--body-file`
alias, a snapshot path instead of the original file. Its refusals are kept
(oversized stdin and a 15,000-byte file both exit 65, the second with
`content guard: write body is 15000 bytes`). The guard's separate
alias-expansion path (`expansion_sources`) is removed, since the expansion is
now the command line. The five round-4 `alias` unit tests are kept, with
two expectations changed to follow gh: an empty `config.yml` now yields gh's
default alias `co: pr checkout` (go-gh's fallback when no alias is set)
instead of none, and an alias loop is now refused instead of expanding until
the depth limit. The other changes in them are the new return types. No other
existing assertion changed.

gh reads `config.yml` and its extensions directory again when it runs. Round 6
showed that this matters for expanded aliases too, and the coordinator
declared it out of scope; see round 6.

## Round 6 and what changed

Round 6 reviewed `24f7842b` and returned CHANGES REQUESTED: 4 blockers, 3
majors and 1 minor. Three blockers and all three majors were places where
gh-paced read gh's aliases differently from gh. The fix follows the round-5
rule: where gh-paced cannot be sure what gh reads, it refuses.

| Round-6 finding | Now | Test (the CLI tests fail on `24f7842b`'s `alias.rs`) |
| --- | --- | --- |
| blocker: a `config.yml` with NEL (U+0085) line breaks or a second byte order mark was read as one line by gh-paced and as several by gh, so gh could run an alias gh-paced never saw | gh-paced refuses to read any configuration holding NEL, LS (U+2028), PS (U+2029), a byte order mark after the first character, a control character, U+FFFE/U+FFFF, or a `---`/`...` document marker after the first setting: possible aliases exit 78 | `cli::a_configuration_with_line_breaks_gh_reads_differently_is_refused` |
| blocker: a quoted alias name with a space in its last word (`"issue 'publish hidden'"`) runs in gh as `gh issue publish`, because cobra names a command by its `Use` up to the first space | the name is placed under its first word, as cobra does; if gh also has a command of that word (a built-in or an extension), which one cobra finds first is not known, so it is refused (exit 64); a name with an empty first word is ignored, as gh cannot invoke it | `cli::an_alias_name_with_a_space_runs_as_its_first_word`, `alias::an_alias_word_with_a_space_runs_as_its_first_word` |
| blocker: a `GH_CONFIG_DIR` that is not UTF-8 was treated as unset, so gh-paced read `~/.config/gh` while gh read the other directory | a non-UTF-8 `GH_CONFIG_DIR`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME` or `HOME` makes the configuration unreadable: possible aliases exit 78 | `cli::a_gh_config_dir_that_is_not_utf8_refuses_possible_aliases` (renamed in round 7, see there), `alias::a_lookup_variable_that_is_not_utf8_makes_the_configuration_unreadable` |
| blocker: gh reads `config.yml` again after admission, so a file rewritten while the call waits can make gh run something else, expanded aliases included | out of scope, by coordinator decision (below); no code change | none |
| major: plain YAML scalars starting with `-`, `?` or `:` followed by a non-blank (`-x: issue list`) were unreadable, so valid gh configurations refused | read as libyaml reads them in block context | `cli::aliases_starting_with_dash_question_or_colon_are_read`, `alias::reads_plain_scalars_starting_with_dash_question_or_colon` |
| major: an alias named like an installed extension was refused, while gh runs the extension | the extension runs (not treated as an alias) when gh-paced is sure gh registers its extensions; gh registers none when one entry of the extensions directory fails to load, so this needs every `gh-*` entry to be a symbolic link or a directory without `manifest.yml`; otherwise the alias is still refused (exit 64) | `cli::an_extension_runs_instead_of_an_alias_of_its_name`, `alias::an_extension_runs_instead_of_an_alias_of_its_name` |
| major: an alias gh would reject for its arguments was refused with a reason quoting the expansion, which can hold a body, into stderr and the audit log | the reason names the alias only | `cli::a_refused_alias_keeps_its_expansion_out_of_the_records`, `alias::a_refusal_does_not_repeat_the_expansion` |
| minor: `classify --help` said every refusal a real run makes is shown; the user guide still said ordinary aliases get opaque redaction | the help names the refusals classify computes and those only a real run makes (content 65, budget and wait 75, unreadable configuration 78); the guide says an expanded alias is recorded with its expansion's redactions | none (text) |

**Out of scope: gh reading its configuration again.** gh-paced reads gh's
`config.yml` and extensions directory once, before admission. gh reads both
again when it runs. Anything that changes them in between, such as a process
rewriting `~/.config/gh` while a call waits for a slot, can make gh run a
command other than the one gh-paced classified and guarded: a different
expansion of a name gh-paced expanded, an alias that shadows a command
gh-paced passed through, or a changed shell alias. gh-paced paces well-meaning
agents; a process rewriting gh's configuration under a waiting call is not in
its threat model, and gh-paced makes no guarantee about it.

The same commit addresses five round-5 majors (finding numbers from the
round-5 report). Round 7 found that three of them are fixed only in part:
F5 (a title gh prompts for is still outside the shared allowance), F6
(lower-case standard base64 still escapes the varying-width rule) and F14
(the `Retry-After` cap shortened a valid server wait; round 7 below replaces
it). F16 and F18 are fixed.

| Round-5 finding | Now | Test |
| --- | --- | --- |
| F5 (partial): the editor reset the size allowance, so a call could send 8 KiB on its command line and 8 KiB more from the editor | the wrapper passes the bytes the arguments used (`GH_PACED_BODY_BYTES_USED`) to the editor shim, and all files saved in one editor session are checked together against one `max_body_bytes` | `guard::editor_text_shares_the_allowance_with_the_arguments`, `cli::text_written_in_the_editor_is_checked` (extended) |
| F6 (partial): single-case base64 (1,200 `A`s) wrapped at varying widths passed | a line counts toward the varying-width block when it holds an upper-case letter or repeats one character | `guard::varying_narrow_wrapping_is_detected` (extended) |
| F14 (partial): a duration of 1e308 in the config panicked | `cooldown_secs`, `plain_403_cooldown_secs`, `max_wait_secs`, `min_watch_interval_secs` and `GH_PACED_MAX_WAIT` must be at most 604,800 s (7 days), the rate-limit refresh timeout at most 3,600 s, and a `Retry-After` is capped at 86,400 s (that cap is replaced in round 7) | `config::durations_must_be_representable`, `pushback::a_huge_retry_after_is_capped_not_infinite` |
| F16: `workflow run --json --json=false` kept a stdin source | the last `--json` occurrence decides | `guard::a_later_false_json_flag_drops_the_stdin_source` |
| F18: the copy kept of a refused edit had no size bound | at most 1 MiB is kept, and the refusal says the rest was not copied | `editor::refused_text_is_kept_up_to_a_bound` |

Test changes in this commit:

- `cli::text_written_in_the_editor_is_checked`: the expected refusal for a
  20,000-byte edit is now `write body is 20005 bytes across 1 source(s)
  (including 5 bytes given on the command line)`, because the 5-byte title now
  counts (F5). The test also gains the shared-allowance cases.
- `alias::uncertain_names_are_refused`: the extension case is built with
  `certain: false`, the case where gh may register no extension, so its
  refusal is still asserted; a `certain: true` extension now runs instead.
- `alias::loads_aliases_and_extensions_from_disk`: `myext`, a directory
  extension without `manifest.yml`, is now not an alias (gh runs the
  extension) instead of refused. The test adds the cases that keep it refused:
  a binary extension's `manifest.yml`, and a regular file, among the entries.
- `tests/replay.rs`: the two hand-built wrapper options gain
  `body_bytes_used: 0`; no assertion changed.

No other existing assertion changed.

Still open from round 5 (11 majors, finding numbers from the round-5 report):
F2 pagination whose real request count exceeds its charge; F7 a lock timeout
dropping an observed cooldown; F8 drainers inheriting descriptors; F9 the
drainer losing a pushback phrase split across the handoff; F10 unbounded pipe
readers in the rate-limit refresh; F11 a failed refresh keeping a stale healthy
snapshot; F12 wall-clock steps refilling budgets; F13 `GH_PACED_MAX_WAIT`
counting requested sleeps rather than elapsed waiting; F15 `--label -L50001`
charged as a limit; F17 `--editor` forms refused; F19 terminal window size not
passed on.

## Round 7 and what changed

Round 7 reviewed `0042a521` and returned CHANGES REQUESTED: 2 blockers and 5
majors. The coordinator approved a narrow round 8 scope: the two blockers, the
`Retry-After` major, and wording. Both blockers let a command run without
pacing; the `Retry-After` cap let calls through before the server's wait ended.

| Round-7 finding | Now | Test (fails on `0042a521`) |
| --- | --- | --- |
| blocker: with an unreadable `config.yml`, `gh help` ran free, but gh adds its `help` command after the aliases, so an alias named `help` (`help: !!str 'run watch 99 --interval 1'`) ran a watch loop with no admission | when gh's configuration cannot be read, every command word is refused (exit 78), gh's own commands, `help`, `__complete` and extensions included; only a line naming no command (`gh`, `gh --version`, `gh --help`) runs | `cli::a_help_alias_in_an_unreadable_configuration_is_refused`, `alias::an_unreadable_configuration_refuses_every_command` |
| blocker: when the configuration could not be read, the "gh registers its extensions" certainty was lost and an extension name ran free, but gh registers no extensions when one entry (such as a stray regular file) fails, and then an alias of that name runs | same rule: no command word runs when the configuration cannot be read, so the extensions directory is not consulted then | `cli::an_extension_name_in_an_unreadable_configuration_is_refused` |
| major: the 86,400 s `Retry-After` cap shortened a valid two-day wait | a `Retry-After` is honoured in full up to 31,536,000 s (365 days); a longer or unrepresentable value starts a cooldown with no end time (`until` is the largest finite double, `f64::MAX`), so every paced call is refused (exit 75) and the message, the banner and `status` say a person must remove `<account>.cooldown` and the `cooldown` entry of `<account>.json` | `pushback::a_long_retry_after_is_never_shortened`, `cli::a_long_retry_after_is_never_shortened` |
| minor: four statements that the command checked is the command gh runs, the `classify --help` list for exit 78, and the user guide's unreadable-configuration bullet | each now says gh reads `config.yml` again and a rewrite during the call is not guarded against; `classify --help` lists exit 78 for every command under an unreadable configuration; the guide states the refuse-every-command rule | none (text) |

**Why every command, not a list of risky words.** gh-paced cannot know what an
unreadable file holds. In gh 2.97, cobra adds `help`, `__complete` and
`__completeNoDesc` after the aliases, so an alias can take those names; an
alias name quoted to include a space (`'pr x'`) adds a second command named
`pr`, which can shadow the built-in; and an extension name runs as an alias
whenever gh registers no extensions. Any command word can therefore run as an
alias. **Cost:** while `config.yml` (or a lookup variable) is unreadable,
`gh auth git-credential` is refused too, so git cannot use gh as its credential
helper, and so is `gh alias delete`, which could have repaired the file. The
refusal names the file, so the fix is to correct it or the variable.

**Why no end time, not a cap.** The coordinator ruled that a server-requested
wait is never shortened, and a cap that sleeps less would shorten it. A wait
past `GH_PACED_MAX_WAIT` already refuses rather than sleeps, so a cooldown
with no end refuses every paced call. Unpaced commands (help, `--version`)
still run. 365 days is far past any wait GitHub sends, so a value above it is
treated as a malformed or hostile header that only a person should clear. The
value round-trips through the JSON state files (the CLI test reads `f64::MAX`
back from both `<account>.json` and `<account>.cooldown`), `status` shows `no end time` and a null
`remaining_secs`, and time formatting shows `a time too far off to show`
instead of a garbage date.

Test changes in this commit, each stricter than before:

- `alias::an_unreadable_configuration_refuses_only_possible_aliases` became
  `an_unreadable_configuration_refuses_every_command`. `pr view 1`, `api` and
  `myext x` were `NotAlias` and are now refused (config); `upload` and
  `issue upload` stay refused; `help`, `help run`, `__complete pr`,
  `auth git-credential get` and `-R o/r pr view 1` are added as refused; `""`,
  `--version` and `--help` are asserted to still run.
- `alias::a_lookup_variable_that_is_not_utf8_makes_the_configuration_unreadable`:
  `pr view 1` was `NotAlias` and is now refused; `help` is added as refused
  and `--version` as running.
- `alias::loads_aliases_and_extensions_from_disk` (unreadable part): `myext`
  was `NotAlias` and is now refused; `pr view 1` is added as refused.
- `cli::an_unreadable_gh_configuration_refuses_only_possible_aliases` became
  `an_unreadable_gh_configuration_refuses_every_command`: `pr view 1` exited 0
  and started gh; it now exits 78 with the same stderr check as `up`, and gh
  never starts. The case that still runs is `--version` (exit 0, one start).
  The ambiguous-flag case is unchanged.
- `cli::a_gh_config_dir_that_is_not_utf8_refuses_possible_aliases` became
  `a_gh_config_dir_that_is_not_utf8_refuses_every_command`: the passed-through
  command exited 0 with one gh start; it now exits 78 and gh never starts.
- `pushback::a_huge_retry_after_is_capped_not_infinite` became
  `a_long_retry_after_is_never_shortened`: 400 nines and `1e400` asserted the
  86,400 s cap and now assert a cooldown with no end time; 172,800 s and
  31,536,000 s are added and asserted to be kept exactly.

No other existing assertion changed.

Left open by the round-8 scope (coordinator decision): the binary-extension
over-refusal, the U+2028 refusal of gh-written configurations, and the F5 and
F6 remainders (all listed under Open items).

## Round 8 and what changed

Round 8 reviewed `62ae6a0c` and returned CHANGES REQUESTED: 1 blocker and 3
minors (all wording). The blocker is older (unchanged since `0042a521`). The
coordinator approved a narrow round 9: the blocker in its fail-closed form,
and the wording.

| Round-8 finding | Now | Test (fails on `62ae6a0c`) |
| --- | --- | --- |
| blocker: a header line of 8,192 bytes or more was dropped, so `Retry-After: ` followed by 9,000 zeros and `172800` (two days) left the 429 without its wait and recorded the 900 s floor; an over-long unrelated header before a valid `Retry-After: 172800` did the same. With `--paginate` the block was dropped and no cooldown started at all | a header line that reaches 8,192 bytes inside a 403 or 429 block starts a cooldown with no end time (`f64::MAX`), the same state as a `Retry-After` over 365 days; the banner and the refusal name `<account>.cooldown` and the `cooldown` entry of `<account>.json`. gh-paced does not try to parse the long value. A status line that long (a long HTTP/1.1 reason phrase) still opens its block. On stderr, a `Retry-After` whose digits run past the 4,096 bytes kept between reads does the same | `cli::a_retry_after_with_leading_zeros_never_shortens_a_wait`, `cli::an_overlong_header_before_retry_after_never_shortens_a_wait` (each in both modes; on `62ae6a0c` the first mode run, without `--paginate`, records 900 s, and with `--paginate` first no cooldown is recorded), `pushback::an_overlong_header_line_never_shortens_a_wait`, `pushback::an_unreadable_stderr_retry_after_never_shortens_a_wait` |
| minor: "gh never sees the alias name" (help text, quick start) is wrong for a shell alias, which is passed to gh by name | both say it holds for ordinary aliases, and that a shell alias is passed by name, charged one WRITE, and what its shell command sends is checked only if the `gh` it runs is gh-paced | none (text) |
| minor: the user guide's "one allowance for the whole call" | the guide says the editor text shares the allowance with the arguments, files and stdin, and that a prompted title, and a second editor opening in the same call, are not counted together | none (text) |
| minor: the user guide's varying-width base64 rule said "both upper- and lower-case letters" | the guide states the rule the code applies (an upper-case letter, or one repeated character, on each line) and its limit: lower-case-only text wrapped at varying widths under 20 columns is not counted | none (text) |

**Rules of the over-long-line check.** The rule follows the coordinator's
fail-closed form. Without `--paginate`, the long line in a 403 or 429 block
commits the block and ends reading, as any line of another shape does there;
the cooldown has no end time whatever came before. With `--paginate`, reading
continues, and the block counts only if the long line ends in CR LF (as every
header gh writes does). A long line ending in a bare LF is body text and drops
the block, as a short one does. In any other block (a 200, say), a long line
ends the block, as before. 503 is not included: GitHub sends `Retry-After`
with 403 and 429, the coordinator's rule names those two, and a 503 never
started a cooldown by itself. A 503 whose `Retry-After` is readable still
starts one, through the existing "any `Retry-After`" rule, so a 503 whose
`Retry-After` sits in an over-long line is a case where a server wait is not
honoured (listed under Open items). Round 9 found two more, fixed in round 10
(see "Round 9 and what changed"), and the residual cases left after them are
listed under Open items too; this paragraph's earlier wording, "the one
remaining case", was wrong.

**The stderr rule.** The stderr scan keeps the last 4,096 bytes between reads,
and a `Retry-After` value still running at the end of what is held is read
again with the next read while its name is within those bytes. Past that, the
remaining digits would arrive without the name. The scan now marks that case,
and the verdict gives a cooldown with no end time. One read that holds the
whole value is parsed in full (9,000 zeros then `172800` read as 172,800 s).

Test changes in this commit:

- `pushback::single_response_reads_only_the_first_block`: the over-long-line
  case keeps its assertion (the 429 is read and nothing after the long line
  is) and adds one: the verdict now has no end time.

No other existing assertion changed.

## Round 9 and what changed

Round 9 reviewed `2ffcbaa1` and returned CHANGES REQUESTED: 3 blockers and 2
minors. One blocker was new in `2ffcbaa1` (a false cooldown with no end time);
the other two are older paths that shorten a server wait. The coordinator
approved fixing all five.

| Round-9 finding | Now | Test (fails on `2ffcbaa1`) |
| --- | --- | --- |
| blocker (new): with `--paginate --jq`, body text `HTTP/2.0 429 ...` LF, then 9,000 `x`, then CR LF and a blank CR LF line, after a healthy page, started a cooldown with no end time: the long CR LF line counted as a header line although it had no colon | with `--paginate`, a long line counts as a header line only if its first 8,192 bytes hold a colon, as a short header line must; a long line without one drops the block. Without `--paginate` the first block is gh's own, so a colon-free long line there still gives no end time | `cli::a_colon_free_long_body_line_starts_no_cooldown`, `pushback::a_colon_free_long_line_is_not_a_paginated_header` |
| blocker (older): with `--paginate`, output that ended inside an over-long first header line of a 429 block (`Retry-After: ` and 9,000 zeros, then `172800`, no line end) had no complete CR LF header line, so the end of the output dropped the block and no cooldown started | output that ends inside a header-shaped (colon-holding) over-long line of a 403 or 429 block commits the block, so the cooldown has no end time, as for an over-long line that did end | `cli::output_cut_inside_an_overlong_header_never_shortens_a_wait` (both modes; on `2ffcbaa1` the mode without `--paginate` already passed, and the paginated one records no cooldown), `pushback::output_cut_inside_a_long_header_never_shortens_a_wait` |
| blocker (older): the rate-limit refresh keeps the first 1 MiB of gh's stdout and stderr; a `Retry-After` cut there after its first digit read as 1 s, so the cooldown was the 900 s floor | the capture reports which streams were cut (`Captured::stdout_cut`, `stderr_cut`, read one byte past 1 MiB). The refresh prints `rate-limit refresh: gh's stderr ran past the 1048576 bytes gh-paced reads and was cut off there` and puts the same note in its audit record. On a stderr cut, `Scanner::stderr_cut_off` marks a `Retry-After` whose value (blanks, then digits) runs up to the cut as unreadable, so the cooldown has no end time | `cli::a_retry_after_cut_by_the_capture_limit_never_shortens_a_wait` (on `2ffcbaa1`: a 900 s cooldown), `pushback::a_stderr_retry_after_cut_off_never_shortens_a_wait` |
| minor: the user guide's base64 limits said lower-case-only text, and "a single-case encoding (base32, hex)", wrapped at varying widths under 20 columns is not seen; lines of one repeated character (`aaaa`) and upper-case hex are seen | the three passages state the predicate: an encoding at varying widths under 20 columns is missed when its lines lack an upper-case letter, unless each such line is one repeated character; upper-case base32 or hex is counted | none (text) |
| minor: the round-8 section above called a 503 with its `Retry-After` in an over-long line "the one remaining case" | corrected in place, with a pointer here | none (text) |

**Why the colon.** The colon test is the one a short line already passes or
fails: a short CR LF line without a colon drops a paginated block. Applying
the same test to the kept 8,192 bytes of a long line makes the two agree, so
a long line counts exactly when a short line of that shape would. It is not
applied without `--paginate`, where the first block is gh's own and no body
text can reach it. (Narrowed after round 10: the colon test now applies only
before the block's first CR LF header line; see "Round 10 and what changed".)

**Why commit at the end of the output.** A paginated reader ignores an
unterminated last line because it may be body text. A long line of a 403 or
429 block that already passed the colon test, and whose end never arrived, has
nothing left that could show it to be body text, and the wait it may hold
cannot be read. Committing the block is the fail-closed choice. A short
unterminated line is still ignored, as before. (Narrowed after round 10: only
for a block that began on the first stdout line or already holds a CR LF
header line; see "Round 10 and what changed".)

**What a cut does not cover.** `stderr_cut_off` looks only at what is held:
a `Retry-After:` name whose value runs to the cut. If the cut falls before the
name, or inside it (`Retry-Af`), the value is never seen, and the cooldown is
whatever the rest of stderr gives (900 s for an `HTTP 429`). The warning still
says that the stream was cut. A cut stdout can make the snapshot unparseable, and
the refresh then warns as before, now also naming the cut. (Wording corrected
after round 10: valid snapshot JSON followed by more than 1 MiB of blanks still
parses.)

Test changes in this commit:

- `cli::assert_overlong_header_starts_a_no_end_cooldown` takes the fake gh
  variable that carries the output (`FAKE_GH_STDOUT` for the two round-9
  tests, `FAKE_GH_STDOUT_HEAD`, which has no line end, for the new one). Its
  assertions are unchanged.
- The fake gh's `api rate_limit` branch writes `FAKE_GH_RATE_STDERR_FILE` to
  stderr when it is set.

No existing assertion changed.

## Round 10 and what changed

Round 10 reviewed `8d9f492c` and returned CHANGES REQUESTED: 3 blockers and 2
minors. The blockers and the "can make" minor are new in `8d9f492c`; the
boundary-wording minor dates from `2ffcbaa1` (corrected after round 11). One
blocker drops a server wait already read
(the unsafe direction); two start a false cooldown with no end time on body
text or prose (the fail-safe direction, which still stops every paced call
until a person clears it). The coordinator approved the fixes below, including
the trade-off in the second row.

| Round-10 finding | Now | Test (fails on `8d9f492c`) |
| --- | --- | --- |
| blocker (unsafe): with `--paginate`, `HTTP/2.0 429 ...` LF, `Retry-After: 172800` CR LF, then 9,000 `X` and `: value` CR LF: the colon after the bytes kept dropped the block and its two-day wait, so no cooldown started (or 900 s from stderr). `2ffcbaa1` gave this no end time (attribution corrected after round 11) | the colon test applies only while the block has no CR LF header line yet. After one, an over-long line, with its colon late or with none, keeps the result `2ffcbaa1` gave: a cooldown with no end time. The Open item that dated the loss to round 9 now names the commit and the narrower scope | `cli::a_long_line_after_a_retry_after_never_drops_the_wait` (both modes; on `8d9f492c` the mode without `--paginate` passes and the paginated one records no cooldown), `pushback::a_long_line_after_a_header_line_never_drops_a_wait` |
| blocker (fail-safe): with `--paginate --jq .body`, a healthy page, then body text `HTTP/2.0 429 ...` LF and `X-Long: ` with 9,000 `x` and no line end: the end of the output committed it, and every later call was refused | at the end of the output, a block cut inside an over-long header line is committed only if it began on the first stdout line or already holds a CR LF header line. Nothing can come before gh's own first block; a later block with no CR LF header line may be a page body cut short | `cli::a_page_body_cut_inside_a_long_line_starts_no_cooldown` (on `8d9f492c`: a cooldown with no end time), `pushback::output_cut_inside_a_long_header_never_shortens_a_wait` |
| blocker (fail-safe): refresh stderr of 1,048,540 `y`, then LF and `Documentation example retry-after: ` reaching the 1 MiB cut: the words in prose matched, and the refresh recorded a cooldown with no end time | `Scanner::stderr_cut_off` counts a `retry-after:` only at the start of its line: what comes before it on its line, trimmed of blanks, is empty or gh's debug marker `<`. `Scanner::feed` is unchanged: it still reads such digits anywhere, as before | `cli::a_capture_cut_after_prose_starts_no_cooldown` (on `8d9f492c`: exit 75 and a cooldown with no end time), `pushback::a_cut_after_retry_after_in_prose_is_not_a_header` |
| minor: "A cut stdout makes the snapshot unparseable" overclaims | "can make", in place | none (text) |
| minor: the Open items said "8,192 bytes or more"; a line of exactly 8,192 bytes, CR included, is read whole | "more than 8,192 bytes before the line end", in place | none (text; `pushback::an_overlong_header_line_never_shortens_a_wait` holds the boundary) |

**The trade-off in the second row.** A real 429 or 403 on a later page whose
output is cut inside its first header line, an over-long one, is dropped like
the body text it cannot be told apart from. Its cooldown is the one stderr
gives: 900 s for an `HTTP 429`, or the plain-403 cooldown, not one with no end
time. That needs gh's output to stop in the middle of a header line of more
than 8,192 bytes on a page after the first. The first page, and any block that
already holds a CR LF header line, keep the no-end result.

**Why the first CR LF header line.** Before it, a status-shaped line and a long
line may be `--jq` body text, and the colon test is what tells them apart, as
it does for a short line. After it, the block is in gh's header format (status
line, then `Name: value` CR LF), and a `Retry-After` may already have been read,
so dropping the block would lose a wait. A later long line keeps the block and
gives no end time, as in `2ffcbaa1`.

**Why the start of a line.** gh puts response headers on stderr only in its
debug output (`GH_DEBUG=api`), one to a line after a `<` marker, as in
`< Retry-After: 60`. A `retry-after:`
later in a line is prose, and a cut after it says nothing about a wait.
`Scanner::feed` is not restricted: a whole `retry-after: 60` anywhere still
lengthens the cooldown, which is the fail-safe direction.

Test changes in this commit:

- `pushback::output_cut_inside_a_long_header_never_shortens_a_wait`: the
  later-page case (`after_page`: a healthy page, then a 429 or 403 block cut
  inside `Retry-After: ` and 9,000 zeros) asserted a cooldown with no end time
  and now asserts no cooldown. **This is the one weakened assertion**, and it is
  the trade-off above. A new case `after_header` (the same block with
  `X-A: b` CR LF before the cut line) takes over the no-end assertion for a
  later page, and `after_page_before` (cut inside `X-Long: `) joins the
  no-cooldown side.
- `pushback::a_colon_free_long_line_is_not_a_paginated_header`: one comment
  now says the colon rule holds before the block's first CR LF header line; its
  assertions are unchanged.
- New: `pushback::a_long_line_after_a_header_line_never_drops_a_wait`,
  `pushback::a_cut_after_retry_after_in_prose_is_not_a_header`, and the three
  CLI tests in the table.

## Round 11 and what changed

Round 11 reviewed `65829cb0` and returned CHANGES REQUESTED: the four approved
round-10 fixes were confirmed, and it found 1 blocker and 1 minor. The blocker
shortens a server wait (the unsafe direction) and is older: it is present at
`0db8f2a6`, the base of this series.

**The finding.** Without `--paginate`, gh writes `HTTP/2.0 429 ...` LF, then
`A-Pad: ` with 4,040 `x` and CR LF, then the whole `Retry-After: 172800` CR LF
in one 21-byte write. Read from the raw terminal gh-paced gives gh as stdout,
with a 64 KiB read, the first read returned 4,095 bytes ending in
`Retry-After: 17`, in 8 of 8 of the reviewer's trials. If delivery of that
chunk to the caller's terminal fails, `runner.rs` marks delivery broken and the
reader stops after the chunk it holds, then calls the end of stdout. The
reader then supplied the missing CR, read the wait as 17 s, and stored the
900 s floor in place of 172,800 s. The Open item written after round 10 said
this needed gh's output cut inside a write, because gh writes a header line in
one write that "a pipe delivers whole". That was wrong: a terminal can hand
over part of a small write in one read, so a complete write does not give a
complete read.

**The rule now.** stdout can stop at any byte, so at its end
(`Scanner::end_of_stdout`):

- a 403 or 429 block cut short (before its CR LF blank line) keeps a wait only
  from a `Retry-After` line that arrived whole, with its line end. Without one
  the cooldown has no end time (`Scanner::cut_header_block`, reported as
  `header block cut off`). A `Retry-After` value that the cut may have
  shortened is never used;
- a last line whose line end never arrived is read as cut: without
  `--paginate`, a `Retry-After` there in a block of any status gives no end
  time. A last line that ends in CR lost only its LF and is read whole, as
  before;
- a cut line is never the blank line that confirms a block. Found while
  writing the byte sweep: a coloured header name cut inside its escape
  (`ESC[1;3`) strips to nothing, and with the supplied CR it read as the blank
  line, so a 429 with its `Retry-After` still to come got 900 s;
- with `--paginate`, the first stdout line is read even without its line end:
  only gh's status line can be there. A block that began on the first stdout
  line now counts at the end of the output whatever line it was cut in (after
  round 10 that held only inside an over-long line). A later page's block
  counts only once it holds a CR LF header line, as before: cut in its status
  line or first header line, it is dropped like a `--jq` page body cut short,
  and stderr decides (900 s for an `HTTP 429`). This is the round-10 trade-off;
  it already covered short lines (see Open items), and this change leaves it
  as it was.

RFC 9110 makes `Retry-After` a singleton field, so the first whole line is the
wait; a second line cut later does not change it.

| Round-11 finding | Now | Test (fails on `65829cb0`) |
| --- | --- | --- |
| blocker (unsafe, older): a terminal read cut inside `Retry-After: 172800`, then delivery failure, stored 900 s | a cut 403 or 429 block without a whole `Retry-After` line has no end time; a cut `Retry-After` line is never trusted | `pushback::output_cut_anywhere_in_a_header_block_never_shortens_a_wait` (every byte cut, 403 and 429, plain and coloured, both modes, and the reviewer's exact 4,095-byte read; on `65829cb0` the first failure is a lone `HTTP/2.0 429` giving 900 s), `pushback::a_later_page_cut_short_never_shortens_a_known_wait`, `cli::a_consumer_gone_mid_retry_after_never_shortens_the_wait` (the reader of a pipe gone; on `65829cb0`: paused for 900 s), `cli::a_terminal_gone_mid_retry_after_never_shortens_the_wait` (stdout a terminal whose controlling side closes after `Retry-After: 17` arrives; on `65829cb0`: paused for 1,728 s, the digits held when delivery failed) |
| minor: round 10's history said `8d9f492c` gave the late-colon line no end time, and called all five round-10 findings new | `2ffcbaa1` gave it no end time; the boundary-wording minor dates from `2ffcbaa1` | none (text) |

The two CLI tests drive the cut through gh-paced itself. The fake gh writes the
response in three steps a second apart (`FAKE_GH_STDOUT_STEPS`): `...Retry-After: 17`,
then `28`, then `00` and the rest. The two interleavings differ:

- Pipe test: the test closes the pipe's reading side before it starts
  gh-paced, so delivering the first step fails and gh-paced stops reading after
  the chunk it holds, which ends `Retry-After: 17`.
- Terminal test: the test reads the terminal until `Retry-After: 17` has
  arrived and then closes the controlling side, so delivery fails on the second
  step and the cut is at `Retry-After: 1728`.

Each asserts the
banner (`the cooldown has no end time`, `before its Retry-After was read
whole`), `cooldown.until` equal to `f64::MAX` in the saved state, exit 75 on
the next call, and that the fake gh ran once.

Fail-before evidence: the production sources of `65829cb0` with the new tests
and a compile shim (the one new field `cut_header_block`, declared and never
set), offline, separate target directory: unit 117 passed and 5 failed
(the two new tests and the three changed ones below), CLI 60 passed and 2
failed (both new), replay 14 passed.

Test changes in this commit. Each changed expectation is now stricter (a
longer or unending cooldown in place of a shorter one), except where noted:

- `pushback::single_response_reads_an_unterminated_last_line`: the input
  `HTTP/2.0 429 ...` LF `Retry-After: 3600` with no line end asserted
  `retry_after == Some(3600)` and a 3,600 s cooldown. **That assertion was
  replaced**: the same input now asserts `cut_header_block` and no end time,
  and the 3,600 s assertions moved to the input that ends in CR. The status
  line alone asserted 900 s and now asserts no end time. The 403 with
  `X-Ratelimit-Remaining: 0` cut keeps its `remaining_zero` assertion and adds
  no end time. New cases: a cut `Retry-After` in a 200 block gives no end time;
  a 200 block cut elsewhere gives no cooldown. One comment now says "after the
  first".
- `pushback::output_cut_inside_a_long_header_never_shortens_a_wait`: the last
  case (`--paginate`, `HTTP/2.0 429 ...` CR LF `Retry-After: 17`, no line end)
  asserted no cooldown and now asserts `cut_header_block` and no end time.
- `pushback::single_response_reads_only_the_first_block`: a lone 429 status
  line keeps its `http_429` assertion and adds no end time.
- New: the two unit tests and two CLI tests in the table.

## After round 11: the rebase and ending a cooldown by hand

**Rebase.** Before round 12 the series was rebased onto agent-utils main
`dceb432245cf1ce0277f68497aa36a5d9a389a27`, 3 commits past `6b891cc1`. It
applied without conflicts, and the 17 files the series touches are
byte-identical before and after. The SHAs in the round sections above are the
pre-rebase commits, kept on the local branch
`coord/gh-paced-pre-rebase-3fc9a6f3` on devbig014. Titles map one to one; the
last two are `3d12eec3` (was `65829cb0`, the head round 11 reviewed) and
`acc64154` (was `3fc9a6f3`, the round-11 fixes).

**Ending a cooldown by hand.** The coordinator asked for the operator's
procedure for a cooldown with no end time: the exact command, and what it
leaves behind. The user guide's pushback section now ends with "Ending a
cooldown by hand". The command takes `flock` on `<account>.lock`, the lock every
gh-paced process takes, around a short `python3` step. That step removes
`<account>.cooldown`, then writes `<account>.json` back with
`"cooldown": null` through a temporary file and a rename (round 12 found
that this step could leave an unreadable state file; see "Round 12 and what
changed"). The section
lists what is left: the buckets, hourly windows, in-flight writes and audit log
as they were, and no cooldown record until the next pushback. It also says what
not to do: clear one copy only, delete the state file, or clear while the call
that met the pushback still runs. There is no `gh-paced` subcommand for this;
none was asked for. The three places in the guide that said "removes
`<account>.cooldown` and the `cooldown` entry" now link to the section.

New CLI test `the_guides_command_ends_a_cooldown_with_no_end_time` takes the
block from the embedded guide, replaces only its `state=` line, and runs it with
`/bin/sh` against a real no-end cooldown (a 403 with `Retry-After: 40000000`,
refused with exit 75 before). Afterwards `status` prints `cooldown: none`, the
next call runs, the state file equals the old one apart from the entry and has
mode 0600, and the audit log is byte-identical. Fail-before, by editing the
guide's block: without its `s["cooldown"] = None` line the test fails at the
null-entry assertion; without its `os.remove` it fails at the assertion that
`<account>.cooldown` is gone. The test needs `flock` (util-linux) and
`python3` on `/usr/bin:/bin`.

## Round 12 and what changed

Round 12 reviewed `3d12eec3..3472af43` (the round-11 fixes and the clearing
procedure, after the rebase) and asked for changes: two blockers and two
minors.

| Round-12 finding | Now | Test (fails before) |
| --- | --- | --- |
| blocker (unsafe, older; present at `0db8f2a6`): after a late signal gh-paced took the scanner without feeding it the end of stdout, so an open 403 or 429 block whose whole `Retry-After: 172800` line had been read was never committed, and the cooldown was nothing or the 900 s that stderr gave | each reader first scans what it can read at once and feeds the end of its stream; gh-paced waits for the readers up to `lock_wait_secs` plus 1 s, then also feeds the end of stdout to its copy of the scanner | `cli::a_late_signal_keeps_the_wait_from_a_header_block_already_read` (on the old runner: no cooldown, 8 runs of 8), `cli::a_late_signal_scans_output_gh_wrote_but_gh_paced_had_not_read` and `cli::a_late_signal_waits_for_a_reader_held_up_by_the_state_lock` (without the reading step, or without the wait: both fail, 3 runs of 3; with a fixed 1 s wait the second fails, 5 runs of 5) |
| blocker (new in `3472af43`): the guide's clearing command opened its temporary file with mode 0600 through `os.open`, so under `umask 0777` the state file became mode 000, and a stale read-only `.clearing` file stopped the command | the command writes to a fresh `mkstemp` file in the state directory and sets mode 0600 on it with `fchmod` before the rename, and removes it if a step fails | `cli::the_guides_command_ends_a_cooldown_with_no_end_time`, extended (on the old command: `PermissionError` on the stale file; with the stale file gone and the umask kept: the test cannot read the state file) |
| minor: the guide said the refresh after a cooldown happens at most once every 60 s | "at most one every `rate_limit_min_refresh_secs`, 60 s by default" | none (text) |
| minor: this note said both cut-output CLI tests close the reading side after `Retry-After: 17` arrives | the two interleavings are described separately under "Round 11 and what changed" | none (text) |

**The late-signal fix has three parts.** A late signal is an INT, TERM, HUP or
QUIT that arrives after gh has exited, while gh-paced is still delivering gh's
output. gh-paced then abandons delivery, does not join the reader threads (one
may be stuck behind a consumer, or waiting for the state file's lock to record
a cooldown), copies the scanner, records the cooldown from the copy, prints
the banner, and dies by the signal.

1. Scanning output not yet read. Since gh has exited, what is still in its pipe
   is output gh already wrote, at most one pipe's capacity (64 KiB by default
   on x86-64; gh-paced does not resize its pipes, and 1 MiB is the default
   limit on resizing by an unprivileged process). On its next poll each reader
   now reads what it can without waiting, up to `LATE_SCAN_BYTES` (1 MiB;
   renamed `READY_SCAN_BYTES` in round 13, when the cutoffs began to use it),
   scans it, delivers none of it, feeds the end of its stream to the scanner
   (which commits an open block as output cut short), sets its new `scanned`
   flag, and stops. Before, the reader stopped without reading, so a 429 page
   that gh wrote while the reader was busy was lost.
2. The wait. gh-paced waits for every reader's `scanned` flag before it copies
   the scanner, up to `lock_wait_secs` plus `LATE_SCAN_WAIT_SECS` (1 s). A
   reader can be held up only by its hook, which waits up to `lock_wait_secs`
   for the state file's lock, and by its 100 ms poll; reading is bounded by
   the 1 MiB. The new field `Invocation::hook_wait_secs` carries
   `lock_wait_secs` to the runner (0 for the rate-limit refresh, which has no
   hook). When the lock is free the readers finish within about 100 ms, so
   gh-paced still dies promptly; when it is contended, gh-paced would wait for
   the same lock to record the cooldown anyway. The first version of this fix
   waited a fixed 1 s; a reader that was still waiting for the lock after
   that was left out of gh-paced's copy, so gh-paced recorded 900 s while the
   reader's own hook recorded the two days only if it won the race against
   the process ending.
3. End of stdout on the copy. After copying the scanner, gh-paced feeds it the
   end of stdout when stdout is teed, in case the stdout reader did not finish
   within the wait (if it did, the second end of stdout changes nothing:
   `end_of_stdout` is idempotent). With the wait in place no test reaches this
   step: removing it leaves all five late-signal tests passing, 3 runs of 3.
   It is kept as the fallback for a reader that never finishes (for example
   one that panicked).

The tests check what gh-paced itself recorded, not only the state file. A
reader's hook can write the two-day cooldown to the state file just before the
process ends, so the state file alone passes by luck: a fixed 1 s wait passed
4 runs of 5 on it. The shared helper `assert_two_day_cooldown` therefore also
requires gh-paced's PUSHBACK banner to give a pause between 172,790 s and
172,900 s and not to say "an existing longer cooldown stays". The banner comes
from gh-paced's copy of the scanner; when the copy lacks the second page and
the reader recorded first, it reads "paused for 172800 s ... (an existing
longer cooldown stays)", which is what the fixed-1-s build printed. With the
fix, gh-paced reads the clock after taking the lock, so a reader's record
already in the state file always ends before gh-paced's own.

The fake gh gained `FAKE_GH_HOLD_OUT=<n>`: a helper process that keeps gh's
stdout open after gh exits and writes `X-Held: <i>` CR LF to it every 0.4 s,
`n` times. That keeps gh-paced reading stdout, with the block open, when the
test sends TERM 1 s after gh's exit. The two unread-page tests hold the
account lock from gh's start, so the stdout reader is in its hook (recording
the first page's 900 s) when gh writes the second page and exits; they let the
lock go 0.1 s and 2.5 s after TERM.

**The clearing command.** Besides `mkstemp` and `fchmod`, nothing else in
the procedure changed: `flock` on `<account>.lock`, remove
`<account>.cooldown`, write `"cooldown": null`, rename. The temporary file is
now named `.<account>.json.clearing-<random>`, exists only until the rename,
and is removed if any step fails. The test runs the guide's block under
`umask 0777`, with a read-only `test.json.clearing` (the old command's file
name) in the state directory. It asserts what it asserted before, plus: the
state file is mode 0600, the stale file is untouched, and the state directory
afterwards lists exactly what it listed before minus `test.cooldown`, so the
command leaves no file of its own.

**Fail-before evidence** (on devbig014, in `ignored/coordw-ghpaced-r5/`,
directories `r14-failbefore/` and `r15-failbefore/`; each build used the new
tests):

- `runner.rs` of `3472af43`: the first test failed 8 runs of 8 with
  `"cooldown": null` in the state file.
- The fixed runner without the reading step: both unread-page tests failed,
  3 runs of 3 (with the state-file check alone the 0.1 s test failed 5 runs of
  5 with a 900 s cooldown).
- The fixed runner with no wait at all: both unread-page tests failed, 3 runs
  of 3. (With the state-file check alone and the 0.1 s test only, this passed
  3 runs of 3; that is what made the banner check necessary.)
- The fixed runner with a fixed 1 s wait: the 2.5 s test failed 5 runs of 5
  on the banner check (on the state-file check alone it failed 1 run of 5,
  with 902 s).
- The fixed runner without the end of stdout on the copy: all five late-signal
  tests passed, 3 runs of 3 (see part 3).
- The guide's old block with the stale file present: `PermissionError` on
  `test.json.clearing`. The old block under `umask 0777` alone: the test's next
  read of the state file failed with `EACCES`.

**Test changes in this round.** Three new CLI tests and the extended clearing
test, all described above. No existing assertion was removed or loosened. The
clearing test's assertion that `test.json.clearing` is absent afterwards was
replaced by the stricter directory-listing assertion, because the test now
creates a stale file with that name on purpose and requires the command to
leave it alone. The three new tests share the helper
`assert_two_day_cooldown`, which checks the banner as above and that both
records of the cooldown (`test.json` and `test.cooldown`) end between
172,790 s and 172,900 s after the signal.

## Round 13 and what changed

Round 13 reviewed `3d12eec3..61f8ab4e` (the round-12 fixes) and asked for
changes: one blocker and three minors.

| Round-13 finding | Now | Test (fails before) |
| --- | --- | --- |
| blocker (shortens a wait; older than this series): a reader that had stopped at an after-exit cutoff left gh's own output unread, and that output was then either handed to the drainer, which does not scan stdout, or, after a late signal, dropped. A third 429 page with `Retry-After: 172800` was lost and the cooldown was the 1,200 s of the second page | before a reader stops at a cutoff it reads, scans and queues for delivery whatever can be read at once, up to `READY_SCAN_BYTES` (1 MiB) | `cli::a_reader_stopped_after_gh_exits_still_scans_what_gh_wrote` (no signal) and `cli::a_late_signal_after_a_reader_stopped_keeps_what_gh_wrote` (TERM 1 s after the lock is released): both failed on `61f8ab4e` with "the banner gives 1200 s" |
| minor: the two unread-page tests of round 12 relied on taking the lock during the fake gh's 1 s sleep, so they could pass without the reading step | the fake gh's new `FAKE_GH_GO=<path>` makes it wait (up to 30 s) for that file before writing; the tests create it only after they hold the lock | the same two tests with the late reading step removed: both fail, 1 run of 1 (900 s) |
| minor: the guide said the clearing command's temporary file is "removed if the command fails" | the guide says it is removed when a step fails with a Python error, and that a kill before the rename can leave it behind, with `<account>.json` unchanged; gh-paced ignores it, and it is safe to delete | none (text) |
| minor: the 1 MiB bound could be overshot by up to 64 KiB, because each read asked for the whole buffer | each read asks for at most what is left of the 1 MiB | none (the overshoot changed no wait) |

**Why the cutoff was reachable with gh's output unread.** The after-exit
cutoffs (2 s of silence, 5 s after gh's exit, 64 MiB) are measured from the
reader's last read. A reader that records a cooldown calls its hook, which
waits up to `lock_wait_secs` for the state file's lock. Time spent there
counts as silence, so the next loop can take the 2 s cutoff (or the 5 s one)
without having read what gh wrote while the hook waited. Before this round the
reader then fed the end of the stream to its scanner and returned the stream,
and main handed it to `gh-paced --drain`, which copies stdout unscanned. The
round-13 review traced this for the late-signal path; the same test without a
signal shows it on the ordinary path too, where it is older than this series:
the drainer has never scanned stdout.

**The fix.** `take_ready` (it replaces round 12's `scan_ready`) reads while
the stream is readable without waiting, at most `READY_SCAN_BYTES` in all,
scans each read, and, at a cutoff, queues it for delivery like any other read.
The late path calls it without delivery, as before. Since gh has exited by the
time either path runs, what is still in its pipe is output gh already wrote:
at most one pipe's capacity (64 KiB by default), or a terminal's buffer. So
the drainer is now left only with what a process gh left behind writes after
the cutoff, which is what the user guide's limits already described.

**The new tests.** Both use `--include --paginate` with stdout on a
pseudo-terminal, `lock_wait_secs` 3, and the account lock held from before gh
starts (the `FAKE_GH_GO` handshake). The fake gh writes a 200 page with a
100 KiB body, then 429 pages with `Retry-After` 60, 1200 and 172800, separated
by 5 KiB of body, and exits 1. The reader's hook for the first 429 waits 3 s;
gh exits during it; the reader reads the 1200 page, waits 3 s in its hook
again, and then takes the cutoff with the 172800 page unread. The test
releases the lock 6.5 s after gh's exit. Without a signal the terminal is
read throughout; the test asserts exit status 1, that gh-paced ran more than
6 s after gh's exit, the two-day cooldown through `assert_two_day_cooldown`,
and that the terminal received all three `Retry-After` lines in order and all
110 body lines, which catches a fix that scans but does not deliver. With the
signal the terminal is never read and TERM arrives 1 s after the lock is
released; the test asserts death by TERM, the late-signal message, and the
two-day cooldown.

**Fail-before evidence** (devbig014, `ignored/coordw-ghpaced-r5/`, logs
`r17-before-fix.log` and `r17-failbefore/`; each build used the new tests.
`r17-before-fix.log` ran 5 CLI tests selected by name, both new tests among
them; each `r17-failbefore/` build ran the 8 late-signal and stopped-reader
CLI tests):

- `runner.rs` of `61f8ab4e`: both new tests failed with "the banner gives
  1200 s".
- The fixed runner without the read at the cutoff: the same two failed, with
  "the banner gives 1200 s".
- The fixed runner without the late read: `a_late_signal_scans_output_gh_wrote_but_gh_paced_had_not_read`
  and `a_late_signal_waits_for_a_reader_held_up_by_the_state_lock` failed
  with "the banner gives 900 s"; the two new tests passed, because the read
  at the cutoff already covers them.
- The fixed runner reading at the cutoff without delivering: the scanner had
  the two days, but `a_reader_stopped_after_gh_exits_still_scans_what_gh_wrote`
  failed on the delivered `Retry-After` values, `["60", "1200"]`.
- The fixed runner: all 8 passed, 3 runs of 3 (8.6 s to 9.4 s each).

**Test changes in this round.** Two new CLI tests, the helper
`assert_stopped_reader_scans_what_gh_wrote` they share, the fake gh's
`FAKE_GH_GO`, and the handshake in the two round-12 unread-page tests, which
replaces their `FAKE_GH_SLEEP=1`. The round-12 description above ("hold the
account lock from gh's start") is now exact: gh writes nothing before the test
holds the lock. No assertion was removed or loosened.

## Round 14 and what changed

Round 14 reviewed `61f8ab4e..50ebf880` (the round-13 fixes) and asked for
changes: one high and four minors. As the coordinator directed for this
round, only the high is fixed in code; three minors are recorded under "Open
items", and the fourth, a false sentence in this note, is corrected.

| Round-14 finding | Now | Test (fails before) |
| --- | --- | --- |
| high (a hang, neither shortens nor lengthens a wait; older than this series, reused by round 13): a read after a poll that reported the stream readable could wait indefinitely | the reader reads gh's stream non-blocking (`ReadEnd`); a read that finds nothing returns at once | `runner::tests::a_read_after_a_stale_hang_up_report_does_not_wait`: failed with `Err(Timeout)` when the flag is not set |
| minor: the lock handshake does not force an unread second page | not changed; see "Open items" | none |
| minor: the "more than 6 s after gh's exit" assertion is checked after the test's own 6.5 s sleep | not changed; see "Open items" | none |
| minor: the module documentation says the hook is called before the chunk that changed the signals is queued, which the stop-time read does not do | not changed; see "Open items" | none |
| minor: the round-13 evidence said every build ran 8 tests | corrected in "Round 13 and what changed" | none (text) |

**The race.** The reader's `readable` is a `poll` for input that counts any
event, and a pseudo-terminal master reports a hang-up when the last slave
descriptor closes. A process gh left behind can close its slave descriptor,
so the master reports the hang-up, and open `/dev/pts/N` again before the
reader's read. The read then finds nothing and, blocking, waits for that
process's next write. Round 14 reproduced the sequence with system calls:
poll returned 16 (the hang-up), opening the slave again removed it, and the
read returned only after a write 0.35 s later. The reader's main loop has
polled and then read this way since the tee was written; round 13's
stop-time read did the same at the cutoff. A reader stuck there reaches no
cutoff, so gh-paced's finish and the drainer handoff stall; after a late
signal, gh-paced uses its bounded fallback while the reader stays stuck.

**The fix.** The reader holds gh's stream as a `ReadEnd`, which sets
`O_NONBLOCK` on it while the reader holds it. `ReadEnd::read_chunk` retries
`EINTR` and returns `Chunk::NotReady` for `EAGAIN`; end of file, `EIO` (a
master whose slave is closed) and other errors are `Chunk::End`, as before.
In the main loop `NotReady` goes back to the cutoff checks and the 100 ms
poll; in `take_ready` it ends the stop-time read. gh-paced creates both kinds
of stream itself (the pipe read end through `Command`, the master with
`O_CLOEXEC`), so no other process shares the open file description whose
flag changes. A stream handed to the drainer gets its flags back first
(`ReadEnd::into_blocking`): the drainer copies with blocking reads until the
last writer closes the stream, and with `O_NONBLOCK` left set its first read
in a pause would fail with `EAGAIN` and end the copy. So the stop-time read
now waits for nothing: a process that keeps writing holds the reader for at
most the time to read and scan `READY_SCAN_BYTES` (1 MiB), and a silent one
not at all.

**Tests and fail-before evidence** (devbig014,
`ignored/coordw-ghpaced-r5/r19-failbefore/`: `summary.txt`, the runners
`runner.good.rs`, `runner.noblock.rs`, `runner.noblockback.rs`, and one log
per run). These are the first unit tests in `runner.rs`.

- `a_read_after_a_stale_hang_up_report_does_not_wait` opens a
  pseudo-terminal, closes the slave, checks that the master polls readable,
  opens the slave path again with `O_NOCTTY`, checks that it no longer does,
  and reads in a thread. It expects `NotReady` within 2 s; otherwise it writes
  one byte to the slave to free the read, then fails. With `O_NONBLOCK` not
  set (`noblock`, the blocking read of `50ebf880`): failed with
  `Err(Timeout)`.
- `a_stream_handed_on_reads_blocking_again` checks that `O_NONBLOCK` is set
  while the reader holds the stream and that the flags are as before after
  `into_blocking`. With the restore removed (`noblockback`): failed, flags
  34818 (`O_NONBLOCK` still set) against 32770. The same runner also failed
  the two drainer CLI tests, `late_output_after_a_quiet_spell_is_delivered_and_scanned`
  ("line 1" never arrived) and `late_output_past_the_elapsed_cutoff_is_delivered`
  ("line 12" never arrived). `noblock` failed this test too.
- The fixed runner: the 2 unit tests and 12 CLI tests selected by name
  (late-signal, stopped-reader, late-output and background-helper tests) all
  passed, 3 runs of 3, 8.6 s to 9.6 s each.

No test was changed and no assertion was removed or loosened.

## Test changes worth a reviewer's attention

Round 1 changed these existing tests. Every change makes the test stricter or
follows a behaviour change the review asked for:

- `budget`: a cost above the hourly cap now gives an infinite wait (it was
  admitted into an empty window).
- `pushback`: the plain-403 cooldown in the test config went from 120 s to
  1,800 s, because 120 s is now below the 900 s floor and is a config error.
- `classify`: a paginated write costs 10 (was 1); `my-alias --help` is WRITE
  (was LOCAL); flag names in reasons are the canonical long forms.
- `guard`: base64 cases now include prose (longest run 5), a 1,600-character hex
  dump (counts 1,600), a 2,000-dash ruler (counts 2,000), and 4,000 repeated
  `x` (refused); before, digit-free runs were exempt.
- `state`: quarantine now expects saturated windows, a cooldown and restored
  leases (it expected empty buckets); `reap` returns the reaped holders.
- `config`: the floors are asserted; values that used to be accepted below them
  are now errors.
- `cli::stdin_reaches_gh_untouched`: a READ now proves 100,000 bytes of stdin
  reach gh unread; `api graphql --input -` is asserted to be WRITE and replayed
  byte for byte (an earlier comment called it READ, which was wrong).
- `IN_FLIGHT_POLL_SECS` went from 2 s to 5 s, with a warning on every poll
  instead of every 30 s.
- `replay::corrupt_state_pauses_the_account_for_an_hour` asserts the hourly
  budget text in the refusal, because a refusal names the longest wait (the
  3,600 s window, not the 900 s pause); the pause is asserted through the saved
  state file instead.

- `concurrent_processes_share_one_write_budget` (in `tests/cli.rs`) checks the
  write spacing on the admission times gh-paced records under the shared lock,
  not on the fake gh's own start times, which include bash start-up jitter. The
  spread of the fake gh's start times is still asserted (at least 1.8 s for three
  writes at one per second). Round 1 noted that those admission times were then
  sampled before the lock; they are now sampled after it, and
  `replay::time_is_read_after_the_lock_is_taken` checks that directly.
- The `ratelimit` unit test's post-reset expectations were corrected during
  development. The rule they check: a resource whose reset has passed counts as
  full; READ and WRITE use `core` and `graphql`; SEARCH also uses `search`.
- Bugs found and fixed during development: a floating-point refill that could
  spin on a sub-millisecond wait; the child inheriting gh-paced's blocked signal
  mask; overriding a signal the caller had set to ignored (as `nohup` does); a
  guard that reported only its first reason; misaligned `status` columns.

Round 2 changed these existing tests:

- `classify::watch_loops_are_charged_and_fast_ones_refused`: the deadlines went
  from 300 s to 120 s (`run watch`) and from 600 s to 270 s (`pr checks`), the
  new per-poll estimates.
- `cli::watch_past_its_deadline_is_stopped`: `watch_cost` in the test config
  went from 2 to 6, so the 2-token startup plus 2 polls of 2 requests still
  give the 2 s budget the test asserts.
- `guard::base64_detection`: 40 bare SHAs now count 1,600 (they counted 40).
- `guard`: the attached-shorthand case has full equality again (round 2's
  goalpost finding).
- `state::corrupt_state_is_quarantined_conservatively` and
  `budget::saturated_bucket_blocks_for_an_hour`: `hour_used() == 30` became
  `blocked_until == now + 3,600 s`, because the recovery block is no longer a
  window entry; the budget test adds caps of 1, 30, 500 and 5,000 and requires
  the block to hold under each. The quarantine test's
  `!paths.state().exists()`, which asserted the gap row 10 closed, became
  "the saved recovery state equals the loaded one".
- `replay::corrupt_state_pauses_the_account_for_an_hour`: the refusal text is
  now `read budget blocked until <time> after state recovery` (it was the
  500/hour window text), and the saved buckets are asserted to carry the block
  and no tokens. The refusal at +901 s and the run at +3,601 s are unchanged.
- `state::inherited_file_ids_include_open_files` became
  `only_the_locked_open_file_proves_descent`, and
  `snapshot::sweep_removes_only_old_snapshot_directories` became
  `sweep_removes_only_abandoned_snapshot_directories`, following the new rules.

The commit for round 4 changes three existing tests, each to a stricter
expectation that follows a fix:

- `guard::base64_detection`: 200 lines of `abcdefghij` counted 10 and now count
  2,000 (the equal-width rule refuses them).
- `pushback`: a header block cut off before its blank line gave no cooldown and
  now gives its `Retry-After` (3,600 s), also when cut inside its next header
  line.
- `cli::slow_consumer_receives_every_byte` now runs `api --include --paginate`
  (it ran `api --include`): its header block follows 1 MiB of body, which only a
  paginated call can print, and a single-response call now ignores it. Every
  byte is still asserted to arrive.

The landing commit after round 4 changes these existing tests:

- `classify::search_commands`: `status` moved from SEARCH cost 3 to READ cost
  10, and the test asserts that 10 fits the default READ burst.
- `guard::uninspectable_forms_are_refused` and
  `guard::uninspectable_reads_boolean_values`: interactive `issue create` and
  `pr merge` moved from the refused list to the allowed list, because round 4
  required them to run; the editor guard tests above cover their text.
- The watch-loop unit tests run with `GH_PACED_ALLOW_WATCH=1` in their config
  (`clsw`); their assertions are unchanged.
- `cli::watch_past_its_deadline_is_stopped` and
  `cli::watch_that_ignores_term_is_killed` set `GH_PACED_ALLOW_WATCH=1`, and
  the fake gh's `FAKE_GH_SLEEP` sleep now sends its own stdout and stderr to
  `/dev/null`. The timing ranges (1.9 to 7.5 s, 6.9 to 20 s) are unchanged.
  Why: both tests time `Command::output()`, which returns when the caller's
  stderr reaches end of file. The deadline kills the fake gh, a shell, and
  leaves its `sleep` running as an orphan that held gh's stderr. Before the
  drainer, gh-paced closed that stream at the 2 s silence cutoff. With the
  drainer it is relayed until the orphan exits, as plain gh would leave it,
  so the tests measured the sleep (8.06 s and 30.09 s) instead of the
  deadline. The real gh is one process and leaves no such orphan. A
  descendant that holds stderr after a deadline goes through the same
  drainer path the late-output tests cover; no test now combines a deadline
  with such a descendant.
- `tests/replay.rs` sets the two new `Ran` and wrapper fields (`cut_off: false`,
  `self_exe: None`); no assertion changed.

The follow-up commit after round 3 removes or loosens no assertion. It adds
assertions to five existing tests (help detection, grouped shorthands,
pagination and limit costs, watch loops, alias inspection), adds one test
(`limit_values_are_read_as_gh_reads_them`), and makes five tests take
`state::child_guard` (see round 3, where the inventory now also carries the
runner spawners and observers that arrived beside those five and joined the
guard in 0.11.0).

## Open items

- Budgets are per host; hosts do not share state. More than four hosts on one
  account need a tighter config file.
- Classification works from command lines, not HTTP requests.
- Pushback detection depends on gh's error wording.
- Watches need `GH_PACED_ALLOW_WATCH=1`. The per-poll figures are estimates
  from gh's code paths, not measurements. A `run watch` on a run with more than 100 jobs, or with several
  jobs that fail during the watch, can make more requests than it paid for
  before the deadline stops it; the deadline still bounds its wall time and the
  30 s floor its rate.
- Output a process gh started writes after the post-exit cutoffs goes to a
  drainer, which has the limits listed under round 4.
- A flag value shaped like `-L<n>` is read as a limit (see round 4).
- With `--paginate`, a page body containing a CRLF header block can start an
  unneeded cooldown.
- No crash-injection test for quarantine (see round 3).
- 11 round-5 majors are open (listed at the end of round 6).
- gh reads its configuration again when it runs; a change while a call waits
  is out of scope (see round 6).
- A binary extension (a `gh-<name>` directory with `manifest.yml`) makes
  gh-paced unsure that gh registers extensions, so an alias with the name of
  any installed extension is refused (exit 64) although gh runs the extension.
  gh 2.97 only stats that manifest when it registers extensions. This
  over-refuses; it does not bypass pacing.
- A `config.yml` holding U+2028 or U+2029, which gh's own YAML writer can emit
  inside a quoted alias, is unreadable to gh-paced, so every command is refused
  (exit 78) until it is rewritten.
- F5 remainder: a title gh prompts for on a terminal is not counted with the
  editor body, so the two can exceed `max_body_bytes` together, and a second
  editor opening in one call is checked against what the command line left,
  not against the first opening. The user guide says so (round 8).
- F6 remainder: lower-case standard base64 wrapped at varying widths (for
  example `abcd` repeated, at alternating 16 and 12 columns) passes the
  varying-width rule. The user guide states the rule and this limit (round 8;
  wording corrected after round 9).
- Server waits that can still go unhonoured or be shortened:
  - a 503 whose `Retry-After` is in a header line of more than 8,192 bytes
    before the line end starts no cooldown; the over-long-line rule covers 403
    and 429 only (round 8; boundary wording corrected after round 10);
  - with `--paginate`, when the first header line of a 403 or 429 block (the
    line after its status line) has a name longer than 8,192 bytes, no colon is
    in the bytes kept, so the line drops the block like body text, and a
    `Retry-After` after it is lost. This came with the colon rule in `8d9f492c`
    (the fixes after round 9, reviewed in round 10); since the fixes after
    round 10 it applies only before the block's first CR LF header line;
  - with `--paginate`, a later page's 403 or 429 block whose output ends inside
    its first header line, an over-long one, with no CR LF header line before
    it, is dropped as a `--jq` body cut short would be, so the cooldown is the
    one stderr gives (900 s for an `HTTP 429`), not one with no end time. This
    is the trade-off accepted after round 10 (see "Round 10 and what changed");
  - with `--paginate`, output that ends inside a short first header line of a
    later page's block (`HTTP/2.0 429 ...` LF, then `Retry-After: 172800` with
    no line end) is dropped, as body text would be, so the cooldown is the one
    stderr gives. The rule predates round 8; it is the short-line form of the
    trade-off above. Since the fixes after round 11, gh's own first block
    (one that began on the first stdout line) counts, with no end time;
  - with `--paginate`, a cut last line after the first stdout line is not
    read, so a `Retry-After` cut there in a block of a status other than 403
    or 429 gives nothing (a 403 or 429 block gives no end time). This predates
    this series (`0db8f2a6`); GitHub sends `Retry-After` with 403 and 429;
  - a `Retry-After` in the HTTP-date form (RFC 9110 allows it) is not parsed,
    so a 429 carrying one gets the 900 s floor. GitHub documents the
    delta-seconds form. Not changed in this series; noted after round 11;
  - the rate-limit refresh keeps 1 MiB of stderr; a `Retry-After` whose name
    falls after the cut, or is cut inside the name, is not seen, so the
    cooldown is the one the rest of stderr gives. The cut is reported (round 9).
    Since the fixes after round 10 a cut counts only for a `retry-after:` at
    the start of its line, after blanks or gh's debug `<` marker; the same words
    later in a line, cut in their value, read as the digits held;
  - output that stops before the status code arrives leaves nothing on stdout
    to read, so stderr decides, as for a call without `--include`.
- Fixed after round 11: output that ended inside the digits of a short
  `Retry-After` value (`Retry-After: 17` with no line end) read the digits
  that arrived. The item here said this needed gh's output cut inside a write,
  because a pipe delivers a small write whole; round 11 showed a terminal read
  cut inside one write, and delivery failure then ends the reading there. See
  "Round 11 and what changed".
- Cooldowns with no end time that the cut-output rule can start without a
  limit (the fail-safe direction; each stops paced calls on the host until a
  person clears the cooldown, as the user guide's "Ending a cooldown by hand"
  describes):
  - `gh api -i ... | head -n1`, or any consumer or terminal that goes away, or
    a kill, cutting a 403 or 429 block before a whole `Retry-After` line,
    including a 403 that was only a permission error, which would otherwise get
    the plain-403 cooldown;
  - with `--paginate`, a page body printed with CR LF line endings that is cut
    at the end of the output inside a block shape it holds, which got 900 s
    before;
  - a 403 cut after the place where gh's sorted header order would already
    have put `Retry-After` (gh-paced does not use that order);
  - without `--paginate`, a `Retry-After` line cut in a 200 block.
- A `Retry-After` above 365 days stops paced calls for the account on the host
  until a person clears the cooldown (see round 7).
- After a late signal (see "Round 12 and what changed"), gh-paced waits for
  its readers at most `lock_wait_secs` plus 1 s. A reader that has not
  finished by then (it would have to be stuck outside its hook, or have
  panicked) has the output it has not read left out of what gh-paced records.
  A reader that stops, whether at a late signal or at an after-exit cutoff
  (since round 13), first scans at most 1 MiB of unread output, only what can
  be read without waiting: all that gh wrote unless its pipe was resized
  beyond that, but not everything a process gh left behind may still write;
  after a cutoff, that later output goes to the drainer, which does not scan
  stdout. While the lock
  is contended, gh-paced can take up to that bound, plus its own wait for the
  lock, to die after a late signal. No test reaches the fallback that feeds
  the end of stdout to gh-paced's copy.
- A late signal commits a 403 or 429 header block still open on stdout as
  output cut short, so a block without a whole `Retry-After` line by then gives
  a cooldown with no end time. gh's own output is all scanned first (see the
  item above), so this needs a block that gh itself left unfinished, one that
  a process gh left behind is still writing, or a reader that did not finish
  within the wait. This is the fail-safe direction, like the items above.
- Round-14 minors, not changed (see "Round 14 and what changed"):
  - the tests that hold the account lock fix when the reader takes the lock,
    not how far gh has written by then. A stdout reader delayed until both
    small pages are written scans both in one read before its hook, so
    `a_late_signal_scans_output_gh_wrote_but_gh_paced_had_not_read` and
    `a_late_signal_waits_for_a_reader_held_up_by_the_state_lock` could then
    pass without the late read; and if the first hook of the two round-13
    tests starts long enough after gh's exit, the second can take the
    released lock before the 2 s cutoff, so they could pass without the read
    at the cutoff. Each mutant run so far failed as expected; an
    acknowledgement from the reader would make that independent of
    scheduling;
  - in `assert_stopped_reader_scans_what_gh_wrote`, the check that gh-paced
    ran more than 6 s after gh's exit comes after the test's own 6.5 s
    sleep, so a gh-paced that had already exited passes it. The cooldown and
    delivery checks are unaffected;
  - the `runner.rs` module documentation says the reader calls the pushback
    hook before queueing the chunk that changed the signals. The stop-time
    read at a cutoff queues what it reads first and the reader calls the hook
    once afterwards, so that output can reach the consumer before its
    cooldown is recorded.
