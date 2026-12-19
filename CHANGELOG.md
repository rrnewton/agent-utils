# Changelog

User-visible changes to agent-utils, newest first, grouped by week (Sunday to Saturday). Each
line names its tracking issue; `#N` is `.minibeads/issues/agent-utils-N.md` in this repository.
Older changes are in the git history. If your team went down, start with the
[recovery guide](common/docs/agentctl/recovery.md).

## Week of 2026-12-20 (Dec 20-26)

**agentctl**
- agentctl 0.44.0: `-C DIR` changes directory before discovery in both editions, the top-level help groups every command by job with summaries read from the parser, and the core reads answer `--json` with a versioned schema and one error document on failure — with no renames and no default-output change, because live scripts parse `list` and `status` without a flag; `adv` tiering, a human default and the no-project error stay later slices (#3350 agentctl-cli-slice1).
- agentctl 0.43.0: a validate slot refuses a lane by name in both editions, before a record, tab or pane stands, because the lifecycle won't let a bound lane finish — it can't carry the handoff a plain stop requires, wrkslots doesn't salvage its work, and recycle refuses it; the refusal names a fresh agent slot for the lane and `wrkslots run` at the checkout for a command, the #3195 landing check still runs first so older pairings keep their refusals and their agent launches, and revive and the owner bind judge the same way (#3132 slot-type-launch; hermetic Git and Eden tests only).

**wrkslots**
- wrkslots 0.25.0: `shell-command` and `run` take the slot type from the record — slot names are unique across types — and the JSON reply and printed `run` line carry the held type, so a launcher judges what it may bind from evidence instead of meeting a mismatch it never asked for; a named type the record doesn't hold still refuses, a coordinator box carries none, and the image verbs keep their agent default (#3132 slot-type-launch).

**farmd**
- farmd 0.59.0: the HTCondor envelope carries the whole expected manifest claim in one typed field, kept in the coordinator record so a giveback's resubmission can't return unpinned, and the launcher re-derives it before displacing anything while the wrapper does it again from its own single config load just before the plan, with a typed giveback for a mismatch — a pinned cold digest at either readiness gate included — and ordinary refusals for a veto, custody, or a broken pin; no submit path pins a claim and no requirement renders one, so it stays dark until matching and the disposable proof land (#3146 validate-spool-typed-request-design).
- farmd 0.58.0: a typed giveback in the HTCondor wrapper result resubmits a foreground job without spending an attempt, holding only the refusing node until it republishes its manifest fact or a capped backoff passes, with a ceiling of its own; ordinary could-not-run starts still spend attempts, the background reclaim is unchanged, and nothing emits a giveback yet because the envelope carries no expected claim (#3146 validate-spool-typed-request-design).
- farmd 0.57.0: the HTCondor launcher publishes a manifest fact on a slow thread of its own and every successful capacity-cron run advertises the claims, empty set included, while the parser believes only the foreground partitionable ad whose static identity still matches; nothing matches on a claim yet, and the disposable proof beside both startds is still owed (#3146 validate-spool-typed-request-design).
- farmd 0.38.0: Windows gets the client, and only the client — the job verbs, health, dashboard, tray, and installer speak the reference wire over numeric loopback TCP, usually through an SSH forward, while a worker, a server, HTCondor, worker configs, and Unix sockets refuse by name; the installer's v1 transaction writes a tray launcher and a Startup stub where Linux has a unit and its enabled link, tokens are judged by their DACL instead of a mode, status still can't see Task Manager's StartupApproved switch, and no interactive shell click is proven yet (#3105 farmd-tray-dashboard).

## Week of 2026-12-13 (Dec 13-19)

**agentctl**
- agentctl 0.42.0: the headless wrapper wakes the Rust bridge for the turn it just wrote — a name-only datagram after a chat prompt starts, a reply block lands, or an approval event is appended, with delivery scanned before capture in that round — because polling left a bound agent waiting on the ten-second scan and the reader round-robin; the event log stays the one durable queue, replay and the retained polls cover a lost wake or an undiscovered bridge without storing anything twice, and it lands after #3321 restored correct capture, with a disposable bound lane's live proof still owed before deploy (#3178 headless-push-events).
- agentctl 0.41.1: converting a Claude lane to headless no longer races the old process, because `stop` waits after the pane close for the pinned harness and the session's writers and reports `harness_exited` in both editions, a headless resume preflights those writers before writing a record or a unit and refuses by name without signalling them, and a wrapper guard refusal lands in the agent directory, where the failed start finds it beside journalctl's own stderr instead of `(no journal lines)` (#3194 headless-session-writers).
- agentctl 0.41.0: `!nobots` anywhere in a chat message keeps it from the bots altogether — no request, no reaction, no answer and no delivery, whoever sent it, in a bound thread and on a rescan too — because the operator's ignored prefixes only match at the start of a message and still earn a rejection reaction; the exact lowercase token counts with punctuation around it while `!nobotsx` delivers, `!help` lists it, Python's bridge honours it as Rust's does, and a listed relay peer's signed mail is the one exemption (#3171 chat-nobots-token).
- agentctl 0.40.0: Pi runs as a pane, headless over RPC, and as an agentcloud driver, with structured model and effort, assigned sessions, exact transcript receipts, steering, interrupt and compaction; headless approvals never wait, because Pi asks nothing before tool calls and extension dialogs are cancelled at once, while a pane question can still park a turn and the profile listing says so. Fixtures and live probes cover the wire forms; a live pane run, a live wrapper turn and a live cloud session remain unproved, and the harness support matrix names each row (#3126 agentctl-pi-driver, #3128 agentctl-pi-headless).
- agentctl 0.39.2: a pending Codex goal the thread already holds exactly is filed delivered with `native_goal` proof and never retyped, because a redundant `/goal` opened the Replace picker over every prompt behind it; any doubt still types as before, the working wait confirms its own picker even when a pursuing lane reports working at once, and `prompts`/`answer` take the narrow-pane picker whose option descriptions wrap or are cut, while near misses and quoted pickers keep their refusals; ordinary followups behind an idle-gated goal deliver while the pane works instead of waiting thirty minutes for it, with `status` naming the `head_of_line_block` and the watcher reporting a stale held slash once (#3180 codex-goal-pending-retype).
- agentctl 0.39.1: a bound headless agent's fast answer reaches the thread with its delivery emoji, because capture now judges transcript blocks from delivery start rather than confirmation, which a finished short turn can precede by seconds, and the submission check counts the wrapper's own start and transcript-recovery stamps (#3321 headless-reply-capture).
- agentctl 0.39.0: a delivered receipt grades what proved it — `harness_transcript`, `screen` or `lifecycle`, with the evidence words and `transcript: proved|unproven` — because three sends a recipient said it never saw were in its transcript as user turns all along while their receipts carried no evidence at all; a confirmed record now takes one positive transcript look before it closes, and a miss never downgrades the delivery or types the prompt again (#3160 delivered-transcript-proof).
- agentctl 0.38.3: the watch hooks-trust sweep skips headless, cloud and turn-runner records, because it judged only the harness and a headless Muse lane therefore failed with "it has no pane" in every pass; a genuine Muse pane still has its exact dialog answered, and a malformed record still reports (#3159 hooks-trust-pane-only).
- agentctl 0.38.2: the durable writer's directory sync follows a linked directory as its temporary and rename always did, so the writer keeps no second copy of the linked-state trap; entries and temporary cleanup keep refusing links (#3158 team-pin-symlinked-bridge-state).
- agentctl 0.38.1: `services team-pin` carries the outbound helper through a bridge state the unit names by its old migrate-state link, because discovery now resolves that link the way the bridge itself does instead of failing the durable write with `Not a directory` after the rename landed; the unit spelling stands, a linked `bridge.json` still blocks at the census and again under the state lock, and the rollback copy replaces a planted leaf rather than writing through it (#3158 team-pin-symlinked-bridge-state).
- agentctl 0.38.0: tier0 status notices coalesce into one daemon digest per recipient, released to an idle recipient after one quiet minute or a 30-minute cap, with deadlines ordering eligible work below absolute tier3, spacing never waived, queued copies revalidated before a drain, and notices saying `[agentctl daemon]` while historical parsers accept the old prefix (#3131 message-pacing).
- agentctl 0.37.1: headless Muse sessions get their workspace, because the wrapper ignored the agent's directory and a fresh `muse serve` lane ran with no workspace tools while looking healthy; canonical `workspaceRoots` travel on `session/start` and every turn, so a resumed older session is repaired in place, and a fresh session that still reports no workspace is refused (#3154 headless-muse-workspace-roots).
- agentctl 0.37.0: `agentctl replace NAME --file brief.md` gives a finished lane a new task in a fresh session, ending its old session and relaunching it in the same pane, tab and slot on the same harness or another, with the brief as the new session's first prompt; it means what deleting and starting new would mean, so chat bindings and children don't follow without `--keep-bindings`, a lane that isn't idle refuses unless you wait or force it, prompts queued for the old task need an explicit policy, and `--name` renames the lane for its new task, Muse panes included in both editions, and a slotted lane recycles its slot through wrkslots with caches kept and a fresh branch at the landed ref, though that slotted path still needs its real-lane proof and an Eden checkout refuses (#3137 agentctl-replace-new-task).
- agentctl 0.36.0: an Eden slot lane works in its checkout, with the slot path and any checkout alias recorded for revive, restart, restore and coordinator turnover, in both editions — the write-sandbox coercion excepted, since that's Rust-only and Python now refuses a profile declaring `write_sandbox` instead of launching it unboxed — and with the Rust slot manager's loader judging Eden backings by the Eden rule; cgroup is the monorepo candidate because it confines nothing, userns keeps the view and the alias but still can't do Sapling store work, root and a missing mount refuse before a record or a tab stands, and an old slot manager refuses rather than starting a lane in its slot. Hermetic Muse tests are the whole evidence — cgroup at the mount, an alias across two revives, the early refusals — beside a real coerced write-sandbox launch in Rust of a harness with no root relay, which Muse isn't (#3195 agentctl-eden-slot-launch, first slice; no live Eden lane has run through it yet, and the daemon stays outside the caps).
- agentctl 0.35.1: incomplete pacing evidence reads as uncertain, because only absence reads as empty and a held outcome is uncertain when the census or a queue search could not see everything (#3131 message-pacing).
- agentctl 0.35.0: `agentctl pacing` joins held judgements to delivery receipts over day files, by exact recipient and message id, with ambiguous and unjoinable rows named rather than guessed at (#3131 message-pacing).
- agentctl 0.34.2: pacing rows name the registered lane rather than its harness, and enqueue stamps take the pacing lock once because locking it twice inside one struct literal hung every managed enqueue (#3131 message-pacing).
- agentctl 0.34.1: pacing telemetry names its message with an additive message id and queued time in both editions, while older rows without the fields are not joinable (#3131 message-pacing).
- agentctl 0.34.0: Rust watcher drains pace agent messages and never pace the owner, with drain and retry sharing one order and judgement, held work keeping its pacing reason, and Python refusing `--tier` because that edition has no watcher; this commit must not land alone, since its managed enqueue deadlocks and the telemetry fix later in this stack removes that deadlock (#3131 message-pacing).
- agentctl 0.33.0: a chat event sink may opt into `short_refs.snapshot`, the whole short-reference document of one channel, offered by the running bridge at its first check, on a change, and on a five-minute heartbeat, so a reader that doesn't share the bridge's disk can resolve references and a dropped record heals itself; records carry only the known v1 fields, a damaged file offers nothing, the consumer deploys first because an older bridge refuses the whole sinks file, and no consumer or live sink stands in this change (#3196 chat-short-refs-push, producer slice).
- agentctl 0.32.0: `doctor` names a bridged team that doesn't link the `agentctl-chat` skill in both `.agents/skills` and `.claude/skills`, with one `chat-skill-link` row per missing, copied, broken, wrong, or unreadable path, because setup linked the suite skills once and a team that connected a deferred bridge later had no step that added it; a valid user-level link covers a missing team path while a wrong one isn't excused, unbridged teams owe nothing, a bridge discovery can't see isn't covered, and setup now links and verifies the skill when chat is connected (#3136 chat-skill-link-check).
- agentctl 0.31.0: a coordinator replacement rewires the old generation's reports first, through every set, handover, `stop --handover-to`, health turnover, and `--as-coordinator`, and `agentctl coordinator repair-reports [--from OLD] [--apply]` audits without writing and repairs reports an earlier replacement stranded, without claiming unowned or other-registry lanes; a rewire that would close a raw cycle clears the coordinator's own edge first, so the printed split stays runnable, `--apply` refuses while a record is unreadable, and a success warns when the tree is materially wider than the counted span, while cap arithmetic doesn't change (#3129 direct-report-cap-guidance).
- agentctl 0.30.1: `org move` normalizes a raw cycle the effective tree hides — through the coordinator's ignored manager, reshaped, attached under, or repeated over the current root — because the old planner stopped at an effective match and the strict split checks then refused the split its warnings print; a disconnected cycle stays, the read-back compares recorded managers, org writes take the one global lock order beside a coordinator replacement, and the speaker guides state the same-user trust model plainly (#3135 org-move-team-speaker).
- agentctl 0.30.0: `org move` inserts a new root above the coordinator or moves a subtree to a new parent in one command, with a dry run that shows both trees and every write, because the old three-command dance silently dragged every implicit report along; the planner pins what would drift, refuses ambiguous records by name, and reads the tree back under the locks. `org speaker` lets the root or the owner console grant a named lieutenant a revocable team-speaker right that `tree` shows, while the interim stays a local handoff through the root (#3135 org-move-team-speaker).
- agentctl 0.28.1: every direct-report cap refusal and the warning at 6 print the split that fits — one start creating a sub-coordinator that takes a fitted counted subset, beside the same subset delegated to an existing live one — because the old refusal named only `delegate`, which assumes a sub-coordinator a full coordinator often hasn't got; where no single start can fit both managers it says so, a refused `--takes-reports` subset is corrected to the nearest count that fits, and cap arithmetic doesn't change (#3129 direct-report-cap-guidance).
- agentctl 0.28.1: every direct-report cap refusal and the warning at 6 print the split that fits — one start creating a sub-coordinator that takes a fitted counted subset, beside the same subset delegated to an existing live one — because the old refusal named only `delegate`, which assumes a sub-coordinator a full coordinator often hasn't got; where no single start can fit both managers it says so, a refused `--takes-reports` subset is corrected to the nearest count that fits, and cap arithmetic doesn't change (#3128 direct-report-cap-guidance).
- agentctl 0.28.3: `!who` charts the current agent's subtree alone — a bound thread's agent, or the channel's own agent when no thread is bound — because admission scoped a chart only from a binding, so a channel whose agent sits under a coordinator answered with the whole registry above and beside it, while a bound thread buried its agent under the chain above it; a vanished binding still never widens, a bridge target that isn't registered keeps the whole registry and names the missing target first, a cycle outside the subtree doesn't print though `!who NAME` still reaches it, and the footnotes print as their own paragraph, since prose straight after a list folded `Details:` into the last agent's line (#3197 chat-who-subtree).
- agentctl 0.28.2: `!who` places every lane by the control tree, so a lane whose manager edge doesn't resolve — none recorded, proof-less, foreign, or naming an earlier coordinator generation — hangs under the designated coordinator instead of going flat in the channel or dropping out of the coordinator's thread, and a coordinator with a parent no longer prints its subtree twice; disconnected cycles keep their header and stay outside the bound sub-team, counts describe the tree shown, sibling order still ranks only resolved edges, detail names the actual cause without printing a token, and the pinned legend line is gone (#3127 chat-who-effective-tree).
- agentctl 0.28.1: a direct-report cap refusal and the warning at 6 print the split that fits — one start creating a sub-coordinator that takes a fitted counted subset, beside the same subset delegated to an existing live one — because the old refusal named only `delegate`, which assumes a sub-coordinator a full coordinator often hasn't got; where no single start can fit both managers it says so, a refused `--takes-reports` subset is corrected to the nearest count that fits, and cap arithmetic doesn't change (#3128 direct-report-cap-guidance).
- agentctl 0.28.0: `services team-pin` moves a bridge's outbound helper inside the bridge's own transaction and counts only the pinned snapshot's canonical file as on the pin, because the census and guide had pointed `bridge.json` at the team's `current` link, which the runtime refuses at startup, so a bridge could read converged and not restart; skips write nothing, failures restore a real old helper, digest-pinned authority blocks the move, prune keeps the snapshot a helper names, and the report's outbound fields change as its changelog names (#3109 team-pinned-agentctl).
- agentctl 0.27.0: `services team-pin` deploys one registry from its committed submodule gitlink and flips that team's `current` last, while a marker makes host-wide turnover skip the registry and watch repair keeps working; the snapshot still carries agentctl and Slack only, with the rest named uncovered (#3109 team-pinned-agentctl, first slice).
- agentctl 0.26.0: a lane can switch harness in place in the Rust edition, keeping its name, pane, tab, queue, slot and chat bindings while the target starts fresh with a handoff; fresh sessions are captured from what the harness reports or holds, never invented, target profiles with environment variables refuse, and agy directions are fake-tested only (#3090 agentctl-harness-switch-in-place).
- agentctl 0.25.1: `watch` and `watch-agents` now drain a queue holding only `inflight/` items, which every pass used to skip because nothing was pending, so an item a dead drainer claimed is quarantined as possibly submitted and never retyped, a live claim stays with its owner, and an item whose stamps prove no input began returns to pending and is typed by the same pass; each `queue_drains` row gains `inflight`, `inflight_remaining`, `quarantined`, and `reclassified`, with its typed and quarantined figures taken from the drain results themselves rather than filenames observed around them, and the row carries each remaining claim's age and why the drain left it there, so a young live claim stays healthy in both watchers while one past a ten-minute bound, or one the pass couldn't judge, doesn't; `--check-only` reports the inflight items without changing anything on disk (#1434 inflight-only-queue-recovery).
- agentctl 0.24.0: `chat deregister` silently archives one readable, stopped, discovered bridge on the same filesystem from a digest-pinned dry-run plan, with a resumable journal, unprotected queue tombstones only, no force and no undo; journals fence both editions and Python refuses the command with exit 2. `chat retire` shares the wider queue derivation, so it may now refuse typed, demand `--force` for unreadable or archived unknown rows, or tombstone queues it previously didn't see (#3085 chat-bridge-deregister).
- agentctl 0.21.0: headless Muse stops misreporting (#3091 headless-muse-honesty). An interrupt names the exact turn the harness started, or refuses; a host refusal reaches the caller and holds no queue. A vanished queue item is `unknown` and one set aside untyped is `cancelled`, never `delivered`, and a headless `send` exits by its outcome, so this is a behaviour change for anything that read exit 0 as delivered. A failed Muse turn records its typed error for `tail`, `doctor` and the watcher, the journal search finds `sessions/YYYY/MM/DD/<id>`, and `doctor` in both editions diagnoses a wrapper record from its wrapper, queue and event log instead of calling it a missing pane. A disposable live drill passed end to end before the review fold, and a scripted MSP peer covers the busy turn, compaction beside it, the refusals and the failures; the drill has not rerun on the folded code.
- agentctl 0.18.0: chat event sinks stamp proved post authorship (closed kinds and origins, unknown where unproved) and may opt into a publisher-only `binding.changed` wake, poll staying truth; consumer store and display remain, and the Rust API breaks as its changelog names (#3060 chat-authorship-events, D1 and D2).
- agentctl 0.17.1: a Codex spinner beside faint, unknown, or foreign composer text no longer reads as empty and idle, so a drain won't paste over it or press Enter on it in either edition; every composer-shaped key path attributes the whole composer, while a braille spinner beside only the drain's own prompt still submits it (#3089 codex-spinner-drain).

**agent-teams**
- agent-teams 0.6.1: `--version` reads its exact commit from the hash-bound stamp beside the binary, so an unrelated commit no longer recompiles it (#3199 head-provenance-stamping).
- agent-teams 0.6.0: a lieutenant holding an `agentctl org speaker` grant sends and receives team mail as themselves, fresh `--to-agent` mail and replies included, while old receivers still deliver everything to their coordinator and a revoked address reroutes there with a warning instead of losing the message; the team identity, tag, and frozen signature material don't move, and `relay.sig4` covers the new agent fields (#3135 org-move-team-speaker).
- agent-teams 0.5.0: the hub-relay gate lands before the hub, so the ledger honours exactly one well-formed relay hop only from the key-authenticated peer a dedicated forced command named, with the hop bound to the envelope's origin and every other trace route-refused before a claim on every path in, while link health skips a route only while it's fresher than twice `link.ping_seconds` and a manual down stays down; nothing produces a trace yet, so no live traffic moves, and spool, pull and link supervision remain (#3115 mesh-relay-auth, mesh foundation slice 1).
- agent-teams 0.4.2: a refused attempt in the sender's outbox keeps the receiver's exact `accepts_from` reason beside the state, the resend after an unknown receipt included, while successes keep their bare state (#3118 agent-teams-refusal-detail).
- `accepts` shows and amends one sender's `accepts_from` kinds; show/probe expose rules (#3063 agent-teams-accepts-amend).

**wrkslots**
- wrkslots 0.24.1: create journals are readable in both editions again and an interrupted `create --attach-branch` can finish, because the journal now records an attach properly; **persisted format:** attach journals carry `planned.attach_existing` plus an `x.min_wrkslots_version: 0.24.1` floor, ordinary journals keep their old shape, broken 0.24.0 journals recover where they recorded the state and refuse fail-closed where they didn't, resume re-proves the branch before resetting it, and abort never deletes a pre-existing pushed branch.
- wrkslots 0.24.0: `create --attach-branch` (both editions) attaches an existing local branch when not checked out elsewhere and already contained on the configured remote (using explicit `--start`, else `refs/remotes/<remote>/<branch>`, else the pushed local tip), refusing unpushed or checked-out branches.
- wrkslots 0.23.0: `pre_remove_hooks` configuration key runs ordered shell commands (or `{command, slot_types}` entries) in every checkout before removal in both editions and refuses on non-zero exit before salvaging or deleting anything; explicit single-slot `remove` adds `--skip-pre-remove-hooks` (requiring `--coordinator-authorized`).
- wrkslots 0.22.0: `clean-caches` accepts repeatable `--exclude SLOT` to keep named slots untouched during `--yes` or report-only runs, reporting them as `EXCLUDED` and refusing unknown names or `--only` combinations before touching any cache.
- wrkslots 0.21.14: Eden removal no longer enumerates a whole revision or holds the registry locks through its slow proof, because parent versions come from calls scoped to each changed path, one slot's Sapling, Eden and daemon calls share aggregate pre-destructive, destructive and locked pools under per-call caps, and ordinary removals defer the fresh proof and removal sequence behind a finish journal and the deletion flock; recovery, proof manifests, mixed Git-and-Eden rows, dirty or down-daemon validate checkouts, direct finishes and removals without a complete reconciled plan stay inline, where the pools bound their external calls rather than the lock hold and a hung daemon can still hang a plain FUSE read, while the destructive reserve follows the sequence into the locks, bounded removal commands bring the caller back and reap the process group it can reach -- a transient service under the user manager or a root helper that outlives `sudo` may outlive the refusal, so a privileged unmount timeout ends the removal's mount work there and any unbind problem ends a create rollback before it deletes the only redirection record its retry reads, with a fresh host mount table judging an ordinary unbind failure and verifying a successful one, since the privileged `umount` runs in the host namespace and a peer namespace's own table would call a busy host bind clean and miss a stacked copy alike, so a retry repeating a finished `umount` recognizes that bind as already gone rather than failing on `not mounted` for good, while a bind the host still shows or an unreadable host table keeps the original problem, the read runs in a clipped killable child on every route rather than reading `/proc/1` direct, a pool spent before the read refuses by name where a read that spends what was left is an unreadable table outside supervision, leaving the original problem behind a failed `umount` and the verification problem behind a successful one, with the supervised read's payload, child and opened path pinned rather than a root entry every namespace has, and both sides of its bound pinned too, since a generous caller alone can't show a tighter pool reaching the call as itself, and a grouped validate item whose fresh census refuses rolls its prepared finish back, fence included, so the rerun the refusal invites doesn't meet its own journal or the batch seal, while a rollback that can't prove its conditions keeps the journal and names `wrkslots recover`, Eden stretches spend neither clock of the item budget either (60 seconds before the salvage work a slot carries scales it), in-process FUSE hashing included, since a clean checkout that fits its pools otherwise refuses at the registered liveness command without spawning it, while Git, liveness and census work keep that budget, with the guide scoping the pools to the Eden calls they bound -- the in-process hashing, archive re-hash and teardown beside them answer to no time bound at all, and a pure-Eden item reports `seconds_before_deletion: null` because its finish never ends the deadline -- and a timeout still earns no table read in its own attempt, and the image backend's `sudo` probe and FUSE mount keep their own runner outside this path, while salvage lets the ledger alone feed classification, the bundle and the exports and takes custody of the rest -- the census used to union in every candidate no sibling ledger recorded, which let a clean review slot at its recorded head enumerate 859 drafts (the split between ledger nodes and adopted orphans isn't recoverable from that archive) and spend Sapling's whole cap writing an 885 MB partial patch for a merge older than the slot, so the unrecorded candidates after draft attribution now go into the receipt's `unjudged_custody` list against the backing repository that `eden remove` never destroys, with rewrite relatives of recorded drafts staying accounted and a bundle still carrying intermediate ancestors down to the public bases, custody alone archives a receipt and nothing else, a merge the slot owns takes a header record naming the bundle as its carrier instead of an export verification only re-hashed, and the read-back clones only where a patch needs proving in one, with custody outside the digest so sibling activity can't invalidate a standing proof, a custody-only archive with its custody emptied or deleted failing as hollow instead of verifying as an older archive no version wrote (mounted salvage rewrites it, a gone checkout refuses), and no gate yet on deleting or reseeding a backing that custody still names -- and a thousand changed tracked files can still refuse, and scratch fixtures, stub daemons and real Sapling against test repositories are the whole evidence, with no real daemon or lazy checkout touched (#3187 wrkslots-eden-remove-aggregate-timeout, the full stack from 0.19.0; Python edition, since the Rust edition refuses Eden removal).
- wrkslots 0.18.0: the Eden host cap reads the kernel mount table beside the slot daemons wrkslots manages, so a checkout cloned by hand holds the cap exactly as a slot does and the fixed reserve for the default instance goes away, with that instance still never invoked or read; breaking, since the `eden` status object drops `default_instance_reserve` and a cap sized around the reserve now judges the measured host, while an unmounted hand-made checkout and a hand-made NFS one stay invisible by design (#3240 eden-census-mount-table).
- wrkslots 0.17.3: an ordinary remove finishes behind a refusing proxy when every checkout's exact salvage commit sits in a verified bundle under the default archive root, so slots at the cap don't wait for a flag nobody passed; the outage must repeat without redirects, deletion re-verifies the bundle, and a changed checkout, authentication and host-identity failures still refuse, while recovery replaces a lost shared bundle (#3323 wrkslots-offline-removal).
- wrkslots 0.17.2: removing a slot with a shared submodule doesn't break Git in the sibling slots any more, because the fence repair repoints the linked worktree's own `gitdir` link instead of writing `core.worktree` into the primary's shared module config and then deleting the fence it named; it also clears a value an earlier fence left there, and the Rust edition never made the write (#3179 wrkslots-core-worktree-removal).
- wrkslots 0.17.1: `--version` reads its exact commit from the hash-bound stamp beside the binary, so an unrelated commit no longer recompiles it (#3199 head-provenance-stamping).
- wrkslots 0.17.0: `wrkslots recycle` in both editions keeps configured caches at the same path, archives gitignored cruft outside them before deletion, rechecks an exact clean list, and journals an interrupted run to completion, while dirty, unpublished, held, gated, mismatched, and Eden checkouts refuse by name (#3137 agentctl-replace-new-task).
- wrkslots 0.16.0: `shell-command` names an Eden slot's checkout and where its pane lands in both editions, validates the alias before printing under the view's own rules — masked and symlinked-parent paths included — and refuses a slot-type mismatch, while a direct `run` shares the one-Eden-checkout guard and refuses Eden under root outright; the Rust loader also stops judging an Eden backing by the Git sibling rule, so one Eden slot can't refuse another slot's launch (#3195 agentctl-eden-slot-launch, first slice; userns still can't do Sapling store work and no live lane has run yet).
- wrkslots 0.15.3: one Eden slot no longer poisons the Rust loader, since all three Rust sites dispatch on `vcs` instead of judging an Eden host backing by the Git sibling rule (#3195 agentctl-eden-slot-launch).
- wrkslots 0.15.2: a validate owner that only moved cgroups still proves its slot, because owner authority compares pid, start ticks, boot, and host while agent slots keep exact equality (#3141 wrkslots-validate-owner-cgroup).
- wrkslots 0.15.1: a fenced custody retry proves what it deletes (#3114 distributed-dag-partitioning).
- wrkslots 0.15.0: cache custody transfers a slot cache by journal, and a stale journal can't delete a recreated slot (#3114 distributed-dag-partitioning).
- wrkslots 0.12.0: the Python full `doctor` proves kache store identity when opted in -- a `kache:` section plus mismatch, unverifiable, second-daemon, default-store, and grouped wrapper-without-store findings, from `/proc` and store state only, kache never invoked; off pays no scan and `--quick` names it skipped. Budget/GC, the build guard, the Rust half, and retirement remain (#3067 kache-store-identity, first slice).

**dagrun**
- dagrun 0.23.0: validation enables raise-only zero-test memory raises, so a step proved killed at its own cap before one test starts at 1.5x that installed cap under the configured ceiling, while no baseline is lowered or estimated; this lands after #3150 takes 0.22.0, and the cross scenario still needs a heavy-window run (#2339).
- dagrun 0.22.0: journals and validate receipts say whether a hint derives its cap from a baseline, beside peak, ceiling and memory events (#3150; this takes 0.22.0, before #2339).
- dagrun 0.21.1: `--version` reads its exact commit from the hash-bound stamp beside the binary, so an unrelated commit no longer recompiles it (#3199 head-provenance-stamping).
- dagrun 0.21.0: journal `step_end` records carry the read-back memory ceiling and the kernel's memory counters beside the peak in both editions, with measured zeros kept and unmeasured cgroups contributing none of the fields rather than a requested cap or invented zeros.
- dagrun 0.20.0: declared outputs are measured under one bounded, contained, byte-identical contract in both editions, with directory symlinks never followed and hashing timed (#3114 distributed-dag-partitioning).
- dagrun 0.19.0: journals carry each boxed step's memory peak, steps stop inheriting the outer profile store, and gates point profiles beside the ledger while archiving every pruned run's journal gzipped first (#3114 distributed-dag-partitioning).
- dagrun 0.18.0: time-series traces carry cgroup memory beside CPU in both editions, with unmeasured and after-exit anon cells blank rather than zeroed (#3114 distributed-dag-partitioning).
- dagrun 0.17.0: steps declare typed inputs and outputs, and outputs are measured into the profile row; inputs have no consumer yet, and nothing learns a size or prices a transfer (#3114 distributed-dag-partitioning).
- dagrun 0.16.0: published artifacts can carry measured bytes, and validation adapter bundles declare theirs across 25 edges (#3114 distributed-dag-partitioning).

**farmd**
- farmd 0.37.0: the GUI installer gets a typed backend, because a tray shouldn't duplicate unit logic — `install plan|apply|status` self-copies the binary, writes the client config health and the dashboard now read, and manages the tray unit transactionally, so a failure partway leaves no partial install and a repeat changes nothing; credentials stay out, status executes nothing, and `tray --stream` carries real health under the poll contract, beside the Linux StatusNotifierItem tray, while Windows waits for its client-core port (#3105 farmd-tray-dashboard).
- farmd 0.36.0: the reference worker advertises an all-or-nothing manifest claim with leased eligibility false; nothing matches on it and HTCondor carries none yet (#3146). Upgrade the server before workers, because the field appears automatically and an older server refuses the claim parse; rollback needs workers first and every persisted worker record still carrying a claim rewritten or removed, since an older server won't read a record carrying the claim.
- farmd 0.35.0: a dark hermetic profile-manifest producer, with one typed preflight carrying the observed image digest and every static shape refusing before a runtime spawns; no caller, lease wiring, or credit stands in this change (#3146).
- farmd 0.34.0: placement sits beside class, because a background job isn't a kind of job — foreground work reserves CPU and memory against the live governor band, while background work reserves memory under its own cap and concurrency on a separate HTCondor startd, runs at nice 19 with the idle weight, and yields first; both backends read one dated governor fact, START mirrors the launcher's admission apart from the host reserve, a declared snapshot vetoes the node when it's absent, torn, stale, or future-dated, and an evicted job resubmits under a durable epoch with one ceiling instead of spending an attempt or coming back twice. Governed HTCondor execution still refuses by name, though a disposable pool proved band caps, freeze, reclaim, and container isolation, because a binding reserve and undefined-identity reachability still owe evidence, and request carving stays raw, so oversubscription isn't fully delivered there (#3186 farmd-politeness).
- farmd 0.32.0: a box whose administrator hasn't delegated the cgroup controllers can run one named profile anyway, because doctor reported `cgroupControllers []` beside a present pinned image and every job refused with no next step; doctor names the `user@.service.d` Delegate= drop-in and the fresh session it needs first, and `"limits": "wall-timeout-only"` is the operator's explicit choice where nobody will make that change — ungoverned Podman at network none, trusted submitters, one slot, no CPU, memory or pids bound at all, the wall timeout and proven custody still binding, and the advertisement, every attempt reason, doctor and the v7/sandbox-10 manifest all naming the policy, while a box that can enforce limits refuses the stale opt-in. A disposable job on a genuinely undelegated box still owes the live proof, and 0.31.0 stays the pool slice's (#3172 farmd-controllers-missing; #3173 farmd-readonly-input-mount is filed as design, since a host path needs a content-identity decision before a mount).
- farmd 0.31.0: one strict inventory prints a standing HTCondor pool and installs nothing — partitionable primary and backfill slots, fixed ports, one scoped token per node, capacity admission before matching, and a host launcher whose quotas hold the envelope and whose client waits for custody before an evicted attempt answers; classification is bilateral and undecided HTCondor work refuses before anything is written, while the governor ramp, an object-store plugin, and any live deployment remain (#3139 htcondor-standing-pool).
- farmd 0.30.2: a setup timeout isn't broken custody in the unwired lease core, so a loaded host and a tight bound can't drain the pool one unbroken pair at a time (#410 farm-ci-local-cross-host).
- farmd 0.30.1: the unwired lease core proves the target it hands out from a fresh measurement, canonicalises a checkout's refs to the job's own bundle at every lease, and a failed delta costs the pair rather than the job (#410 farm-ci-local-cross-host).
- farmd 0.30.0: one exclusive lease covers a checkout and its target as a pair, because a retained target under a fresh clone ran at about 97% of plain while preserved mtimes halved the wall time; concurrent jobs take reflinked reserves, a crashed, dirty, or corrupt pair is quarantined, and the cache receipt carries the pair story. Nothing is wired yet (#410 farm-ci-local-cross-host).
- farmd 0.29.0: the cache receipt judges values as well as names, because its allowlist alone carried a registry token under `RUSTFLAGS` and a host path under `CC`; versions and compilers now have shapes that can't hold either, flags refuse secret-shaped names and paths outside the container, and the guide admits free text can't be proved clean. Cargo's other compiler, wrapper, and target spellings refuse in every profile so a target-only receipt can't claim kache didn't run while a workspace wrapper ran it, the worker's receipt check runs the internal consistency itself, and buck-re credit refuses by name instead of reading as false. Still contract only, with nothing mounting a cache (#3008 job-farm-prototype).
- farmd 0.28.0: warm kache and cargo runs earn the same ordinary CI credit as hermetic ones in the manifest contract, with either cache half allowed alone and the old developer-only cap gone; the credit requires a receipt in the ledger row naming the target's provenance and lease, the proved kache store or why it didn't run, toolchain versions, and the flags and environment that mattered, while action-cache entries and verification quorum still need a hermetic run. Nothing mounts a cache yet, and the HTCondor replan puts Condor in Podman containers in charge of network scheduling, with data tiers judged before transfer and the reference backend staying local (#3008 job-farm-prototype).
- [HTCondor mixed shapes](ai_docs/reports/measurements/2026-12-16-htcondor-mixed-shapes/REPORT.md): a disposable two-host pool ran 15 farmd jobs against artificial 8-CPU/16 GiB partitionable caps, so `HTCONDOR.md` can cite mixed CPU and memory vectors and a shared port inside the ephemeral range hiding a node for 117s beside the loopback record; the binary was a scratch build off a divergent branch and the guests mostly slept, so nothing there proves current farmd, Rank, packing quality, fair share, saturation, or a NAT execute box (#3008 job-farm-prototype).
- farmd 0.27.0: HTCondor submits adopt by `FarmdJobId`, every client verb batches its schedd query before the transaction lock, the upload fence comes from the coordinator record, and wrapper phase timings reach the attempt record; fake-schedd tested, with a real pool still to judge the constraint in this commit (#3138 htcondor-submit-adoption).
- farmd 0.26.0: `farmd accept-cache` proves a wrkslots cache custody journal against the pinned slot and store, refusing a stale journal over a recreated slot (#3114 distributed-dag-partitioning).
- farmd 0.25.3: the unwired registration contract refuses a key history no transition can reach, including a revoked key after an active one that would otherwise still take work (#3130 account-presence).
- farmd 0.25.2: the account-presence plan settles registered machines as named and reachable under their account, with the job server's global dispatch view and worker keys in place of worker bearer tokens, beside the warm-cache, HTCondor, and dagrun-size settlements; the typed registration contract lands pure and unwired, with strict OpenSSH key parsing and rotation and revocation transitions (#3130 account-presence).
- [Farm consolidation audit](ai_docs/reports/research/2026-12-16-farm-consolidation-audit.md) names one owner per contract and the proof gates retirements wait for.
- farmd 0.25.0: the delegated cgroup hook fresh-mounts cgroup2 over `/sys/fs/cgroup` in the container's namespaces before job code, so nested cases keep the job uid where a widened payload behind a read-only mount couldn't be used at all, and any failure refuses the attempt rather than running it undelegated; a disposable container proved the shape, while a live governed validate job still owes proof (#3120 farmd-cgroup-mount).
- farmd 0.24.1: the static musl target builds, since one ioctl request now uses the portable `libc::Ioctl`, and a dedicated workflow builds that target, proves the binary is static, and runs its help; the local release proof ran, while the workflow still owes its first CI run (#3116 farmd-static-binary).
- farmd 0.24.0: attempts carry bounded typed phase timings for partitioning, with absence kept distinct from zero and refusals carrying none; breaking `farmd/wire/v4`, so server, workers and clients upgrade together (#3114 distributed-dag-partitioning).
- farmd 0.23.0: trusted governed profiles may delegate the payload cgroup for nested cases, beside unconfined seccomp and system paths; schema v6, sandbox 9, and a live governed job still owes proof (#3113 farmd-seccomp-field).
- farmd 0.22.0: governed attempts that spawned carry memory and pids high-water marks plus cumulative CPU for sizing, read before collection; breaking `farmd/wire/v3`, so server, workers and clients upgrade together (#3113 farmd-seccomp-field).
- farmd 0.21.0: trusted profiles may unconfine system paths so fresh sysfs mounts; schema v5, sandbox 8 (#3113 farmd-seccomp-field).
- farmd 0.20.0: `unmask_proc` lets a trusted nested namespace mount fresh proc, proved in a disposable container; schema v4 and sandbox 7 (#3113 farmd-seccomp-field).
- farmd 0.19.0: a trusted network-none Podman profile may name unconfined seccomp, since a tracing workload can't work under an inherited filter; defaults and records don't move, sandbox 6 separates the policies, and the disposable proof remains (#3113 farmd-seccomp-field).
- farmd 0.18.0: the governed rerun 0.17.0 still owed showed a `/build` capped at the whole payload can't reach ENOSPC, because tmpfs pages charge the payload cgroup and the OOM killer takes init with the build, so farmd keeps back a heap-and-init reserve of a third of the payload, at least 128 MiB, with no size or reserve field in config — breaking for profiles that name `build_mount`, since trees get a third less room and a payload leaving under 32 MiB of build now refuses as `build-mount-memory-under-reserve` in admission and `plan`, while sandbox 5 pays for the statfs a job can read and default argv doesn't move. Podman won't carry an inode count, so doctor states that caveat rather than the code claiming a bound it can't set, and a disposable governed run filled the cap beside a heap, with single-page files, and at the reserve floor to a clean ENOSPC each time; a real package build and a nested-procfs decision remain, and no standing worker changed (#3112 farmd-executor-idmap).
- farmd 0.17.0: the disposable governed proof corrected the identity shape 0.16.0 landed dormant, so `build_mount` is now a fresh kernel tmpfs at `/build` capped at the payload memory rather than a bind of the FUSE `/work/build` that records permissions without enforcing them — breaking for profiles that name it, since the bytes spend declared memory and die with the container, and sandbox 4 pays for the recipe while default argv doesn't move. The host probe also refuses a private `TMPDIR` ancestor by name in admission, each attempt, and doctor, plain profiles unprobed, and doctor states the FUSE and bounding-set caveats in words; the tmpfs governed rerun and a nested-procfs decision remain, and no standing worker changed (#3112 farmd-executor-idmap).
- farmd 0.16.0: a governed rootless Podman profile for named trusted submitters may name a subordinate identity farmd maps itself (the worker isn't mapped), allowlisted capabilities for root setup, a writable root filesystem, and a writable chownable `/build`, and any Podman profile may name a fresh empty tmpfs `/test` from a closed in-code allowlist (no source, options, or size in config; the bytes spend declared memory, and schema v3 absorbed the field before anything was wired to a cache), while profiles naming none of it keep their record and every unproven combination refuses by name; default Podman argv moves once under sandbox 3 so settled containers.conf can't undo a profile's namespaces, limits, mounts, or environment, with seccomp staying the operator's settled default, and the shape stays dormant until the disposable governed proof and the reruns the issue names have run (#3112 farmd-executor-idmap).
- farmd 0.15.0 adds `storage audit [--state DIR] [--config FILE]`, and no image: bounded read-only present bytes by tier with the bound each tier really has, entry caps that charge enumeration as well as visits, a symlinked tier root followed and named as such, custody-unknown where a listing didn't finish, and HTCondor coordinator state named as out of scope. The nested-image design and its disposable probes remain (#3107 farmd-capped-storage-images, first slice).
- farmd 0.14.0: `farmd dashboard` serves a read-only loopback page rendered in Rust from `farmd/dashboard/v1`, one health snapshot wrapped whole plus the configured local capacity and doctor's storage tiers without paths, with GPU caps, VM installs, and CPU time named unavailable rather than zeroed and terminal counts labelled as the retention window's; a per-process token in the URL fragment guards the snapshot, since loopback isn't a boundary, and the server owns the five-second poll however many tabs are open. `farmd tray --once` prints the typed tray state, red when the backend doesn't answer and "Open dashboard" by default, while a bare `tray` refuses because neither adapter exists yet and Windows needs a port first; fixtures, tests, and a screenshot script ride along, and the dashboard library, integration, and shell suites have run focused against the folded tree, with the screenshots opened and read; a full validation gate, a live farm, HTCondor, and a tray adapter remain unproven (#3105 farmd-tray-dashboard, first slice).

**vibe-talk**
- vibe-talk 0.11.6: two Backs and two Forwards return the whole way (#3239).
- vibe-talk 0.11.5: Back lands on the previous post's last sentence, and Forward returns (#3239).
- vibe-talk 0.11.4: a reply pauses a read that is still loading, and the sentence light resyncs (#3238).
- vibe-talk 0.11.3: an older step no longer hands back the same page for ever (#3235).
- vibe-talk 0.11.2: a failed refresh no longer waits out twice the hourly cadence (#3235).
- vibe-talk 0.11.1: a colon clause is not a title, and the slug counts toward the header line (#3237).
- vibe-talk 0.11.0: Settings gains a push doctor (#3236).
- vibe-talk 0.10.5: one unproven text no longer refuses a whole older step (#3235).
- vibe-talk 0.10.4: the binary builds with its refresh cadence (#3235).
- vibe-talk 0.10.3: older messages vibe-talk holds, and notices that can go (#3235).
- vibe-talk 0.10.2: a flipped message never takes the reader back (#3234).
- vibe-talk 0.10.1: a Discuss citation stays reachable under the sticky header (#3232).
- vibe-talk 0.10.0: a bridge on another host can push its short references (#3196).
- vibe-talk 0.9.9: the generated element ids catch up with the push banner (#3226).
- vibe-talk 0.9.8: Discuss prints one labelled counts line (#3232).
- vibe-talk 0.9.7: label chips carry a tint of their own (#3231).
- vibe-talk 0.9.6: emoji and bare shorthand links where the number is known (#3230).
- vibe-talk 0.9.5: the push banner takes its red from the theme (#3226).
- vibe-talk 0.9.4: Settings says push is live (#3229).
- vibe-talk 0.9.3: Hide sits beside Glossary on the glossary popup (#3228).
- vibe-talk 0.9.2: a table flattened into a code block draws as a table again (#3227 vibe-talk-code-block-table).
- vibe-talk 0.9.1: the push banner is scoped to servers that expect push (#3226).
- vibe-talk 0.9.0: no push delivery is a red banner, and degraded polling targets what matters (#3226 vibe-talk-push-delivery-banner).
- vibe-talk 0.8.2: nested bullet hierarchies keep every level (#3223 vibe-talk-who-nested-bullets).
- vibe-talk 0.8.1: the Main thread snippet uses the whole box and starts with the message (#3222 vibe-talk-thread-snippet-full-width).
- vibe-talk 0.8.0: Discuss summary links stay in the thread, summaries cite unread messages only, and read and owner links show crossed out, yours in red (#3225 vibe-talk-discuss-summary-links).
- vibe-talk 0.7.1: the composer keeper makes one measured scroll write instead of a restore and a correction, and the browser walks learn 0.7.0's wider rows (#3224 vibe-talk-full-width-gate-fallout).
- vibe-talk 0.7.0: only your own messages and a deliberately chosen other bot show narrower on a phone, while the agent, a person, and an unclassified bot run edge to edge in All and in a thread with tighter inner room; a person's name wears a pill, and an unclassified bot carries a warning banner that opens Who is who for that account (#3221 vibe-talk-full-width-messages).

**local-ci-hub**
- local-ci-hub 0.3.1: `--version` reads its exact commit from the hash-bound stamp beside the binary, so an unrelated commit no longer recompiles it (#3199 head-provenance-stamping).
- local-ci-hub 0.3.0 folds three transfer-policy review blockers before a caller exists: the direct route describes a receiver dialing a listening sender, with both enrolled keys pinned by their own refusal names, a sender-recorded grant and an object bound judged before the dial; FastCDC carries `fastcdc-2020-nc2-seed0` from a closed list beside its explicit sizes, so dedup can't drift on an unrecorded revision, level or seed; and external approval becomes an opaque `approval_ref` rather than free text canonical bytes would carry anywhere. Breaking for the unlanded 0.2.0 Rust shape, which nothing consumed, while test vectors, approval resolution and every connector remain later slices (#3119 store-transfer-routes).
- local-ci-hub 0.2.0 adds the policy half of bulk transfer in Rust — validated manifests for exact digest-addressed bytes, and route selection among an internal object store, a direct pull and private external staging, where classification goes before availability so a broken bucket can't carry internal content external and every skipped route keeps its refusal; no connector or live route exists, and the CLI doesn't move (#3119 store-transfer-routes).

**merge-queue**
- merge-queue 0.2.0: an unstamped donor refuses with the stamped build command in the message, and `scripts/build_stamped.py` stamps hand builds while refusing a build that raced an edit; thirteen crates move provenance beside the binary in this change, with herdr-run 0.4.2, tick-hub 0.2.2, wrkviz 0.1.5, pr-landing-planner 0.1.2, agent-usage, change-classifier, dirsize, and gh-paced each at 0.1.2 (#3199 head-provenance-stamping).

**gate**
- The gate preflight judges the command's own `--base` (`--base REF` or `--base=REF`, parsed once and recorded in the ledger), and both name checkers print the base, merge base and commit count they read, pick a comparable remote main when nobody named one, and fail rather than skip commit messages when no base can be judged — a stale remote ref no longer turns already-landed messages into a lane's failures, and a bogus base no longer waves a new one through (#2308 gate-preflight-issue-parse-and-fmt, #2068 public-tree-confidential-name, #86 scrub-client-names).

**docs**
- A dreaming and wiki plan, [`ai_docs/plans/2026-12-14-dreaming-wiki.md`](ai_docs/plans/2026-12-14-dreaming-wiki.md), proposes four memory layers, markdown in git with owned FTS5 paragraph/section/article search, archived/ with the sliding window as an index, stable plus capped mutable AGENTS.md, and an eval before any claim it helps (#3101 dreaming-wiki).

## Week of 2026-12-06 (Dec 6-12)

**agentctl**
- Raw command lines leave the remaining process output: a work-state file-lock holder (and its watch notice) is named by pid and `comm`, pid alone when unreadable, plus only a fail-closed derived agentctl subcommand and agent — listed top-level options, an allowlisted subcommand, its direct positional, empty arguments keeping their positions — which also governs lock-contention reports and waiter records, while the sampled tool or step keeps its bounded label; `kill-pid` in both editions echoes neither the target's command line nor `--expect-cmdline` on refusal, and its success JSON drops `cmdline` for `comm` and unsalted `cmdline_sha256`; **persisted formats**: `kill-pid.jsonl` goes `agentctl-kill-pid/v1` to `v2` with the same field swap (old lines may precede new ones and are not scrubbed), team driver state and request receipts stay v1 but replace `matched_cmdline` with optional `matched_comm` and `matched_cmdline_sha256`, a legacy `matched_cmdline` ignored and dropped on rewrite, and kick, kick-all and restore-driver printed records omit `expect_cmdline`, which state and request files keep for later execution (#2290 agentctl-remaining-cmdline-in-output).
- The designated coordinator and `restore.json`'s when they disagree are protected uniformly across `tabs` list, `--apply`, `check`, `enable`, the watch, the wrapper and restore's sweeps: their recorded tabs never close in hygiene, a live stale tail viewer is reported `stale-tail-protected` without alerting or moving the check exit and turns over only by deliberate `repair`, a dead viewer heals without a close, and the sole carve-out is restore's fresh-re-checked proven-dead replacement, never a live or indeterminate tab (#2733 agentctl-workspace-hygiene, split 2; #2882).
- Partial: `tabs` list, `--apply`, `check`, and `enable` use the registry's designated coordinator when `restore.json` names none, and keep `restore.json`'s while reporting `designation_problem` when they disagree, `exclude` lists the designated name, or the designation cannot be read (on `check` the exit still rests on proven drift); the listing's `pane_missing` rows name only Herdr-backend records Herdr itself proves pane-gone, with placeholder retire shapes where one fits and never a token or digest, coordinator candidates marked with no command, and no planned action, so protected-close policy is not in this split (#2733 agentctl-workspace-hygiene, split 1).
- One manager's live effective direct reports are capped in both editions by `direct_report_cap` in `REGISTRY/settings.json` (default 8, 0 off, an unusable value warns and uses 8, a fixed warning at 6): free-floating, stale-token, other-registry, and cycle-cut agents count at the designated coordinator, a stopped parent keeps its children, unreadable records are named and count for nobody, an over-cap `start` refuses with exit 1 before any pane, record, slot, or brief with the retire and delegate commands filled in, `adopt` warns only, `manage` and `delegate` refuse only an increasing move past the cap, and cap participants serialise on `.direct_reports.lock` while stop, rename, designation, adopt, and restore can still change the tree. The Rust `agentctl delegate --to SUB NAME... --brief-file PATH [--dry-run]` moves a validated subset (stopped lanes included) with one generated-roster message to the target only, and `start --takes-reports A,B,C --file PATH` creates the sub-coordinator while full, at least two counted live reports and both managers inside the cap after the move; Python counts every start at the root and refuses the control commands by name. Coordinator guidance gains skip, sibling, and wider-lane pacing (#3015 agentctl-direct-report-cap).
- Finishes and status-file requests ride one per-recipient `watch-agents` digest: the first routine notice after a quiet period goes in that pass, later routine digests keep `--min-notice-interval` (default 600 seconds; a unit that pins 300 keeps 300), and a blocked agent, a `BLOCKED:` verdict, a dead agent, or a red alert bypasses it with the pending routine lines; one turn notices once per level, safety notices stay direct, lanes send no completion message where a watcher runs, and the tick template spends no cadence while its last tick waits unread (#3014 agentctl-notice-digest).
- A busy headless urgent head now carries its bounded live backlog in one combined input, head first, with dead inputs filed before scheduling, a special item always alone and bounding non-urgent work, no older-urgent barrier, a size tail left pending, and the #2590 headless-wrapper-starves-normal-sends fairness backstop unchanged; a head that dies in the delivery race writes nothing and the wrapper rescans, and low and urgent-special inputs have no fairness bound (#2834 agentctl-delivery-lag, Slice D).
- Headless urgent inputs rank owner, peer, then watcher from existing queue fields, and an exact watch-agents child-done notice, red included, counts in memory as normal and turn-boundary so it neither blocks a peer STOP nor goes mid-turn as an urgent input; stored files and queued events keep their fields, and an urgent input does not yet carry backlog (#2834 agentctl-delivery-lag, Slice C).
- Python lifecycle locks and layout migration now defer to both rank gates as ordinary work, in the same one acquisition across a layout migration and before the 300 s deference cap, so the lock guarantee is complete for both current editions; Python gains no urgent or watcher sender, waiter record, or main-lock deadline, and a contended Python lock polls every 10 ms (#2834 agentctl-delivery-lag, Slice B).
- The watch proves running headless agents' recorded console viewers and recreates proven-dead ones with a `headless_viewer` finding; check-only, pinned, and duty-off passes report a dead viewer without typing, an unproven viewer is left untouched, and `repair` recreates a headless viewer in Rust, with Python refusing that class by name (#2791 agentctl-headless-viewer-heal).
- A restricted `chat open-thread` refuses before posting or replacing anything while the agent already has an active binding, listing it with the exact unbind command; only owner paths replace the one live thread, naming what they replaced, and Rust-only `chat bindings` and `chat unbind` list and end bindings (#2839 agentctl-bind-guard).
- `rename` in both editions scans discovered and named bridges and refuses while matched chat bindings are active unless `--move-bindings` or `--end-bindings` carries the choice through the rename journal with thread notices; unchecked bridges are named, and admission routes a bound thread by generation token rather than whoever holds the old name (#2818 agentctl-rename-binding-guard).
- Partial: `team verify` (unless check-only) now really dismisses Claude's strictly recognised auto-mode dialog by its pinned `Not now` label, sending no key to a changed or unrecognised form; plain `revive` and plain restore still have no clearing seam, so the issue stays open for that design and a live capture (#3012 revive-auto-mode-dialog).
- A failed `agentctl services turnover` alert names each failing unit and why, never a blank unit; needs-daemon-reload and inactive skips carry their reasons and do not fail the run, and notify reasons carry no raw unit values and are bounded with a truncation marker (#3010 services-turnover-blank-unit).
- A slot-owner bind refused for a transient non-lock reason is retried with backoff in both editions, and a bind that still refuses is recorded owed on the running agent, so `status` and `doctor` keep naming it with the `agentctl rebind-slot NAME` remedy until it lands (#1604 start-bind-retry-loud).
- Rust lifecycle locks rank by operation, across a layout migration too: chat and urgent sends (including a `turnover --interrupt` handoff request) go before urgent watcher notices, and watcher notices before ordinary work, with waiter reports naming each `rank`; Python sends do not defer to the gates yet (#2834 agentctl-delivery-lag, Slice A).
- Tab hygiene no longer depends on restore finishing: the watch daemon reorders a recreated workspace and closes only verified orphan shells after a refused restore, grace clocks from another boot restart, and health.json and `tabs --apply` name anything unprocessed in `unprocessed_workspaces` (#2912 tab-hygiene-after-refused-restore).
- A message starting with / is now delivered as text unless sent with --raw-slash by a proven sender; the Python edition refuses --raw-slash, which only Rust types, idle-gated and proved by the harness's answer (#2838 agentctl-model-failure-idle).
- `watch-agents` queue drains run outside the observation pass budget, so a spent budget no longer cancels typing into idle lanes; the serial drain keeps per-agent deadlines and no global bound (#2834 agentctl-delivery-lag, commit 1).
- `agentctl services turnover --global-only` moves only the global binary, with `--adopt-unknown-global` as separate consent for a binary reporting no commit (#2997 services-global-only-adopt).
- `agentctl set-model NAME MODEL --live` changes an idle local Muse pane without restart and updates its record only after Muse's answer and footer prove the switch; unproved harnesses and AgentCloud refuse by name (#2988 agentctl-live-model-change).
- agentctl 0.2.0: agents and Herdr tabs order by the owner policy — lead coordinator and liaison seats, then coordinators (agents with direct reports) by transitive report count, then workers pinned to a live chat thread, then other workers (#2950 agentctl-tab-ordering-policy).

**wrkslots**
- S1 plumbing only, no key deployed: a non-ignorable `reservation_image` section (required lane and metadata-reserve bytes, no fs/mount/quota choices) in both editions, per-image bind records, explicit loop attach with discard disabled and loop-device removal on detach, host mount-table identity and Python launch refusal, and a project-wide Rust writer refusal while the image is configured or recorded; image creation, extent attestation, admission and lanes are S2 and later (#2814 wrkslots-image-reservations).
- A slot hosting registered nested worktrees can change agent when the tree holds only those worktrees and empty directories and every commit since the recorded head is published; **status and doctor counts change**: for a slot whose recorded owner is alive and whose liveness command answers the bound rc 1, present nested registrations are `nested_worktrees` rows instead of `git-registration-without-row` inconsistencies and ENOENT ones are `nested-registration-absent`, while a symlink or file keeps the old kind. `hold` never refuses over registration bookkeeping and prints `hold: N nested registrations (P present, A absent)`, plus `, O not a directory` when that class occurs; heartbeat is unchanged. **Persisted ref format**: a non-UTF8 Git ref in a journal, archive, event or salvage receipt is now stored with each undecodable byte as literal `\udcXX` text and decoded on read (valid UTF-8 unchanged), instead of a lone-surrogate JSON escape the Rust replay refuses; an old Python journal resumes and is rewritten in the new spelling, while an old event chain holding one still refuses in Rust (#2790 wrkslots-shared-nested-host-slot-owner).
- wrkslots 0.11.0: `validate_root` puts new validation slots at `<validate_root>/<slot>/checkout` outside the project in both editions, with recorded roots (legacy rows keep the legacy root, archives never pin the config), named refusals for an unset/changed root, a worktrees-image combination, Eden overlap and a kache store above it, a required `min_wrkslots_version: 0.11.0` floor, and one safe full event replay because snapshots now digest the root (#2698 wrkslots-configurable-validate-root).
- Provisioning a slot image warns by name when `auto` falls back to fuse without passwordless sudo, and probes a fresh fuse image for `O_TRUNC`, refusing a truncate-ignoring fuse2fs before any checkout exists; existing slots keep mounting unprobed (#1599 image-fuse-otrunc).
- `wrkslots ttl-report --format json` rows carry the slot `generation`, so `ttl-teardown --expected-generation` can be pinned without reading a status row (#2725 wrkslots-ttl-report-generation).

**dagrun**
- Partial: `run --pid-namespaces` (opt-in, off by default) puts each step in its own user+pid+mount namespace behind a dagrun PID 1 that reaps adoptees and cleans up leftovers, so a stray kill can only address the step's own processes; a host that cannot provide the namespaces refuses before any step starts, per-step `pid_namespace_opt_out_reason` opt-outs are reported on stderr and in the journal, the reported pid stays the wrapper's host pid, and the issue stays open for default-on test and validate runs (#2922 dagrun-step-pid-namespace).

**vibe-talk**
- Summaries can run on a Muse harness process (`backend = "muse_exec"`): one isolated, tool-free `muse exec` call per summary through the public launcher, which owns the gateway agent identity, with per-kind fallback chains and the loud health banner (#2964).

**merge-queue**
- A faulted donor retains and logs its latest failed probe's bounded output tail in `last-probe-failure.log`, replaced on every re-probe and cleared on a pass (#1286 donor-probe-output).

**gate**
- Gate and rerun ledger rows name `passed_steps`, disjoint from failed and incomplete steps, so a landing tool can credit exactly the steps a rerun ran green (#2401 gate-row-passed-steps).

**docs**
- The owner vibe-talk backlog staffing proposal, [`ai_docs/reports/research/2026-12-09-owner-ui-staffing-proposal.md`](ai_docs/reports/research/2026-12-09-owner-ui-staffing-proposal.md), reads the audited 82 rows against their landed commits and proposes lane queues, a close pass, and the owner decisions that unblock the rest (task `owner-ui-backlog-plan`; no tracking issue filed).

## Week of 2026-11-22 (Nov 22-28, in progress)

**docs**
- A team-recovery guide, [`common/docs/agentctl/recovery.md`](common/docs/agentctl/recovery.md), says what kills a team, what to run in order, how to verify it came back, and what to collect when it does not; the `team-restore` skill now covers `team manifest`, `team act` and `run-agent-prompt`. This changelog starts (#2132).

**wrkslots**
- The Rust edition runs `image status`, the image mount commands, the `worktrees-image` commands and `sandbox show-config` natively, with output matching the Python edition (#1095, #1101, #1116, #1141, #1279).

**wrkviz**
- The Rust edition supports `summarize --agent-scope coordinator` and `summarize-project` (#1077).

**vibe-talk**
- Read-aloud retries recoverable failures at the same block, records why each read stopped, and reports daily failure counters on `healthz` (#2056).

## Week of 2026-11-15 (Nov 15-21)

**agentctl**
- `agentctl team manifest` prints a redacted recovery-facts document (desired set, record gaps, queued prompts, units, lost work), and `team act` queues one allowlisted, idempotent recovery action for the team driver (#1559).
- New `agentctl redact NAME` rewrites a literal string, such as a leaked secret, out of one agent's retained history and archives, with `--dry-run` (#1963).
- `send --to-manager` and `send --to-children` address the caller's manager or children without naming them, and skip-level sends are marked (#1904).
- `rename OLD NEW --keep-alias DURATION` keeps the old name resolving for a while, managed with `alias list` and `alias rm` (#1777).
- `adopt --profile` and `bind-profile` attach a launch profile to an adopted agent, so restore and revive launch it correctly (#1993).
- Revive, restart and restore rebuild a lane's launch from its current profile, and every interactive profile must carry its harness's permission-bypass flag (#1822, #1928).
- `status`, `list` and other human-facing output redact launch arguments (#1937).
- Headless agents take console input as urgent, accept `/interrupt MSG`, always get a console tab, and the chat bridge reads their replies from the event log (#1879, #1973, #1974).
- Muse lanes record their native session at start, `restore` resumes them, and a second `restore` in the same boot replays its recorded outcomes (#1132, #1934, #1945, #2013).
- Launches answer Muse's plugin-hooks trust dialog by policy instead of stalling, and Muse placeholder hints no longer read as unsent drafts (#1773, #1888, #1893, #1932).
- Revive brings back a previous-boot lane whose pane is gone, finishes an interrupted revive from its recorded launch, and no longer deadlocks on its own lock (#1723, #1944, #1992).
- Prompts the harness transcript shows as taken count as delivered, typed prompts in narrow panes are submitted, and `send` always stops at its timeout (#1882, #1897, #2036).
- `watch` pages the owner at Claude Code hook confirmations, runs bounded scheduled tab hygiene, and reads background-task counts only from the live footer (#1784, #1918, #1942, #1971).

**run-agent-prompt**
- New `run-agent-prompt` sends one judgement-only, tool-free prompt to the first harness that answers (Muse, then Claude, then Codex) and prints only the answer (#1559).

**agentctl chat**
- The relay poll no longer starves the owner's channel rescan, and `chat health` reports a bridge that has stopped hearing the owner (#1892).

**wrkslots**
- A per-remote SSH command (`remote_ssh_commands`) reaches remotes that need their own SSH setup (#1940).
- `doctor --stray-worktrees` lists worktrees created outside wrkslots without touching them (#1930).
- `doctor --quick` gives a fast snapshot check, and `status` and `doctor` report interrupted mutations with the command that recovers them (#1700, #1706).
- `finish` handles slots holding only ignored files, a finished slot can still publish its handoff, and `remove-agent-batch` archives ignored files (#1686, #1753, #1868).
- Fields written by a newer wrkslots no longer break older readers of the event log or archives (#1582, #1788).
- Long removals no longer hold the registry lock while salvaging and deleting, and `--wait-lock` also waits out a running finish (#1437, #1735, #1755, #1757).
- Eden-backed slots mount outside the project, roll back a failed create, support several backing repositories, and finish and remove cleanly (#1554, #1555, #1558, #1702, #1730, #1804, #1805, #1925).

**dagrun**
- Learned memory caps keep headroom above the observed peak, so light steps are no longer killed under contention (#1763).

**vibe-talk**
- A Documents view lists shared documents newest first and opens them, or document links in messages, in an in-app reader (#1022, #1041, #1047, #1073).
- The Documents list gains file-name search and star and downloaded filters, and keeps its exact place across Back, view switches and downloads (#1767, #1908, #1909, #1999, #2001, #2005).
- The Documents reader gains React and discussion jumps, and Read starts at the first thing on screen (#2003, #2004, #2006).
- The docked Discuss pane resizes by dragging its title bar, Cmd+D docks or floats it, and its state survives a refresh (#1552, #1556, #1821, #1978).
- Discuss summaries follow the open thread, cover long threads whole, start where the last summary ended, and show earlier summaries and questions as a timeline (#1761, #1811, #1842, #1912).
- Search sorts server hits behind toggle chips, recalls earlier terms with Up and Down, closes with a prominent X, and matches inside link addresses in Links mode (#1786, #1797, #1816, #1852, #1895, #1968).
- Typed hashtags become filterable labels with chips and search, and the Pinned button becomes a Labels drop-down (#1825, #1853).
- Settings gain Appearance (System, Light or Dark), Channel is the default view, and a first-run Welcome and setup guide explain the app (#1780, #1781, #1845).
- Composer drafts sync across devices (#1840).
- Transcript threads appear only in a new Transcripts view, which opens at the newest (#1886).
- Read-aloud continues into a thread and back out, and one click on a message link while reading jumps there and reads it (#1838, #1959).
- `:thread:`, `:msg:`, `:email:` and `:issue:` short references render as links (#1565, #1607, #1796, #1889).
- The page never scrolls a view the user has scrolled, and a reload keeps the view, the linked message and the scroll place (#1849, #1880).

**other**
- local-ci-hub gains a host-limits file with live admission and a limp mode, and writes terminal records under a versioned receipt contract (#1754, #1806).

## Week of 2026-11-08 (Nov 8-14)

**agentctl**
- The agent console gains `/effort` and `/model`, and `agentctl set-model` records a per-agent model override applied at the next turn boundary (#1396).
- `run-headless` now supports Muse agents as well as Claude Code (#1234).
- New `agentctl kill-pid` signals a process only when its command line and start time match, and refuses the user manager, Herdr and other teams' processes (#1420).
- `agentctl team verify` says with evidence whether a restored team really came back, and `team kick` runs a per-team driver that restores, verifies, hands off to the lead and escalates to a human through configured commands (#1414, #1416, #1417).
- Restore copes with a user-manager restart without a reboot, waits for a usable certificate, and boot restore units retry instead of giving up (#975, #1137, #1405).
- Revive, restore and restart deliver an agent's queued messages to its new generation and keep the profile's launch environment (#1023, #1139, #1412, #1413).
- Queued messages can carry a supersede key, periodic automated notices expire, and the whole queue is delivered at a turn boundary (#1156, #1157, #1479, #1480).
- Profiles can declare `required_env`, refusing a launch that lacks it, and Codex lanes accept `max` and `ultra` effort (#1319, #1429).
- Prompts drawn but not submitted in Muse, Claude Code and Codex panes are now detected and submitted, and long briefs are no longer quarantined as misroutes (#1009, #1085, #1323, #1427, #1500, #1546).
- `agentctl services turnover` moves every agent-utils daemon on a host to main, only where its code changed, and refuses a downgrade (#1179, #1289, #1493).

**agentctl chat**
- `agentctl chat` refuses a near-duplicate post in the same channel and thread, and deletes the message file once its text is stored (#1239, #1240).
- The owner can send a raw message, typed as keystrokes into the bridged agent, from a Send raw message checkbox in vibe-talk (#1135, #1136, #1223).
- Chat-driven coordinators cannot park on an in-terminal question, a stale prompt delivers or alarms, and the alarm names the blocked prompt (#1158, #1160, #1372).

**wrkslots**
- An optional `identity:` setting applies a git identity privately to every new slot checkout, and `doctor` reports checkouts that differ (#1096, #1097).
- The worktrees image can mount directly at `worktrees_dir` with slot subvolumes as top-level entries, and its mount, migrate and bind handling is hardened (#1147, #1148, #1149, #1150, #1152, #1162).
- Older wrkslots versions accept new optional config keys and journal fields, `machine` may be `auto`, and post-provision hooks can target slot types (#1109, #1122, #1124, #1163).
- Removal refuses to delete gitignored files outside regenerable caches unless archived or discarded, names unpushed submodule history, and records every ref it found (#1255, #1256, #1302).
- TTL teardown no longer deletes live-owned or held slots, and `clean-caches` skips a slot whose gate is running (#1029, #1491).
- `status`, `audit`, `remove` and `retire-pending` hold their locks far more briefly, and salvage writes much smaller bundles (#1153, #1172, #1247, #1287, #1367).

**merge-queue / gate**
- The merge queue validates each root stacked on the candidates ahead of it and lands by checked fast-forward (#1071, #1475).
- Validator runs receive `MQ_BASE`, `MQ_PARENT` and `MQ_PURPOSE`, `submit --no-exact` clears an exact pin, and submit can require an approval command (#1080, #1094, #1377, #1381).
- `gate.py` fast-tracks owner-requested gates, bounds every ticket wait with aging, and queues a full gate only after a local pass (#1180, #1219, #1262).
- Gates defer while host-configured units or measurement holds are active, with exclude patterns and an observe-only mode (#1406, #1489).

**wrkviz**
- Sessions are labelled coordinator, implementor or reviewer with a confidence, and the summarizer model can be chosen per summary kind (#1155, #1324).

**vibe-talk**
- New Discuss panel: a side agent writes a grouped Markdown catch-up of unread messages with linked citations, saved on the server, and answers follow-ups (#1345, #1346, #1348, #1349, #1350, #1353, #1356).
- Discuss opens as an overlay, docked or maximized panel, resizes by drag, docks under the list on phones, and toggles with Mod+8 (#1344, #1354, #1355, #1386, #1397, #1526).
- Discuss summaries fold by workstream, remember their folds, read aloud like messages, and treat the owner's messages as context, never unread (#1384, #1387, #1497, #1501, #1535).
- The Documents view lists newest at the bottom, searches, stars and hides documents, fetches visible or recent ones with progress, and Back walks through documents (#1079, #1082, #1263, #1264, #1265, #1266, #1307, #1308, #1309).
- The document reader gets a pop-up outline, message-style read-aloud with block highlighting, a multi-level scrubber, and clearer headings and tables (#1038, #1039, #1236, #1327, #1330, #1505, #1508).
- New `vibe-talk search` and `vibe-talk prompts --hours K` commands search the conversation history and print the owner's recent messages (#1338, #1529).
- Voice calls are saved on the server and share one transcript across devices (#1303).
- Drag the separator to size the two columns, a chip jumps to the last unread message above, and the Newest chip counts messages below (#1057, #1167, #1186).
- Threads can be pinned in the thread picker, a synced setting chooses what `e` does after Done, and Post to main starts a new top-level thread from a reply (#1052, #1321, #1550).

**other**
- `agent-teams topology check` has lead and subordinate teams check in, probe each other, and kick a downed peer (#1418).
- gh-paced admits admin API calls listed in a scoped host-local allowlist (#1476).

## Week of 2026-11-01 (Nov 1-7)

**agentctl**
- `restore` brings a team back idempotently from a desired-state spec, `install-units` installs its persistent user units, and coordinators get an I'm-back summary (#740, #742, #743, #746, #810).
- Revive reuses idle shells Herdr restored, finds recorded Claude Code and Codex sessions, revives stopped records with `revive --archived`, and abandons dead candidates (#741, #744, #899, #920).
- New `agentctl handover OLD NEW` swaps coordinators atomically, and `coordinator set` refuses a dead target (#721, #747).
- A coordinator's Herdr tab moves to the front, and `watch` keeps a canonical tab order and closes idle bare shells no agent owns (#849, #976, #979).
- `watch-agents` pages the coordinator about requests in agents' status files (`agentctl requests`), and `set NAME --standing` lets an agent rest idle without notices (#862, #901).
- Queued prompts are delivered at the next turn boundary, and drafts agentctl typed but never submitted no longer block later deliveries (#720, #731, #804, #808, #825, #989).
- `start` and `adopt` record a Muse lane's native session, and `start --resume` and revive recognise resumed Muse and Codex lanes as ready (#811, #916, #921, #928, #946, #947).
- Unrecognised terminal programs are adopted as the `unknown` harness, which pins the pane's real foreground program (#852, #913).

**agentctl chat**
- Owner-only `!` commands list sub-agents (`!who`), open a thread with one (`!@NAME`) and close it (`!end`) (#917).
- An opt-in trace mode posts the agent's non-reply transcript text to a daily trace thread, tagged with metadata (#714, #832).
- A reaction shows how many minutes delivery took, on by default, and requests record model, effort and harness for per-profile latency summaries (#801, #802, #848, #897).
- New `chat settle KEY --settle-as delivered|abandoned` clears a delivery-uncertain request so chat health can recover (#784, #888).
- A restarted bridge holds stale unsent replies (`--hold-replies-older-than`, default 15 minutes) for the coordinator to send or drop, and backfills after an outage stream gap (#745, #781).

**wrkslots**
- `transfer-owner --agent OLD --to-agent NEW` hands a slot whose owner is provably dead to a differently named agent (#1018).
- New `freeze set|clear|status` makes a host refuse every slot retirement and removal while the freeze is set (#780).
- New `reap-stray-worktrees` finds Git worktree registrations no slot or process owns and prunes them with `--apply`, keeping rescue refs (#775, #776, #777).
- A failed provision fetch names the `insteadOf` rewrite behind it, and ssh and https spellings of one remote count as the same remote (#868, #882).
- `create` and `recover` verify every checkout before reporting success, and removal also reclaims the slot's state home and root-owned build files (#796, #881, #911).
- Journals left by dead or interrupted actors no longer block unrelated creates, and `recover` rolls a lagging journal forward (#885, #912, #992, #1007).

**dagrun**
- Per-step priority hints decide which ready steps run first when parallelism is short (#860).
- `--skip TAG=REASON` skips steps at runtime with a recorded reason, and their dependents are skipped too (#867).

**merge-queue / gate**
- New `merge-queue` plans conflict-free batches of ready changes at exact heads, validates them, and lands each change only on its own green; a priority label moves a change to the front (#732, #733, #735, #817, #1008).
- Conflicts confined to declared generated paths are resolved by regenerating them, and `submit --exact` lands a merge commit with both parents intact (#922, #945).
- A decision log records every validation, summarised by `merge-queue stats` (#822, #824).
- `donor run --cap-file` changes a donor's job cap without a restart, and an optional pre-claim check hands back jobs that fail it (#918, #1015).
- A validator that cannot run is an infrastructure refusal, never a red verdict, and withdrawn or stale candidates no longer stall a run (#814, #816, #1006, #1010, #1013, #1016).

**wrkviz**
- Summaries default to the Muse backend in both editions, with Anthropic and Codex still selectable by `--backend` (#839, #842).

**vibe-talk**
- Selecting words in a message offers a Quoted reply chip and a floating quick-reply box that never moves the page (#726, #727).
- A reply quoting under 5% of a message leaves it unread, and message times older than today show the weekday or date (#728, #729).
- A hamburger menu holds common actions beside a real Voice/Channel button, lit blue for Voice (#820, #845, #880).
- Read-aloud can pause on a sentence for a voice reply to exactly that sentence, Autoplay reads the next unread message, and tables are read row by row (#821, #847, #886).
- Cmd+L copies the selected message's link, a deep-linked message stays highlighted until dismissed, and Done updates at once (#889, #890, #892).
- The Draft chip finds every unsent draft, ignores blank ones and really discards on confirm (#819, #846).
- New `vibe-talk recap` prints an unread window of chat history grouped by thread (#717).

**other**
- agent-teams can relay inter-team messages through a chat channel, mirroring direct deliveries and taking over when a direct route is down; `relay trust-key` trusts another team's key (#722, #770, #782, #790).

## Week of 2026-10-25 (Oct 25-31)

**agentctl**
- Headless agents run by `run-headless` get a typed event log, a readable coloured `agentctl tail NAME` with log rotation, and `watch-agents` status (#582, #583, #588, #589, #590).
- `agentctl takeover` and `handback` switch an agent between headless and an interactive session, never with two writers (#591).
- Agents can run and be managed entirely under tmux, with no Herdr, chosen per profile or registry (#507, #514).
- `send` delivers to a busy Muse by steering its running turn instead of waiting for it to go idle (#505).
- `send` and drain give up after a configurable deadline (10 minutes by default), hold no lock while waiting, and refuse prompts too large to type (#702, #703, #705).
- Every `agentctl send` and every tick-hub notice now carries a mandatory header naming its sender (#609).
- Per-agent registry entries move under `agents/` and `locks/`, apart from the registry's fixed files (#593).
- `watch-agents` tells the coordinator the moment a child shows a DONE or BLOCKED verdict, and `agentctl hold NAME --after OTHER` queues landings (#509).
- `watch-agents` tells a stuck agent from a progressing one, shows queued input, classifies blocked harnesses, and reports approval prompts on its next pass (#570, #574, #585, #675).
- `watch-agents` stays fast on large registries and marks a notice reported only after it is delivered (#571, #669).
- `agentctl services` guides a rebuild and restart of a team's long-running services from release binaries (#701).

**agentctl chat**
- The bridge reads agent replies from the harness transcript instead of scraping the screen (#710).
- A chat request prompt is one header line, a fenced message, and short reply commands that find their bridge (#707).
- `chat repoint` retargets a running bridge to another agent or pane live, with health checks (#677).
- A headless coordinator can be bridged to a chat channel, and its permission prompts go to the owner in chat as approve or deny (#594, #601, #671).
- Owner messages are never batched, reach a working coordinator or Muse promptly with receipts, and messages with screenshots arrive again (#556, #615, #678, #690, #698, #700).
- The bridge verifies the target pane before typing, bounds uncertain deliveries, keeps reply order, and survives a slow git check (#581, #587, #681, #682, #683).
- A selectable converted Slack outbound path keeps Markdown headings, tables and line spacing (#530, #534, #550, #551).

**herdr-run**
- herdr-run keeps only a few idle command tabs and reuses the least recently used one (#527).

**wrkviz**
- `summarize` never leaves a partial tree silently, and ingest reads compressed upstream sources at months-long scale (#535, #568).

**vibe-talk**
- The server gathers each channel's whole history into its cache, and page reads and read-aloud are answered from it with Slack behind (#595, #611, #614, #617, #622, #650).
- Settings show each channel's history mode and crawl progress, with a prioritise-now button, and the crawler honours provider rate limits (#602).
- Search runs on the server: an All channels checkbox, results that follow the view, a deeper reach, and an honest scope line (#578, #603, #604, #605, #606, #607, #608).
- The Rust server supervises the Slack tail itself, retiring the Python adapter (#709).
- Read-aloud gains a local CPU voice, another cloud voice and a per-block fallback chain; a silent or failed cloud read stops and says why (#548, #552, #561, #563).
- The voice socket is served through vibe-talk with its own authentication, and call audio can route to the system or Bluetooth device (#553, #619).
- The voice agent reads from the cache, keeps every spoken turn's text, and sends to chat only when explicitly asked (#511, #512, #579, #649).
- Chat permalinks open the message inside vibe-talk, and Back returns (#543, #580).
- Fenced code blocks are syntax-highlighted on the server (#531).
- A page running an older bundle than the server serves says so and offers a reload (#529).
- Two small ticks after Sending mark server and upstream delivery (#621).
- On phones the message box sits flush on the keyboard, pasting on Android no longer sends, and the read strip spans the screen (#566, #573, #575, #610).
- Whatever the reader is looking at no longer jumps away when a thread re-sorts (#612).

**other**
- New `agent-teams` tool delivers exactly-once messages between teams' coordinators across hosts, including over ssh (#504, #557).
- Paired tools such as agentctl, dagrun, herdr-run and tick-hub now run their Rust editions by default; `AGENT_UTILS_ENGINE=python` opts back (#503).

## Week of 2026-10-18 (Oct 18-24)

**agentctl**
- New `watch-agents` tells the coordinator when an agent is stuck at an approval prompt, idle without a verdict, stalled, or dead (#381, #393, #397).
- `answer --text TEXT --replace-draft` safely replaces an inspected, unsent free-text answer to a Codex question (#446).
- Muse lanes launched with launch-flag overrides or `--approval-mode never` now reach a verified idle prompt and accept typed input (#382, #395).

**agentctl chat**
- Chat messages with attached files, such as screenshots, now reach the agent as requests, rescued by a rescan when the event stream omits them (#415, #485).
- The bridge prompt asks agents to answer separate topics in separate chat replies (#435).
- `chat reply` wakes a running `chat run` without `--offer-reply-command`, and replies to requests typed mid-turn into Claude Code are captured (#391, #392).
- A quiet channel no longer lets the Slack cursor fall out of the event stream's retention (#399).
- The Slack outbound helper works with a bot-run client, and the guide documents separate inbound and outbound identities (#383, #390).

**wrkslots**
- `create`, `adopt` and `transfer-owner` refuse agent names the liveness probe cannot judge (#413).
- `remove --coordinator-authorized --attest-agent-stopped AGENT` removes a dead-owner slot whose agent was never registered (#341).
- Slot image mounts copied into unrelated mount namespaces no longer block removal or get mounted twice (#350).

**herdr-run**
- Finished command tabs are retired after an idle TTL (`idle_tab_ttl_seconds`), with a sweep that can run from a timer (#412).

**wrkviz**
- Extracted transcripts are stored as seekable multi-member gzip with an index; older archives must re-run `extract-transcripts` (#329).

**vibe-talk**
- A one-time, short-lived pairing link signs a phone in (#369).
- With `[message_cache] serve` on, page loads are answered from the message cache at once, fed by live Slack ingest and a history backfill (#384, #452, #453).
- The page URL selects the view, and a link can name a single message (#462).
- A message's ⋯ menu copies its link or opens it in Slack, Google Chat or Discord, optionally in the Slack app (#408, #409, #461, #481).
- Reply opens an inline editor in the stream under the message, one box at a time (#410, #467).
- Read-aloud goes block by block, lights the sentence being said, shows a tappable timeline, and its strip gains Play/Pause and Stop (#376, #379, #380, #434, #442, #451).
- Reactions added in the native app show in vibe-talk within seconds (#378).
- Settings sections fold and tile into columns on wide screens, prose becomes tooltips, and All channels sets Clear unread everywhere (#345, #346, #347, #348, #349).
- Every setting outside Screen and keys is stored on the server and shared by all devices (#457).
- With several chat services in one server, channel pickers group channels by service (#355).
- The Threads view shows the main channel and its message box, unpacks threads from their cards, and sorts by update or creation (#404, #419, #426, #440).
- One read mode (Show, Fold, Hide read) applies to every view, thread cards included (#432).
- Search shows unmatched runs as expandable separators and loads older pages in every layout (#262, #439).
- Thread colours are chosen by the server, survive reloads, and neighbouring threads get clearly different hues (#396, #414, #427).
- The voice agent gets the full text of recent messages, recognises the owner's own messages, and stops claiming abilities it lacks (#437, #438, #441).
- Calls can resume on the websocket backend and survive a bridge error, and long spoken summaries and relayed messages are no longer dropped (#330, #331, #337, #352).
- A Settings choice and Ctrl/Cmd+Shift+9 and 0 set how many lines a collapsed message shows (#425).
- `z` and Ctrl/Cmd+Z undo the most recent undoable action of any kind (#443).
- Cmd+/ opens search from anywhere, Ctrl/Cmd+[ and ] go Back and Forward, and Ctrl/Cmd+S reaches the message box from any focus (#344, #403, #422, #423).
- A Settings switch, on by default, hides empty messages everywhere (#386).
- A refused send says why, a slow multi-part send is not posted twice on Retry, and Google Chat mentions are defused instead of refused (#444, #445, #448).
- Each deployment can name its installed app, and vibe-talk is tagged version 0.1.0 (#343, #456).
