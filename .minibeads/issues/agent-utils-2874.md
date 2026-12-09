---
title: 'agentctl-send-pending-no-recipient: a send ends pending with no recipient recorded and never reaches its target'
status: open
priority: 0
issue_type: bug
labels:
- agentctl
created_at: 2026-12-06T12:00:00-08:00
updated_at: 2026-12-08T19:30:00-08:00
---

# Description

A send can end with outcome `pending` and no recipient recorded anywhere the sender can
read, and the prompt then never reaches its target while the sender has no definite word
either way. Reported 2026-12-06 by another team sharing a host, from redacted copies of
two send results and one target status: both sends printed `{"outcome": "pending",
"delivered": [], "pending": [<id>], "blocked": null}` with no recipient field; the ids
never arrived, and a later status of the target listed them in neither its pending nor
its failed entries. The same status listed 31 failed entries, every one labelled "may
not have reached you", most of them "agent-prompt outcome is unknown; prompt may have
been submitted: cannot invoke Herdr: control command was cancelled".

Where the loss happens, on main:

- No recipient is recorded. `QueueResult` (`rs/agentctl/src/agent.rs`) names message ids
  and an outcome but no agent, pane, or generation; a plain `agentctl send` prints it
  unchanged (a `recipient` field is added only for `--to-manager`); the pending-error
  JSON (`{outcome, message_id, artifact, error, safe_to_retry}`) names none either. The
  queue item schema (`rs/agent-queue/src/schema.rs`) has no recipient or structured
  sender field; the only recipient record is the queue directory's `target.json`
  binding (a session value or pane id), which no sender-facing output names.
- Pending can be permanent. A drain stopped before typing (readiness refusal, foreign
  draft, dialog, identity refusal) writes `delivery_state: pending` and stops without
  incrementing `delivery_attempts`, so the attempt bound that files a prompt never
  engages and the blocked head holds every prompt behind it across drains. A
  queue-only send (the shape matching the evidence) depends entirely on later watcher
  drains; a queue stale behind a busy agent or a drain limit raises no held-queue
  notice, and held notices go to the coordinator, not the sender (senders are told
  directly only when the held queue is the coordinator's own).
- Terminal transitions after a pending return are silent to the sender. A prompt filed
  in `failed/` as generic possibly-submitted — the evidence's dominant
  cancelled-control-command class — is returned by neither watcher probe (the
  undelivered-filings probe keeps only undeliverable-text and out-of-attempts errors;
  the misroute probe keeps only `probable_misroute: true` records) and is mentioned
  only in the recipient's best-effort failed digest (#903 queue-failed-digest), which is discarded
  unretried when a pass cannot confirm it. Misroute filings are reported to the
  coordinator within a 6-hour lookback, and the watcher's quarantined-prompt record
  has no sender field. Set-asides (expiry, tombstone, supersede, revive archive) have
  no sender notice at all.
- `safe_to_retry` is reported true while the original prompt remains queued and may
  still be typed, and several pending messages say "safe to send again"; resending
  under a new id can deliver twice, and resending under the same explicit id is
  refused as a duplicate with no statement of the existing item's state.

The transport is lossy in the owner's sense: a sender cannot distinguish "will still
arrive", "arrived", and "will never arrive", and the tool that could decide does not
record or report the decision. Related: #903 queue-failed-digest (recipient-side
notice; this issue is the sender side), #1995 agentctl-muse-working-delivery (same
symptom class on Muse targets), #2804 agentctl-queue-undeliverable-head-blocks (sender notices exist for the undeliverable and
out-of-attempts classes only), and the generation-follow rules this design mirrors:
#2810 (binding survives revive; no issue file on main), #2744 agentctl-chat-binding-follows-token-not-name part B (revived successors followed with
archived-queue evidence), #2809 chat-bridge-rename-strands-requests (rename strands requests addressed by the former
name; same-generation retarget rewrites only the name), #2818 agentctl-rename-binding-guard (rename guard: bindings
move by token, admission routes by token and never to a new holder of the old name).

# Design

Every send ends in a definite state. `delivered` names its recipient and evidence
class; `failed` names a reason class, a `reached_target` verdict, and a `resend`
decision; `pending` is non-terminal only, always carrying its recipient and its
blocked reason class, reported to the sender at the stale threshold, and becoming
`failed` with a notice only for a permanent-class reason, at its own TTL, or at a
registry bound (default 6 hours) — never merely because its lane is busy.

