---
title: 'farmd-credential-location: token defaults put bearer credentials in ~/.config, which home directory sync replicates'
status: open
priority: 1
issue_type: bug
labels:
- farmd
created_at: 2026-12-15T07:45:31+00:00
updated_at: 2026-12-15T08:17:20+00:00
---

# Description

[spacecraft-preview] Farmd's own defaults and examples put client bearer
tokens under `~/.config/farmd`, and that is exactly the part of a home
directory that sync tools are built to carry. On the measured host, home
directory sync replicated the token files placed there to other hosts and
into an archive. The tokens were revoked and rotated on 2026-12-15 and
their values were not read for this report, but rotation is the only
remedy once a credential has been copied: moving the local file afterwards
does not unreplicate anything. Mode 600 did its job against other local
users and was beside the point — sync runs as the owner. Under
#3008 job-farm-prototype. The number was verified free before filing (no
3078 file or reference in this tree or on current main, below the 3200
block, the next free number after #3077 farmd-fuse-trunc-probe; assembly
may renumber it beside parallel lanes).

Verified in code at main (`0effcbfcb`). The client verbs themselves have
no token default — `--token-file` is required — so the unsafe location
comes wholly from what farmd prints and documents:

- `unit_templates` defaults the worker token to
  `%h/.config/farmd/worker.token` (`rs/farmd/src/cli.rs:742`), beside the
  non-secret worker config at `%h/.config/farmd/worker.json`
  (`rs/farmd/src/cli.rs:734`).
- The quickstart's `mint_token` example mints the submitter token to
  `$HOME/.config/farmd/me.token`
  (`common/docs/farmd/QUICKSTART.md:126`, identically in the embedded
  `rs/farmd/src/embedded_quickstart.md:126`), and the helper creates the
  destination directory with a bare `mkdir -p`
  (`common/docs/farmd/QUICKSTART.md:120`), so the directory mode is
  whatever the umask says even though the file ends 600.
- The operations runbook's health poll names
  `$HOME/.config/farmd/admin.token`
  (`common/docs/farmd/OPERATIONS.md:416`) — the most powerful token, in
  the synced tree. Its enrollment step says only "save it mode 600 on
  the worker", with no location and no sync warning
  (`common/docs/farmd/OPERATIONS.md:62`).

Two scope corrections, so the fix does not chase what is already right.
The server identity is not in the config tree: the template's server
state already defaults to `%h/.local/state/farmd/server`
(`rs/farmd/src/cli.rs:733`), `identity.key` lives inside that state
(`rs/farmd/src/server.rs:150`) created 600 and refused wider
(`rs/farmd/src/server.rs:159`, `rs/farmd/src/server.rs:171`), and the
state root itself is created 700 or refused
(`rs/farmd/src/lib.rs:163`). Token files are likewise refused wider than
600 at read (`rs/farmd/src/lib.rs:1423`). What is wrong is only where
client tokens are told to live, and that nothing anywhere says a synced,
shared, or archived home is part of the credential boundary.

# Design

Credentials are state, not configuration. Client tokens default under
`~/.local/state/farmd/` — a credentials directory of their own, say
`~/.local/state/farmd/credentials/`, rather than inside the server state
(which holds the identity and token hashes) or a worker `state_dir`
(which holds attempts and bundles) — in a mode-700 directory with
mode-600 files, on every surface that names a location: the
unit-template `--token-file` default, the quickstart `mint_token`
example (whose helper also creates the destination directory 700, not
umask-default), the operations enrollment and health-poll text, the
user guide where it discusses token custody, and a one-line warning
where the installer points the operator at the runbook
(`rs/farmd/install.sh` installs no credential and should keep it that
way; the warning is text at the moment someone is about to mint). The
non-secret worker config stays in `~/.config/farmd`, and the docs say why
the two split: config is meant to be carried between hosts, a bearer
token is per-host and per-role, and one token per box only bounds a leak
if the file actually stays on that box.

