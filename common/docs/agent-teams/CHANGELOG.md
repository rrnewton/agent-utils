# agent-teams changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.10.0] - 2026-12-28

### Added

- `machine add --solo NAME`: also sets `agentctl solo` on the machine, so that
  its agentctl (0.56.0 or newer) brings up no agent but NAME.
- Guide: "From an empty machine to the first answered message".
- Alerts from a machine: the uplink carries `info` of the one service
  `agentctl-watch`, and `machine add` registers it on both sides.

## [0.9.3] - 2026-12-28

### Fixed

- The key line shown by the plan of `machine add` is the written one also when
  the machine's home directory is a link; if they would differ, `add` stops.
- The notice about a held-back machine names both limits, not only the hourly one.

## [0.9.2] - 2026-12-28

### Changed

- The plan of `machine add` shows the exact line for `authorized_keys`.
- After an outage of the coordinator, waiting mail of a cloud machine moves
  again within 5 minutes, no longer after up to an hour.

### Fixed

- A message recorded as accepted but never queued is handed over again when
  the machine repeats it.
- ssh's messages lose addresses written as `user@IP:` or with a link name too.

## [0.9.1] - 2026-12-28

### Fixed

After two security reviews, for a cloud machine that was taken over:

- An uplink refuses a message whose reply would go to anybody but its sender,
  header fields that are not single words, `hold` and `resume`, bodies that are
  not text, lifetimes over 7 days, and IDs that belong to another host. The
  header line now starts with the machine it came from.
- The hourly limit also counts messages the coordinator could not take.
- `use_user_ssh_config` cannot be combined with `uplink`.
- `machine remove` leaves a host alone that is reached by another route, and
  `machine add` stops before any change when the name is taken.
- The machine record, which may name a login, is private.
- One exchange with another host ends after `answer_timeout_seconds` (default
  120), its answer is bounded, and at most 20 lines of ssh's messages are
  logged for each session.

### Changed

- Topics, supersedes and rates count for each sending team and host, no longer
  for the team on all its hosts together.

## [0.9.0] - 2026-12-28

### Added

- `machine add | check | remove | list`: connect a cloud machine's agents with
  this host, both ways, and undo it. `add` and `remove` show a plan and change
  nothing without `--apply`. They are the only commands that edit
  `authorized_keys` (one marked line, with a backup) or run `systemctl --user`.
- Declaration key `limits.pace_at_limit`: hold mail back from the first message
  over `per_sender_per_hour`, instead of delivering it with a warning.
- A file `host` in the configuration directory names this host, after
  `$AGENT_TEAMS_HOST` and before the hostname.

### Changed

- `link run` on an uplink route logs ssh's messages without the address.
- `check` no longer warns about a pinned recipient in a `members` team.

## [0.8.0] - 2026-12-28

### Added

- `init --members` (declaration key `members`): every running agent of the
  registry may send as itself and be addressed by name, without a grant of its
  own. Mail that names nobody still goes to the designated coordinator.

## [0.7.0] - 2026-12-28

### Added

- Uplink: a machine that cannot dial its coordinator sends its mail through
  the session the coordinator's host opens. An `ssh` route takes an `uplink`
  object (`teams`, `per_hour`, `max_body_bytes`), the machine uses the new
  route driver `uplink`, and `link run` on such a route stays connected,
  reconnects and answers. The machine can only ping, hand over its own mail
  to the listed teams' coordinators and ask for its own receipts; number and
  size are capped, and its messages are marked as a machine's report. See
  "A machine that cannot dial home" in the guide.

### Changed

- Mail over a route with an uplink lives at least 24 hours by default.

## [0.6.3] - 2026-12-24

### Changed

- The path constraint moves to `agent-queue` 0.2.0, whose delivery-order
  fields, duplicate settlement and claim judgement belong to agentctl
  0.51.0 through 0.51.15. That minor is still unlanded in the same stack,
  so the claim judgement growing its public API in 0.51.5 earns neither
  the crate another bump nor this tool another patch. 0.51.6 through
  0.51.13 moved no crate code, and 0.51.14 and 0.51.15 changed only the
  crate's rustdoc, README and send-kind schema description, inside that same
  unlanded 0.2.0, so the constraint didn't move again. Nothing here changes behaviour either. This tool's
  only queue cancel writes the short internal reason `retracted`, well
  inside the crate's new 2,400-byte bound, its queue work otherwise
  enqueues and asks the single-phase lookup, which still errors on an
  identifier in several ordinary phases, and it doesn't call the claim
  judgement, recovery, withdrawal or a `QueueItem` literal. The patch
  exists because a manifest can change what ships, so the version rule
  doesn't let the constraint ride alone.

## [0.6.2] - 2026-12-22

### Changed

- A delivered team message stamps its queue document `ordinary`, from the send-kind set both agentctl editions now record on the queue documents they write. Team routing is ordinary traffic however it arrived, so queued team mail reads as real work when agentctl judges a finished stamp, rather than as something guessed from its message ID, and team mail delivered after the verdict cancels that later stamp too, since the transaction now reads the processed lane under the queue's delivery lock beside the waiting ones. The scope is queue documents, not every prompt: a turn-runner's turns live in its own runtime format and carry no kind, and stamping the document doesn't itself clear a lane's finished stamp, which the Rust send path or a watcher pass that proves the lane working again has to do. The wire, the message ID, and delivery don't move.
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