- Record the recipient at enqueue: structured `recipient_agent`, `recipient_token`
  (generation), and `sender_agent` on the queue item (rs/agent-queue schema, mirrored
  in the Python edition); `QueueResult` and the CLI failure JSON carry a `recipient`
  object on every ending (plain, queue-only, and error). Before typing, the drain
  resolves the item's recorded recipient against the current generation, split three
  ways (the token, not the name, is the generation identity; alias resolution already
  refuses a replaced generation): a revive (`revived_from` chain, same logical agent)
  carries pending items to the new generation, re-stamping their recipient token —
  the existing revive queue carry moves pending items with their ids and order, and
  bindings follow a revive the same way (#2810; #2744
  agentctl-chat-binding-follows-token-not-name part B); a rename (same
  generation, exact token match) carries the item under the new name with the
  recorded name re-stamped (the same-generation retarget rule of
  #2809 chat-bridge-rename-strands-requests, the token-matched binding move of
  #2818 agentctl-rename-binding-guard); a replace by a different generation, or a recorded
  name that no longer resolves to the recorded token (no live alias, expired alias,
  reused name — the stranded shape of #2809
  chat-bridge-rename-strands-requests), files `failed: recipient_replaced` with a
  sender notice and types nothing into the new holder (the token-at-admission rule of #2818
  agentctl-rename-binding-guard). When the tool is unsure which case applies (an incomplete rename/revive
  journal, a forked or broken generation chain, multiple candidate generations),
  the item is HELD: not typed, not filed, and the sender is told at once by name —
  recipient, what is unsure, and what event resolves it. Registry events resolve
  the hold into one of the cases above; unresolved at the item's bound it files
  `failed: recipient_unresolved`. Mail is never dropped and never delivered to the
  wrong agent.
- Tell the sender every terminal outcome: generalise the watcher filing probe to every
  `failed/` filing and to set-asides not caused by the sender, one notice to the
  sender (when a registered agent) and one to the coordinator route per (agent, id,
  recipient), kept while the record exists (no 6-hour lookback). Misroute notices gain
  the sender as a recipient.
- Bound pending by a closed blocked-reason enum recorded on the item, counted in drain
  passes and events, not wall-clock verdicts. At the stale threshold the sender is
  told the item is still pending, naming the recipient, the reason class, and since
  when (coordinator copy once per hold). No send to a busy lane is filed failed for
  busyness: an item files `failed` only for a permanent class (recipient refused,
  pane missing, binding mismatch, foreign draft, dialog) after a bounded number of
  consecutive passes recording the same class with the screen settled between
  passes — so followers proceed, the head-filing pattern of #2804
  agentctl-queue-undeliverable-head-blocks — or at its own
  TTL/`not_after`, or at a registry setting's bound defaulting to 6 hours. The
  6-hour default is the only clock; tests inject it. An expiry notice names the
  recipient and states the item was not typed, so a resend is safe.
- Make resend idempotent: `safe_to_retry` only when the prompt is provably not queued;
  a resend naming an existing id returns that id's current definite state and types
  nothing new; after an unproven filing, same-id resend re-checks arrival evidence
  before re-queueing.
- `agentctl status NAME --message ID` prints the one definite state for a sender
  script, including recipient token and resend decision.
- Reader skew: every persisted addition is additive and readable by the older builds
  still running on both registries (pinned service snapshots, the shared installed
  agentctl, plain-client drainers, the Python edition). New item fields ride the
  queue schema's permissive extra fields (no `deny_unknown_fields` exists in
  rs/agent-queue; the attribute's chat-runtime uses are provider wire types, not
  these paths); no new `delivery_state` or cancel-reason variant is ever written;
  held items live in a new `held/` lane (created only when needed, the `inbox.v2`
  precedent) that no older enumeration types, with `delivery_state` staying
  `pending`; expiry/replacement filings use the existing `failed/` phase and
  sidecar shape; the notice ledger is a separate file (`delivery-notices.json`) an
  older watcher never opens, so an older state rewrite cannot drop it; result JSON
  additions are additive keys. Tests read new records through an old-shape reader
  fixture (a held item parses, is absent from the old pending enumeration, and is
  never typed) and old-format fixtures through new code, both ways.
- Settings: the pending-expiry bound and the stale threshold are product settings
  named in one place beside the send deadline (`pending_expiry_seconds`, default
  21600; `queue_stale_seconds`, default 600, overridable by the existing watcher
  flag). Tests carry the readings in their events and never wait on either bound.
- `safe_to_retry` narrows to provably-not-queued endings (queued-pending and held
  report false; the failure JSON gains `still_queued` and `resend`). Every in-repo
  producer and test is updated or confirmed in the same change: the definition and
  emitters in rs/agentctl (agent, CLI, legacy CLI), the Python emitters
  (cli, legacy_cli), and their tests in both editions; the field name and type are
  unchanged, and the userguides gain the contract note.

Tests drive real queue directories and scripted pane states with events (drain passes,
screen settles, transcript entries), never wall-clock budgets, and pass on a hot
machine. Both editions implement the same contract; the cross/differential shard for
this path covers it. This change touches agentctl core, so it gates with a full
validate before landing.