`.local/state` is a convention, not a proof. Some sync setups carry it
too, so the warning is the load-bearing half: before minting, verify the
credential directory is on a local filesystem and excluded from home
directory sync, shared filesystems, and archives/backups the operator
has not chosen — and that the server state, identity included, gets the
same check. Farmd cannot detect sync and should not pretend to.

Existing installs are not moved by code. The runbook gains the migration:
a token that has been in a synced or archived tree is revoked and
re-minted to the new location (drain, revoke, mint, restart, as rotation
already reads), never just moved; a token provably never synced may be
relocated and its unit re-rendered. Doctor warning about a config-tree
token is a decision to make and record, not an assumption: doctor today
takes only `--config` and knows no token path
(`rs/farmd/src/cli.rs:390`), so a warning means either a new
`--token-file` argument or a name-only look at the legacy default
directory. If it is built, it reads metadata only, never contents, names
paths without values, and warns rather than refuses — an operator may
have a config tree that is genuinely local. If it is not built, the
issue records why the defaults and docs alone were judged enough.

# Acceptance Criteria

- No default, template, quickstart, user-guide, or operations example
  places a token or identity under `~/.config`; one consistent
  credentials location under `~/.local/state/farmd/` is named everywhere,
  directory 700 and files 600, and a test pins the printed unit
  template's token default so it cannot drift back silently.
- The quickstart mint helper creates its destination directory 700
  regardless of umask, and the embedded quickstart and user guide match
  their sources.
- Quickstart, operations, and the installer's closing note warn that
  credentials and server state must be verified local and excluded from
  home directory sync, shared filesystems, and unchosen archives, with
  `.local/state` named as a convention rather than a guarantee.
- The runbook's migration says a synced or archived token is revoked and
  rotated, not moved; nothing in code moves, reads, or logs an existing
  token to migrate it.
- The doctor-warning question is decided in the change: implemented
  metadata-only as above, or declined with the reason recorded here.
- Patch version bump and changelog line per `rs/farmd/AGENTS.md`, since
  the printed template default changes; the changelog tells operators
  with installed units that their units do not update themselves.

# Notes

## Implementation note (2026-12-15, unrun)

[spacecraft-preview] Implemented in farmd 0.10.1, with #3079
farmd-doctor-state-permissions and #3080 farmd-unit-startlimit; left
open because no test, build, or gate was run (light checks only:
rustfmt, `sh -n`, a static unit verify, and a tree sweep showing the
only `~/.config/farmd` paths left are the non-secret worker config).
One location everywhere — `~/.local/state/farmd/credentials/`,
directory 700, files 600: the unit-template `--token-file` default
(pinned, with the config path, by the structural template test in
`rs/farmd/tests/governor.rs`), token/identity/unit-template CLI help,
the quickstart helper (`install -d -m 700`, so it also tightens an
existing destination directory) and example, the user guide,
operations enrollment, health poll, checklist, and credential-leak
entry, and a one-line installer closing warning; the installer still
installs no credential. Embedded quickstart and guide are symlinks to
those sources, checked as such. Operations carries the migration:
synced, archived, or unprovable tokens are drained, revoked, and
re-minted, never moved; only a provably never-synced token may be
relocated and re-rendered; no code moves, reads, or logs an existing
token. The changelog says installed units do not update themselves.

Doctor warning: declined, on purpose. Doctor takes only `--config`
and knows no token path, so a warning needs either a new
`--token-file` argument that exists solely to be warned about — and
says nothing on every run that omits it, which is the run the runbook
prescribes — or a name-only look at the legacy default directory,
which misses every custom config-tree location, warns on a genuinely
local config tree, and reads as custody checked when only one guessed
path was. Either is false reassurance beside a boundary farmd cannot
detect at all (sync itself), so the defaults, the verified-local
warning at mint time, and the rotation migration are the fix, and the
guide and runbook say plainly that doctor checks no credential
custody. Unverified until the suite runs: the new test compiles and
passes, and no printed surface was missed beyond the sweep above.
