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
  `--admin-allow-file`); an admitted allowlisted call prints one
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
   your own wrapper);
2. gh-paced built in the agent-utils checkout the tool runs from
   (`rs/target/release/gh-paced` or `rs/target/<host>/release/gh-paced`), then
   a `gh-paced` on `PATH`. It wraps the real gh: `$GH_PACED_REAL_GH`, else the
   first `gh` on `PATH` that is not itself a gh-paced wrapper script. The
   account is configured outright in `$GH_PACED_ACCOUNT`, with the host in
   `$GH_HOST` (github.com when unset). With no account configured the tool
   refuses: the active gh login isn't a configuration, and nothing asks gh or
   GitHub who the caller might be;
3. `gh` on `PATH`.

No home-directory location is assumed, and nothing is built on demand. Other
callers that simply run `gh` from `PATH` rely on that `gh` being a wrapper
like `gh-team`, so put one first on the agents' `PATH`.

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
one, and a hostname, repository, api URL or git credential request naming
another host refuses at exit 64. Local calls need no login:

```bash
gh-paced --account octocat -- pr view 12 --json state
```

Or make your own `gh` wrapper script hand every call to it:

```bash
exec gh-paced --account octocat --real-gh /usr/bin/gh -- "$@"
```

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

Anything gh-paced does not recognise is charged as a WRITE. A wait longer than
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