# Acceptance Criteria

- A queue-only send's result JSON and queue record name the recipient agent and
  generation token; `status --message` reports its pending state with deadline, then
  delivered after a drain types it.
- A permanently blocked head (recipient refused) files `failed` after the bounded
  passes, the prompt behind it delivers, and the sender and coordinator each receive
  one notice naming the reason, `reached_target: no`, and `resend: resend_safe`.
- A foreign draft (composer text agentctl did not type, solid or faint/placeholder
  forms) refuses delivery untyped — nothing appended, no Enter pressed, draft left
  byte-identical — and files `failed: foreign_draft` at the bound with the sender
  told (including when the blocked agent is the coordinator); repeat sends end the
  same way with no possibly-submitted filings, and same-id resend delivers once
  the composer clears.
- A queue stale behind a busy target escalates to its senders at the stale threshold
  (recipient, reason class, since-when), is not filed for busyness across further
  busy passes, and files `failed: pending_expired` only at its TTL or the injected
  registry bound, with a sender notice stating it was not typed.
- A generic possibly-submitted filing (cancelled control command after typing began)
  notifies its sender once with its verdict and resend decision; a watcher restarted
  after any gap still tells (no lookback loss).
- Same-id resend of a delivered prompt returns delivered and types nothing; of a
  pending prompt returns its pending state; of an unproven filing re-checks arrival
  evidence and re-queues only on proven non-arrival. No resend path can type a prompt
  twice.
- Revive carries: a pending item revived into the new generation is delivered by it
  (recipient token re-stamped; a stale notice names the new recipient), and an item
  in flight at the revive files uncertain with a sender notice, never replayed.
- Rename with an exact token match carries under the new name (recorded name
  re-stamped, sender told, no resend); a rename whose recorded name no longer
  resolves to the recorded token (expired alias, reused name) and a replace by a
  different generation each file `failed: recipient_replaced` with sender notice,
  and nothing is typed into the new holder.
- Unsure generation (incomplete journal fixture): the item is held, the sender is
  told by name, and nothing is typed; a journal-completion event resolves the hold
  to carry or file, and the bound event with no resolution files
  `failed: recipient_unresolved` with a sender notice.
- Reader skew: a new-format held record parses under an old-shape reader fixture,
  is absent from its pending enumeration, and is never typed by an old-shape drain;
  an old-format queue is delivered by new code; a settings file with the new keys
  leaves an old-shape settings read unchanged; a simulated older-watcher state
  rewrite leaves the notice ledger intact and each owed notice is still sent once.
- `safe_to_retry` reports false for queued-pending and held endings and true only
  for provably-not-queued endings, at every emitter in both editions, with the
  named existing tests updated or confirmed.
- Existing queue, digest, and watcher tests keep passing; the harness support matrix
  is updated in the same change if any per-harness cell changes.

# Notes

Filed from a read-only diagnosis on main (2026-12-06) of redacted evidence copies
supplied by the reporting team; that team's registry, panes, and configs were not
read, and no agent, host, or person is named here. The diagnosis also covers
#2875 agentctl-misroute-quarantine-busy-target (the verdict side); the two share the
definite-state contract and the sender-notice machinery and may land as one change
or two, both gated in full.

## Resolution Notes (fix round, 2026-12-08)

Delivered shape, after cold review of the first implementation:

- Reach is three-state (`reached_target: proven | proven_not |
  unproven`), persisted additively; the legacy `reached_pane`
  field maps unproven to `yes` so older readers never invite a
  duplicate resend. Reading the legacy field back is conservative
  the other way (G1): a legacy `yes` is proven, but a legacy `no`
  without `reached_target` reads unproven, because the binary
  writers collapsed unproven into `no`. An arrival recheck on
  such a legacy record may prove arrival (transcript proof
  reclassifies it delivered) but never non-arrival from absence;
  positive wrong-pane evidence (a peer newly showing the prompt)
  still decides. Unproven resend guidance is the same-id
  recheck below, never a bare resend.
- A send naming an existing explicit id answers that id's definite
  state and types nothing new. For a failed possibly-submitted or
  unproven filing, a same-id resend rechecks arrival evidence and
  requeues the same id only on proven non-arrival; later transcript
  proof reclassifies the filing delivered and notifies the sender
  once.
- Enqueue stamps `recipient_agent`, `recipient_token` (a
  `sha256:<12hex>` marker; the raw token is never persisted or
  printed), and `sender_agent` on the queue item. Pending receipts
  name the deadline and the marker; receipts answer from archive
  records after a stop; stranded-archive set-asides notify senders.
  Printed markers are stable (G2): token redaction is idempotent
  and never marks a marker again, so a printed `recipient_token`
  is the same marker in both editions and still matches its token.
