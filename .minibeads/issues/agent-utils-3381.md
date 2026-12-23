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
variable holds a plainly fake placeholder, so a target gh infers from a
repository remote fails authentication instead of running as somebody else.

Targets the wrapper can read get a refusal by name first: `$GH_REPO`, every
`--repo` value, a `gh api` hostname or full URL, an attestation hostname, and
the host in a git credential request. `auth status` and `auth token` are
pinned to the configured login, since the bare status tests every host gh
knows and the bare token prints the active one. Shared-state auth commands
refuse on every route now, aliases included. A token read without
`--no-refresh` stops being local, because it can refresh over the network.

The resolver moves with the pacer, in dagrun, the planner and wrkviz, since a
pacer that proves a guessed account hasn't fixed anything. An account has to
be configured outright, the host travels in the line, and the tests show the
resolver never calls gh to discover anybody. Plain-`gh` callers still rely on
a wrapper first on `PATH`, and the guide now says which ones those are instead
of claiming every tool resolves.

Names follow the existing guides. The owner account is named, because it's
the public name of this repository and an operational guide that won't say
the value to configure isn't much use. The suspended bot stays unnamed, here
and in the design note, as it already was.

The limits are named rather than smoothed over. The proof shows which stored
credential gh receives; it can't show GitHub still accepts it, and a revoked
login fails on the paced call itself. A positional URL or an inferred remote
isn't refused by name, because gh-paced would have to guess which arguments
are URLs and which are body text, though the placeholder keeps either from
running as another login. An extension that reads the credential store itself
stays outside the proof, as its own HTTP client stays outside the pacing.

Light verification only, with the farm owed: the pure identity rules and the
Rust resolver rule compile and pass standalone with warnings denied, the
Python resolver and copy tests pass, the wrkviz metadata case passes, and the
shell wrapper parses. No GitHub call of any kind was made — the only gh runs
were its own help and a fake credential store in scratch. The committed Rust
tests cover ordering before the refresh, ambient removal, a missing login,
other hosts and accounts, pinned auth, credential requests and the hostname
option, and they haven't run yet.

## Terms

- **Configured identity**: an account named outright, with the GitHub host its
  login is stored for. The active gh login isn't one, and neither is an ambient
  token.
- **Local proof**: gh-paced reads that login's stored token from gh's
  credential store with `--no-refresh`, before admission, and refuses when
  there isn't one. It proves which credential gh gets, not that GitHub accepts
  it.
- **Other host family**: github.com, a `ghe.com` subdomain and
  `github.localhost` read `GH_TOKEN`; everything else reads
  `GH_ENTERPRISE_TOKEN`. A paced child gets the real token in one and a fake
  placeholder in the other.
- **Explicit target**: a hostname, repository, api URL or git credential
  request gh-paced can read from the line, the environment or stdin. Targets gh
  infers itself aren't explicit, and the guide names what covers them.
