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
  and (when named) body fields match the host-local admin allowlist
  (`~/.local/etc/gh-paced/admin-allow`, or `$GH_PACED_ADMIN_ALLOW_FILE` /
  `--admin-allow-file`). Every method on every endpoint gets judged, so a
  hooks `GET` entry doesn't cover a `DELETE` beside it, every `--input`
  contributes its fields, and a branch rename is a POST alone; an admitted
  call is charged as priced, a hooks `GET` as a READ, and it prints one
  `GH-PACED ADMIN-ALLOW` line and is recorded in the audit log;
- refuses write bodies larger than 8 KiB or containing long base64 runs,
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
   your own wrapper), carrying no added environment;
2. gh-paced built in the agent-utils checkout the tool runs from
   (`rs/target/release/gh-paced` or `rs/target/<host>/release/gh-paced`), then
   a `gh-paced` in a nonempty `PATH` entry. It wraps the real gh:
   `$GH_PACED_REAL_GH`, else the first `gh` in a nonempty entry that might not
   itself wrap gh-paced, since any readable script naming gh-paced anywhere
   in it, and a hardlink to gh-paced, are too wrapper-shaped to wrap again. A
   configured real gh meets that same judgment and refuses by name rather than
   being skipped for another file. The account is configured outright in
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

One host rule covers every configured route, gh-paced itself included, and
`gh-team` follows it for direct `PATH` callers too. Each nonempty `$GH_HOST`
and `$GH_TEAM_HOST` first has to be a hostname gh-paced would accept — `.`,
`:443` and `github.com:443:443` refuse where they're read, since normalization
alone laundered the first two into github.com, while a trailing colon goes only
when it's an empty port, so `x.example:8443:` is invalid everywhere — and it's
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
run `./gh`. The marker declares a contract rather than proving one — any
script can copy it, and whoever controls `PATH` already chooses the code —
while a custom wrapper without one stops answering for a configured account
until its owner adds the marker and means it, or names the wrapper in
`$AGENT_UTILS_GH`.

No home-directory location is assumed, and nothing is built on demand. The
rest of the suite doesn't resolve, and a `PATH` wrapper reaches only some of
it. Rust dagrun's artifacts, the Rust planner's default, Python
local-ci-hub's remote provider (which dispatches workflows, so it writes) and
the minibeads submodule all run `gh` from `PATH`, so `gh-team` first on the
agents' `PATH` covers them — although minibeads' `--token` loses its meaning
there, since the wrapper drops that variable and a bot-attributed call goes
out as the configured account, with nothing warning anybody; that reading comes
from the pinned submodule, which an archive without submodules can't check,
since `ext/minibeads` is an empty gitlink there. The Python
planner's `--gh-cmd` bypasses the resolver completely, its `--net-wrapper` in
both editions and Python wrkviz's `GhApiTransport(gh=...)` are explicit seams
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
by tool. An empty `PATH` entry isn't defended against tree-wide either: the
resolver, both planners and the wrappers resolve every bare name they spawn
from a nonempty entry or refuse, while other tools still spawn bare names in
places. GitHub Actions writes with the workflow token GitHub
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
by stack beside it — `SSL_*`, `OPENSSL_*`, `CURL_*`, `GNUTLS_*`, `X509_*`,
keylogs, `GODEBUG`, the named CA bundles, the TLS-weakening switches, `NETRC`,
JVM and Node options and GitHub token aliases by meaning — as `GH_DEBUG` and the browser
and pager programs do, so a clone's environment can't replace its transport, a
prepared repository's own `.git/config` can't arrive through `GIT_DIR`, and no
per-call variable chooses a certificate authority beside the caller's proxy.
There's no generic `*_TOKEN` sweep, because that would take `SSH_AUTH_SOCK` and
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
redaction. A credential key isn't text, though, wherever it stands. Keys answer
by their components, so `privatekey`, `passphrase` and `clientsecretstring`
fail closed while `author`, `sort_key` and `public_key` run, and parameters get
scanned at every `=` and `:` once escapes come off to a fixed point, nesting
past 32 rounds refusing rather than being read half-decoded. Api fields in every
spelling, nested keys, JSON bodies and every `--input` answer the same way, with
prose inside a body string staying prose; the costs are that a token can't
travel as data, `token_type` beside one refuses too, and an `--input` past 1 MiB
refuses, a large binary upload included. An unknown endpoint scheme refuses
however few separators it carries, a bare password refuses without punctuation
beside it, and a clone flag's URL value is a target while its branch or filter
answers only for a credential. Credential `get`, `store` and `erase` read the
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
execute test for gh-paced and the real gh alike. A hard-coded `--account octocat` couldn't honestly carry the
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
credentials in URLs, headers and body fields over-approximately, `--json=…` and
an encoded `%40` delimiter included, emails losing
their local part, and it records a parent by pid, program and directory rather
than by its arguments. Free text you typed as free text — a query, a label, a
branch, a path, a caller tag inside its charset — still stands as you spelled
it, so don't put secrets there.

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
price — zero, negative, a word, empty, missing or too large to read — refuses
at exit 64 rather than costing one token, beside a valid limit too, and a
missing watch interval answers the same way.

A `gh api` line is priced by reading rather than by whichever endpoint looks
benign. Each method meets each endpoint on its own, pagination already inside
the cost, and the call takes the tightest bucket (WRITE over SEARCH over READ)
beside the largest cost, because the readings are alternatives for one call
and picking one whole could hide a 10-token search behind a 1-token write.
Only GET and POST read GraphQL, so a DELETE, TRACE, HEAD or OPTIONS carrying a
query writes, as an empty or missing query, stdin, a mutation and a line with
no endpoint do; a bare `search` is SEARCH, and `GET rate_limit` gets its free
reading only as the whole line. Every priced flag counts beside that, each
method, `--input`, limit and interval included, and pagination or a watch is
on when any occurrence is on. A script that appends `--paginate=false` to a
caller's `--paginate` therefore still pays 10 tokens — drop the caller's flag
instead — while a single false really is off and `--include` keeps pflag's
last occurrence, since it describes output rather than pricing anything. The
same scan reads `--label -dL --limit 1000` as a limit without a number and
refuses it; `--label=-dL` keeps the label one word. A wait longer than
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
