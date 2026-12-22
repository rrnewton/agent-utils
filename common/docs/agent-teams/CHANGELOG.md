# agent-teams changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.7.0] - 2026-12-22

### Changed

- One command table drives the help and `--json` (#3358 agent-teams-cli-slice1). The top-level help groups all 32 commands by job -- the old help named 27, missing `relay ban`, `unban`, `alarms`, `keygen` and the whole quarantine group -- and `help <command>` and `<command> --help` exist at last, with the exit codes that command returns, including the states the old table left out of 65, 75 and 76. Nothing was renamed or moved, and no exit code changed its meaning: an unknown ID is still 76 in text `status` and 75 in `status --json`, now pinned and documented rather than surprising.
- `--json` answers one document on stdout everywhere it has a form, failures included. A failure is one `agent-teams-error/v1` document with the message still on stderr and no `id` or `state` in it, so a backpressure refusal can't read as custody. `retract`, `pump` and `relay confirm` honour the flag they advertised, a same-key retry and a refused or re-keyed `relay trust-key` stay one document, and `seen`, `prune`, `resolve`, `init`, `join`, `link status|up|down`, the relay mutations and `--json --version` gained documents. Existing documents keep their fields. Documents, `body`, `hook`, `serve`, `drain-one`, `ssh enroll`, `link run`, `relay setup` and `relay announce --print` refuse the flag by name before doing anything.

### Breaking

- `--help` and `--version` work in command position only, and an option's value belongs to the command. `--text --version` sends that message instead of printing a version, and a stray late flag no longer stops the command it trails (`prune --version` prunes), everything after init's `--argv` is the deliverer command exactly as typed, `help nosuch` exits 2 instead of printing the full help, and a bare `--json` is an error document rather than a usage page. The globals still stand on either side of the command, unknown flags still aren't refused, and protocol argv didn't change at all.

## [0.6.1] - 2026-12-16

### Changed

- `--version` reads its exact commit from the hash-bound stamp beside the binary, or from a commit a deliberate build named, instead of from a build script that watched HEAD. An unrelated commit doesn't recompile this tool any more (#3199 head-provenance-stamping).
## [0.6.0] - 2026-12-16

### Added

- Team speakers (#3135 org-move-team-speaker): a lieutenant the root granted a revocable right through `agentctl org speaker` now sends and receives team mail as themselves, on registry teams with an agentctl queue. `send --to-agent NAME` addresses one agent, `reply ID` answers the speaker who sent the original, and a reply link carries replies from builds with no agent fields at all. The wire stays `agent-teams-message/v1` with additive agent fields under `relay.sig4`, plain sends keep their exact shape and IDs, a recorded ledger target outranks every other routing rule, and a revoked, unknown or unverifiable speaker address reaches the coordinator with a warning. Sender proof resolves to the nearest registered agent first, so a nested lieutenant is never mistaken for their coordinator.
## [0.5.0] - 2026-12-16

### Changed

- The hub-relay gate is real before the hub is (#3115 mesh-relay-auth,
  mesh foundation slice 1). The ledger reads the whole `relay_trace` on
  every path in and honours exactly one well-formed hop whose hub is the
  key-authenticated peer in `accepts_relay_from` and whose `from_peer`
  is the envelope's origin, so a second hop, a malformed trace, a
  private body, a hop that is not three hosts, and any asserted peer
  all route-refuse before a claim. `ssh enroll` writes `--peer-auth key`
  into the forced command and routes never pass it, which means a hub
  pushing over an owner's ssh configuration or a command route cannot
  relay, and a line enrolled earlier needs the flag before that peer
  relays anything. Nothing produces a trace yet, so no live traffic
  moves. Link health also goes stale: a sender skips a down link only
  while `checked_at` is fresher than twice `link.ping_seconds` (default
  30, with `link.down_after_failures` default 3, both now honoured by
  the runner), a manual down stays down, and `link status` names a stale
  record. Spools, pull, unique node identities and link supervision
  remain later slices.

## [0.4.2] - 2026-12-16

### Fixed

- A refused attempt in the sender's outbox keeps the receiver's exact
  reason beside the state (#3118 agent-teams-refusal-detail), so status
  names the `accepts_from` rule to amend instead of the bare word
  `refused`. A fence carries its reason the same way, and the resend
  after an unknown receipt records its answered attempt at all, which
  it hadn't. Successes and detail-free refusals keep the bare state
  they always recorded. The receiver-side declaration still belongs to
  its owner.

## [0.4.1] - 2026-12-14

### Added

- Version prints its build commit (#3064 semver-enforcement).

## [0.4.0] - 2026-12-14

### Added

- Sender backpressure (#762 agent-teams-backpressure): a new send or reply queues nothing and exits 77 when the destination already has 3 unsettled outbox messages or one over 15 minutes old, naming oldest id, state and reason. `--queue-anyway` overrides; same-key retries answer first.

## [0.3.1] - 2026-12-14

### Fixed

- Delivery outcome notices are kind-specific, directed, service-safe and re-emitted on a later successful status query when the old unwatched mark has no new or told notice; terminal, unreachable or unknown entries get none (#904 agent-teams-delivery-outcome).

## [0.3.0] - 2026-12-14

### Added

- Direct-route status, JSON and outbox show a receiver-held message's bounded, sanitized reason and expired-held display; terminal states clear it (#2326 agent-teams-status-held-reason).

## [0.2.0] - 2026-12-14

### Added

- `accepts FLEET` shows `accepts_from` (also in `show`/`probe --json`) and add-kind/remove-kind amends one sender without rewriting policy (#3063 agent-teams-accepts-amend).

## [0.1.2] - 2026-12-13

### Fixed

- Backups beside an entry stay bounded (#856 agent-teams-seq-backups):
  every JSON write leaves at most twenty timestamped backups of that
  name, fixed files in `backups/<stem>/` and everything else — outbox
  and ledger entries, notices, keys, `teams.json` — beside its file,
  where entry pruning already finds them. A stuck entry rewritten every
  pump no longer piles one up per pump forever, and the backup a write
  just copied is always kept, whatever the clock did.

## [0.1.1] - 2026-12-13

### Fixed

- A pump re-walk no longer mirror-posts a stored envelope (#863
  relay-mirror-rewalk, part (a)): only a direct accept that hands the
  message over in that walk posts the copy, so `known` and receipt
  answers settle without one and enabling mirror later never backfills
  what was already delivered. A crashed claim found with the deliverer
  answers `known`, not `accepted`.

## [0.1.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