- Undeliverable and out-of-attempts filings record reach too
  (G3): text that can never be typed is proven-not; out of
  attempts takes the verdict its stamps prove, else unproven.
  Every notice (watcher undelivered and quarantine notices,
  sender notices, the owner alarm) decides the resend from that
  recorded verdict — proven-not resends, unproven and pre-verdict
  filings take the same-id recheck — and no notice instructs
  reading a pane as the decision procedure.
- Blocked heads: a closed blocked-reason enum is recorded on the
  item; permanent classes file `failed` (reached-no) after
  `BLOCKED_PASS_BOUND = 3` consecutive settled passes so followers
  proceed; busy classes never file for busyness.
- Notice ledgers are kept while their filing record exists (no
  lookback expiry); pre-existing filings batch-notify per sender on
  the first pass with this build instead of being skipped.
- `still_queued` is computed from actual queue state for explicit
  ids at every emitter, the enqueue-cancel ending included.
- The Python transcript proof reads a 4000-line scrollback tail
  where the Rust edition reads the harness transcript file. The
  bound is the safe direction: a prompt buried under more than
  4000 lines of output reads unproven in Python (same-id recheck),
  never proven-not, and the Rust witness still reclassifies it.
- Differential parity (2026-12-08): the screen transcript-region
  proof is part of the definite-state proof in both editions,
  baseline-aware. Each delivery records its pre-typing transcript
  counts (`transcript_baseline`: visible and scrollback copies of
  the typed text above the composer) with the inflight barrier;
  only a count that rose proves the delivery was taken, staged
  composer text never counts, and a repeat send of identical text
  already above the composer is not proved by the old copy. The
  Rust plain-client verdict now reads the screen transcript
  region (its composer-view machinery) beside the harness
  transcript file, with the settled second look the Python
  verdict uses before a proven-not filing; the Python verdict
  threads the recorded baseline through its recheck paths.
  Copies count only where typed input lands (the read-back
  fingerprint regions), so words printed into tool output never
  prove a delivery, and the pane-level screen proof never
  overrides a probable-misroute or recipient-changed verdict:
  only program-level evidence (the harness transcript) rescues
  those filings.
  Python also records the confirmed input stamps
  (`paste_started_at`, `paste_written_at`, `key_sent_at`,
  `prompt_written_at`) as the Rust tracking runtime does, so
  both verdicts weigh the same evidence. A filing with no
  recorded baseline keeps the legacy presence semantics. The
  herdr-agent differential's transport-lost-after-write case now
  expects delivered (rc 0) in both editions: the fixture submits
  the prompt and then loses the transport, so the new copy above
  the composer proves it taken and delivered is the truthful
  definite state. Managed pending artifacts differed only in
  `recipient_token`: the generation token is minted per start,
  so its marker can never agree across roots; the writers stamp
  the same marker shape, and the snapshot now normalises the
  marker value while still pinning its presence and shape.
- Python edition parity: three-state reach recording (legacy
  mapping included), transcript proof before misroute filings —
  read from the scrollback tail when the prompt has scrolled past
  the visible screen, matching the Rust harness-transcript reach
  (G4) — deadline-free typing, the pending-expiry bound, blocked
  filing, same-id answers, and recipient stamps are mirrored. The Python receipt
  surface is `status --message ID` with the Rust document and exit
  statuses; the Rust edition answers both `receipt` and
  `status --message`. (This replaces the draft's Rust-only receipt
  statement above.)
- Gate-round clarifications (2026-12-08): delivered, pending/held,
  and failed send documents share one field set in both editions
  (`agent`, `pane`, `recipient {agent, pane, token}` beside the
  queue result or failure fields); `agent` and `recipient.agent`
  name the resolved record agent, never a typed rename alias. The
  receipt command string names its own edition's surface (Rust
  `agentctl receipt NAME ID`; Python, which has no receipt
  command, `agentctl status NAME --message ID`), and the
  differential canonicalizes that one string while comparing the
  receipt document itself exactly. A resend naming a delivered id
  answers delivered (rc 0) and types nothing new — the definite
  state, replacing the pre-#2874 duplicate refusal. Paused input
  stays a refusal (an error before anything is queued), never a
  blocked-pending filing, in both editions. Proof reads are
  best-effort in both editions: a screen or scrollback read that
  fails degrades that proof leg to unproven and never raises out
  of a drain, a verdict, or a recheck. A drain lists the prompts
  it set aside untyped (`cancelled`: pending-bound expiry and
  tombstone retirements), present only when nonempty. Recovery
  and adoption preserve legacy record and queue bytes: recipient
  and baseline stamps apply only to items the current build
  enqueues or claims for typing, never retro-stamped onto adopted
  legacy items by recovery, receipt, or archive reads.
