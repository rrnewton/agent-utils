# agentctl changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

0.51.1 through 0.51.11 and 0.51.13 are breaking patches, which doesn't contradict that
rule. 0.51.0 through 0.51.15 landed as one stack over 0.50.9, so nobody
received an intermediate version, and the minor 0.51.0 earned carries
every break in that stack against 0.50.9. Each review commit still took
its own patch and entry, because there's no batch exception, and each
entry names any breaks as breaking against the commit below it. That
stack has landed, and 0.51.16 stands outside it as an ordinary patch, so
the stack covers nothing later: a breaking change now needs a new minor
again.

## [Unreleased]

## [0.61.4] - 2026-12-29

### Fixed

- A date before a colon no longer travels bare inside a definition fence (#3455 definition-requests-weekly-thread). The escaper stripped a named set of marks from a token's ends before judging the core, and its comment argued a colon needed no place in that set because a colon escapes on its own — which does nothing for the date beside it. Ordinary agent prose reading "2026-12-21: landed", a bold or underscored date, `#2026-12-21`, and a date written with slashes all stood in plain sight, so Slack linking one would have failed the request's hash here after vibe-talk had already recorded the post. Both crates now scan each token for linkable cores instead of maintaining a list the next punctuation mark would defeat: a run of digits, hyphens, and slashes escapes where its trimmed core carries at least seven digits and no alphanumeric character touches the run, which also reaches two dates one semicolon joins. Letters still keep a timestamp, an id like `weekly-2026-12-21`, a Slack timestamp inside a namespaced message id, and a hash plain, so fences don't grow for the ids every source carries. The tests iterate every ASCII mark rather than a list copied from the code, and the shared fixture pins a colon date and a bold one in the bytes both sides render. This version also corrects the 0.61.2 entry, which described the code worse than it behaved in three places: every parseable response fence escapes rather than only this envelope's, the cross-channel refusal sits at admission only so a saved record still finishes, and fixture freshness plus placement closes the recorded loop where placement alone doesn't. Live asking stays off.

## [0.61.3] - 2026-12-29

### Fixed

- The definition-request prompt asks for two dates by name instead of one that could mean either (#3456 dated-glossary-definitions). It used to ask when the definition was established or last verified, and vibe-talk read the answer as a known start, so an agent that honestly wrote today made old messages look as though nobody had defined the term before today. The fence shape now carries `verified_on`, and the prompt adds `established_on` only where the evidence shows when the meaning itself began, with the reason said out loud. An answer to the earlier prompt still files on the other side, where its one date counts as a verification; neither crate depends on the other, so an older bridge beside a newer vibe-talk and the reverse both stay honest.

## [0.61.2] - 2026-12-29

### Fixed

- A definition answer's fences travel escaped, because Slack auto-links inside code blocks and the plain JSON the prompt asks for carried an href, a `moonbase.rs` label, and a bare date in plain sight (#3455 definition-requests-weekly-thread). The bridge does the escaping itself in `publish_one`, the one path every agent reply takes, since an agent can't be trusted to hand-escape JSON and a reader can't reliably undo Slack's markup: every fence in a definition reply that parses and carries the response schema goes out as compact JSON through the relay's fence algorithm — domains and mentions, phone-shaped tokens and bare dates, and the bullet glyphs Slack rewrites. The correlation id gets no say in that, another envelope's answer in the same reply included, because extraction scans the whole weekly thread and would otherwise meet exactly the fence Slack had auto-linked. Prose, an unparseable fence, and an ordinary request's reply stand verbatim. The stored reply keeps the agent's text, so retries render the same body, and the prompt now says the bridge handles transport escaping. Request fences took the same upgrade in both crates at once, since their weeks and met-on dates had the same exposure with only a hash to catch it as a refusal. Admission also refuses a source whose channel isn't the envelope's, which makes "excerpts don't cross channels" structural rather than a producer habit; citations in an answer may still cross, since an id and a link aren't somebody else's paragraph. That refusal sits at admission only, deliberately outside the validation saved requests re-run on every read, so a cross-channel record an older build already saved still reads, delivers, and publishes instead of wedging every scan, and there's a test proving the saved record finishes. The recorded loop now proves the halves together: real Daily passes record a transcript under this crate's fixtures that the Slack rescan, the Discord plugin, and bridge admission all consume byte for byte, and answers recorded from `publish_one` and the real mrkdwn converter teach vibe-talk's next pass. Freshness plus placement does the test-selection work, in that order, since placement alone doesn't: a producer change selects its own suite and turns the exact fixture check red first, and regenerating then touches a path on the consumer's side, which adds the other suite to the same diff, while a hand-edited fixture on its own wouldn't run the side that generated it. The fixture README says as much, and a Python contract test pins both halves rather than letting either document overclaim.

## [0.61.1] - 2026-12-29

### Fixed

- The last two readers of a saved definition request keep the synthetic line too (#3454 chat-system-sender-class). `DeliveryEntry` flattened the whole post for its excerpt, so a stalled or quarantined request carried the bot's unvalidated human line out under the bridge's own WARNING tag, and `chat stranded` reads records as plain JSON, so it printed the same line in both its forms to whichever agent ran the listing. One `listing_text` match now decides what any listing may quote, with each caller keeping its own shaping so an ordinary excerpt doesn't move, while the plain-JSON reader takes a pure summary from the envelope and fails closed to one fixed line when the id or term count isn't usable; presence of the field alone classifies the record. Hostile tests run the real entry into the held and both quarantine warnings, a real admitted record through both stranded forms, and a malformed-envelope table through the reader. The guide and the reminder loop also say outright that an unanswered batch earns one ordinary reply reminder, because that treatment is deliberate and a reminder carries only a reply ID. Nothing rewrites state a pre-fix bridge already saved, which rests on the same fact as the closure fix: this slice hasn't landed, so no deployed bridge should hold such a record, and a trial bridge that admitted one would still have the line in its saved warning or tombstone.

## [0.61.0] - 2026-12-29

### Added

- The definition-request prompt now asks for the answer shape vibe-talk reads back (#3455 definition-requests-weekly-thread). Each term gets its own reply, so a provider's post cap can't cut an answer in half, and the prose a person reads stands beside a `vibe-talk-definition-response/v1` fence naming the correlation id, the verdict, the definition, a definition site that links, its dependencies, the scope and the date. The instructions name a fence without printing one, since capture syntax still can't stand in a prompt body the bridge wrote from validated fields. Shared fixtures grew the producer's half too: one day's four terms, the exact two posts its greedy split makes of them at a stated cap, and the response fence itself, with this side admitting both posts and landing the response back in the weekly thread. Neither crate depends on the other, so those bytes are what keeps the loop honest across the boundary.

## [0.60.1] - 2026-12-29

### Fixed

- A definition request's human line no longer reaches the agent later (#3454 chat-system-sender-class). The saved message keeps the whole post, so an unanswered request's closure notice used to quote that arbitrary bot line in bridge-authored prose, and the retirement tombstone printed it back; thread history, the closure listing and the tombstone now share the bridge's synthetic summary, and a hostile closure test holds the notice, its log and the tombstone to it. The prompt body closes the same class of leak from the other side: the normalized term stands in a quote with the term it came from, and every other interpolated field goes through capture neutralization, versions, ids, dates and permalinks included, so no instruction stands outside a quote and no reply marker or fence survives anywhere in the body. `chat deregister` also knows the definition-request ledger instead of reporting it as an unknown entry, and the guide names the two trusts that remain, an unproved weekly thread and a chatty bot's share of Slack's watched threads, beside the corrected rollback story.

## [0.60.0] - 2026-12-29

### Added

- The chat bridge gains a system sender class for glossary definition requests (#3454 chat-system-sender-class). `system_senders` names one vibe-talk bot per channel with a daily cap, and the class follows the relay peer precedent before stopping short of it: a relay post never reaches an agent, while a definition request does, so its sender gets less. Only a thread reply carrying one valid `vibe-talk-definition-request/v1` envelope becomes a request — bounded terms and sources, a hash, an id and idempotency key admitted at most once from a ledger that outlives the request record, and a place that agrees with the post itself. The weekly root, prose, commands and invalid envelopes earn a log line and nothing in the chat. No bang command, binding, approval, grant or reaction is reachable from the class, an old grant for the bot narrows at once in every channel, `--all-members` skips it and says so, and the request waits behind the owner in the queue under a new `system-request` send kind both editions know. The bridge writes the prompt itself from the validated fields under a header naming vibe-talk infrastructure, whatever `labels` calls the bot, with terms and excerpts quoted as data inside the request; the human line beside the fence reaches no pane, and shared fixtures pin the canonical JSON, hash and fence escaping for the producer that lands in #3455. Slack and Discord deliver only a thread post from the configured bot carrying the schema, verbatim — Slack's rescan is the path in and it watches the bot's threads, or a weekly thread would fall out of the history window — while the pairs travel on the subscription itself, so backend configuration can't drift from the bridge and the core refuses the bot speaking elsewhere. A bridge without the class leaves the field off the plugin wire, and an older plugin refuses a start that carries it. Don't roll a bridge back while a definition request stands retained: an older build's saved-request validation refuses the record outright, because the bot isn't an allowed sender and holds no grant, so request reads wedge until a build that knows the class comes back.

## [0.59.3] - 2026-12-29

### Fixed

- Installing the Muse skill no longer takes `muse` from `PATH` in the Rust edition (#3402 suite10-typed-assignments). 0.59.0 taught the shared harness resolver to search `PATH`, and the skill installer called that resolver, so a planted executable in a `PATH` directory could become the program that writes Muse's own configuration; the installer now takes a fixed-location route — the system directories, then the account home's, with `AGENTCTL_MUSE_BIN` still overriding — which is the candidate list both editions have always promised there. A harness launch still trusts the caller's `PATH`, because that's the binary their shell would run. The validation graph's artifact-edge census also counts the core eval's edge, so it expects 26.

## [0.59.2] - 2026-12-29

### Fixed

- A bare Python revive no longer names `revive --archived` about a registry that hasn't proved the absence (#3402 suite10-typed-assignments). An archive beside a missing or unreadable `agents/` — what a mount that isn't up yet leaves behind — got the hint, where the Rust edition gives the unproved refusal, and its test encoded exactly that fixture. Both directories have to list, and the record has to stay absent on a second look, before either the hint or the plain unknown-agent answer; a differential case without `agents/` pins both editions to the refusal, and the cross harness now scrubs every `AGENTCTL_<KIND>_BIN` override from the caller's environment, since an ambient one could steer both editions at a host binary. The 0.59.0 and 0.59.1 entries below also say no more than the code does: the preflight covers an interactive Herdr backend and the Muse pane, a headless start still keeps its record, the root-slot relay resolves Claude Code and Codex after its slot query, and the differentials judge only part of the seam.

## [0.59.1] - 2026-12-29

### Fixed

- The Python edition now carries the interactive half of 0.59.0, which shipped in Rust alone while saying agentctl did it (#3402 suite10-typed-assignments). A pane harness resolves from an `AGENTCTL_<KIND>_BIN` override for any harness, then `PATH` under the same safety rules, then the fixed locations, in the same error words; a missing Herdr or an unresolvable Muse pane harness refuses an interactive start by name before a slot query, workspace probe, pane or record, while a launch that really starts and then fails keeps its record and a headless turn-runner start keeps its `launch_failed` record where its backend isn't there, because the preflight is the interactive core's; the root-slot relay resolves its Claude Code and Codex after the workspace probe and slot query, with no record or pane standing there; and `list` and `status` stay silent about tab gardening, with no probe attempted, where no `systemctl`, foreground watch or pin stands, though a pin, a watch, or a `systemctl` that's there and failing keeps its object. A bare revive names `revive --archived` where stop left an archive, saying to run it with the Rust edition, and an explicit record pin reads at the top level of a row in every record shape. The differentials judge the two editions alike on the tab-gardening silence and its counter-cases, the missing Muse harness and the archived revive, rather than normalizing the difference away; `PATH` resolution, a missing backend, relay overrides and explicit pin shapes rest on each edition's own tests, since a fake Herdr always stands in the cross harness. The Rust tab tests now prove a failing `systemctl` is really probed beside the silence.

## [0.59.0] - 2026-12-29

### Added

- The typed-assignments seam the clean-environment eval asked for, in the Rust edition (#3402 suite10-typed-assignments); 0.59.1 mirrors its interactive half in Python. The Rust edition resolves its harness from `PATH` before the fixed install locations, which stay as the fallback a unit with a bare `PATH` depends on, and a Herdr backend or a pane harness agentctl itself must resolve refuses an interactive start by name before any record, pane or slot query, so `list` and `doctor` don't trip over a lane nothing could have started; Herdr starts its native kinds by name, the root-slot relay resolves Claude Code and Codex after its slot query, and a headless wrapper start saves its record without resolving its harness first. The rest is Rust-only by mechanism, because Python's headless lanes are a turn-runner rather than a wrapper: a host with no `systemctl` at all launches a headless wrapper detached and says so in `wrapper_launch`, while a manager that should answer and doesn't still refuses, and `--pinned` and a profile's `pinned` reach headless wrapper lanes. A bare revive of an archived lane names `revive --archived` instead of calling the lane unknown. Real registries from three released binaries read in place, and reporting shows core work arriving unknown rather than finished.

### Changed

- `list` and `status` in the Rust edition say nothing about tab gardening on a host with no `systemctl`, no foreground watch and no pin. An ordinary Rust start still carries the automatic tab timer's warning where no `systemctl` stands, since a visible degraded state beats promised silence; Python installs no runner, so it has no such warning.

## [0.58.1] - 2026-12-29

### Fixed

- Parse Antigravity CLI (`agy`) three-rule composers when a passive background-task drawer (`●`/`○` task lines above `N task(s) · /tasks`) is drawn below the composer, stepping up one rule pair to match the `>` composer band and keeping both the drawer and status bar in `view.footer`, and pass the known harness to screen/draft readers in watcher auto-delivery and transient recovery so empty `agy` composers with active background tasks are never rejected as `blocked_dialog_open` or `blocked_foreign_draft` while live modals and pickers remain blocked.

## [0.58.0] - 2026-12-29

### Changed

- A chat bridge expands an emoji citation exactly as it expands a tag, because the bridge assigned the number and shouldn't make the reader wait for a snapshot to learn it. `🧵060`, `✉️942` and either form with one space before the number leave as links on Slack and Discord alike, while code stays code and a number the bridge no longer retains stays as written with its warning. A Discord bridge's short-reference snapshots push now, too: the publisher offers a snowflake beside a canonical Slack timestamp under one rule with the sink proof and the consumer, where it once demanded Slack's shape of every entry and one Discord entry refused the whole document, so an enabled snapshot sink carried nothing for Discord (#3510 discord-short-links).

## [0.57.2] - 2026-12-29

### Fixed

- Give provider replay cursors (`ProviderCursor`) their own 256 KiB bound (`MAX_CURSOR_BYTES`) while keeping `MAX_TOKEN_BYTES` at 8 KiB for IDs and delivery tokens, raise plugin frame and durable checkpoint/intent/receipt/mismatch record bounds to match, prune Discord threads idle beyond their `auto_archive_duration` from the cursor while still delivering later messages there, and stop resetting `provider-health.json` on bare `subscribe()` so first-poll failures surface in `chat health` and alarm the coordinator within minutes (#732).

## [0.57.1] - 2026-12-29

### Fixed

- Recognize running Antigravity CLI (`agy`) turns (`esc to cancel`, `N task(s) · /tasks`, and live queued rows paired with a running/queued footer) for `send --urgent` and post-Escape settlement, and enable verified mid-turn follow-up delivery into `agy`'s framed composer while preserving solid user drafts and blocking live modals (#719).

## [0.57.0] - 2026-12-29

### Changed

- A profile's `write_sandbox` means a confined view or a refusal, where it used to pass a project configured for `cgroup` straight through and leave the lane limits-only without a warning. A configured cgroup now coerces to userns for Muse in either mode and for an interactive Antigravity lane, refuses Claude Code and Codex panes with the root relay named rather than inventing a sudo launch, and refuses a form with no view — headless Claude, Codex, Pi and Antigravity, and Pi in a pane. An Eden slot on a cgroup project refuses too, since cgroup is the monorepo form and a default shouldn't move that lane into a view that masks the store Sapling locks; the older root-to-userns coercion for Eden stands. Spelling cgroup stays the named exception everywhere, a recorded isolation counts as spelled so revive and restore don't move a lane that already stands (a self-heal replacement is a fresh start, so a recorded userns Claude lane under a sandbox profile refuses instead of standing back up into a form that died on every spawn), a coordinator project box isn't a lane and keeps its --box-isolation, and launches without the opt-in keep their old behaviour, which is what holds the editions together since Python refuses the key outright. The strict-disk checker reads the configured isolation with the same table, so it can't call a limits-only lane boxed, and it drops the stale claim that headless lanes can't take a slot (#3490 writable-set-confinement).

## [0.56.5] - 2026-12-29

### Fixed

- A pane that only says an approval phrase is no longer a blocked pane. The phrase scan behind the typing gate, `send --urgent`, the readiness signature and the watcher's approval-prompt episode counted a phrase anywhere in the bottom twelve rows, so a reply that said "approval required", a quoted file, or the changed-files rows a tool result draws blocked every typed delivery and, through the queue, every restart, until a later turn pushed the row out of the window. It now reads no phrase in or above the harness's input box when one is drawn, because a dialog takes that box's place: Muse's verified idle editor, or Claude Code's framed input box (two rules around a prompt row that is not a numbered option), for a pane that is Muse, Claude Code, unknown or unnamed. The rows below the box are still read, except Muse's known terminals panel, whose rows are text the agent wrote. Every dialog still blocks: Muse's command form and peer dialog, Claude Code's permission dialog, picker and folder trust, and Codex's banner above its composer. The same proof scopes the generic menu detector behind an unknown harness's status, guards and approval episode (its numbered-menu and yes/no readings are unchanged), the Claude folder-trust check the send and launch guards make, which a quoted trust file above an idle box used to hold, and the auto-interrupt's dialog-hint guard; the relay trust check now reads its own harness's dialog, not any harness's. Codex draws no ruled box, so it has no such proof and keeps the scan, and a plain `cat` of a whole Claude Code dialog still reads as a form through the loose recogniser; both are #3502 quoted-dialog-form (#3474 false-approval-prompt).

## [0.56.4] - 2026-12-28

### Fixed

- The orphan journal repair accepts an archived record a kept-slot stop left at `running`, when the `stop.json` beside it is dated at or after the restart began and every process the record names is proved dead (#3492 orphan-restart-journal). An older receipt, a live or unreadable process, a record that names none, and any other lifecycle stay standing with their reasons.

## [0.56.3] - 2026-12-28

### Fixed

- Restart and custody journal filenames mask from their bytes under one rule in both editions, so a stray entry can't print whatever follows its last dot and a non-UTF-8 name earns a marker instead of a crash or a lossy raw path (#3492 orphan-restart-journal).

## [0.56.2] - 2026-12-28

### Fixed

- The restart journal reader masks the generation in its own error in both editions, so a torn journal can't print another generation's unshaped token through a repair failure or bare doctor; `custody` stays literal, and the standing claim covers the journals the reader pins (#3492 orphan-restart-journal).

## [0.56.1] - 2026-12-28

### Fixed

- The orphan journal repair reports partial work beside any later lock, rejudgement or move failure, masks unshaped generation tokens in failures, and gives every pinned standing journal its reason; bare doctor labels unreadable journals by the reader that refused (#3492 orphan-restart-journal).

## [0.56.0] - 2026-12-28

### Added

- `doctor --repair-orphan-restart-journals` (the Rust edition only) retires an exited restart journal no rerun can clear, whole into `.restarts/custody/retired/` (#3492 orphan-restart-journal). Bare doctor reports the finding first, and the revive and grant refusals name the remedy in both editions. The repair proves the live record absent rather than unreadable, reads the archived generation strictly, refuses beside a revive, rename, departure or custody, and re-judges the exact bytes under the operation, binding and lifecycle locks before anything moves; every other pinned journal stays standing with its reason.

## [0.55.1] - 2026-12-28

### Fixed

- An event sink's dropped-count lock is unlocked explicitly, not only closed. A child process being started in another thread could keep a copy of it for a moment, and a wake in that moment left its queue past `max_queued` until the next one.

## [0.55.0] - 2026-12-28

### Added

- `watch-agents` recovers a provably stuck headless turn without another team, the designated coordinator included. It bounds progress rather than turn length, so a long gate whose counters move is never touched, while a turn that stands still across rechecks with owner work waiting escalates through a notice, an interrupt of that exact turn, a wrapper restart that keeps the session and the queue, and a replacement coordinator only with proof. `--self-heal-minutes` (300), `--self-heal-coordinator-minutes` (60), `--self-heal-denied-minutes` (5) and `--no-self-heal NAME` set the bounds, every step lands in `self-heal.jsonl`, and notices name the exact restart command unit discovery found (#3473 agentctl-stuck-turn-selfheal).

### Fixed

- A headless policy denial reaches the harness that offered `abort` rather than `denied`, instead of writing an empty line and logging a denial nobody received. Feedback rides only on a choice that takes it, and where the reject choice takes none the wrapper queues a tool-failure note for the next turn boundary; a denial the wrapper made itself names who asked and who refused — the harness's automated reviewer or the harness itself, and then the deny-at-once policy, or the no-approvals session for an unasked prompt from an `allowAll` or approvals-off session — while an owner or timeout denial names who answered, or that no answer came, and doesn't name the source, a held prompt's presentation receipt keeps the request id's JSON type, the decide carries the wrapper's own id so its confirmation or refusal lands in the log as itself, and a held prompt offering nothing that carries the decision stays held, and an owner who tries gets told, while an unasked one leaves the call to the self-heal ladder. The bridge-down alarm names its unit's restart command too, and owner work a wrapper claimed and hung on is visible in `owner_waits` (#3473 agentctl-stuck-turn-selfheal). Every Muse session agentctl chooses is UUIDv7 now, turnover and fresh or reset foreign workers alike, since serve refused a v4 session outright.

## [0.54.5] - 2026-12-28

### Fixed

- A send with a lock timeout no longer gives up when looking up the pane in Herdr takes longer
  than that timeout (#700). It looks again until its own deadline, and it keeps naming a lock it
  found held instead of the last, unfinished look.

## [0.54.4] - 2026-12-27

### Fixed

- `send --queue-only` no longer waits while another process types to the same agent (#699
  queue-beside-typing). It waited for the whole delivery, up to minutes on a busy pane.
  Moving, stopping or replacing the agent still makes it wait.

## [0.54.3] - 2026-12-27

### Fixed

- The Python edition loads on Python 3.10 and 3.11 again: one message in `revive.py` used
  a string form that only Python 3.12 can read.

## [0.54.2] - 2026-12-27

### Changed

- The `herdr-server.service` unit sets `OOMPolicy=continue`, so one agent out of memory no longer ends the server and with it every other pane.

## [0.54.1] - 2026-12-27

### Fixed

- `promote`, and so `adv recovery restore`, moves the queue together with the record when it learns the conversation from the pane. Before, the queue stayed bound to the pane and every send and drain was refused (#697 restore-queue-rebind).
- `anchor NAME --replace --session-id S --new-conversation`, the repair `status` recommends for that, accepts a queue still bound to the same pane. A queue bound to another pane is still refused.

## [0.54.0] - 2026-12-27

### Added

- A chat bridge on Discord links its short references. With the server's id in `discord_guild_id`, `:thread:NNN` and `:email:NNN` leave as Markdown links to the thread and the message, a prompt's header and `chat thread` name the same links, and `short-refs.json` and the `short_refs.snapshot` record carry the bare Discord ids. An older vibe-talk refuses such a snapshot and resolves nothing, as before (#694 short-message-references).
- The bridge's own replies take a number from the counter its messages use, so a later message can cite them: `chat reply` prints it as `message`, `chat thread` shows it, and `:email:NNN` links once the reply is posted. **Persisted format:** a saved reply gains an optional `message_number`; one written before has none and is not numbered later.
- `chat health` names the setting that is missing when short references cannot be linked, on a `links:` line and as `unlinked_references`. It changes no verdict.

## [0.53.0] - 2026-12-24

### Fixed

- A refused replace no longer keeps the prompts `--cancel-pending` cancelled for it; a rerun also finishes a replace stopped during the archived-queue carry or drain by proving its published candidate, every cluster of writes by name proves the judged generation under its lock through the tail and cleanup, a cancellation binds to the held prompt rather than its id, and a launching or ready candidate that can't be proved either way exits through `--abandon-candidate` on the replace itself, with arrivals after the exit in a custody set of their own and a Python restart taking the same operation lock (#3437 replace-custody, #3137 agentctl-replace-new-task). The cancellation still runs before the exit, since it's the fence that keeps a drain from typing the old task's prompts into the old session while the replace waits, and the screen, draft, panel and slot checks only mean anything at the exit's final proof. Replace therefore writes each prompt's exact queue files to durable custody beside its journal before it cancels that prompt, arrivals during the wait included, and a refusal before the `exiting` journal commits the operation — a dirty slot, a composer draft, queued UI input, background items, a lane that won't go idle, an interrupt that didn't happen — puts every prompt file back byte for byte under the lifecycle and delivery locks. A process killed during the wait, or during a forced interrupt before the planned journal even stands, no longer strands its cancellations, because a rerun loads the set its journal claims before it judges anything, while custody no replace journal claims goes back before any fresh replace or harness switch judges anything else, so the restored prompts face that caller's own pending policy and a switch can't mint a token nothing would look for the set under again. A plain restart and a bare revive refuse the custody file itself by name instead of reaching that token first, a restart journal, a pending revive with the old generation archived, an archived record's plan and a switch's own journal included; the replace or switch they name settles the set into the queue that generation occupies and only then refuses the journal, so finishing it carries the prompts. What the settle couldn't put back — a prompt a later decision had already settled, say — doesn't live only in that refusal's sentence either: a switch journal records its own set, while every other shape gets a durable carry beside the custody, keyed to the old generation, because a restart rewrites its journal at every phase, finishing a revive may abandon its candidate and launch under a fresh one, and custody with no journal beside it is still a target build and a pending policy away from the settling run's own planned journal, which a clean refusal then removes. The token alone identifies the generation in both files, so renaming a live lane behind a lone carry or standing custody doesn't brick it. Switch journals follow token lineage plus a standing harness-switch marker's session rather than the name recorded inside them, which keeps a renamed lane's journal visible, leaves a stale same-name journal unattributed, and lets a pending revive adopt only its own generations while merely naming a third live lane's journal; damage under a proved former token or an unlistable `.restarts` needed for marker discovery refuses strictly and warns best-effort, while a journal whose token aged out once its marker is gone and no owed work remains can't be attributed and stays alone as the residual. The revive that publishes the new generation reads the carry under its locks, moves it to the published token before its journal goes, and keeps it through the queue drain and whatever the finishing operation still has to do, so a kill or an error in that window leaves the set where the next operation looks; the finished restart or revive therefore names those prompts in `orphan_custody_unrestored` and its warnings, a team-restart row, a restore row, a `revive --all` row, a coordinator handover and a `team act` revive receipt included, with the driver saving the plan's set before the revive and the outcome before the verify-after so its own error or crash can't empty that receipt. Nobody consumes the carry lane by lane, either: `revive --all` and a team restart take the consumable prompts out only once the whole report is ready to return, restore only after a complete final report is written and synced, and the driver only after the outcome stands in its state, while a lane another operation holds keeps its carry for the next operation instead of stalling the batch. Errors name the whole set the revive's readings held, prompts settled after the plan or the entry reading included, and `team act` reads state merged with the request file and receipt, so a pending report names the saved set, an identical terminal repeat returns its receipt even under `--enqueue-only`, a blocked dry run refuses at exit 1, and a state file that lost the entry rebuilds it from the request copy when that copy landed. A driver configuration that won't load no longer stops `team act` before that ledger either, since recording a request and replaying a receipt run no driver: `--enqueue-only` still enqueues, a terminal repeat still answers, and a waiting call reports its kick failed with the request pending in its JSON, while an invalid request id and a descendant PID namespace still refuse before anything enqueues. Every custody merge, the CLI's polling one included, now goes through the driver's one rule, so a prompt an abandoned candidate retracted can't reappear from a stale copy and damage a reading couldn't get past warns even when no ids remain beside it. An epoch closeout prunes only what the ledger provably holds, so a terminal entry whose request file is missing, unreadable or another request's stays in state with its only receipt, custody and kill evidence alike, and the closeout folds the files again after each pass so a different request blocked beside live work under one id still gets its own receipt. A user-manager restart in the same boot closes stale work the same way a reboot does, although the incident is boot-scoped: queued work refuses for its stale epoch, and work that was running closes `unknown`, since nobody can prove its effect didn't fire. The tab a restart, replace or named revive moves after printing is the lane that actually stands, too, because `replace --name` kept no alias for the typed name and looking that name up quietly moved nothing. A dry-run plan and the revive's early judgement read both generations a pending journal names, so a damaged copy on either side blocks the plan by name rather than reading as a clean queue until the real run. Damage a final row's reading couldn't get past warns beside whatever ids survived and alone when none did, an unreadable revive journal list (which still falls back to the lane's record, a headless or cloud record included) and a record that stands there unreadable included, because prompts a settle couldn't put back may stand unnamed there. A success that didn't judge custody names the set too: a headless wrapper takes no carry and a best-effort capture can't judge a lane however cleanly its copies read, so restore and `revive --all` keep the earlier ids beside the sound subset and the standing carry, while rows no real revive reached honor the plan's judgement and still catch a settle that landed after it. Naming isn't spending, since restore rows in the revived class carry `orphan_custody_consumable`, an explicit empty list included, for only the prompts a finished revive strict-judged; the displayed field may grow with a standing union between attempts, so a second interruption can't turn that union into something a third attempt spends. That subset is bound to its generation in `orphan_custody_generation`, the token's `sha256:` marker and never the token, so a resumed attempt spends only where the marker matches its alive proof, and a promotion, an unjudged success and every row from before the marker spend nothing, since a double report beats spending a replacement's prompts. The marker binds only what a row proved: an ordinary skipped or refused row takes none over a journal union, a row in the revived class keeps the marker its subset needs, and `orphan_custody_display_unbound: true` stops a later single-token attempt from stamping one over the union or dropping it by that marker, while spending still follows the marker and subset alone. An incomplete report seeds only the registered lanes and the configured coordinator once it knows the names, so a removed lane stops reappearing and a deconfigured coordinator doesn't become an agent row, while `removed_lane_custody` keeps their custody named through the complete, replayed report, beside a returning lane's new row when there is one, since a headless wrapper, a damaged carry or a replacement holding the name can't be trusted to carry the old set and nothing spends the entry; a second manager restart or a forced run after completion keeps it too, because real runs seed that field from this boot's reports even though rows stay on the strict filter. A pipe or a dangling link at custody, its carry, or the `restore.json`, `watch.json` or escalation configuration a command loads refuses by name instead of hanging a command or reading as absent, tab-unit and daily-turnover writes, a gentle shutdown and turnover's recipient included, and `--write-agents` refuses a configuration it couldn't re-read rather than overwriting it with a fallback. Readers that were already best-effort degrade on the same terms rather than hanging: the alarm and restore reports a kick or a verify reads give no usable report (the shepherd's strict alarm loader still refuses), pinned names and restart peers list nobody, and marker discovery skips unattributed restart-journal damage exactly as it already skipped damaged JSON, while every path a token lineage proves reads strictly. Turnover and tab-hygiene pins joined the strict side, since only true absence means no pin, which is what keeps a piped pin from hanging the verify behind a waiting `team act`. A running marker is evidence in its own right, too, whether or not its request file can be read, so stale or expired marked work closes `unknown` rather than refusing as though its effect provably never fired, while fresh rerunnable work recovery meets still requeues and runs, since a marker appearing after reconcile closes every verb `unknown` in the queue; a bound file is canonical for the request it names, which means hand-damaged state can't flip a dry run into a real one or sneak a stale epoch past a closeout; and every reconcile closes work stranded under older incidents, with a waiting caller kicking again while no driver holds the lock, so a request that lands after the last fold of a transition gets its receipt from a run somebody actually scheduled, as long as the wait outlasts the retry cadence and a kick works; a repeat after the incident moved reads a terminal receipt back, while pending stale work still refuses. A pane journal beside a headless record names its carries and damage in a bare revive, a handover and an archived plan alike, a replacement that lands during an abandonment names nothing, a carry a batch consumed during an exit isn't named or spent again, and a journal-write error never quotes a raw token, even one somebody wrote by hand, since the paths it does name carry the marker. An abandoned candidate retracts the prompts only its copy held from every saved plan, row and receipt for that operation, so a later strict reading names an id somebody queued again instead of the retraction suppressing it for a whole epoch, while the old generation's set stands beside any settle that landed after the abandonment, named without being spent when the relaunch was a headless wrapper, a coordinator handover's result and its later designation or stop errors included. Each cancellation records its custody set's own randomly drawn id after the shared words, so a concurrent replace's reason and a caller's copy of those words aren't this set's to claim. A restore whose writes fail keeps the cancelled copies it couldn't replace, along with the journal and custody a rerun finishes from, and it blocks a fresh operation by name; a clean one takes the custody out before the journal, so a kill between the writes leaves a journal a rerun handles. A prompt a drain already typed, one its sender withdrew with or without an outcome, and one a supersede, an expiry or another sender's cancel set aside under its own reason isn't resurrected or overruled, and it gets named beside the refusal, and a queue that had no delivery lock file may keep the empty one its cancellations created, since unlinking a lock another process may hold would split it. A withdrawn id somebody requeued goes back as the new prompt, though, including the drain-first shape where a drain filed it under this set's own tombstone before any poll saw it pending; there the refusal puts it back pending in `inbox.v2/` without the cancellation stamps and without claiming original bytes custody never held, since that tombstone is the only reason it isn't pending. A replace that goes through keeps its cancellation exactly as before. The brief's id gets the same treatment whether the caller supplied it or the fresh session derived it: an id the queue already knows refuses before anything is cancelled, every poll of the wait judges whatever stands under that id by its document, the queueing after the recycle never adopts a foreign prompt, a brief in another phase, or a tombstone, and a rerun that already carries the harness-switch marker judges the brief the same way, with a brief already delivered as success and an absent id as the only one it queues again; a cancel landing after that judge and before the revive's carry is named as owed work in the result and the journal, since the carry's own rows wouldn't have mentioned it at all. Later reviews found callers still reaching that machinery through older doors, and those doors take narrower, accurate terms now. A coordinator handover revives a dead target through the journal-aware judgement and names an alive target's standing custody in its result, where a plain `coordinator set` gets the structured refusal; it proves the exact record and journal it judged again before designation, including under the target's lock, so a readable journal that arrived meanwhile can't ride through unnamed. A real pane restart adopts only its own journal's set into the carry before any journal goes — the journal fence refuses every journal a route doesn't own exactly, a same-harness switch journal included, with the standing custody named in the refusal — an archived plan and a dead headless wrapper's preflight strict-read without writing — restore therefore leaves that wrapper down on a damaged carry — and judged pending-revive paths read a third-token record's carry and journal beside the journal's own copies without adopting either for a journal that can't finish. An alive lane's skip isn't a strict custody judgement, although standing rows still name their best-effort reading, and a plain restart refuses an owed switch handoff under the live token while naming the switch rerun instead of journalling over its slot rebind or notice. The standing reader holds the set its binding proves — third-token carry, lone headless or cloud carry, scoped switch journals and their damage — and `revive --all`, a team restart and a shutdown snapshot both halves per lane, so a replacement landing beside a standing journal lends the loser nothing there. A team snapshot fences the restart itself while letting a journal anchored to that record finish, with team membership still coming from the opening control view as the residual; restore hasn't made that migration and still binds to the one token its plan holds, which can name a replacement beside a journal without making anything spendable. A journal list that won't list still names what the record reaches, refresh failures in the record half name their standing set, and a pipe at the lane's own restart journal refuses a fresh mark, a refresh and a launch-arguments change, clearing included. Restart, revive and its marks, and launch-arguments changes resolve a kept old name before looking for a journal, so the old name reaches the structured refusal, and the four named revive modes conflict with each other and with `--all` in clap rather than the sweep or one mode silently winning. Restore seeds a current lane's display custody in `unjudged_lane_custody` from the first progress write, before the slot, certificate and Herdr waits, so a forced or second-epoch run killed there doesn't erase what a damaged carry can't name again; nothing spends the entry, and a complete report rows every current lane. Every boot-report reader shares one filter, the strict rows that resume lanes included: a recorded registry identity decides wherever the file stands, an identity-less report inside the registry counts, and a report naming another boot, no boot, or a disagreeing epoch counts for nobody. Outside, the pre-identity name proof stays a subset test, so a smaller team inside a larger team's names can still lend a legacy replay; a custody-carrying identity-less outside report isn't legacy, though, and counts for nobody. Locations answer one lane at a time in read order, which isn't recency — a same-boot downgrade writing a legacy location last is the named residual — and a row stops dropping its generation marker merely for gaining damage where the set itself stands unchanged. `team verify` and the manifest fail the tab row over a `watch.json` that won't load, conflict with `restore.json` included, instead of judging live tabs under defaults, with everything else still returned; standalone verify keeps the file and loader reason, while the manifest carries only `the watch configuration cannot be read; no live tabs judged` and a static fix, since that loader can quote the file's own keys and values and bounded evidence would only shorten the leak. Scoped restart and switch journals and the teams file meet a pipe on the strict reader's terms, and the stat-then-read races in pins, prune and plugin discovery judge the descriptor they opened. A waiting `team act` re-kick carries only the elapsed time the wait has left on the same monotonic clock, so a backward wall-clock jump can't extend its foreground driver. An unreadable canonical request, or one naming another incident or id, stays pending instead of borrowing an older receipt, while a readable file whose visible fields differ is a different request and retained state answers only when those fields name exactly one hash. A standing switch or replace journal doesn't waive `--expected-token`: without a pending revive both sides of the mint bind, beside one that journal is authoritative, a real archived pane revive judges the token under its lifecycle lock before renaming anything, and stop judges it before abandoning a dead candidate; `revive --fresh` and `revive --refresh-profile` bind their mark, refresh and refusal to the token too, with restore's fresh start bound to its plan's token the same way.

- **Persisted format:** `agentctl-revive-debt/v1` gains an optional `queue` half and a `coordination_amended` flag, and the restart journal, revive journal and replace custody gain optional `operation_id` and `attempt_id` fields. Every operation that publishes a generation writes that queue debt before its revive journal unlinks — a bare revive and a plain restart included, since neither had a route back to its archive — keyed to the published token and naming the archive owed, the processed ids no carry may replay, the brief and the cleanup state, and the marker goes only once the amendment, carry and cleanup are all done. One fresh or restart operation runs on a lane at a time across both editions, held on a lock nobody waits for — the Rust switch, replace and plain restart take it, and Python's restart, the one such route that edition has, takes the same file on the same terms — so a concurrent operation or a second rerun refuses before it settles, cancels, exits or recycles anything, while the standing proofs catch a moved generation before anything writes by name and the attempt in every standing proof separates reruns of a single operation. Readers treat a missing queue half or identity as unrecorded rather than as a match, so journals and debts an older build left still finish on the terms they always had (#3437 replace-custody, class 2).

- An archived-queue carry no longer replays a prompt an intermediate generation already typed: the processed proof comes from the queue debts of the whole lineage, each new debt inherits that proof and writes what the generation it archived had typed back into the standing debts, and a generation's own archive covers a kill between its drain and the debt write behind it. Copies were already atomic; the carry now also repairs a torn copy an older build left standing — unless it's a torn pending or in-flight copy of an id the debt records as processed, which fails the carry and keeps the journal or debt standing instead, since repairing it would hand the drain a prompt it has already typed — checks duplicates against every phase of the live queue, surfaces a lane that won't list or a document that won't read, and keeps the journal when its carry or drain fails, a switch with no brief to note it on included (#3437 replace-custody, class 3).

- A switch or replace whose published candidate stops before its queue carry finishes no longer loses the predecessor archive: the published rerun requires a candidate proved alive, so the interrupted rerun now collects the archive its debt names into the candidate's queue at entry, the ordinary revive archives the two halves together, and the new generation's debt takes its operation, brief and cleanup from the journal the caller actually owns instead of a path rebuilt from the old token, which also keeps a severed replace's debt from standing beside a token nothing answers to. `--brief-inspected` reaches the brief judge at entry — marker, pending-revive and dead-candidate reruns, dry runs included — where it used to reach only the tail's owed-work notes, so an in-flight brief can't strand a lane whose journal fences a bare revive; the brief stays quarantined and a foreign prompt under its id still refuses (#3437 replace-custody, class 4).

- **Persisted format:** a strictly proved superseded switch or replace journal retires to `.restarts/custody/retired/<token>.<sha256>.json` (a numbered copy if that name stands), and results, rows and receipts that made or planned the retirement carry `retired_switch_journals`, with masked journal and quarantine paths, the judged bytes' digest, operation, phase, unrestored prompts and the dry flag. Rust owner routes make that judgement before they fence strangers: revive, archived, dry and debt-prelude forms included, plus its profile refresh and fresh mark; plain restart, a cloud restart included; and switch and replace at entry, at their claim, and in their plans. The real run writes and syncs the carry first, rechecks the journal byte for byte, and only then moves the exact file, while a dry run or plan reports the retirement and changes nothing. A marker-matched copy is never retired and still fences bare routes, though two places let a proved handoff pair through without fencing its own operation: a switch or replace claim and its plans in Rust, and `resume` in both editions, since a kill between the copy and the original's removal leaves the pair standing and the rerun needs the lane unpaused. The proof is whole-document rather than a shared session — the original under its starting token, the documents equal apart from the phase, attempt stamp, operation id, owed brief and unrestored set, the operation id agreeing where both stand, no custody beside either file or under the starting token both documents name, and no live or unreadable lane holding the `new_name` under the current name alone. Rust carries a further handoff only where it proves itself an exact clone, and cleanup fences the whole directory under its lock before recording or deleting anything, rechecks custody, the target and the carry before each removal, and syncs the directory before the marker goes, so a clone disqualified during the tail keeps the marker and every journal; Python deletes nothing, so its resume stays strict at exactly one handoff. A restore report carries a real retirement between attempts and through its replay, removed and unjudged entries and a forced run, while a dry row stays a plan that none of those routes unions. Custody no journal claims, beside an exact pending revive, an ordinary restart journal at its own path, a handoff pair in the caller's own scope that the custody itself keeps from proving, custody under a standing journal's starting token, or their combinations, settles first under the locks and then refuses with a route that can actually run — or an operator's decision, plainly, where none can — while a copy the scope can't discover or can't prove settles nothing and names an operator, and the dry plans share that sentence apart from its tense instead of sending the operator in a circle. A batch that gets a real outcome back replaces that lane's dry custody plan with it whole, and a dry warning says the journal still pins the lane until a real run moves it. An archived interactive lane whose only refusal is an owed switch or replace, or standing custody, renames back as `running` and returns the custody refusal, with no edge rejudgement and no departure clearing; a headless lane never renames back that way. An ordinary guarded save still pins on a loser until an owner route clears it, and Python retires nothing and names no custody ids, by the decision the issue records, because strict attribution needs the scope judgement its lineage can't make; its fence fails closed and mutates nothing, and its refusals name a Rust route on the lane the journal itself names as the remedy, which matters where the refused name stands only as a `new_name`. Pin refusals also say only what each journal proves now: a revive journal pins exact record bytes by digest, rename, restart, switch and replace journals reserve names and still owe their operation, and a departure marker owns the record (#3437 replace-custody).

## [0.52.0] - 2026-12-24

### Added

- Tab gardening turns itself on. A successful start, adopt, or coordinator designation installs the tab-only timer when the duty is on, nobody pinned an opt-out, and no runner exists, going through the same dry-run safety gate as `tabs enable --timer`. A pin, an off duty, a healthy runner, and any keeper or foreground presence all stay untouched, and a host without systemd or a census that isn't safe warns in the report instead of failing the start. The agent watcher also tells the coordinator once about a standing `hygiene-daemon-dead` problem, since tabs otherwise drift until somebody runs the check by hand.

## [0.51.17] - 2026-12-24

### Fixed

- A tabs dry run names the order moves a pass takes, because the pass reconciles order before the planner and the listing used to report only planner actions. Enabling through the keeper now names the timer route too, since forcing it would drop hand-added unit lines.

## [0.51.16] - 2026-12-24

### Fixed

- An empty or malformed embedded commit is absence rather than a
  commit (#3415 build-stamped-cli). The stamped checkout build blanks
  the provenance names it owns instead of dropping them, because
  an unforced `[env]` entry in a Cargo home config only fills in a
  name the environment doesn't carry at all, and Cargo passes the
  inherited environment to rustc. A forced entry still wins even
  for an owned name, so this reader has to judge malformed values
  as well as empty ones.
  Reading that empty string as a commit would have printed a bare
  `commit` line, put `""` in the capabilities document and refused
  every state change for a binary that supposedly came from nowhere,
  so the commit and fingerprint now have to be exact lowercase
  hexadecimal and the dirty flag stands only beside a named commit.
  A build that really names its commit reports exactly what it did
  before, and the Python edition's version moves with the Rust one's
  because the editions agree.

## [0.51.15] - 2026-12-24

### Fixed

- The clock failure the prompt-time renderer swallowed doesn't
  stop ordinary prompts in Python's drain, because the new
  set-aside reading took the time on every prompt and let the
  failure raise where the prompt-time renderer had always
  swallowed it. A claim whose reading or typing preamble raises
  closes on the way out too, so the same process can quarantine
  the barrier instead of reporting a clean empty result over it.
  The reading asks for the time only
  where a valid deadline needs one now, so a prompt with no
  deadline isn't stopped by a missing clock while a deadline the
  drain can't judge stops it instead of typing or cancelling on a
  guess, and the service's shutdown signal still propagates.
  The queue crate's README stands alone beside its rustdoc, an
  archived receipt's test asks for the advice this stack actually
  gives, and the standing-prompt turnover test launches its own
  session rather than refusing a parallel test's wrapper as a
  second writer.

## [0.51.14] - 2026-12-24

### Fixed

- The stack's public rustdoc stands alone too, because the gate's
  content preflight refused nineteen lines that named the other
  edition, a sibling tool or development history, and 0.51.12 had
  cleared only the Python package. The queue schema's send-kind
  description says "the tool's own teaching" in all three copies,
  and a journal's first phase keeps its meaning without the banned
  word. Nothing behaves differently, and the internal
  `agent-queue` crate stays at its unlanded 0.2.0.

## [0.51.13] - 2026-12-24

### Fixed

- **Breaking**, and the bullet below is what breaks. Python's drain
  refuses a lone filing naming a different id than its file again,
  where the reclassification pre-check this stack's replay wrote let
  that copy slip past, so a drain ignored it or let a misnamed
  barrier hold the queue in its place, and the same queue raised
  only once some other filing earned the scan. No crate code moved,
  so the internal `agent-queue` crate stays at its unlanded 0.2.0
  and agent-teams needs no new patch.

- The pre-check compares every readable candidate's present id with
  its file name now, an archived holding barrier included (owner
  358 review). A missing id stays allowed, and an unreadable filing
  still doesn't count, because the loader refuses it in both
  readers, so a lone filing that wasn't possibly submitted, under
  its own name or none, remains the one candidate reclassification
  always passes over. Rust doesn't move, since its reclassification always passed a lone unreadable
  copy over whatever the error was and its predicate was exact as
  written. The guide's lock-free paragraph also takes its real
  scope — a queue hold adds no wait of its own, though busy work
  beside it keeps the loop polling, as does a composer-unreadable
  refusal in Rust — the 0.51.12 entries mention the guide and skill
  terms they changed, and `reclassified` says settlements beside
  transcript proof in both editions.

## [0.51.12] - 2026-12-24

### Fixed

- Twelve public docstrings in the Python package no longer name Rust
  or lean on the other edition, and the guide twice and the agentctl
  skill once say "the shared queue" where they said "the queue
  crate", which the published-package check refuses (owner 358
  review). Each one says the behaviour in its own
  terms instead: the slash brief's Unicode `White_Space` trim, the
  watcher words a start has to teach, the queue lanes this package
  won't touch, and the rerun a refused promotion names. The code,
  comments and runtime refusals don't move, so nothing behaves
  differently. No crate code moved either, so the internal
  `agent-queue` crate stays at its unlanded 0.2.0 and agent-teams
  needs no new patch.

## [0.51.11] - 2026-12-24

### Fixed

- **Breaking**, and the bullets below are what breaks. Python lets
  the stranded notice fail rather than raising out of an archive
  the rename has already published, where a directory at the
  self-notice destination or a file in the way of the coordinator's
  inbox took the whole stop down after the pane had closed. Its
  sweep also reports a filing the destination holds even where the
  directory fsync or the source unlink then fails, where a
  read-only lane used to leave that item in two lanes with no row,
  notice or log. No crate code moved, so the internal
  `agent-queue` crate stays at its unlanded 0.2.0 and agent-teams
  needs no new patch.

- The notice write takes the guard the sweep got in 0.51.10 (owner
  358 review). `_raise_archived_stranded` still did a bare `mkdir`
  and `_atomic_json` in both branches, so ordinary readable items
  raised a raw I/O error once the sweep succeeded: a file where
  `.stranded-notices` belongs, a directory under the self-notice's
  name, a file or a read-only directory in the way of the
  coordinator's inbox, where a full disk takes the same branch and a
  retry couldn't find the source. The coordinator branch was halfway
  there, since a notice name that exists in any form already skips
  the notice. The whole notice is best-effort now, as both of Rust's
  writes are, and it's silent the same way, with the filings
  themselves standing forensic in the archive. A designated name no
  path can hold answers nothing, as serde's refusal of a lone
  surrogate does before Rust sees one; a designation that resolves
  to no one directory, and a deeply nested designation or archived
  record, lose the notice the same way rather than raising. The
  filing had the mirror problem. `cancel()` and `quarantine()` put
  the destination write and the unlink inside one catch, so a
  failure after the write returned `False` with the destination
  already filed. Publication is the line now. A write that raises
  asks the destination whether it holds exactly these bytes, because
  a directory fsync can fail after the replace while a standing
  collision, a FIFO or a symlink the failed write left there isn't
  this filing, and a number that overflowed a float files as a
  literal the queue reader then refuses; the sidecar and the unlink
  are best-effort after that, a bad sidecar not unfiling its item as
  before. Rust can't make the duplicate at all, since it rewrites
  the source in place first and a read-only lane fails there, before
  anything moves. Committed tests drive read-only pending, second
  and in-flight lanes through the sweep, one of them through the
  real archive move and its notice, a failing directory fsync
  beside an overflowing stamp and a blocked destination, a write
  that never reached its replace beside a collision, a FIFO and a
  symlink, and the blocked notice shapes in both branches beside a
  surrogate, reserved, both-layouts, NUL and deeply nested
  designation, a deeply nested archived record and a self-notice
  that still lands.

- The 0.51.10 bullet stops claiming the queue README names Python.
  The word doesn't appear there at all, as its standalone check
  wants, and the sentence never needed it: that paragraph's subject
  is the drainer that won't take `inbox.v2/`, a waiting tombstone,
  an `inbox/` `raw_slash` or a valid future hand edit, so the README
  keeps its drainer-scoped wording while the guide and the matrix
  name the edition. The 0.51.10 entry is corrected below.

## [0.51.10] - 2026-12-24

### Fixed

- **Breaking**, and the bullets below are what breaks. Python's
  archived-queue sweep guards the notice row for a field the queue
  reader accepted and keeps a row only where its filing succeeded,
  where an envelope whose `from` isn't an object, a stamp in the
  first hours of year 1 or a directory at a destination raised out
  of an archive the rename had already published. Its revive carry
  reads prompts and their order through the queue reader itself, so
  a FIFO can't block it under the new queue's delivery lock and a
  symlink or a document with no text stays in the archive, while
  the status counter skips a carried sidecar that isn't UTF-8
  instead of crashing on it. No crate code moved, so the internal
  `agent-queue` crate stays at its unlanded 0.2.0 and agent-teams
  needs no new patch.

- The readers outside the drain finish the job (owner 358 review).
  0.51.9 put the sweep's items through the queue reader and stopped
  at its reader, but the sweep wrote the cancelled record before it
  described the item: `describe()` walked `envelope.from.team`
  without asking whether either level was an object, and its stamp
  guard wrapped the reading but not the conversion five hours west
  of UTC, which year 1 doesn't survive. Both raised after the
  filing, leaving a duplicate in two lanes, later work unswept and
  no notice at all, and a directory under a cancelled, failed or
  sidecar name took the whole sweep down the same way. The row now
  answers nothing for a non-object, as Rust's `Value::get` does,
  the whole stamp falls back to now, and each filing answers per
  item: the sweep keeps a row only where the filing succeeded, a
  filing it can't make leaves that item unreported where it stands,
  and a sidecar that can't be written doesn't unfile the item
  beside it. The carry's prompt reader was the other half. It was a
  plain `read_text` that borrowed only the queue reader's shape
  bound, so a FIFO in any lane blocked the carry indefinitely while
  it held the delivery lock, a symlink to a valid document outside
  the queue carried in, and a failed, in-flight or cancelled
  document with no text or a non-string id came over where Rust's
  `load_message` skips it; the carried order read the same plain
  way. Both go through `_load` now. A pending FIFO therefore drops
  in Python where Rust's raw `fs::copy` of an unreadable pending
  prompt still hangs on it, which the guide says plainly, because
  that's the better answer rather than a parity loss to hide.
  Copying sidecars raw also made a bad-UTF-8 one reachable, and
  `_queued_archived_undelivered` caught only `OSError`, so every
  status and list row crashed on a file nobody was meant to read;
  it catches `ValueError` beside it and doesn't count what it can't
  decode, as Rust's counter doesn't. Committed tests drive a
  non-object envelope at both levels, year 1 and a blocked filing
  at every sweep caller beside later work, the same bad row through
  the real archive move and its notice, and FIFOs in the pending,
  in-flight, failed, archived and cancelled lanes beside a symlink,
  no-text and empty documents, a bad id and
  a bad-UTF-8 sidecar carried as exact bytes and then counted
  through a real status row.

- The damaged-duplicate sentence names Python in the guide and the
  matrix, while the queue README keeps its drainer-scoped wording,
  since its standalone check refuses an edition's name there. It's
  true of Python, because Python's drain judges the copies before
  it loads the pending one alone, while Rust's pane drain loads
  the pending copy first: a damaged pending copy beside a
  processed record alone quarantines raw
  there before the judgement sees the set, and a damaged other copy
  beside a readable pending one still errors in both when the
  judgement reads it. Nothing in the drain moved, since nothing
  types late in either edition, and the 0.51.9 entry is corrected
  below. (Two claims weren't whole here, and 0.51.11 answers them.
  The sweep was guarded but its caller wasn't, so a directory at the
  self-notice destination or a file in the way of the coordinator's
  inbox still raised out of a published archive; and a filing the
  sweep couldn't finish didn't always leave the item where it
  stands, because a read-only lane or a directory fsync failing
  after the replace left it filed in two lanes with no row at all.)

## [0.51.9] - 2026-12-24

### Fixed

- **Breaking**, and the bullets below are what breaks. Python's revive
  carry copies tombstones and failure sidecars as their exact bytes,
  where a torn or deeply nested one used to crash the carry part-way
  through the new queue, and its archived-queue sweep skips what the
  queue reader won't read, in flight included, where a deeply nested
  file raised out of an archive the rename had already published. No
  crate code moved, so the internal `agent-queue` crate stays at its
  unlanded 0.2.0 and agent-teams needs no new patch.

- The damaged-file fix reaches the readers outside the drain (owner
  358 review). 0.51.8 gave the carry's document reader the queue
  reader's shape bound and stopped there, so `move()`'s fallback
  still parsed a tombstone the new queue gave work and the sidecar
  copy parsed a failed item's `.error`, with nothing catching either:
  a 10,000-deep unknown tombstone or sidecar raised `RecursionError`
  after later work had already landed, and a torn one had always
  crashed the same sites. Neither file is the carry's to read, and
  Rust copies both raw, so Python does now too — exact bytes through a
  private temporary file and a no-replace link, a source that isn't a
  readable regular file left in the archive rather than blocking the
  carry. A cancelled copy still goes over as the document the reader
  read, and an unreadable pending prompt still splits the editions,
  since Rust files it raw in `failed/` with an invalid row where
  Python leaves it in the archive. The archived sweep is the clearer
  half: it skipped a torn file and raised on a deeply nested one, so
  items now go through the queue reader, bound and `RecursionError`
  included, as Rust reads them with `load_message`. A stamp no float
  or calendar holds doesn't raise out of its notice, either, and a
  deadline no float holds compares as the integer it is in both
  places. The carried order takes the document reader's bound as
  well, where a 10,000-deep or surrogate file used to keep a timed
  place in an order whose reader then skipped it. Committed tests
  drive deep, torn and surrogate tombstones and sidecars through a
  real carry beside later work, and the same shapes plus in-flight
  and huge stamps through the sweep.

- The deadline and deadline-ending sentences take their real scope,
  in the guide, the matrix, the queue README and Python's help. The
  guide's hard-deadline paragraph is Rust's now, agent lock, exit 75
  and `send_deadline_seconds` included, because Python's clock starts
  before the first lifecycle lock but bounds neither that wait nor a
  later attempt's, it doesn't read that setting, and each locked
  attempt's lock waits attempt before they check while readiness
  keeps a zero-length probe, so free locks and an idle pane can type
  a send past the deadline too. A probe refusal isn't pending by
  promise: the set-aside reading asks first, and a permanent block
  can file ordinary work at its settled-pass bound, where busyness
  stays pending. The standing sentences fold in the count parse — a
  clean copy expiry reaches ends expired there, its count unparsed,
  while typing evidence or a drain that doesn't run expiry leaves
  the same deadline to a count parse that quarantines a count that
  isn't a count — and the damaged ones fold in the torn duplicate,
  since a lone standing prompt quarantines raw where a damaged copy
  in a judged set errors with nothing moved, and an unreadable
  tombstone says nothing only where a readable count and no cancelled
  copy let the reading speak. The dead `_set_aside_retired` and the
  internal comments that kept the old absolutes go with them, and the
  0.51.7 and 0.51.8 entries are corrected below. (Several claims
  weren't whole here either, and 0.51.10 answers them. The sweep's
  reader was fixed but its notice wasn't, so an envelope whose
  `from` isn't an object and a stamp in the first hours of year 1
  still raised after the archive published, and a directory at a
  destination took the whole sweep down; the carry's prompt reader
  and its order still read plain, so a FIFO blocked the carry under
  the delivery lock where a symlink and a document with no text came
  over; a bad-UTF-8 sidecar the raw copy made reachable crashed the
  status counter; and the damaged-duplicate sentences here and in
  0.51.8 were Python's answer rather than both editions', since
  Rust's pane turn loads the pending copy first.)

## [0.51.8] - 2026-12-24

### Fixed

- **Breaking**, and the bullets below are what breaks. A tombstone
  Python meets at a prompt's turn or on the readiness reload keeps the
  operator's own reason, where the drain used to hardcode "already
  retired" at those two sites, and a count that isn't a count beside
  one quarantines the raw bytes. A queue document Python's reader used
  to accept but no write could carry back — a lone surrogate, or a
  deadline nested past the reader's bound — quarantines raw rather
  than crashing the drain out of expiry or its atomic write, and a
  tombstone that won't read settles its prompt with no detail instead
  of stranding it in flight. A deadline that passes while typing ends
  expired on the not-staged return rather than filing at the
  permanent-block bound. No crate code moved, so the internal
  `agent-queue` crate stays at its unlanded 0.2.0 and agent-teams needs
  no new patch.

- The drain asks the set-aside reading where the claim judgement left
  it (owner 358 review). A tombstone alone makes that judgement answer
  retired, and both Python sites then set the prompt aside in hardcoded
  words, so the reading that keeps the operator's reason went unasked
  exactly where the review looked first. Rust lets the judgement fall
  through, and Python does now too: at the turn the retirement reaches
  the count parse and then the one reading, and on the reload the drain
  remembers it, asks the reading after the count and before the
  delivery-order gate, and lets a deadline alone meet the gate first.
  That order keeps the count's precedence, since a count that isn't a
  count quarantines the raw bytes with the tombstone standing beside
  the filing it couldn't settle, while a cancelled copy still
  outranks the tombstone and a retirement still wins over a malformed
  order. An occupied claim lock in Python likewise settles a retirement
  in the tombstone's words. The not-staged return had the smaller
  sibling: it counted a permanent blocked pass first and filed at the
  bound, so it asks the reading before that count now, and again after
  reading the settled screen, as Rust asks twice. A committed Python
  test drives both sites plain, spent and expired, the malformed
  retirement beside its deadline-alone control, the invalid count, the
  cancelled copy, the claim lock and the not-staged bound with its
  filing control, and the cross differential gains a tombstone landing
  while the work ahead of it types.

- A damaged deadline gets a torn file's answer (owner 358 review).
  Selection used to refuse any `not_after` key, which at least answered
  a standing surrogate or a 10,000-deep deadline; judging them moved
  the refusal somewhere worse, because Python's JSON reader accepts a
  lone surrogate where serde refuses the document, so the cancel
  reason raised out of expiry and deep nesting raised in the atomic
  write. The queue reader's shape bound refuses both now, in a string
  or a key, and the generic queue takes that bound without taking a
  byte bound — a `queued_at` that overflows a float still types as
  untimed, since only the bounded readers refuse a non-finite number.
  Every caller already handled the error, so each shape takes the
  answer its site gives a torn document: a standing prompt quarantines
  its raw bytes intact with later work going on, an unreadable
  tombstone says nothing, selection and the supersede scan skip the
  file, and the revive carry's document reader and carried order treat
  it as torn. The reason bound also replaces a surrogate built in
  memory rather than raising. The cross cases compare the outcome and
  the raw bytes, since the sidecar's words are each reader's own.

- Three sentences take the scope both editions actually have, and the
  code keeps Rust's order. The guide no longer says a racing document
  gets the answer the standing one would have got, because expiry and
  the turn ask the reading before the gate while the reload runs the
  gate before a deadline alone: a spent, expired document with a
  malformed order expires standing and files malformed when the edit
  lands during the wait, and one the gate holds expires standing and
  stays pending on the reload. A deadline that lands during a wait
  doesn't always end expired either, since a readiness refusal judges
  the stale pre-wait document and its write-back can land over the hand
  edit, while an occupied claim lock returns a deadline alone to its
  pending lane in both editions. Python's selection doesn't refuse
  "only" a future hand edit, because `inbox.v2/`, a waiting tombstone
  and an `inbox/` `raw_slash` still refuse the queue, and future means
  a whole number of unsigned milliseconds within 64 bits, so a future
  float is invalid. The same care reaches the neighbouring claims: the
  claim judgement comes first, so a processed record settles its copy,
  a decisive filing holds one pending and a torn duplicate errors with
  nothing moved, expiry only answers where that drain runs it, and a
  readable invalid deadline is what expires as invalid.

- The handoff limits and Python's own help say the rest plainly. Normalizing
  the journal first doesn't rescue a registry an older build already
  wedged, with the revive standing beside the `exited` original; that
  shape still refuses in the old circle, so the current-token marker
  isn't the one limit left. A same-operation copy wins only when it's
  already in `handoff` at the destination, while one there in any other
  phase is written over, and the different-journal error describes the
  escape without naming the journal's path. Python's `--deadline` help
  no longer promises that an untyped prompt stays pending, since this
  edition doesn't stop at its loop head and an idle pane's zero-length
  readiness probe can still succeed past the deadline where Rust stops.
  The queue crate's README states the drainer's obligation without
  naming an edition, which is what its standalone check wanted, with
  the gate order and the other selection refusals in the same paragraph.
  The 0.51.7 entry is corrected below where its sentences weren't true
  of that commit. (Several claims weren't whole here either, and
  0.51.9 answers them. The reader's bound didn't reach the revive
  carry's tombstone and sidecar parses or the archived sweep, so a
  torn or deeply nested file still crashed both, and the carried
  order only gained a `RecursionError` catch, which left a damaged
  file its timed place. A damaged document didn't simply quarantine
  raw, either: a damaged duplicate errors with nothing moved, an
  unreadable tombstone doesn't always settle its prompt with no
  detail, and "no write could carry back" wasn't true of nesting
  just past this reader's bound or an overflowing float. The guide
  kept a hard-deadline paragraph eighteen lines from its scoped
  sentence, the new help promised a probe refusal pending where a
  permanent block can file it, the standing sentences didn't fold in
  the count parse, and "as Rust asks twice" was true of the
  not-staged count rather than its placement.)

## [0.51.7] - 2026-12-24

### Fixed

- **Breaking**, and the bullets below are what breaks. A switch or
  replace rerun puts its journal into `handoff` at the record's token
  before it revives the lane, so a crash inside that revive no longer
  wedges a lane whose only journal still stood in `exited` under the
  original token — the window 0.51.6's ownership proof didn't reach,
  where no verb could finish either journal at `ready` — and a
  different journal already standing where the handoff belongs now
  refuses by name instead of being landed over. Python reads a
  passed or invalid `not_after` in `inbox/` as Rust does, standing
  at its turn or landing during a wait, so the prompt goes aside
  expired instead of filing a spent one possibly submitted, typing
  a clear one, or refusing the queue before selection; only a
  future hand edit there still refuses whole, since writers put a
  real deadline in `inbox.v2/`.
  The internal `agent-queue` crate stays at its unlanded 0.2.0,
  because no crate code or constraint moved, so agent-teams needs no
  new patch either.

- The handoff journal takes its handoff form first (owner 358
  review). 0.51.6 proved a handoff revive by the journal standing in
  `handoff` at the revive's old token, but a crash between the
  original revive and the journal move — the designed "landed in
  another pane" error returns before that move too — leaves the only
  copy in `exited` under the original token, and nothing moved it
  before a dead lane's rerun revived the lane. A crash inside that
  revive then erased both facts at once: the standing revive stopped
  the journal reading as a handoff, and neither the phase nor the
  path satisfied the ownership proof. The rerun now
  normalizes the journal before anything revives the lane, which
  carries the ownership and the departure decision together, since
  the document keeps naming the generation the operation started
  under, its departure account included: a severing rerun still
  takes the handoff branch and prepares nobody, and an unproven
  `launching` candidate still needs the explicit
  `--abandon-candidate`. A journal already in handoff form isn't
  rewritten, the copy lands before the old unlink so a crash between
  them leaves a duplicate the rerun reads past, and the same helper
  serves the move after a revive mints a new token, where a journal
  already at that token now takes the `handoff` phase the old path
  comparison skipped. A copy of this same operation already standing
  at the destination wins, because a concurrent rerun may have
  patched facts into it; anything else there is another journal, and
  the move refuses rather than landing over it, with this operation's
  journal left where it stood. One limit stays: a departure marker
  for the current token beside a crashed handoff revive still
  refuses at the claim's pin, with its escape named, even though the
  handoff would clear that token later. The committed matrix gains
  the pre-move shape for a replace and a switch at `launching`,
  `launched` and `ready`, a duplicate and a nested handoff, the
  no-crash controls, a planted departure marker on disk beside
  another lane's, and the strangers, the journal in the way included.

- Python's set-aside reading learns the deadline (owner 358 review).
  Rust's attempt bound asks `set_aside_reason`, which covers a passed
  or invalid `not_after` beside the retirement, while Python asked
  `_retired` alone, so the two editions didn't give the same answer
  in the same words the way 0.51.6 claimed. `_set_aside_reason` is
  the queue crate's reading in its order and its words: a cancelled
  copy outranks a tombstone, which keeps its own reason where it can
  be read, and both outrank the deadline; a null or future deadline
  is no deadline, equality has passed, and anything that isn't whole
  unsigned milliseconds expires as invalid, because typing on a
  guessed reading of a damaged bound is the one answer its writer
  didn't allow. The drain asks it wherever it judges a prompt it
  selected itself — the item's turn, the attempt bound spent or clear, a
  readiness refusal, the last look before typing, and the returns
  from typing that didn't stage or misrouted — so a deadline that
  lands during a wait, or passes during one, ends `expired` in
  `cancelled/` with Rust's detail, bounded at 2,400 bytes, under the
  identifier the file name carries. Work behind it goes on, a barrier
  set aside this way holds nothing where one filed at the bound goes
  on holding, and under a caller's smaller budget the deadline still
  wins rather than stopping the drain pending. Selection follows
  the same reading: a passed or invalid `not_after` in `inbox/` no
  longer refuses the queue, so a standing spent, clear, invalid or
  typed document gets the answer Rust gives it — a clean copy in the
  expiry pass, which now asks the same reading instead of spelling a
  passed deadline a second way, and a typed one at its turn before
  the gate — while `inbox.v2/` and a future hand edit in `inbox/`
  still refuse whole. The cross differential covers the spent, clear
  and invalid races, those standing shapes, and the future split,
  rather than typing the expired prompt in its control.

- One guide sentence takes its real scope, and no code changed for
  it. `drain --deadline` isn't
  quite "starts no prompt after that many seconds" in Python, where
  an idle pane's zero-length readiness probe still succeeds, so a
  drain whose deadline has already passed can type there; Rust stops
  at its loop head. The guide, matrix, queue docs and Rust CLI help
  carry all of it — the quickstart, skills and Python help already
  stated the handoff and the bound at a scope that's true now — and
  the 0.51.6 entry is corrected below where its sentences weren't
  true of that commit. (Several claims weren't whole here, and 0.51.8
  answers them. The drain didn't ask the reading at the turn or the
  reload where a tombstone alone made the claim judgement answer
  retired, so it hardcoded "already retired" and never quarantined an
  invalid count there; a standing lone surrogate or deeply nested
  deadline crashed the drain rather than expiring as invalid, and the
  not-staged return filed at the permanent-block bound before asking.
  The gate's order also made the wider sentences false in both
  editions, since a spent, expired document expires standing yet can
  file malformed or stay held on the reload, a readiness refusal judges
  the stale document and can write it back over a hand edit, and an
  occupied claim lock returns a deadline alone pending. Python didn't
  refuse only a future hand edit either — a waiting tombstone and an
  `inbox/` `raw_slash` refuse too, and a future float is invalid — its
  `--deadline` help still promised an untyped prompt pending, and the
  queue README named an edition its standalone check refuses. The
  handoff claims were prospective in a way "one limit stays" hid: an
  already-wedged registry still refuses in the old circle, a
  same-operation copy wins only in `handoff`, and "refuses by name"
  names no journal path. The sentence above it wasn't true either,
  as 0.51.9 records: the guide, matrix, queue docs and Rust CLI help
  didn't carry all of it, since the queue README can't carry the
  handoff or `--deadline` and Rust's only help change here carried
  the handoff alone, whatever the quickstart, skills and Python help
  already stated.)

## [0.51.6] - 2026-12-24

### Fixed

- **Breaking**, and the bullets below are what breaks. A switch or
  replace rerun finishes the revive its own handoff started where a
  crash interrupted it, where the claim and a bare revive used to send
  an operator back and forth with no verb that could finish either
  journal. Python expiry keeps a clear copy carrying any typing
  evidence pending, where it could cancel one as never typed. A copy
  arriving during the readiness wait meets the attempt bound on the
  merged document in both editions, where Rust typed a spent prompt
  and Python could leave one pending under a result reading delivered.
  Python's blocked reason also gains the first duplicate hold among the
  prompts its drain selected, even where that drain stopped before the
  held prompt's turn. The internal `agent-queue` crate stays at its
  unlanded 0.2.0, because no crate code or constraint moved here, so
  agent-teams needs no new patch either.

- The handoff owns the revive it started (owner 358 review). The rerun
  had learnt to revive a lane that died after its handoff journal was
  kept, but the claim's revive ownership didn't follow it: it still
  asked the journal's document to name the revive's old token, which
  only the original relaunch does, since a handoff journal names the
  original generation while it stands under the live one. Every crash
  shape wedged the same way, crash copy in `exited` or not. Ownership
  got wider by one proved shape rather than looser. The original
  relaunch still needs the marker its saved target carries, so a bare
  revive before any target save stays a stranger's, while the handoff
  journal standing in `handoff` at the revive's old token proves the
  later revive this operation's, because only a saved target and a
  minted token put it there. The marker can't join that second proof,
  since success clears it before unlinking the journal and a crash in
  that window leaves none, and a handoff standing anywhere else proves
  nothing about that revive. Two shapes behind the fence came with it.
  A severing handoff prepares nobody in any shape now, because its
  departure settled when the new token minted and preparing one on the
  crashed rerun would move reports the run that didn't crash never
  moved. Copy agreement also leaves the departure account out of
  identity beside the phase and `brief_owed`, since a re-prepared
  departure patches its nonce into the current journal alone and a
  crash copy can't follow that patch. The revive's own rules still
  decide the candidate, so a crash at `launching` reaches the
  unproven-candidate answer and needs the explicit
  `--abandon-candidate` before the rerun starts afresh, instead of the
  stranger refusal that hid it.

- Expiry reads the one typing-evidence list in Python (owner 358
  review). Python judged the duplicate set correctly, then asked
  whether the clear copy was ever typed with a four-field test that
  missed `possibly_submitted`, `typing_began` and most of the paste and
  key stamps Rust reads. An aged pending copy beside a safe archive
  therefore ended "never typed" on the archive's word alone, and that
  cancelled detail is exactly what tells a sender a fresh send is
  safe. `_ever_typed` is `_typing_may_have_reached` now, flag included,
  so any typing evidence bars the pane expiry, the item's own
  `not_after` and a lone prompt included, while a clean clear copy
  still expires.

- The attempt bound follows the reload (owner 358 review). Rust checked
  the count before it dropped the lock and never again, so an
  `inbox.v2/` copy merging a spent count in during readiness typed a
  prompt whose earlier attempts may already have typed it. Python
  rechecked, but it broke with the item pending and the outcome still
  reading delivered. Both editions now share one judgement between the
  turn and the reloaded document, in the same words. At the queue's own
  bound the merged prompt files possibly submitted, safe archive and
  all, ordinary work behind it going on where a filed barrier keeps
  holding; under a caller's smaller budget it stays pending at its
  canonical copy and that drain stops saying so. A retirement or a
  passed `not_after` still wins over the bound, a spent prompt never
  starts a batch, and a count that isn't a count quarantines the raw
  bytes rather than leaving the prompt pending in silence.

- Python names a duplicate hold it never reached (owner 358 review).
  Rust rescanned the selected paths when a limit, a deadline or a
  refusing pane stopped it early, where Python named only a hold its
  loop visited, so an ordinary blocked pane hid the filing behind the
  first prompt from a watcher reading the blocked reason. The closing
  rescan now asks the selected paths in delivery order and only reads:
  a torn set, a processed record and a retirement ahead of the hold
  neither hide it nor move a byte, the stopping reason keeps its place,
  and the hold stands ahead of the delivery gate, as Rust orders the
  clauses. Work the drain wasn't asked to take stays out of its answer,
  a start's `stop_after` included, since the teaching behind a brief
  wasn't that drain's to report. The cross differential compares the
  whole blocked reason and the aged typed copy in both editions.

- The guide stops claiming two things the code doesn't do, and no code
  changed for either. A lone misnamed pending item isn't a judged set,
  so both editions keep its established drain path and type it under
  its document's own id, where a resend and a receipt reading the
  copies for a named id error on the mismatch; the refusal the guide
  promised needs another copy or a tombstone beside it. There's no
  multiple-phase limit in either edition's resend or receipt, either,
  and that scope is now stated, because the queue crate's single-phase
  `message_artifact` lookup, with `message_state` and `settled_message`
  over it, still errors with no paths on several ordinary phases and
  agent-teams still asks it. The same honesty reaches the neighbouring
  sentences: a standing internal copy's `send_kind` isn't checked and
  stays as it stands, and recovery by itself still leaves a processed
  barrier with no claim for the drain scans to settle. The guide,
  matrix, quickstart, skills, queue docs and CLI help in both editions
  carry all of it, with the 0.51.5 entry corrected below where its
  sentences weren't true of that commit. (Two of the four weren't
  whole here, and 0.51.7 closes them. The handoff proof reached only
  a journal the move had already put in `handoff`, so a crash between
  the original revive and that move, then another inside the rerun's
  revive, wedged the lane with no verb at `ready`; and Python's bound
  asked about a retirement alone, so a `not_after` landing during the
  wait filed a spent prompt possibly submitted and typed a clear one,
  and a queue holding one at selection refused whole.)

## [0.51.5] - 2026-12-24

### Fixed

- **Breaking**, and the bullets below are what breaks. A drain no
  longer types a pending copy beside a processed record, a claim in
  flight or a decisive filing: it settles the first shape and holds
  just that item in the other two, with the result naming the hold
  instead of claiming the queue delivered around it, where both pane
  editions and the wrapper could type work that's already typed and
  a two-inbox prompt could error after delivery. A same-id resend and
  a receipt answer copies in one order in both editions, so Rust's
  multiple-phase refusal and Python's first-phase answer are both
  gone, a requeue on proven non-arrival heals a held pending copy
  instead of refusing another phase, and expiry won't relabel an aged
  duplicate expired. Recovery judges a claim's copies before it
  rewrites anything, refuses an unreadable claim beside other copies,
  and settles a claim a processed record answers rather than
  quarantining it. A copy naming a different id than its file, copies
  disagreeing on the identifier or on a `send_kind` both carry, and a
  merged ordering item carrying a deadline, a supersede key or
  raw-slash provenance all refuse by name now, while the latest
  operator release wins with its own reason. The internal
  `agent-queue` crate stays at 0.2.0, because that minor is still
  unlanded in this same stack and already carries the breaking API;
  the claim judgement grows it further without earning another bump,
  and agent-teams needs no new patch for a constraint that didn't move.

- The claim judges every copy before typing (owner 358 review). The
  shape wasn't hand-made, whatever the old comments said: returning a
  clean claim beside any filing, or an older requeue, left a pending
  copy the proof scan never saw and the gate let through beside its
  own failed copy, so the drain typed a teaching again and then typed
  the work behind it. A pane drain now merges the whole set for
  identity at the item's turn, before set-asides, the gate, pacing or
  the attempt bound, and again on the reloaded item after readiness;
  the wrapper judges duplicates in its scan and again under the lock,
  batches included, and a batch candidate with any other copy or a
  tombstone ends the batch. A processed record with no claim in flight
  settles the set and counts delivered, a tombstone or a cancelled
  copy retires it so the Rust cancel stays the escape beside a filing,
  and a claim or a decisive filing holds just that item. Other work
  may pass an ordinary hold, while a pending barrier beside its own
  holding filing ranks as the filing, so the gate holds everything
  behind it. The result names the first duplicate hold still pending
  and dedupes its pending ids, since ordinary work passing a held
  prompt mustn't let the drain read delivered. Decisive means any copy
  in `failed/`, any barrier filing released or not, or an ordinary
  dated archive that's unsafe — an attempt-bound error, a proven or
  unproven verdict, or typing that may have reached the prompt without
  a proven non-arrival. A safe ordinary archive alone doesn't bar a
  fresh pending copy, which types without importing filing stamps
  while delivery consolidates the archive away. Rust merges two
  pending lanes into `inbox/` for an ordering item and `inbox.v2/`
  otherwise, refusing a merged order carrying `not_after`, a supersede
  key or raw-slash provenance; Python still won't drain `inbox.v2/`,
  a copy landing there before the claim included. Expiry judges each
  identifier once, so only a clear canonical copy faces the bound, and
  a failed barrier a processed record answers settles at the start of
  a pane drain and in the wrapper scan, released or not and target or
  none, because a headless queue runs no proof scan.

- A resend reads copies, with no multiple-phase limit in either
  edition (owner 358 review). Rust's named limit understated itself,
  since its lookup errored on any two ordinary phases with no paths or
  remedy, while Python took whichever phase sorted first and could let
  a pending copy outrank its filing. Both now merge the whole set for
  identity and answer a claim in flight, a processed record, a
  decisive filing, a cancelled copy and only then pending, draining
  and `--queue-only` alike, although queue-only still drains and
  rechecks nothing. Ordinary dated archives alone stay acknowledged
  whatever their stamps say, because `failed ack` is tidying and a
  fresh send under that id is the established flow; a pending copy
  beside an unsafe archive answers failed, and one beside a safe
  archive answers pending. Proof moves the whole set, and proven
  non-arrival heals a held pending copy into the one prompt the
  requeue writes, rather than leaving a pending copy the drain holds
  and a filing no resend can move. A claim, a processed record or a
  cancelled copy still refuses that requeue by name, paths included.
  A receipt uses the same order with one difference: archives alone
  still answer failed and acknowledged, a pending answer merges only
  the pending copies, and a failed answer merges its filings first.
  Agentctl's own internal work counts any filing, a safe archive
  included, since an acknowledged teaching isn't absent. The queue
  crate's single-phase lookup keeps its contract and still errors on
  several ordinary phases, so callers answering duplicates read the
  copies themselves; that's why agent-teams, whose queue work only
  enqueues, cancels and asks that lookup, sees no behaviour change here.

- Recovery judges before it rewrites (owner 358 review). Both
  editions stripped the claim's tracking stamps and only then merged,
  so "nothing moved" wasn't the whole story: an operator who removed
  the wrong filing, as the error instructs, got a quarantine where the
  claim could have gone back as stranded. A readable claim's whole set
  now judges on its original bytes first, a torn or disagreeing set
  refuses with the in-flight bytes identical, and an unreadable claim
  beside other copies refuses by name while a lone torn claim keeps
  its raw quarantine. A processed copy settles the claim against
  itself before any cancel, return or quarantine, and that prompt
  counts as neither recovered nor quarantined. A never-typed or
  stranded Rust claim, and a wrapper input the transcript proves
  unread, stay for recovery beside a decisive filing, a processed
  record or a cancelled copy, since their own stamps don't answer what
  the other copy may have typed; a safe archive doesn't bar the
  return, and the wrapper judges the set before rewriting a received
  input too. Python has no return of its own, so its recovery settles
  a processed claim and otherwise files the judged set as it did.

- Identity covers the copies a merge used to trust (owner 358
  review). The reader refuses a document whose `id` names a different
  prompt than its file, in the copies and filings-only readings alike,
  while a missing `id` stays allowed and the file name wins. The
  merge adds the identifier and `send_kind` to identity: two different
  kinds refuse as raw values, unknown strings included, since
  different producers aren't provably one prompt and decoding both to
  unknown would hide that, while an absent or `null` kind loses to one
  a copy carries. `typed_as` and the sender stay out, because a batch
  legitimately changes what one typing carried and a sender stamp is
  provenance beside the prompt. Two releases keep the latest finite
  time with its own reason, a tie keeping the first copy so the
  editions can't pick different words. Teaching that queues as its
  own item remains the non-work `orientation` kind, and the auto-fresh
  notice behind its barrier remains `brief`, since it tells the lane
  to continue its previous task; a brief copy beside an orientation
  copy therefore refuses rather than merging into whichever came
  first. The queue crate's new public claim judgement
  (`judge_pending_claim`, `PendingClaim`, `failed_filings_decisive`,
  the recovery and processed-barrier helpers beside them) rides the
  unlanded 0.2.0 above. The guide also stops saying either edition can
  finish a switch, stops promising a handoff note on every restore or
  shutdown row, and names Python's pending-pair fence for what it is:
  it runs before the switch wording, so it gives no exact rerun,
  inspected escape or note. The matrix, quickstart, skills, queue docs
  and CLI help in both editions say the same, with the 0.51.4 entry
  corrected where its settlement sentences weren't true of that commit.
  (Four claims here weren't whole, and 0.51.6 closes them: a handoff
  revive that crashed wedged between the claim and a bare revive,
  Python expiry still relabelled a clear copy carrying most typing
  evidence as never typed, a copy arriving during readiness bypassed
  Rust's attempt bound while Python could read delivered over a spent
  prompt, and Python didn't name a duplicate hold its drain never
  reached. Two more sentences read stronger than the code and still do,
  now stated at their real scope: a lone misnamed pending item types
  under its document's own id, and the crate's single-phase
  `message_artifact` lookup keeps its multiple-phase error outside the
  resend and the receipt.)

## [0.51.4] - 2026-12-24

### Fixed

- **Breaking**, and the bullets below are what breaks. Abandoning a
  candidate on a bare revive's own judgement beside a standing switch
  or replace journal now refuses before anything mutates, in the dry
  plan, restore's row and the real run alike, where a bare revive
  could end that operation's attempt and close a pane it had opened
  before the relaunch met the fence. An explicit `--abandon-candidate`
  still works there, for any abandonable candidate, because it's the
  only way past an unproven one and abandoning launches nothing: the
  attempt is kept as evidence, the minting round after it fences the
  journal again, and
  the error names both halves. The opt-in recovery ladder's restart
  and a promote needed no new fence, because 0.50.0's strict
  pinned-record fence already refused both before either could end or
  rewrite anything. Duplicate queue copies that disagree on the prompt
  itself, or an unreadable duplicate beside a readable one, now refuse
  by name with nothing moved, where recovery, a resend, proof, a
  requeue, a delivery
  settlement or a failed receipt could move, outrun or quietly skip one
  copy; a requeue beside a copy in another phase refuses too (0.51.5
  heals a pending copy on proven non-arrival instead, and it also
  closes the claim this commit hadn't judged, makes a resend read
  copies in both editions, and judges recovery before any rewrite,
  since "nothing moved" here still allowed a rewritten claim), a
  failed settlement reaches the drain instead of being swallowed, and withdrawal
  takes every pending copy rather than one lane. A cancel reason keeps at
  most 2,400 bytes and truncates with a marker, where an operator's note
  travelled onto a filing uncapped. Receipt deadlines and advice change
  where they invented an ending: ordinary work a barrier held before the
  held stamp existed carries no pane bound pending or in flight, a journal
  hold says the same, a failed receipt answers from every filing copy
  merged, and an attempt-bound filing no longer invites a requeue. The
  internal `agent-queue` crate goes to 0.2.0 for the breaking Rust API
  below. The 0.51.1 through 0.51.3 entries now say only what those
  commits carried, with this one's fixes named where they touch them.

- A duplicate switch or replace journal closes whole, and candidate
  abandonment meets the fence without losing its one deliberate escape
  (owner 358 review). Moving a journal still writes the handoff copy
  first, since the other order could lose it whole, but a copy now has
  to prove itself rather than merely name the lane. It needs a
  `harness_switch` object and agreement with the owned journal on the
  whole document but for the phase and a replace's `brief_owed`, which
  is exactly what the move and a later handoff change, and the owned
  journal has to stand in the same strict set, so ordinary restarts
  never qualify. The claim, the revive the rerun drives, its debt
  amendment and the handoff rename all own that copy beside the current
  journal, because exempting the claim alone would've left the rerun
  refused by its own revive's minting round or its debt amendment,
  while a second operation for the lane still refuses as a stranger.
  Success removes only copies of the operation it finished — the
  duplicates first, then the marker, then its own journal — so a second
  operation that appeared during the handoff keeps its journal.
  Removing only the exact-token copy left an `exited` leftover a switch
  rerun couldn't even reach, while a replace rerun would exit the live,
  already-taught lane again. A copy that won't go stops the sweep with
  the reachable handoff and the marker still standing, and the note now
  says its journals couldn't all be removed. The strict fences 0.50.0
  brought already refused the recovery ladder's restart and a promote
  before either could end or rewrite anything, so neither needed a new
  fence here. Candidate abandonment did. The candidate is judged whole
  before anything mutates, its failed pane included, and the stranger
  fence runs after that judgement when no flag was given, so abandoning
  a dead, not-ours or failed-in-its-own-pane candidate on the revive's
  own judgement refuses in its own words in the dry plan, restore's row
  and the real run alike, while finishing a pending revive beside a
  stranger still refuses as a bare revive. An explicit
  `--abandon-candidate` keeps its exception for any abandonable shape,
  not just the unproven one, because it's the only way past an unproven
  candidate, the owning routes pass no such flag, and abandoning
  launches nothing. The attempt is marked failed and kept as evidence,
  and the minting round after it fences the journal again. Its dry plan
  blocks while saying what the flag does, and the real error says the
  candidate went, the attempt was kept, and the relaunch then refused
  with the rerun named, which needed the round loop to carry the
  abandonment evidence into a later refusal. A pending revive beside a
  restart journal still isn't an exception, because only the operation
  that owns exactly that journal may finish the revive under it, and
  that switch or replace rerun still abandons its own dead candidate
  under its own journal. Python needed nothing else here, since it has
  no ladder, no switch or replace to close a duplicate with, and no
  abandonment at all, while its promote already refuses a pinned record.

- Duplicate filings settle as one prompt (owner 358 review). Both queue
  layers read every copy of an identifier, dated archives included, and
  merge them into the record that can only get more careful: typing
  stamps and possibly-submitted flags join, attempt counts take their
  maximum, an operator's release stands (the first copy's here;
  0.51.5 keeps the latest with its reason, and adds the identifier
  and `send_kind` to identity), and the reach verdict keeps the
  answer that bars the most, so a claim's paste stamp outranks a filing's
  proven non-arrival. Copies that disagree on the text, the original
  text, the delivery order or raw-slash provenance aren't one prompt, so
  they refuse by name rather than lose a copy, and the error names the
  field and every path. Recovery consolidates an ambiguous, untracked,
  ordinary or stranded claim with `failed/` and every archive, including
  a cancelled barrier whose tombstone and release stay, and a Rust or
  wrapper claim returning to a pending lane merges with the copy already
  there, stranded stamps included.
  A confirmed delivery removes the filing, pending duplicate and
  cancelled copy beside it in pane drains and the headless wrapper alike,
  while an in-flight copy other than the one settling refuses, because a
  drain may be typing it. The drain's proof scan skips that live claim
  instead and waits for its drain. The delivery consolidation stamps the
  work a settled barrier held before it removes the tombstone or cancelled
  copy that proved the hold, with a tombstone recording no usable time
  counting as now; only then does the state check consume a tombstone
  that's spent, so a copy that arrived meanwhile keeps the tombstone it
  still needs and live, failed-barrier and unknown tombstones stay.

- A resend can't leave a copy behind to keep holding the queue (owner 358
  review). A same-id resend rechecks the merged filing, so an archive's
  stamps decide beside a blocked `failed/` copy, and proof and requeue
  then move the whole set. A processed record beside a holding archive
  needs no transcript look: the scan, a delivered resend and agentctl's
  own internal work all settle the stale copies. That didn't keep a
  pending duplicate from typing the prompt again, though, whatever
  this entry first said: the scan saw filings rather than claims, a
  clean claim beside a filing returned to pending, and Rust's resend
  refused any two ordinary phases while Python's took the first.
  0.51.5 judges the claim, the resend and recovery whole. The proof scan judges
  every copy before it rewrites anything, where the old scan rewrote an
  archive as queued, dropped its possibly-submitted flag and swallowed
  the transition's failure, so no later scan would even try it. A lone
  torn filing stays forensic material, and a lone delivery still moves
  without a reread, because a drain may have written a stamp JSON can't
  read back. Withdrawal judges and removes every pending copy, after
  stamping the work a barrier held, since withdrawing it leaves no
  artifact behind.

- Receipts ask the settled-barrier question expiry asks (owner 358
  review). One shared helper in each edition decides whether a barrier
  held ordinary work, by its `delivery_order_held_at` stamp or by a
  settled barrier's artifact for work queued before the stamp existed,
  and pending, in-flight and journal-held receipts all use it. Work a
  no-stamp build released therefore carries no pane bound, apart from its
  own valid `not_after`, and claiming it doesn't bring one back. Python's
  settled scan reads a tombstone as a tombstone at last, since the item
  loader refused every one for carrying no text, and an overflowing stamp
  can't crash a Python drain. An attempt-bound filing's resend advice now
  says transcript proof can reclassify it delivered and nothing can
  requeue it; beside a journal that sentence waits for the rerun, as the
  ordinary sentences do. The watcher's residual stays: it doesn't run the
  gate or the settled scan, so held work no pass has stamped yet — the
  pre-stamp settled case included — can still read as ordinary in a sender
  notice and be promised the bound, while the receipt each line names now
  tells the truth and expiry never applies the bound to any of it. A
  barrier an older build withdrew or deleted leaves no artifact at all,
  so unstamped work behind that gap still expires.

- Cancel reasons keep at most 2,400 bytes, cut on a character boundary
  with a truncation marker, on the tombstone, the release stamp and the
  set-aside detail alike. The bound sits above every reason a caller can
  validly build, so it only ever cuts an operator's unbounded note: chat
  retire, the longest, validates its author at 200 bytes and its reason at
  2,000, and its tombstone adds the prefix for at most 2,238 bytes, which
  survives whole. Truncating rather than refusing is deliberate, because
  stopping the prompt is the point. The `agent-queue` crate goes from
  0.1.0 to 0.2.0, the pre-1.0 minor a breaking change earns: `QueueItem`
  grew four public delivery-order fields across this stack, which breaks
  an exhaustive struct literal, `SendKind` grew the non-work `orientation`
  kind, cancel, recovery and withdrawal change behaviour, and the
  duplicate-settlement and settled-barrier machinery is new public API.
  It's an internal library with no changelog of its own, so its
  user-visible effects live here and in agent-teams 0.6.3, which only
  moves its constraint. A malformed journal isn't a gap in that fence,
  either: the strict readers refuse the whole set in both editions,
  because nobody can say which record an unreadable document pins, while
  the sweep won't delete what it can't parse or prove is a copy of the
  operation it finished. The guide, matrix, quickstart, skills, queue
  docs and CLI help say all of it, including the sparse `--to-children`
  error the send help used to deny and the in-flight item several
  inspection summaries left out.

## [0.51.3] - 2026-12-24

### Fixed

- **Breaking**, and the bullets below are what breaks. A receipt for a
  name whose directory isn't live while a rename or revive journal
  stands is an error naming the journal and its rerun (exit 75, with
  an error document rather than a receipt under `--json`), where it
  used to answer with a JSON document from an archived copy that
  couldn't speak for the queue the rerun is about to carry forward.
  The Rust cancel works beside an incomplete revive or rename
  journal wherever a readable live record stands, where it used to
  refuse the load outright, though a busy lifecycle lock defers it
  and the archive-to-publication window refuses it by name. Python
  queues and drains beside a spent tombstone it used to refuse for
  good, and agentctl's own internal work queues there beside a
  waiting one too, with the drain still refusing afterwards.
  Receipt and watcher documents change their wording and their
  deadlines where they invented an ending: a journal and a delivery
  order stand together in the reason, the gate's escape is the
  queue's own (pane, journal, headless or archived), work a barrier
  has held keeps no deadline in flight any more than pending, and
  the watcher's sender notices stop promising the pending bound for
  ordering items and stamped work. The 0.51.2 entry below now says
  only what that commit carried, with this one's fixes named where
  they touch it.

- A revive beside a cancelled prompt no longer wedges the new queue
  (owner 358 review). The carry set that prompt aside in the new
  generation and then copied its tombstone over anyway, leaving
  nothing a drain could clear it with, so Python refused every send
  and every drain into that queue, the revive's own drain included.
  Both editions now judge a tombstone in four states: live, while a
  pending or in-flight copy stands; failed-barrier, while a readable
  barrier filing stands in `failed/` or a dated archive, released
  stamp notwithstanding, since only a Rust drain or wrapper scan
  settles that release; spent, when only processed, cancelled or ordinary failed
  copies stand; and unknown, when no directory holds the identifier
  yet, so a later arrival still gets set aside. The carry copies a
  tombstone only when the new queue still gives it work, or when
  neither queue has seen its identifier, and a sweep under the new
  queue's delivery lock closes the carry, so a spent orphan an older
  build left standing heals on the rerun; an unknown one survives,
  because nothing in the new queue can tell it from a tombstone for
  work that hasn't arrived. Python's lane refusal counts only the
  tombstones that aren't spent and stays read-only, so a spent one
  doesn't block a send, and the next drain that reaches the sweep
  removes it; Rust sweeps in the pane drain and the wrapper scan as
  well. Setting an item aside consumes the tombstone only once it's
  spent — expiry, a supersede and retirement in both editions, the
  archived sweep in Rust — which is what stops one copy's ending
  from taking a tombstone another copy still needs. Python still
  doesn't settle a failed-barrier tombstone, since nothing there
  writes a release stamp; a Rust drain or wrapper scan records the
  held work's exemption from the tombstone's own time, stamps every
  failed copy,
  and removes the tombstone once no live copy needs it.

- The Rust cancel is the escape the journals name, so it reads the
  record beside them (owner 358 review). Loading refused an
  incomplete revive or rename outright, which made a teaching filed
  failed in the queue a revive had just published uncancellable —
  exactly the state the rerun's error told the operator to cancel
  and rerun. A published revive, where the readable record already
  carries the journal's new token whatever the phase says, and a
  rename whose directory already stands under the new name take no
  lifecycle lock at all, so a running rerun can't defer them; only
  the delivery lock is still tried without waiting, as it always
  was. Every other state only tries the lifecycle and identity
  locks and re-reads the journals and the record under them, both
  journals together included, so a crashed revive before publication
  or a rename before its move cancels normally. A busy lock defers
  the cancel by name — an operation that's running, a higher-ranked
  waiter or a layout move alike — and the printed fix is to rerun
  the cancel once that command ends. Between archive and publication
  there's no readable live record to cancel in, so the verb refuses
  that state by name and recreates no agent directory, queue or
  tombstone; rerun the revive first. The journal sets parse whole,
  so an invalid journal anywhere in the registry refuses outright.
  A switch or replace journal alone never fenced the cancel and
  still doesn't, since the verb consults only `.revives` and
  `.renames`; those matter where a revive or a rename stands beside
  them. Python's half is narrower: agentctl's own internal items —
  a journal's teaching and brief, a paused restart's notice — queue
  without the lane refusal, waiting tombstone included, because
  refusing them left a revive journal standing on the escape its own
  error had named. A caller's send still refuses, and the drain
  refuses afterwards either way.

- A receipt names the journal and the order together, and its escape
  belongs to the queue it's reading (owner 358 review). The journal
  used to win outright, so work an operator still had to answer read
  as work a drain would deliver once the journal completed. The
  reason now puts the journal first with the gate beside it, escape
  included, and the resend ending follows what the order still
  needs: a drain delivers it under its order, types it when the
  order allows, needs an operator first, or files its own malformed
  order invalid rather than typing it, a numeric `not_after` still
  allowed to end it. The gate's escape renders by context. A live
  pane keeps its old wording byte for byte; beside a journal the
  cancel works, though a busy lock may defer it, and a same-id
  recheck waits for the rerun, since a resend still loads first and
  refuses; a headless queue keeps the cancel, which needs no live
  wrapper, drops the recheck it never had, and names the wrapper's
  next scan as what files a malformed head; and an archived copy
  offers no cancel, no recheck and no coming drain anywhere in the
  document, the held reason included. A pane filing under a journal
  defers its recheck until the journal completes, proven
  non-arrival included, while a settled headless copy keeps its
  plain transcript and cancel wording beside the journal reason,
  since it bypasses the queue reader. In-flight work stays in
  flight under a journal, because it's claimed and may have typed:
  a pane copy names the journal alone, since the reader sets no
  in-flight order reason, and a wrapper copy may keep its barrier
  reason while claiming less, because the wrapper never checks these
  journals. Work carrying the held stamp keeps a null deadline in
  flight as well as pending, where claiming it used to bring the
  pane bound back, and a valid `not_after` still shows as the one
  deadline it has. A name whose directory isn't live answers from
  an archive only when no rename or revive journal stands; a
  switch, replace or restart journal alone isn't consulted there.

- The watcher's sender notices stop promising an ending the pending
  bound won't deliver (owner 358 review). A stale or journal-held
  line for an ordering item, malformed order included, or for work
  carrying `delivery_order_held_at` now says the bound won't set it
  aside, though its own `not_after` may where it carries one, and
  names the receipt for anything holding it or needing an operator,
  since the notice itself doesn't run the gate. Ordinary work keeps
  its old endings word for word, and a notice holding both kinds
  judges them line by line rather than letting one ending speak for
  the batch. One limit stays, and the code says so where it lives:
  the watcher reads the documents alone, so held work no pass has
  stamped yet — a pass that couldn't drain, a contended delivery
  lock, an old item carried in mid-pass, or a barrier that settled
  under a build that wrote no stamp — still reads as ordinary work
  in the notice and can be promised the bound. The receipt is
  narrower, because it runs the gate: only the pre-stamp settled
  case reads ordinary there, and only until expiry rescues it from
  when the latest barrier settled. Expiry itself never applies the
  bound to any of these, so the notice can overpromise an ending
  without the prompt ever being lost. Python has no watcher, so this
  is the Rust edition's alone. (0.51.4 gives the receipt expiry's own
  settled-barrier question, so the pre-stamp settled case doesn't read
  ordinary there any more; the watcher's residual above stays exactly as
  stated, because a notice still doesn't run the gate or the settled
  scan.)

## [0.51.2] - 2026-12-24

### Fixed

- **Breaking**, and the bullets below are what breaks. The strict
  journal fences 0.50.0 brought already refused the real routes
  around a standing switch or replace journal — a plain restart, a
  bare revive, a fresh mark, a profile refresh, a turnover, and
  planning a new switch or replace — and what changes here is that
  no dry or live row walks past one either, so restore and
  `revive --all` block a live lane rather than skipping it, a dry
  restore won't promise a promote, and the refusals name the rerun
  that works with its inspected escape instead of a generic pin.
  Python refuses a `fresh_revive` mark it didn't journal, and
  refuses that journal by its Rust rerun too, so a lane it used to
  resume and then teach as fresh now needs the Rust revive. An
  attempt-bound filing never requeues in code, so a same-id resend
  that could requeue one on a latest-attempt look now leaves it
  failed, and a journal whose candidate asserted the old conversation
  isn't taught from the stopped record's mark. Markers holding
  U+FFF9–U+FFFB become unusable, with the registry's default whole
  where the key held them and a usage error where a watcher pinned
  them. Receipt documents change where they invented an ending:
  ordinary headless work and an in-flight barrier lose the pane
  pending bound, and an archived copy loses its deadline and every
  live cancel, recheck or typing promise beside it. Work a barrier
  has held also stops expiring when the barrier settles, so old
  carried work types where a cancel used to expire it, and a cancel
  beside a processed copy answers `set_aside` rather than `too_late`.
  The escapes are in the same commit, because the fence on its own
  would have turned silent loss into an identical wedge.

- The queue remembers what a barrier held, and a resend writes the
  filing it read (owner 358 review). Both editions found an
  acknowledged barrier in its dated archive and then wrote
  `failed/<id>.json` unconditionally, so a verdict-changing recheck
  duplicated the filing and transcript proof could leave the archived
  copy holding beside a `processed/` copy, with a receipt saying
  delivered. The actual filing path now travels through the recheck,
  the requeue, the reclassification and the error, and cancel releases
  a holding filing beside any other copy, since older queues may
  already hold that shape, while keeping the tombstone a pending or
  in-flight copy still needs and stamping the filing either way. A
  released filing beside a processed copy holds nothing and stays
  `too_late`, and `queue retire --dry-run` judges a failed barrier as
  the real run does. Held work takes a durable
  `delivery_order_held_at` stamp before recovery, a tombstone, expiry
  or typing can settle the barrier — both pane editions, the wrapper
  scan, cancel with the lock free, and a contended cancel's tombstone
  time when it settles — so cancelling the barrier, a priority or
  limited drain, and a blocked pane after the teaching lands can't
  expire work whose receipt promised no deadline. Work queued after
  the release keeps its ordinary bound, its own valid `not_after`
  still ends it, and expiry also recognises a barrier that settled
  under a build that wrote no stamp. An attempt-bound filing never
  qualifies for a requeue now, in the recheck and again in the requeue
  itself: transcript proof can still reclassify it delivered, but an
  earlier attempt may have typed what the latest look can't see. A
  never-typed filing at the same count isn't one. (That held for a lone
  filing, and 0.51.4 makes it true of copies an older queue already
  held. A resend moved the first ordinary phase and left an archive
  holding beside a processed copy, the proof scan rewrote that archive
  and swallowed the failure, and recovery refused its destination on
  every drain when an ambiguous claim stood beside `failed/`, so a queue
  cancel had released still couldn't drain. Duplicate copies settle as
  one prompt there, or refuse by name where they aren't one.)

- A handoff journal fences every row as well as every route, and
  inspection closes it (owner 358 review). The strict readers
  decide, in every phase and whatever harness the record names,
  since a published switch has already made the harnesses equal,
  and the loose discovery behind a refusal only words which rerun
  it is; the stale sweep won't take a switch journal either,
  because it carries `token` rather than `old_token`. A pending
  revive beside a restart journal isn't an exception, because
  only the operation that owns exactly that restart journal may
  finish the revive under it, so a bare revive, its dry plan,
  restore, a promote and the gentle shutdown all refuse or block
  rather than publishing a candidate the owner didn't relaunch,
  and a shutdown row still names the handoff it leaves owed. An
  archived record's dry plan names the fence where it sits when a
  switch or replace is its only pin, while a real interactive
  revive renames that one shape back first and then refuses, so
  the rerun can find a live record; any other stranger, and a
  headless lane, keeps the strict error before the rename. A
  switch takes the new `--orientation-inspected` (it
  needs `--switch-profile` and conflicts with `--dry-run`), covering a
  teaching judged failed, cancelled or unknown beside a handoff
  notice filed failed or cancelled, and a replace's
  `--brief-inspected` covers the teaching and the brief together,
  which matters for a legacy brief that needed a teaching in front of
  it. Only settled filings close this way, so a pending, held or
  in-flight item still keeps the journal for a drain to land, as does
  other owed work; the result keeps `orientation.inspected: true`, so
  a closed journal doesn't read as a taught lane. A handoff rerun also
  revives a lane that died after its journal was kept, under ordinary
  revive rules, which is what makes a dead legacy replace reachable at
  all. A handoff-phase journal never takes the exit path, whatever the
  marker says, with success removing the journal before the marker and
  reporting an unlink failure instead of ignoring it. (Candidate
  abandonment still mutated an attempt behind that fence here, and
  0.51.4 judges the candidate whole before anything mutates: abandoning
  one on a bare revive's own judgement beside a switch or replace
  journal refuses in the dry plan, restore's row and the real run alike,
  while an explicit `--abandon-candidate` still ends any abandonable
  candidate, since abandoning launches nothing, and the minting round
  after it fences the journal again with an error naming both halves. A
  crash during the journal move also left a duplicate that success,
  removing only its own copy, could leave fencing the lane for good;
  0.51.4 has the rerun own a copy that proves itself the same operation
  and success remove only that operation's copies, duplicates first,
  then the marker, then its own journal, so a second operation naming
  the lane keeps its journal. The recovery ladder and a promote weren't
  gaps here, because 0.50.0's strict pinned-record fence already refused
  both before either could end or rewrite anything.)

- Python refuses a fresh mark it didn't journal, the way Rust's
  headless preflight does, because its revive would resume the old
  conversation and then teach it as fresh, superseding its queue. A
  journal Rust already wrote still finishes there, where no restart
  journal or coordination makes the lane the Rust edition's. The
  mark fallback
  for a journal with no `fresh` field now needs the candidate's
  agreement in both editions, so a candidate that asserted the old
  conversation isn't taught, while an older Rust candidate and a
  harness that mints its own ids still count as fresh. Python's journal
  refusals name the Rust rerun and its inspected escape, since this
  edition has neither verb, and it refuses `--orientation-inspected`
  itself rather than calling it unknown.

- Receipts stop inventing deadlines and live escapes. Ordinary
  headless work no longer carries the six-hour pane bound the wrapper
  doesn't enforce, a journal hold over a wrapper queue won't promise
  it either, and an in-flight barrier keeps its exemption in both
  editions, a hand-edited valid `not_after` still honoured. Work a
  barrier has held keeps a null pending deadline after the release,
  and a journal hold over stamped work says the bound won't set it
  aside. An archived receipt drops every live promise beside the held
  reason it already kept: no deadline, no drain typing an in-flight
  copy now, and no cancel or same-id recheck against an agent that no
  longer exists, only the reach verdict the filing recorded, with a
  cancelled copy saying it was set aside untyped. The Rust receipt also
  sorts dated archives the way Python does, so a duplicated id answers
  from the same copy in both editions. (Two of those sentences weren't
  true of this commit, and 0.51.3 makes them true. The archived copy
  dropped the live promises beside its held reason, but the reason
  itself still offered the Rust cancel and a same-id recheck for a
  failed head, and a coming drain to file a malformed one invalid,
  against an agent that no longer existed; and the null deadline was
  a pending one only, because claiming work a barrier had held
  brought the pane bound back in flight. A journal also still won
  outright over the delivery order here, and a headless gate reason
  offered the recheck no headless lane has. Work a no-stamp build had
  released still carried the pane bound in its receipt until expiry ran,
  too, and an attempt-bound filing's advice still invited a requeue;
  0.51.4 fixes both, and a duplicated id answers from the copies merged
  rather than from whichever copy sorted first.)

- The docs catch up with what the code already did, and the 0.51.1
  entry below now says only what that commit carried, with this one's
  fixes named where they touch it. Relationship sends were never the
  shared printer's to judge, the batch commands print no undelivered
  document at all, the strict handoff judgement is a switch or
  replace rule alone beside 0.50.0's strict journal fences, and a
  missing teaching is queued again before the judging.
  Markers also refuse the interlinear-annotation characters above, in
  the same table and the same words in both editions. The guide,
  matrix, quickstart, skills and the queue crate's own docs now carry
  the fence and its escapes, the held stamp and its rollback cost, and
  the attempt bound as code rather than as a promise.

## [0.51.1] - 2026-12-24

### Fixed

- **Breaking**, and the bullets below are what breaks. A queue that
  drained behind a failed or archived barrier now waits for an
  operator, a headless receipt can answer `held`, and Python's drain
  changes both its exit ranking and what it files at the attempt
  bound. Markers holding a line separator or a default-ignorable
  character become unusable — the registry's default whole where the
  key held them, a usage error where a watcher pinned them — a
  whitespace-only brief refuses in every start path, and a fresh
  replace refuses a taken brief id while an oversized one is the
  caller's usage error again. A journal rerun that finds a failed,
  expired, wrong-lane or mismatched copy errors before it writes
  anything, where it used to carry on. The 0.51.0 entry below
  describes only what that commit carried, with this one's
  extensions named where they touch it, so none of these read as
  having arrived a version earlier than they did.

- A failed teaching keeps holding its queue until an operator
  answers it (owner 358 review). An in-flight barrier holds everything,
  and both pane gates otherwise rank a failed barrier beside the pending
  ones, archives included, so a pending sequence 0 still goes before a
  failed sequence 1 and nothing types behind a failed head, and so
  acknowledging a digest doesn't quietly end the hold, crash recovery
  and a malformed order file into the same hold, and the headless
  wrapper ranks them the same way in its own selection. Only barriers
  join from `failed/`, which is why a failed slash still releases its
  teaching. `agentctl adv delivery cancel` in the Rust edition is the
  guaranteed escape, filed headless barriers included: a failed or
  archived barrier stays filed with `delivery_order_released_at` and its
  reason, both editions honour the stamp, and a contended cancel leaves a
  tombstone the gate honours at once and the next Rust pane drain or
  wrapper scan settles onto the copies. Python has neither cancel nor the
  failed acknowledgement and refuses a waiting tombstone, while the ack
  itself is tidying only and releases nothing. There's no requeue verb,
  so a same-id resend reaches the archives only to recheck arrival —
  transcript proof reclassifies a filing delivered, proven non-arrival
  requeues, and reached or unproven work, attempt-bound filings included,
  stays failed; a headless lane has no such recheck path at all. Python
  files at the pane attempt bound in Rust's shape, ordinary prompts
  included, and work a barrier holds doesn't expire under the pending
  bound while it waits, though its own valid `not_after` still ends it;
  writers can't set one on an ordering item. Python's drain also exits
  in Rust's ranking now (#3091), which the failed barrier finally made
  visible: an unknown state is 1, a quarantine is 76 even beside the
  remainder it held, a remainder alone is 75, and a drain that only set
  prompts aside untyped is 65 rather than a success. A queue carrying
  `inbox.v2/` work still isn't Python's to drain at all, teaching
  included. A journal
  rerun judges what it finds before it writes anything, in both editions
  for a non-replace fresh pair, so a failed, expired, wrong-lane or
  mismatched copy errors before any write and names only the escapes
  that exist — the Rust cancel verb for a failed barrier, since a
  same-id resend requeues only on proven non-arrival and an
  attempt-bound filing never qualifies — instead of leaving a half
  pair or carrying anything. (Three of those sentences weren't true of
  this commit, and 0.51.2 makes them true. A recheck of an archived
  barrier wrote `failed/` from the identifier and duplicated the
  filing, so transcript proof could leave the archive holding beside a
  processed copy that cancel called `too_late`; held work escaped the
  pending bound only while the gate still returned held, so cancelling
  a failed barrier usually expired the work behind it; and nothing in
  the recheck tested the attempt count, so an attempt-bound filing
  could qualify for a requeue.)
- The journal decides a fresh conversation's teaching, whichever
  owner finishes it (owner 358 review). A bare revive, a restore or
  a plain restart refuses a replace journal it doesn't own, and the
  replace rerun that does own it no longer teaches the candidate a
  second time under its old name, because the replace brief stands
  as a barrier of its own and work arriving during the relaunch
  waits behind it. A switch or replace handoff rerun judges the queue
  itself, so a teaching or brief still pending, cancelled or failed
  keeps that journal owed instead of letting the notice close it
  over an untaught lane, while a missing teaching is queued again
  before the judging and a missing replace brief is ensured the same
  way. That strictness is the switch and replace rule alone: a plain
  restart deletes its journal either way once the relaunch is done,
  noting an undelivered teaching and leaving the barrier as the
  fence. A brief a watcher delivered clears
  its own debt without an inspection flag, and cancelling a failed
  barrier releases the queue without closing an owed brief, which
  still needs `--brief-inspected`. A legacy replace takes a teaching
  barrier at sequence 0 in front of its undelivered brief at 1, and a
  delivered brief carries whole to `processed/` with no late barrier,
  naming `orientation_gap` in the result and its warnings. (The
  strict fences already refused the real routes around the journal here,
  but a live lane's dry row still read as a skip restore could walk past,
  a stale sweep could delete the journal, a cancelled teaching had no
  inspected escape, and a dead legacy replace wedged for good; 0.51.2
  blocks those rows by name and adds the inspection beside the fence.
  Candidate abandonment could still end an attempt beside a switch or
  replace journal before the relaunch met that fence, too; 0.51.4
  refuses the automatic kind before anything mutates, while an explicit
  `--abandon-candidate` still works, with the minting round after it
  fencing the journal again and the error naming both halves. Python
  could also resume a lane carrying a fresh-revive mark and then teach
  that old conversation as fresh, which 0.51.2 refuses.)
- Python finishes a Rust revive journal inside the journal,
  teaching included, where no restart journal or coordination
  makes the lane the Rust edition's, and a failed carry leaves the
  journal for a rerun rather than losing the queue. Both editions
  supersede the old
  conversation's delivery order in every copied phase, queue paused
  lanes' notices behind their barriers, bring archived barriers and the
  replace brief over in their dated directory so an ack and a revive can't
  drop a hold or requeue a judged brief, and report orientation states
  rejudged from the queue after the last drain. A taken brief id
  refuses a fresh replace, and an oversized fresh replace is the
  caller's usage error again.
- A headless receipt can finally say `held` (owner 358 review). A
  pending or in-flight wrapper item takes the queue reader's own
  document, so a teaching waiting on its slash and everything behind
  an ambiguous in-flight barrier name the order holding them instead
  of reading as ordinary backlog, while settled phases keep journal
  wording rather than claiming a pane proof. An archived held copy
  drops the live drain's promise in both editions, and a journal hold
  won't promise the pending bound will end a teaching that bound
  exempts. (Ordinary headless work still carried that pane bound here,
  an in-flight barrier still lost its exemption in the receipt, and an
  archived copy still offered a cancel and a recheck against an agent
  that no longer existed; 0.51.2 drops all three.)
- Verdict markers refuse the characters a screen rewrites or renders
  away. An interior U+2028 or U+2029 types as a line feed, so the word
  would be taught across two lines while the watcher kept the raw
  bytes; default-ignorable characters go the same way, in both
  editions and in the same words (0.51.2 adds U+FFF9–U+FFFB, which
  Unicode leaves out of that set). A whitespace-only brief also refuses
  in every start path, on its own bytes.
- A Rust start whose brief stayed pending names its recipient, as a
  send always did and as the Python edition's start did all along
  (owner 358 review). The document stays narrower than that sounds: the
  shared printer names the recipient only for a typed undelivered error
  with a message id and one statically known target, through the send's
  own document builder and record reader; a manager grant's charter,
  a revoke, a departure cancel and a named org move or speaker verb
  are single-agent targets there, while park and unpark stay batches
  even at one name, a manager decline names only its proved caller,
  and an org audit reads the whole registry. Relationship sends were never
  the printer's to judge, because only the send knows whom it resolved,
  and the send names them — `--to-manager` always, `--to-children` for
  each child it queued or typed for, an errored child staying agent and
  error alone. `revive --all` and `restart --team` print no such
  document in either edition, since each agent's failure becomes that
  agent's report row; what stays sparse is a typed outcome that bubbles
  up with no one target, a handover, restore, services, the
  compatibility commands or an id-less lock wait. A revive or replace
  usually folds
  its drains into its report, and an unknown pane is omitted at the
  top level with
  `recipient.pane` and the token null. Python's orientation help also
  stops calling the command a replay of what a lane taught earlier
  received, and the changelog's rollback warning names the turnover an
  older binary can't finish.
- The documentation catches up with delivery order. The guide gains
  the queue format, its exemptions and the rollback warning, and the
  matrix, quickstart, skills, setup template and receipt help stop
  claiming a refused goal teaches nobody outside the cloud, a revive
  crash window that no longer exists, or verdict words a registry
  hasn't configured. The rollback warning also stops offering a cancel
  as the safe route, since an older drainer would then type the backlog
  untaught and an older cancel or revive can't be trusted with a failed
  barrier or the old ordering; drain to completion, or stop the drainers
  and accept that explicitly. The cross differential compares a receipt's
  deadline as its distance from its queueing time, scoped to receipts,
  so deadline arithmetic elsewhere still has to agree exactly.

## [0.51.0] - 2026-12-24

### Added

- A fresh conversation gets one short orientation, and nothing
  routine repeats it (owner 358). A fresh start with a brief carries
  the text above the brief — interactive in either edition, the Rust
  headless wrapper in the brief's own queue item, a Python turn-runner
  lane, and a cloud session with a paragraph that admits no watcher
  reads its verdict — while a fresh revive or switch queues it as a
  barrier before the carried queue, inside its journal, and a replace
  and a turnover successor carry it in their journalled prompts.
  Restore rides the revive. (0.51.1 makes the replace brief a barrier
  of its own, gives a legacy in-flight replace a teaching barrier in
  front of an undelivered brief, and lets the journal decide the
  teaching whichever owner finishes it; this commit's replace brief
  carried
  no barrier, so work arriving during the relaunch could reach the
  fresh conversation first.) A slash brief travels bare with its
  teaching ordered after it by name. Ordinary work may pass a held
  slash, and a filed, cancelled or missing brief releases its
  teaching, so only the cloud refuses to teach after a goal it
  withheld or couldn't deliver. Resumed conversations get nothing,
  the harness's own raw selectors included, and neither do ordinary
  sends, batches, chat requests, briefless starts, `chat launch`,
  adoption, attach-self, a turn-runner `reset`,
  `anchor --new-conversation` or `herdr-subagents`, because agentctl
  won't wake a turn just to teach. `agentctl orientation` renders the
  same template from the registry's current settings, blanks for an
  unknown caller, writing nothing; it isn't a replay of what a lane
  taught earlier received. The text teaches the verdict words an
  agent may claim — waiting is blocked, with the wait named in the
  same line — beside `agentctl send`, `--queue-only` toward a manager,
  and no completion message where a watcher runs; the chat silence
  reminders and failure notices didn't move.
- Queues learn a delivery order, because timestamps can't say "teach
  this conversation first". An `inbox/` item may carry
  `delivery_order` as a barrier with a sequence, which holds
  everything else while it's pending or in flight, or
  as `after` a named item, which waits only while that item stands.
  The gate rechecks at claim time in pane drains and the headless
  wrapper alike, a priority drain brings the barriers with it, and
  ordering items are exempt from the pending bound and blocked-pass
  filing, pass pacing, and never join a batch (0.51.1 extends the pending
  exemption to ordinary work a barrier holds, and ranks failed barriers
  beside pending ones). A malformed order
  files invalid at its own turn rather than reading as absent.
  Rollback is the cost to plan for: a drainer older than the field
  ignores it, can type a teaching before its slash, and can expire or
  blocked-file one outright, so drain every queue's ordering items
  before pointing an older bridge, watcher or wrapper at it. An older
  binary can't finish a turnover once the oriented prompt stands
  either, although it leaves the bytes intact for a current one.
- The registry owns its verdict words. `done_markers` in
  `settings.json` holds 1 to 16 markers of 1 to 64 bytes, with the
  duplicates, whitespace, control, direction and
  stripped-first-character refusals the parsers require (0.51.1 adds
  the line-separator and default-ignorable refusals); both the orientation and `watch-agents` read it, the
  watcher at the top of every pass, with `DONE:` / `BLOCKED:` where
  the key is missing and that default whole, with a warning, where a
  present value is unusable. Exactly two means finished, then blocked.
  Only the exact marker `BLOCKED:` bypasses the routine notice
  interval, so a renamed blocked word gets its verdicts at digest
  speed. A watcher that still pins `--done-marker` wins for itself,
  warns on stderr that orientations render the registry's words, and
  takes the same rule as a usage error.
- The Python edition runs `agentctl adv delivery receipt NAME ID`
  through the same reader as `status --message`, `--json` and exit
  statuses included, so the spelling the orientation teaches is real
  in both editions. It refuses a wrapper or cloud record by name and
  gives a turn-runner lane its own remedy, and it judges the newest
  archived generation, held copies included. A printed `receipt` field keeps the
  old `agentctl receipt NAME ID` spelling in both editions, as printed
  exact commands do, and the cross differential
  compares it exactly now.
- An interactive start sizes the exact text that will queue. Both
  editions check the composed prompt, orientation and shown control
  characters included and a resumed brief too, against the 120 KiB
  typed limit before the record exists. That limit is new in Python,
  where a start used to queue a prompt a Rust drain later refused,
  and it's scoped to interactive start briefs, since the turn-runner
  has no typed limit. A replace checks its whole composed first
  prompt in the plan and the run alike. (A whitespace-only brief still
  started a lane here; 0.51.1 refuses it in every start path.)
- The manager an orientation names and the kind its queue item
  carries both follow 0.50.0 rather than the raw records. A recorded
  chain is read through the role-effective tree, with the nearest
  reachable manager on that tree winning and the designated
  coordinator as the fallback only where it's reachable too, so a
  nominal, finished, departing or parked manager doesn't collect a
  lane's reports just because an old edge names it; a Python start is
  the one exception, because that edition records no edge and still
  names the ancestry-proved caller who created the lane, else the
  designated coordinator. Teaching that queues as its own item — the
  item behind a slash or goal brief, and a fresh revive's teaching
  barrier — stamps `orientation`, a new `send_kind` that isn't work,
  while the auto-fresh notice behind that barrier stays `brief`,
  since it tells the lane to continue its previous task, and
  teaching above a brief, catch-up or handoff prompt rides that
  prompt's own kind. The brief in the pair stays `brief`, since a
  start brief doesn't become a raw command or a goal just because the
  harness acts on it only alone. That keeps a lesson from cancelling
  a finished stamp where the work beside it was refused, filed, or
  made of notices, and the open set reads the new stamp as unknown
  work in an older build rather than making the item unreadable.

### Fixed

- An auto-fresh Muse revive can succeed at all. Verification expected
  a resume selector the fresh launch never carried, so it refused
  every candidate as unpinned; the journal now records the typed fresh
  start, an interrupted auto-fresh revive is recognisable on the
  rerun, and verification trusts the attempt it recorded. A restore
  catch-up for a fresh conversation also stops claiming a launch
  brief holds the task, since no fresh restore path sends one.

## [0.50.9] - 2026-12-24

### Fixed

- The stuck-paste backstop can see a paste sitting still above an
  animated monitor panel (#3441 backstop-animated-panel). The static
  fingerprint kept the ◆/◇/◈ markers a terminals panel cycles through
  below the editor, so each animation step read as new output and reset
  the watcher's poll run while its exact-tail match held on every pass.
  The markers go the way of the spinners and clocks in the watcher and
  in both editions' inline stage waits, where Rust compared the exact
  bottom region on a grace poll slower than those clocks and Python
  demanded byte-identical screens. A stranded candidate with no proof
  it arrived also no longer expires with the two-hour lookback, because
  that window passing doesn't take a paste out of a composer. Confirmed
  work keeps its `possibly_submitted` flag, so a numeric `confirmed_at`
  or a `draft_recovered_at` keeps the lookback and the cap instead of
  making nearly every proved prompt on a busy lane a permanent
  candidate, and the watcher stamps a record recovered once a prompt
  it pressed leaves the region.
  Python's region match stops counting the panel and footer below the
  bottom rule as content after a paste, which had made a tail-only
  paste above a panel miss by several rows.

## [0.50.8] - 2026-12-24

### Fixed

- A part-way rehome carries its error boxed (#3412
  agentctl-muse-settings-notice). Naming the prompt a drain stopped
  on grew the delivery error, and the coordination rewrite returns
  that error beside the reports that already moved, which put the
  pair past clippy's size threshold in the combined tree. Neither
  change does this alone. The moved names and the diagnostic read
  exactly as before.

## [0.50.7] - 2026-12-24

### Fixed

- The hint-table prose says what the code and the live dogfood
  actually showed (#3412 agentctl-muse-settings-notice), the three
  corrections cold review left for the combined tree. The 0.50.5
  entries and the support matrix no longer call the clipboard-less
  image-paste sentence a later rewording or the table a union across
  releases, since one Muse carries both sentences and chooses by
  clipboard availability. The issue's criterion records the patched
  Python drain that did deliver the oldest prompt, rather than
  claiming no live pane was drained, and it still doesn't credit
  that dogfood to patched Rust. The table comments in both editions
  also stop saying only an exact whole-editor match counts, a line
  the prefix rules below them have contradicted since the truncated
  hints landed: a whole hint counts, and so do the bounded
  ellipsis, edge, word-clipped and long bare prefixes. No behaviour
  changed.

## [0.50.6] - 2026-12-24

### Fixed

- A redraw reaches Muse's TUI instead of only its launcher (#3412
  agentctl-muse-settings-notice). The live lane that exposed this had
  the exact settings notice over its bottom rule, a completed turn in
  its transcript, and prompts still queued, yet a bounded patched drain
  typed nothing because the notice survived the redraw and could
  therefore be a draft. It wasn't one: the pinned launcher doesn't
  catch SIGWINCH, the TUI under it in the same foreground group does,
  and the notice row held the notice plus the rule tail it overwrote,
  which an editor draft doesn't produce. Both editions now signal the
  pinned generation's whole process group, as a terminal resize reaches
  a pane's foreground group. One coherent observation has to show the
  exact pinned generation first, so a reused pid can't hand over its
  group, and the caller's own group refuses by name. The recovery
  ladder's redraw in Rust had the same defect and takes the same path,
  with the group in its evidence line.
  A disposable Muse TUI in a pty settled what the earlier entries
  overstated. A signal to the launcher alone produced no output, the
  group signal repainted the whole frame at the same size, damaged
  cells an outside writer left over the rule cleared, and the same
  words pasted as a real draft stayed wrapped inside the editor and
  survived the redraw. Real process groups in both test suites now pin
  the signal itself, since fakes repaint however a test tells them to.
  Nothing here drains, stops, cancels or deploys anything.

## [0.50.5] - 2026-12-23

### Fixed

- A finished Muse pane drawing the clipboard-less image-paste ghost
  reads idle again, instead of staged with its queue held behind
  text nobody typed (#3412 agentctl-muse-settings-notice). Muse
  draws "Paste an image file path or URL into the prompt" on a Linux
  host without a desktop clipboard, where the table only knew the
  Ctrl+V sentence, and the plain status read — the one status, the
  readiness gate and the typing baselines share — can't tell an
  unlisted ghost from a draft by styling, so it failed closed as
  designed and the watcher's draft read agreed with it. Both
  editions' tables carry both sentences now, pinned to the same 24
  strings the installed Muse embeds, because one Muse chooses
  between them by clipboard availability rather than a release
  replacing one with the other. The frame needed no repair: its
  decorated top rule, bottom rule and footer were intact, and only
  the table was stale. Real text keeps its answers — words before or
  after the ghost, a near-miss plural, the ghost's opening words in a
  wide pane and a collapsed paste all stay staged, a progress row
  above the ghost is a running turn. Rust's ANSI editor read still
  decides first where it gets styling, so the ghost's own words in
  default intensity are typed text there; Python and the plain
  status read have no styling to consult. The change itself deploys
  nothing.

## [0.50.4] - 2026-12-23

### Fixed

- The published Python package's new docstrings stand alone again
  (#3412 agentctl-muse-settings-notice). The whole-plan farm run's two
  stack-owned reds were one cause: `absorb` explained itself by naming
  the other edition, which the package checker refuses in public
  documentation, and a scan past its first stop found
  `pending_retryable` doing the same. Each now states its own rule —
  what either probe settled stays settled while the later probe decides
  what still waits, and only a readiness timeout or held work earns
  another probe. The 0.50.3 entries below also name their scope
  precisely now, since that fix reads broader than the loops it changed
  if you take it alone. No behaviour changed, and the base's two
  pre-existing type errors stay untouched.

## [0.50.3] - 2026-12-23

### Fixed

- A slash command in front of ordinary work no longer restores the
  whole-budget wait on a foreign draft where the composer-occupied
  ending applies, the defect the delta review reproduced with a fake
  clock (#3412 agentctl-muse-settings-notice). The ending fires only
  on a staged pane, so it now covers every readiness look in the loops
  that carry it — Python's managed send and drain, and Rust's
  single-prompt watcher drain (`drain_one`) — the slash the rule cut to
  a probe and the recheck after a yield included. A genuine zero
  budget and a direct call keep probe wording, only a working pane
  still holds a slash, and Rust's ordinary send and plain drain keep
  the behaviour they had before this stack, where a foreign draft can
  still hold those two for their budget.
  Every locked attempt also seeds the record identity it answered for,
  so a record replaced during the first attempt earns an attempt at the
  first gate sample instead of waiting for housekeeping, and staged or
  unknown panes no longer cost a screen read at poll frequency for a
  hash the loop threw away. The spacing claim names its one exception
  now: the final attempt runs at once when less than a probe interval
  of budget is left.

## [0.50.2] - 2026-12-23

### Fixed

- Nothing types into a Muse frame the settings-notice repair set
  aside, which is the defect cold review simulated from the changed cells
  (#3412 agentctl-muse-settings-notice). Muse repaints only changed
  cells, so the paste left notice remnants beside it, the composer
  stayed unreadable, and the queued prompt would have been quarantined
  instead of delivered. Every Muse typing baseline in both editions,
  the live model command included, now forces a redraw of the pinned
  process, re-verifies it around the re-read, and pastes only into a
  frame that no longer needs repair; a notice that survives the redraw
  may be a real draft, so the prompt stays pending. Behind that, a
  foreign draft keeps its composer-occupied ending where the old
  in-call wait had it, Python's probe merge keeps every result fact
  the Rust merge keeps, locked attempts keep a lock-free gap, a
  replaced record earns an attempt, and composer-unreadable retries
  belong to the blocked prompt. The readiness gate can't see a staged
  recovery, a later Codex draft, or a queue arrival, so housekeeping
  bounds those at 30 seconds rather than the probe interval.

## [0.50.1] - 2026-12-23

### Fixed

- A finished Muse pane holding Muse's settings notice reads idle
  again, and a managed drain waiting on an unready pane no longer
  holds its locks for nearly the whole poll cycle (#3412
  agentctl-muse-settings-notice). The notice is printed at an empty
  editor's cursor and wraps over the bottom rule, so the frame held
  one rule and the parser found no composer; both editions now set
  the exact notice aside only where the live frame proves it, while
  any other editor text stays a draft and a quoted capture above a
  real draft stays staged. Managed sends and drains poll a coarse
  readiness signature lock-free and retake the locks only for a new
  ready-looking state, housekeeping, or one final attempt, with the
  locked attempt still rechecking the recipient and screen before
  it claims anything. The composer-unreadable backoff is slept
  lock-free too, a no-op prelude resolve and a busy settled hash
  are skipped, and Python gains the probe loop it didn't have.
  Goal, start briefs, bridge drains with a configured wait, direct
  legacy and foreign paths still wait inside one lock hold; the
  issue names them with their bounds as follow-up.

## [0.50.0] - 2026-12-22

### Added

- Management beyond the helpers an agent created itself is a
  granted role with a charter, and parking is a different record
  that points at the coordinator, so the tree can't display a
  delegation that never happened. One role-effective tree now
  decides routing, the cap, display, and tab order: an assigned
  edge nobody authorized reads as unclassified and the lane nests,
  counts, and routes to the nearest manager who is real, a creation
  edge still authorizes exactly the helper it created, and decline
  and revoke stick until a fresh grant. A finished worker never
  holds reports, because the watcher stamps a proved verdict or a
  due dead episode and rehomes the span in the same transaction,
  while stops and severing replaces prepare a departure before any
  route takes a lock. `manager grant|revoke|decline|list`,
  `park`/`unpark` with `--dry-run`, `org audit [--json]`, and
  `org departure cancel` are the new Rust verbs, and the Python
  edition refuses them by name with their syntax documented.
  Queue documents gain an explicit `send_kind` in both editions, so
  work and notices aren't told apart by guessing at message IDs.

  The Python edition reads the tree even though it writes almost
  none of it. Its cap, its `children_count`, and its list ordering derive
  the same role-effective parents and counting from the recorded
  fields, and its queue documents carry the same `send_kind` set,
  because a cap that still believed a nominal manager in one
  edition would be the bypass the other edition just closed.
  Deliberate un-owning counts in both readings: Rust's
  `manage --clear` of a resolved edge, `start --no-edges`, a
  profile's `record_edges: false`, and `adopt --no-edges` stamp a
  marker, so a clear that would increase a full root past the cap
  refuses and names parking, where lanes already free-floating
  stay free. Ordering feels the root fallback directly. Every
  parentless readable agent hangs under the coordinator, so its
  transitive count is every other readable agent and it always
  lists first, ahead of a bridge target or a marked liaison
  however much they lead; `children_count` at the root likewise
  includes parked and free-floating lanes, which makes it a
  nesting count rather than a cap span. Placement, proof, and
  counting are three sets on purpose, and the guide records that
  decision where the tree is defined. A free, stale, foreign,
  malformed-edge, or self-edge lane proves no parent and counts
  for nobody, while a resolved edge, a deliberate-unowned marker,
  and a park prove the parent the derivation landed on, with a
  parked lane spending no span until its review passes.
  Broadcasts, team restarts, skip-level marks, raw-slash standing,
  and the lean hook read proved parents, since hanging under the
  coordinator was never a report anybody proved and placement
  alone would mail another team's free lanes; parked lanes take
  neither a broadcast nor a team restart. There's no depth bound
  on any of those walks, either. A set of the names one walk has
  seen ends it, so a nominal chain reaches a granted ancestor
  however far away it stands while a cycle still finds nobody,
  in both editions' trees. A departure marker
  names the generation it un-owned a span from, so health
  turnover's replacement rewires what its stop had to
  un-own, retry included. It doesn't rewire every report in
  every registry: a coordinator whose recorded edge rolls its
  span to an eligible granted ancestor leaves that span with the
  ancestor, since the stop had a real manager to hand it to.

  The transactions respect work and pins that arrived while they
  were judging. One scan places every queue document in its
  phase — waiting, claimed, processed, and failed — and the
  stamp, the notice-only clearing, and the finish withdrawal
  all read it, since a wrapper that starts work during a pass
  shouldn't get its span moved for it. The phases carry
  different evidence. A tombstone or a deadline sets aside work
  nobody claimed, and neither recalls claimed work, because a
  cancel admits the prompt may already be typing; a failed
  filing counts where typing may have reached the pane, which
  is where an acknowledgement deadline files work that's
  running. A verdict doesn't date claimed work, while processed
  work is dated by its confirmation and failed work by its
  newest barrier stamp. A dead
  stamp keeps the narrower question: waiting work cancels
  nothing, and work that crossed the barrier after the pass's
  own clock does, since that harness came back or was never
  gone. The watcher also looks again just before each stamp,
  with no lock held, so work typed at the pane defers a verdict
  and a harness that answers again defers a death; work typed
  between that fresh read and the stamp write can still take a
  stamp, since none of the locks excludes terminal input. A busy
  lock can send the rounds around again for two minutes, and that
  bound governs the rounds rather than the whole window. A later
  pass clears the stamp once it proves the newer turn, without
  bringing the span back.
  An unreadable queue document stops the stamp it could cancel
  (`unjudged`), dated by phase and file time so a stale corrupt
  filing strands nothing, where the withdrawal still leaves a
  finish standing on an unknown alone.
  Digests explain turns one by one rather than by count, and only
  a confirmed one explains any: a claimed digest hasn't
  necessarily run, a failed one may never have reached the pane,
  and a held count the screen can't make exact is only a lower
  bound. A combined prompt stays one delivery and held input
  one that hasn't run, so enough mail can't explain work typed
  by hand.
  A digest queued during one digest turn and run as the next can
  therefore alarm, and a screen-only interactive lane gets no
  notice-only rule at all, since nothing bounds what somebody
  typed there.
  The stamp round is likewise the one path that holds the cap
  leaf under a queue delivery lock, and it takes every lock as a
  nonblocking try, so it waits on nothing while holding
  anything and comes back instead.

  The pin lives in the record save rather than in a list of
  callers, because the writers that walked past a list were the
  automatic ones. It covers a pending revive, rename, or
  restart journal — `.restarts/` included, so a replace that
  crashed after its harness exited keeps the span it meant to
  keep — and a departing record's exact bytes. Apart from one
  resume, a route skips the check only for the pin it owns
  exactly, with archived backfill and session transfer still
  writing directly under their own pin reads; loading knows
  only revive and rename journals, because those make the
  generation unsure while a departing lane still has to list
  and answer status:
  `resume` beside a handoff journal alone may clear the pause,
  in both editions, because a handoff that owes its notice to a
  paused lane would otherwise be stuck in a circle, while every
  earlier pinning phase, a revive or rename journal, and a
  departure still refuse, and pausing again does too. A
  span sweep skips a pinned report with a named warning, a
  command that named the pinned lane or its target refuses
  whole, and an automatic pass skips that lane and reports why,
  so a cloud send still sends and a session follow says which
  lane it left alone (`repair_skipped` on a doctor row, `session
  follow skipped, because …`, a session re-pin warning). The
  save refuses as `record write refused: {reason}; nothing was
  changed`, where a command that checked before its side effects
  uses the shorter `{what} refused: …`. Creation meets the same
  pin before any side effect, as `the name is reserved, because
  …; nothing was created`, since a journal reserves a replace's
  `new_name` as surely as it reserves bytes. Adopt beside a
  malformed departure marker refuses in both editions now, where
  Python used to warn and proceed. Stopping or renaming a lane a
  restart journal holds refuses with that rerun named, and
  completion rejudges the carried edge when it resumes. A dry
  revive fences the journals it doesn't own in both editions,
  after its skips, so a dead lane under a rename or restart
  journal reads `blocked` with that rerun named rather than
  promising a revive the real command refuses. The fail-closed
  bargain is broad on purpose: every save scans all the journals
  and markers, so one corrupt journal anywhere refuses named
  writes to unrelated lanes and skips every automatic one until
  an operator clears it. Grant
  guidance follows the caller wherever Rust prints it, while
  Python's root split prints no grant a root couldn't take:
  direct
  where the caller may grant or no lane can be proved, and
  attributed to the coordinator, the owner, or a granted manager
  above the target otherwise, command included either way.
  Recovery notices follow the role walk beside the direct sends
  and held-queue sender notices, and `!who` shows `· departing`
  and `· finished (KIND)` on the chart line, with `- finished:
  KIND` in detail. Its help text no longer promises a manager
  cycle a header, because a derived chart cuts the cycle at its
  first member instead.

  The watcher keeps
  its notices honest beside those writes: a headless queue its
  wrapper hasn't delivered raises its own stalled notice beside
  a standing verdict, a finish whose lane got work after
  classification is withdrawn before anything sends, claimed
  and failed filings included, and a pass
  that can't rebuild the control view after stamping flushes
  nothing by pre-stamp recipients in the quick check or the rest
  either. A screen marker no reply row vouches for makes an
  episode and never a stamp, whoever drew the screen, so an
  unknown TUI — which has no transcript — stamps only when it's
  due dead. The shared archived-record scan also reads privately
  now, for session ownership and the audit alike, since a loose
  or symlinked archive record isn't one agentctl wrote. An
  archived departure repeat deliberately doesn't scan: it
  rejudges the one directory the stale route pinned, exact
  bytes included, and locks the name itself, so a same-token
  copy nobody judged can't refuse it and a crash that archived
  the lane before any marker existed converges on the retry.

  This isn't parity, and the residuals are named rather than
  smoothed over. A lane Python creates records no edge, so every
  Python start stamps the deliberate-unowned marker under the cap
  lock and the lane keeps counting at the coordinator, concurrent
  starts at the boundary included; a Rust start whose caller
  couldn't be proved still leaves a free-floating lane, since
  nobody chose to un-own it, and a Python adopt does too. The
  departure and revive transactions stay Rust's, so a Python stop,
  revive, or restart refuses a lane that holds recorded reports,
  carries coordination fields, or stands departing, naming the
  Rust command and changing nothing, where a valid marker alone
  still stops and revives there. Python fails closed on state it
  can't judge as well: a departures directory it can't open or
  scan, a file standing where that directory belongs, a
  revive-debts directory that isn't private or won't scan, and a
  standing debt entry it can't decode each count as malformed
  rather than as nothing standing, with only an absent directory
  reading as empty. Work Python queues carries its
  kind and still doesn't itself clear a finished stamp, which a later watcher pass has to prove
  away. A turn-runner's turns aren't queue documents, so
  `send_kind` covers queue documents, not every prompt agentctl
  can deliver. Python's `restart --team` still walks raw recorded
  edges by name where Rust restarts proved descendants. A dry
  revive proves less than its row might suggest, too: its
  `carried_edge` is the real rejudgement on a snapshot, but no
  shape takes locks or runs the evicted-token transaction, and an
  archived interactive row checks little beyond its sessions and
  that edge.

  **Upgrade order.** Run `agentctl org audit` and grant the real
  lieutenants before restarting the watcher on this build, or one
  pass routes a whole team's routine notices up to whoever holds
  the spans now. The flood is bounded, since digests coalesce per
  recipient, but there's no reason to take it. Granting first
  doesn't reach work already in flight either: a batch already
  formed, a live tier-0 copy, and a digest sitting unread in a
  nominal manager's queue keep the recipient they were queued to,
  because a copy that may have been typed can't be un-sent. The
  audit names the managers whose queues may hold them, and one
  pass of stale digests is the cost. Nothing refuses
  retroactively, so a span the roll-up pushed past the cap warns
  in the tree and the audit while the next start that would
  increase it refuses, naming parking and retiring before a split.

## [0.49.5] - 2026-12-21

### Fixed

- The farm's three delta reds on the headless Codex union clear,
  and behaviour doesn't move (#1233 headless-codex). The
  hidden-command census names all five hidden commands instead of
  counting the four that stood before the Codex relay joined them,
  so a swapped name can't keep it green. Python's repair case pins
  the turn-runner boundary sentence the branch deliberately added
  rather than banning the word, while still refusing a demand for a
  turn-runner session. Clippy gets the blank line out from under
  the headless box isolation doc comment and the console's
  no-interrupt refusal as one condition. The known base mypy pair
  stays untouched, and a live Codex turn and slot drill are still
  owed.

## [0.49.4] - 2026-12-21

### Fixed

- The guide and harness support matrix no longer lend Antigravity
  an interrupt or a resumable start it doesn't have (#1233
  headless-codex). Its console offers no `/interrupt`,
  `agentctl interrupt` and `turnover --interrupt` meet the same
  refusal, and urgent delivery stays serial and queued; only a
  restart, revive or restore of the same record resumes the
  bound conversation, since a new start refuses `--resume` and
  the record names a wrapper id. The Python edition's help and
  turn-runner refusals now count Antigravity among the Rust
  wrapper records that edition can't run. Code behaviour didn't
  change, and a live Codex turn and slot drill are still owed.

## [0.49.3] - 2026-12-21

### Fixed

- A headless Codex leader that obeys SIGTERM can't call off the
  SIGKILL over a tool child that ignored it (#1233
  headless-codex). The third review drove that orphan through
  the real relay: the kill was keyed to the running slot, so
  the loop reaping the leader inside the grace cancelled it.
  The relay tracks ending groups with their kill deadlines
  now, and only group death clears one. A turn settles and a
  stop signal leaves only once the groups they ended are gone,
  and a stop brings every deadline inside its own budget, the
  group the loop registered with the full grace and already
  reaped the leader of included. Still no live turn; that and
  a slot drill remain open.

## [0.49.2] - 2026-12-21

### Fixed

- The second review of headless Codex lands, and this time the code
  compiled and its focused tests ran before anything was claimed
  (#1233 headless-codex). The relay's SIGKILL grace is now two
  seconds against the wrapper's five, with the margin asserted at
  compile time, because equal graces meant a relaunch raced the
  relay's kill against the wrapper's and a hot host could leave tool
  children writing as orphans. A stop signal also waits for an exec
  caught mid-spawn to register instead of exiting over it, and the
  acknowledgement deadline no longer reopens mid-turn delivery: an
  acknowledged turn that hasn't started stays unsettled until its
  result, while a relay that never acknowledged anything ends and
  restarts clean. An unpersisted wrapper answer must name the
  sidecar's thread where a sidecar stands, and blocked-wrapper
  messages stop printing the placeholder. Still no live turn; that
  and a slot drill remain open.

## [0.49.1] - 2026-12-21

### Fixed

- Headless Codex gets its review fixes before anything relies on it
  (#1233 headless-codex). The relay ends its exec's process group
  itself when its stdin closes or a signal asks it to stop, with a
  parent-death SIGKILL as the backstop, because a fresh exec names no
  thread the writer census could find; an interrupt is tied to its
  own pid and turn under one lock and escalates to SIGKILL after five
  seconds. A thread whose record write fails stays in memory and in a
  sidecar beside the record, with the write retried on each init and
  launch, while a turn naming another lane's thread fails and ends.
  Nothing is written mid-turn on an adapter that takes no steering —
  Codex, and the Muse exec relay with it — so cancel, TTL, supersede
  and a bare interrupt's hold keep working in the durable queue.

  The proofs and surfaces say only what's true now. A rollout without
  the prompt is unknown rather than absent, since the smoke's started
  turn left exactly that shape; the bypass check judges the rendered
  exec in both editions, attached short options refuse by name, and a
  pending placeholder reaches neither edition's census, mirror,
  status or doctor. The console offers approvals only where one can
  wait, init names the version the relay probed so drift can warn,
  and the guide and matrix stop claiming that `error` ends a turn or
  that `-C` is merely left off. Still no live turn: that, and a slot
  drill, remain the issue's open work.

## [0.49.0] - 2026-12-21

### Added

- Codex joins the headless wrapper in the Rust edition
  (#1233 headless-codex, under #1232 headless-harness-adapters), so
  `agentctl start NAME --mode headless --harness codex` gets the same
  queue, event log, `tail`, `console`, `status`, interrupt, cancel,
  revive and restore as the other wrapper lanes. The adapter runs one
  `codex exec --json` per turn through a hidden relay, with the prompt on
  stdin and `codex exec resume <thread>` after that, following the Muse
  exec relay rather than opening a second persistent lifecycle beside
  the app-server client goals already use. Codex mints its thread, so a
  fresh record holds a pending session until the first
  `thread.started` — `status` says null with `session_pending: true`
  until then — and the wrapper persists the real thread before the turn
  settles. Tool items, assistant text, normalised usage and a typed
  failed turn all land in the event log the watcher already reads.

  The limits refuse by name instead of hanging. There's no steering, so
  an input that arrives mid-turn is acknowledged as queued and runs
  next; there's no approval surface, so the bypass flag is required at
  start and at every wrapper launch while approvals, a sandbox and
  trust arguments refuse; `/compact` is only a prompt; and takeover,
  handback and turnover refuse, the last because its journal names a
  session the caller chose. Slots are cgroup only, with userns, root and
  masked paths refused. The profile shape didn't move, so a lane starts
  from an interactive profile with `--mode headless` or from an ad-hoc
  start, and a profile carrying `env` still can't run headless at all.

  No live turn has completed under it yet. The 2026-12-21 smoke saw a
  thread start and a resume repeat it while the gateway stayed silent
  past 120 s and 180 s, so the rest rests on a scripted fake and #1233
  stays open for the live turn and a slot drill, as #3128 does for Pi.
  The Python edition's headless Codex is still its turn-runner, and its
  help and refusals now say so where a caller would assume the wrapper;
  its loader refuses a wrapper record to any command that names one,
  while scans, `doctor` and the session census still read them.

## [0.48.3] - 2026-12-21

### Fixed

- Restart a positional headless stream after an unacknowledged input or Antigravity partial timeout. Antigravity deduplicates successful results without requiring consecutive counts, and turnover checks the bound native conversation for lingering writers.

## [0.48.2] - 2026-12-21

### Fixed

- Install standalone headless units without requiring a Herdr executable.

## [0.48.1] - 2026-12-21

### Fixed

- Terminate Antigravity headless input messages with a newline so the harness can read them.

## [0.48.0] - 2026-12-21

### Added

- Run Antigravity over a supervised headless stream and bind its native conversation before delivering queued input.

## [0.47.7] - 2026-12-21

### Fixed

- Takeover drops three needless borrows that clippy under the newer compiler refuses.

## [0.47.6] - 2026-12-21

### Fixed

- The headless slot's comments stand alone in the published package
  (#3328 headless-slot-box). The farm cleared 0.47.5's docstrings and
  then met the Rust half of the same case, which held eight lines of
  this stack's own wording. The `--claude-bin` help now says "despite
  this flag's name", and four private explanations drop the history
  or the other edition's name without losing their point. Where a
  banned word is the subject itself — legacy adoption's stop guards,
  and the test helper that wants the real interpreter rather than the
  launcher on PATH — the note is a plain comment instead of public
  rustdoc, because neither item is public.

## [0.47.5] - 2026-12-21

### Fixed

- The headless slot's farm reds get their fixes
  (#3328 headless-slot-box). The restore tests no longer redefine a
  helper, because the one that scripts a manager's Eden restart has a
  name of its own instead of sharing the older per-project one's,
  which had stopped the whole test target from building. The cross
  differential expects the `wrkslots` a restore row names, null
  where nobody configured a manager, rather than
  dropping a field the guide documents, and the slot manager's
  docstring stands alone in the published package.

## [0.47.4] - 2026-12-21

### Fixed

- Restore's slot phase asks each lane's own manager
  (#3328 headless-slot-box, review fixes). Restore took one
  registry-wide manager, and so did the watch, restore-teams and
  the team driver behind it, so a lane whose record pinned the
  only manager there is got no remount, no reboot hold and no
  transfer. The revive itself already proved the slot through the
  pin, but the hold exists for the window before that revive, when
  cleanup can retire a dead lane's slot, and `slot_holds` was
  simply empty there.
- Records settle their managers one by one now, through the same
  resolver a stop uses: a caller-named manager, then the pin, then
  the registry's as a fallback alone. Remounts and Eden restarts
  group by project and manager together, and a lane's bind evidence
  is the check its own manager ran, so a mixed registry never
  merges two managers' slots or answers one lane from another
  manager's registry. `slot_images_by_project` carries one row per
  check, naming its `wrkslots`, while `slot_images` keeps the
  restore project's first row and a dry run still lists projects
  alone. A hand-edited pin refuses its lane by name in every row
  instead of falling through, and a lane that settled on nobody
  says so in its hold row rather than vanishing from it.
- The watch's slot-image duty reaches the pin too. Its cadence used
  to be spelled by clearing the manager between passes, which made
  "not this pass" and "the registry resolved none" the same value;
  the cadence travels as itself now, several checks get findings of
  their own so one project's failure can't silence another's, and a
  lone check keeps the subject alerts have always keyed on.

## [0.47.3] - 2026-12-21

### Fixed

- A reused pid no longer proves a lane owns its slot
  (#3328 headless-slot-box, review fixes). Restore compared pids
  alone where it drops a reboot hold and again where it decides a
  lane needs no hold, while a live revive plan did the same in both
  editions, so a harness that reused the previous boot's owner pid
  before its bind landed looked like the owner while wrkslots still
  judged that generation dead. Ownership now takes wrkslots' own
  `live` answer for the recorded generation beside the pid, and the
  report names the state it got instead of repeating one number.
- The remedy reaches the manager the record pinned. Launches, a
  stop, takeover and the wrapper's bind already used it, while a
  live plan, a slot recycle and `rebind-slot` itself still resolved
  the project, so a shell-only lane whose bind failed was told to
  run a command that couldn't find its manager. A cgroup caller's
  box identity doesn't reach a boxed spawn either: a wrapper run by
  hand drops it at each harness spawn, as a detached launch and a
  takeover holder drop it from the child they start, rather than
  turning a supported launch into a userns crash loop.
- The two review tests prove what they were written for. The stop
  rejudgement fake stands where the explicit launch pinned its
  manager, with the team copy refusing by name, and both handover
  archive collisions are built private, since the
  private-directory refusal arrived before the collision.

## [0.47.2] - 2026-12-21

### Fixed

- A headless relaunch proves a unit somebody wrote by hand under
  `adv` (#3328 headless-slot-box beside #3351 agentctl-cli-slice2).
  Services discovery already classified `adv ops run-headless`,
  prefixes included, as the lane's wrapper, but the preserved-unit
  proof new with the slot work matched only the rendered old form, so
  a revive from a timer would have erased that unit's environment,
  harness pin and recognised words instead of keeping them. The proof
  now canonicalises through the same tier table, and nothing else
  loosened: a listing, a usage error, another verb or lane, a global
  in the middle and every hand-written order stay unproven, and the
  render still writes the old spelling for this cycle.

## [0.47.1] - 2026-12-21

### Fixed

- The headless slot review compiles: four stop-guard lifetimes stop shadowing the impl, five record helpers stay private to their module tree, the preserved-unit tuple has a name, and the ordinary marker change drops its lock explicitly.

## [0.47.0] - 2026-12-21

### Fixed

- The headless slot's proof now decides everything that runs inside it
  (#3328 headless-slot-box, review fixes). Start settles the profile
  file before the slot moves the lane and records that configuration
  root, refusing a file inside the slot, so a planted
  `.agentctl/profiles.json` changes nothing and start and restart read
  one file; `run-headless` refuses profile environment outright, since
  the child it would land on is the slot manager outside the box, and
  the wrapper sets `AGENTCTL_AGENT` last. A wrapper or takeover holder
  run by hand inside a mount view refuses before it writes anything,
  as a detached launch already did, because a cgroup lane would
  otherwise keep the caller's view with every slot writable.
- A relaunch doesn't depend on the shell that asked for it. Start
  records a shell-only `wrkslots_bin` (a configured one stays
  unpinned), takeover carries the proved manager into its pane, and a
  revive, turnover or handback keeps a proved unit's environment and
  harness pin instead of taking a timer's stripped environment, while
  a fresh start still rewrites the unit whole. Every launch holds the
  lifecycle lock until the wrapper holds `headless.lock`, so two
  revives can't restart each other's wrapper.
- Restore, handover and stop judge before they move anything. A reboot
  hold goes only when the live harness owns the verified slot on a
  fresh row, so a wrapper in backoff keeps its protection and an
  operator's hold is never the one dropped; `stop --handover-to`
  preflights the whole stop, token and digest included, before the
  designation moves; and a keep-slot stop refuses beside a live
  orphan harness rather than archiving a record nothing names.
- `-C` and slots agree about where a command stands. A profile's
  `write_sandbox` derives the slot from the canonicalised `--cwd`,
  subdirectory and `-C` spellings included, and the manager has to
  keep that slot at the very directory the name came from. A relative
  `AGENTCTL_WRKSLOTS_BIN` means what it meant to the shell that set it,
  the Rust edition ignores a bare name with a warning rather than
  consulting `PATH`, and a headless unit takes `PATH` and the rest
  absolute. The live drill refuses a unit it didn't create and counts
  a refused write only as EROFS, never as a missing directory's errno.

### Changed

- **Breaking** (minor below 1.0): a slotted headless lane carries
  `agentctl-headless/v2-slot`, so a build from before headless slots
  refuses it as having no valid session instead of running its harness
  unboxed; a lane started before the stamp keeps v1 until a current
  build writes its record, so refresh the units to a current agentctl
  first during a rollback, and only then start slotted lanes. A
  headless profile carrying environment entries now refuses on
  relaunch too, not only at start, and Pi under userns refuses by name
  — the box doesn't share `~/.pi`, so its sessions wouldn't be there
  for resume or delivery recovery, and cgroup is its form.

## [0.46.0] - 2026-12-21

### Added

- A headless lane takes a proper wrkslots slot in Rust (#3328
  headless-slot-box), boxing only the wrapper's harness child through
  `wrkslots run` while the wrapper keeps the queue, control socket, event
  log and approvals outside the box. Start resolves `--slot` and a
  profile's `write_sandbox` through the identical resolver a pane takes
  and records the same five fields, and `run-headless` re-proves the slot
  on every launch, so the unit, console, restore, revive, turnover and
  handback all re-enter it and a boot restart can't drop the box.
  Agentctl spawns the argv `shell-command` renders, real interpreter
  included, with `--require-in-place` making a failed scope placement
  a refusal at spawn rather than a monitor that changes the pid, so
  the run execs at every step and keeps exactly-once queue delivery, the
  identity pin and the process-group stop exactly as they were; each
  spawned harness binds as the slot's owner, restarts included, the build
  cache comes with the box, and the lane's turnover handoffs directory
  stays writable; a slot manager older than wrkslots 0.26.0 refuses by
  name instead of leaving agentctl to rebuild the command. Muse gets
  the full userns view on both transports, Claude Code gets cgroup and
  refuses userns by name, Pi follows Muse's policy unproven live, and
  root refuses for every headless lane, since sudo would stay the
  wrapper's child with the harness below a monitor.
  `--project-box` refuses by name where it used to vanish silently. The
  live drill ran a real Muse turn in a disposable project: the slot, the
  output, the cache and the handoffs were writable, the sibling slot, the
  primary checkout, the control directory and the registry refused
  read-only, and a unit restart brought the same session back in the same
  slot with ownership rebound before one more message landed exactly
  once.
- Headless revive exists, and restore gives every reboot hold an exit
  (#3328). The wrapper is the liveness — a lane in harness-restart backoff
  is alive, a silent socket under a held lock is blocked rather than dead
  — and the relaunch keeps the token, session, queue and slot, archived
  lanes included, judged whole before any rename. Restore no longer
  strands a hold on a lane it didn't revive, which recording slot fields
  alone would have done to every live or refused headless lane; it also
  asks each lane about the runtime it has, sweeps no viewer tabs for
  headless lanes, offers them no fresh start, and stops letting a down
  Herdr block lanes that don't live in it. Headless stop runs the
  identical slot gate a pane does, keep-slot included, takeover boxes its
  interactive child and won't fall back to an unboxed session, and
  coordinator turnover and handover keep the slot they're replacing or
  leaving. Nothing reaps a harness whose wrapper was killed outright,
  since its scope sits outside the unit's cgroup; the next wrapper still
  refuses a second writer. Python has no wrapper to box a child for, so
  it refuses a headless slot naming the Rust edition and refuses a
  slotted wrapper record at load.

## [0.45.0] - 2026-12-21

### Changed

- The commands a lane types all day keep the top level, and the rest
  move under `agentctl adv` in five groups, with every old spelling kept
  as a hidden alias so nothing that calls agentctl broke
  (#3351 agentctl-cli-slice2).
  Delivery evidence, naming internals, operations, recovery and chat
  administration are the groups slice 1's help already taught, moved
  rather than reclassified: the Rust top level goes from 87 visible
  commands to 51 including `adv`, 30 chat verbs join the 37 top-level
  ones, and `chat` keeps the reply loop — `reply`, `sent`, `thread` and
  the reads around them — because the caller grep says those are everyday
  verbs, whatever the plan's shorter list said. A family moves intact, so
  bare `adv ops tabs --dry-run` is still the listing, `services` keeps its
  own globals after `services`, and `chat alarm` keeps its positional
  verbs. Python isn't a mirror and doesn't pretend to be: it moves 18
  registered top-level commands and five chat verbs, its listings name
  only what it registers, the four names it refuses by name without
  registering (`pacing`, `tabs`, `services`, `team`) refuse identically
  under `adv`, and the names it doesn't know gain no stubs. One tier
  table per edition drives a prescan, the listings and prefix matching,
  which is what makes the alias guarantee trivially true instead of
  something to prove verb by verb; a table test holds the top level, the
  groups and the chat split against each parser, so the next command
  can't land in no tier.
  Prefixes work inside `adv` and nowhere else, per level and with an exact
  name always winning, since `watch`, `migrate`, `restore` and `grant`
  all prefix siblings; an ambiguous prefix lists its candidates and exits
  2 rather than guessing. An alias prints nothing extra on stdout, ever,
  and its deprecation note reaches stderr only when stderr is a terminal.
  Globals stand before `adv` or after the full verb, with an option in the
  middle refused as a usage error rather than run from the wrong registry.
  Output didn't change anywhere: defaults stay byte-identical, `--json`
  schemas and exit codes keep their meanings, and an error document still
  names the canonical verb. Rendered units, bridge prompts and printed
  exact commands keep the old spelling for this cycle, because a unit
  outlives a binary upgrade and a queued prompt may meet an older binary;
  the readers of somebody else's command line learned both forms in the
  same change instead — services discovery (a bridge's legacy `--state`
  included), the lock holder's canonical verb, the lean hook's exact
  full-name equivalents and no prefixes, and the cross guard, where a
  miss would have been a hermeticity hole rather than a missing name.
  Hidden protocol didn't move, `history` stayed with `tree` and `tail`
  because a session lineage isn't delivery evidence, and the harness
  verbs' help lines now name the harness or mode they apply to, with tests
  pinning the wrong-harness refusals. Alias removal, sugar verbs, a
  human-readable default, new Python stubs and any state or schema change
  stay later decisions.

## [0.44.0] - 2026-12-21

### Added

- agentctl finds its project from anywhere you point it, its help fits how
  people look for a verb, and the core reads carry a versioned JSON
  contract, in both editions and with no command renamed or moved
  (#3350 agentctl-cli-slice1).
  `-C DIR` (also `--chdir`) changes directory for real before the parser
  runs, repeatable and cumulative as `git -C` works, so the existing upward
  `.agentctl` discovery and every relative path start there; it stands only
  before the command, which keeps the lean hook refusing it, and a directory
  that can't be entered is named with exit 2, before `--help`, `--version`
  or a parse error about some later word — a word the prefix scan can't
  place ahead of it (an unknown option, a missing value, `--`, a combined
  `-hC`) leaves the line to the parser, in both editions. Service
  discovery folds a unit's own `-C` chain in the same way and then
  resolves its registry as the command does, from that directory, the
  unit's own `Environment=` and script assignments and its home, with
  `restore-teams` keeping no discovery, so a hand-written nested unit
  isn't attributed to a `.agentctl` that doesn't exist. Printed exact
  commands pin the discovered registry and the Herdr absolute where the
  command ran. The top-level help groups the commands by job with one-sentence summaries read from the parser, lists
  only `-C`, `--help` and `--version`, and leaves every command's own help
  whole; a test holds the group table against the parser exactly, so the
  next command can't land in no group. `list`, `status`, `doctor`,
  `profiles`, `capabilities` and `read` answer `--json` with a schema
  (`agentctl-list/v1` also names the registry that answered, and status's
  schema replaces the record's storage schema in that document only),
  `receipt`, `tree`, `history` and `requests` carry theirs the same way, and
  a runtime failure under `--json` prints one `agentctl-error/v1` document
  beside the same stderr and exit. `read --json` masks token-shaped
  strings in plain terminal text unless `--show-tokens` is given, which
  means a message id in pane text masks too, since the document carries
  no id of its own to protect it. A broken pipe under
  `--json` keeps the plain behaviour rather than printing a second
  document to the pipe that went away. Defaults didn't change at all, because
  live scripts parse `list` and `status` without a flag; a human-readable
  default, `adv` tiering and the no-project error stay later decisions.
  Recount at the base: Rust 91 top-level commands (87 visible) and 15
  families holding 98 verbs, Python 57 registered of which 38 work, and
  nothing is Python-only any more.

## [0.43.0] - 2026-12-20

### Changed

- A validate slot refuses a lane by name, with the routes that
  stand (#3132 slot-type-launch, both editions in the same words).
  Wrkslots now infers the record's type and carries it in the
  `shell-command` reply, so the launch call itself can judge it
  before a record, tab or pane exists, which covers start, the
  root relay line, revive and restart beside Rust's write-sandbox
  and coercion routes. The lifecycle decides it rather than the
  launch: a validate slot can't carry the handoff a plain stop
  requires, wrkslots doesn't salvage its work, and recycle refuses
  it, so supporting the bind would mean redefining the type. The
  refusal names a fresh agent slot for the lane and `wrkslots run`
  at the checkout itself for a command, never at an alias that
  exists only inside its box. The owner bind refuses a validate
  status row too, since a hand-written record can still name one.
  Pairings keep their order: the #3195 landing check runs first,
  and a #3195-era manager that names a landing directory but no
  type keeps launching agent slots, because its own mismatch
  check already proved the type. Type gets no record field, since
  it can't change while a slot stands. Hermetic Git and Eden tests
  are the evidence; no live lane ran.

## [0.42.2] - 2026-12-20

### Fixed

- Agentctl clears the clippy warnings Rust 1.99 and 1.100 raise against it, without raising the declared 1.85 floor. The headless request cap counts with a compare-exchange loop instead of the deprecated `fetch_update`, whose replacement needs 1.95, and the remaining needless borrows, duplicate import, and test-only bool are gone.

## [0.42.1] - 2026-12-20

### Fixed

- A finished Muse lane whose top editor rule carries `ctrl+o to expand` reads idle again in both editions (#3165 agentctl-muse-collapsed-rule), so its queue drains. Quoted and indented lookalikes still refuse.
- A tab-hygiene probe that can't run names the same reason in both editions (`cannot run systemctl: ... (os error 2)`, or the timeout), where Python said only that systemctl could not run.

## [0.42.0] - 2026-12-18

### Added

- The headless wrapper wakes the bridge for the turn it just wrote in
  Rust (#3178 headless-push-events), so a bound or headless agent's
  delivery and reply usually don't wait for the ten-second scan or the
  bound-reader round-robin. The typed event log stays the one durable
  output queue: after a chat prompt starts, a reply block lands, or an
  approval event is appended, the wrapper sends a datagram naming only
  the agent to each discovered bridge of its registry, and the bridge
  runs its delivery scan before it captures the target log and the
  woken bound reader in that round. A lost wake, a bridge that was down,
  or one discovery can't see still delivers and captures through
  startup replay, reconciliation, and the retained polls, and neither
  path can store a reply or save a receipt twice. A headless loop
  notices a wake within its 250 millisecond provider wait, a pane target
  without an output stream within a second, and
  `AGENTCTL_HEADLESS_PUSH=off` turns the notification off without
  touching the log. It lands after the capture fix it needed (#3321
  headless-reply-capture), because a wake that only forced a broken
  scan to run sooner would've earned nobody an emoji; hermetic tests
  cover the events, datagram, coalescing, and named capture, while a
  disposable bound lane's live proof still remains before deploy. The
  Python edition keeps the version and doesn't gain the wake.

## [0.41.1] - 2026-12-17

### Fixed

- Converting an interactive Claude Code lane to headless no longer races
  the process `stop` never waited for (#3194 headless-session-writers).
  Closing a pane isn't a death certificate: the native process runs in
  its own systemd scope, catches the hangup, and held `--session-id`
  through a headless start made 125 ms later, whose wrapper refused a
  second writer five times and burned the unit's whole start limit.
  `stop` now waits up to a minute after the close for the pinned harness
  and every writer of the sessions the record names, and reports what
  the kernel proves as `harness_exited`, in both editions. A headless
  start resuming a session preflights the same writers before any
  record, directory or unit exists, waits briefly, and then refuses by
  name with each writer's pid and program, signalling nothing, because
  a session somebody is legitimately using looks exactly like a
  lingering one. A wrapper guard that still refuses records the reason
  in `headless-refusal.json` beside the record, and the failed start
  falls back to that file while keeping journalctl's stderr, so a host
  whose journal isn't readable by the unit's own user no longer answers
  "(no journal lines)". Codex and unknown TUIs keep the stop they had.

## [0.41.0] - 2026-12-17

### Added

- `!nobots` anywhere in a chat message keeps it from the bots (#3171
  chat-nobots-token). The bridge makes no request for a tagged message,
  adds neither an acknowledgement nor a rejection reaction, posts no
  answer or notice, changes no binding and delivers nothing, whoever
  sent it and whether outbound is on; the cursor still moves past it.
  The spelling is exact and lowercase and the character on either side
  must not be a Unicode letter or digit or `_`, so `!nobots.` counts
  and `!nobotsx` doesn't, and quotes or code around it don't change
  that. Live batches, a rescan and a gap's backfill all end at the same
  admission in Rust, while the Slack and Discord providers drop a
  tagged post earlier too, since a stranger they'd reduced to a
  textless rejection would otherwise still get a reaction. Python's
  single-coordinator bridge honours it on its poll, its reconciliation
  and its stream. A listed relay peer is the one exemption, because its
  signed envelope can quote the token as prose, and `chat open-thread`
  refuses tagged text before it posts. `!help` lists the token with its
  boundary. Editing it into a message afterwards does nothing.
  chat-subscription 0.1.1 holds the one Rust copy of the rule, with
  chat-subscription-slack 0.1.2 and chat-subscription-discord 0.1.1
  calling it.

## [0.40.0] - 2026-12-17

### Added

- Pi runs as a pane, headless over RPC, and as an agentcloud driver in
  the Rust edition (#3126 agentctl-pi-driver, #3128
  agentctl-pi-headless), with structured model and effort, assigned
  sessions, exact transcript receipts, turn ends and latest model from
  its transcript, and steering, interrupt and compaction over RPC.
  Headless approvals never wait, because Pi asks nothing before tool
  calls and extension dialogs are cancelled at once, while a pane
  question can still park a turn and the profile listing says so. A
  provider error ends the turn as a typed error rather than a success.
  Python lists and checks Pi profiles and refuses to launch them.
  Harness switch and replace refuse Pi by name, and the harness
  support matrix names each row a live run still owes.

## [0.39.2] - 2026-12-17

### Fixed

- A pending Codex goal the thread already holds exactly is filed
  delivered with `native_goal` proof and never retyped, because a
  redundant `/goal` opened the Replace picker over every prompt behind
  it (#3180 codex-goal-pending-retype). Any doubt still types as
  before, the working wait confirms its own picker even when a
  pursuing lane reports working at once, and `prompts`/`answer` take
  the narrow-pane picker whose option descriptions wrap or are cut,
  while near misses and quoted pickers keep their refusals. Ordinary
  followups behind an idle-gated goal deliver while the pane works
  instead of waiting for it, with `status` naming the
  `head_of_line_block` and the watcher reporting a stale held slash
  once per hold. Both editions carry all of it.

## [0.39.1] - 2026-12-17

### Fixed

- A bound headless agent's fast answer reaches the thread, and its
  delivery emoji follows (#3321 headless-reply-capture). Capture judged
  transcript blocks against the moment delivery was confirmed, but a
  headless wrapper can finish a whole short turn before the submit call
  returns, so an answer written seconds earlier was discarded without
  even counting as a capture miss. Attribution now runs from delivery
  start, which still excludes anything written before the prompt could
  have been seen. The submission check also counts the wrapper's own
  `started_at` and transcript-recovery stamps, because a bound headless
  agent under a TUI target reaches that check rather than the target's
  receipt-when-started path.

## [0.39.0] - 2026-12-17

### Added

- A delivered receipt grades what proved it (#3160
  delivered-transcript-proof). Three sends a recipient said it never
  saw were in its transcript as user turns all along, but the receipts
  answered with no evidence at all, because the screen path
  short-circuited past the transcript and threw its own evidence away.
  A confirmed record now takes one positive look at the harness's own
  transcript before it closes (Claude Code, Codex and Muse, Rust
  edition), and every processed record carries `delivery_proof` —
  `harness_transcript`, `screen` or `lifecycle` — with the words
  behind it, in both editions. `agentctl receipt` prints that grade
  beside `transcript: proved|unproven`, and only the first kind earns
  a plain "no" on resending; the others say "no blind retype", since a
  miss is unproven rather than disproved and the prompt is never typed
  again on one. Older records grade by the stamps they still carry,
  including the screen-region rescue that rides in `transcript_proof`.

## [0.38.3] - 2026-12-17

### Fixed

- The watch hooks-trust sweep skips records that have no pane (#3159
  hooks-trust-pane-only). `watch` runs the sweep over every registered
  name and the sweep judged only the harness, so a headless Muse lane
  passed the check and then failed with "it has no pane", which put a
  `hooks_trust` problem in every pass for a healthy lane. The sweep
  now asks for a Muse pane before it takes the lifecycle lock, and
  again under it: headless, cloud and turn-runner records are silent,
  adopted foreign panes stay excluded, and a malformed record still
  reports. This is Rust-only, since the watch sweep is.

## [0.38.2] - 2026-12-17

### Fixed

- The durable writer's directory sync follows a linked directory
  (#3158 team-pin-symlinked-bridge-state), as its temporary and rename
  always did, so the writer keeps no second copy of the trap that
  0.38.1 fixed in discovery. Entries and temporary cleanup keep
  refusing links, and no ownership check lands on a sync that callers
  also use for an unowned parent.

## [0.38.1] - 2026-12-17

### Fixed

- `services team-pin` carries a bridge's outbound helper when the unit
  names its state through a link this user owns (#3158
  team-pin-symlinked-bridge-state). `chat migrate-state` leaves that link
  at the old path and the bridge follows it, but services discovery kept
  the unit's spelling, so the durable write renamed `bridge.json` into
  place and then failed with `Not a directory` while syncing the link
  itself. Discovery now resolves the state exactly as `--bridge-state`
  does and leaves the unit as written. A linked `bridge.json` is still
  refused, at the census and again under the state lock, and
  `ROLLBACK.sh` replaces a planted leaf rather than writing through it.

## [0.38.0] - 2026-12-17

### Added

- Tier0 status notices (#3131): finished turns and threshold idle
  notices coalesce into one daemon digest per recipient, released
  to an idle recipient after one quiet minute or a 30-minute cap,
  with deadlines ordering eligible work below absolute tier3 and
  spacing never waived. Queued copies are revalidated before a
  drain, telemetry logs the releasing gate, and notices now say
  `[agentctl daemon]` while historical parsers accept the old
  prefix.

## [0.37.1] - 2026-12-17

### Fixed

- Headless Muse sessions get their workspace (#3154
  headless-muse-workspace-roots). The wrapper ignored the agent's
  directory when it opened a `muse serve` session, and the serve
  process's own directory doesn't stand in for it, so a fresh lane ran
  with no workspace tools while status and doctor called it healthy.
  Canonical `workspaceRoots` now travel on `session/start` and on every
  turn, since `session/resume` can't carry them and the turn repairs an
  older session in place. A fresh serve session that still reports no
  workspace is refused rather than called ready.

## [0.37.0] - 2026-12-16

### Added

- `agentctl replace NAME --file brief.md` gives a finished lane a new
  task in a fresh session (#3137 agentctl-replace-new-task). The old
  session ends and the lane relaunches in the same pane, tab and slot, on
  the same harness or another through `--profile`, with the brief as its
  first prompt. Replace means what deleting and starting new would mean,
  so chat bindings and children don't follow without `--keep-bindings`, a
  lane that isn't idle refuses unless you wait or force it, and prompts
  queued for the old task need an explicit policy, arrivals during the
  idle wait included. `--name` renames the lane for its new task, and
  rename now supports Muse panes in both editions. A slotted lane's slot
  recycles through wrkslots by default, caches kept, cruft archived and a
  fresh branch at the exact base commit the journalled plan pinned;
  `--keep-checkout` leaves the tree as it is, and a slotted rename needs
  the recycle. The slot is preflighted under the exit's own
  idle-and-empty-queue proof, a crashed recycle recovers through its typed
  journal, and no other operation's journal is ever recovered for it: the
  journal's target has to match the plan the replace recorded, whole,
  while a journal status couldn't name a slot for, or couldn't validate,
  refuses instead of disappearing. A prompt arriving inside the exit's
  flap check goes back to the wait rather than refusing, and a preflight
  refusal names the prompts already cancelled. The
  Python edition refuses `replace` by name, because it has no same-pane
  reuse, and the journal fence is Rust-only for the same reason.

## [0.36.0] - 2026-12-16

### Added

- An Eden slot lane works in its checkout (#3195
  agentctl-eden-slot-launch, first slice). Wrkslots names the mount
  and the landing directory, and agentctl records that directory
  with the slot path and any `--slot-checkout-alias`, because revive
  and restore used to assume the cwd sat under the slot; restore
  derives the slot from that path, and coordinator turnover carries
  the alias to the replacement. Cgroup is the monorepo candidate and
  gives limits with no file-system confinement at all. Userns keeps
  the view and may bind an existing empty host directory as the
  alias, while the masked backing store means Sapling commands that
  read the store still don't work there. Root refuses an Eden slot in
  agentctl before a record or pane stands. The coercion that can save
  such a launch belongs to the Rust edition alone, since only it
  implements `write_sandbox`: a harness with no root relay runs under
  userns when the project says root — Muse has a relay, so it keeps
  root and meets the refusal — and wrkslots keeps root printable for
  exactly that. Python used to warn once about the key and then launch
  unboxed, so it now refuses a profile declaring `write_sandbox` by
  name at start and on revive, as it already did for `masked_paths`.
  A `/tmp` alias, a missing or dead mount, a reply landing somewhere
  other than what was asked for, and a slot manager that names no
  landing directory all refuse just as early, rather than starting a
  lane in its slot. Both editions carry the Eden launch itself, the
  coercion excepted and the Rust slot manager's loader included, and
  older records and launch specs still read; an older Eden record
  refuses revive with the way out instead of a changed-mapping
  message, root included.

  Hermetic tests are the whole evidence, and Muse runs in them:
  cgroup at a mount outside the project, a userns alias replayed
  across two revives, and the early refusals, beside a real coerced
  write-sandbox launch of a non-relay harness in Rust and Python's
  refusal of that key. No live Eden lane has
  run through this route, mount-sandboxed monorepo work isn't
  supported in any mode, and the daemon stays outside the slot's caps
  (#1423). The matrix therefore gains a partial Muse cell that says
  exactly that, and it leaves Claude Code and Codex unproven.
## [0.35.1] - 2026-12-16

### Fixed

- Incomplete pacing evidence reads as uncertain (#3131
  message-pacing). Only absence reads as empty: an unlistable
  telemetry directory fails the report by name, and a held outcome
  is uncertain when the archive census or a queue search couldn't
  see everything, unless two copies already prove ambiguity. Joins
  cover the six item lanes and failed archives in live and archived
  queues under the same identity bar, and coverage reconciles
  conflicting rows, skipped files, and day files outside the window.

## [0.35.0] - 2026-12-16

### Added

- `agentctl pacing` reads pacing telemetry back (#3131
  message-pacing). It groups repeated judgements by registered
  recipient and message id, joins held messages to live or archived
  delivery receipts, and reports total queue delay and
  rolling-minute burst size by sender, recipient and tier, with
  malformed, unjoinable, conflicting and ambiguous rows counted in
  the open. Telemetry moves to day files pruned after 90 days, and
  the legacy single file still reads. The Python edition refuses the
  command by name.

## [0.34.2] - 2026-12-16

### Fixed

- Pacing telemetry and budget reminders name the registered
  recipient, not the harness kind a pane target carries (#3131
  message-pacing). A drain that can't name a registered lane still
  spaces prompts and writes no pacing rows. The enqueue stamps also
  take the pacing lock once, since locking it twice inside one
  struct literal hung every managed enqueue on itself.

## [0.34.1] - 2026-12-16

### Added

- Pacing telemetry rows carry the message id and queued time, so a
  reader can join a held judgement to its delivery receipt.

## [0.34.0] - 2026-12-16

### Added

- Message pacing (#3131 message-pacing), first slice: Rust watcher
  drains space tier 1 updates and tier 2 blockers, which carry a
  reason, while owner directives proved by bridge or console
  provenance never wait. No flag claims owner standing, though the
  provenance shapes stay as spoofable as the queue ordering they
  came from. An exhausted owner budget reminds the recipient lane,
  or a stamped agent sender, once per calendar hour through the
  watcher digest. Spacing delays rather than coalesces; the plan
  lists what remains.
## [0.33.0] - 2026-12-16

### Added

- A chat event sink may opt into `short_refs.snapshot`, the whole
  short-reference document of one channel, so a reader that doesn't
  share the bridge's disk can resolve `:thread:` and `:email:`
  references (#3196 chat-short-refs-push). The running bridge's
  publisher offers it on its first check, when the published file
  changes, and again every five minutes of loop progress; whole is
  what makes a queue with age and count bounds safe for it, since a
  dropped snapshot is healed by the next change or heartbeat and
  retirements come along for free. There's one record per channel,
  configured channels first and then any channel the document
  retained, an empty channel sends an empty document, and each
  record is built field by field from the known v1 fields, so no
  text, sender, request key, token or unknown key can ride in it. A
  missing file is rebuilt once, a damaged one offers nothing and
  advances nothing, and a record past 1 MiB or an entry outside its
  bound logs and queues nothing rather than truncating. Queue proof
  proves a snapshot whole before a worker posts it, and a snapshot
  never waits for the dropped-count lock. Nothing changes by
  default, and no sink asking for snapshots means the publisher
  does no work at all. **Deploy order:** the consumer first, then
  the bridge build, and only then the sink entry plus a restart,
  because an older bridge refuses a kind it doesn't know and turns
  every sink in the file off. Rust only, as with every event sink,
  and the consumer is owed; no live sink is configured by this
  change. No harness cell moves.
## [0.32.0] - 2026-12-16

### Added

- `doctor` names a bridged team whose agents can't load the chat
  skill (#3136 chat-skill-link-check). When discovery proves a chat
  bridge serves a registry named `.agentctl`, both editions check
  `.agents/skills/agentctl-chat` and `.claude/skills/agentctl-chat`
  under the team root beside it, and each path that isn't a link
  resolving to a directory whose `SKILL.md` names `agentctl-chat`
  gets a `chat-skill-link` row under `registry` that makes the report
  unclean. The row's `problem` separates `missing`, `not-a-link` for
  a copy that would go stale at the next update, `broken-link`,
  `not-the-chat-skill`, and `unreadable`, and its `remedy` names the
  links to make. A valid user-level link covers a team path that
  doesn't exist — the shared user agents directory or Codex's or Muse's own for the agents path,
  Claude's for its own, resolved the way the skill installer resolves
  them — while a bad user link is named rather than called missing
  and a wrong team path isn't excused, since it can shadow the user
  one. Setup's shape and two real directories are both
  clean, an unbridged team and a registry that isn't a team's owe
  nothing, and a bridge discovery can't see isn't covered, so the
  setup skill now links the skill when chat is connected and verifies
  both paths itself. Existing bridged teams with neither form will
  read unclean until they add a link. No harness cell moves: the check
  reads the team root and doesn't branch on a harness.
## [0.31.0] - 2026-12-16

### Added

- A replaced coordinator's span counts again, and the lanes an earlier
  replacement stranded have a supported repair (#3129
  direct-report-cap-guidance). Nothing rewired a replaced coordinator's
  reports, so a live registry could show seven running lanes in the tree
  under a designated coordinator whose counted span read zero, every lane
  carrying an earlier generation's token. Every replacement now reaches one
  seam — a plain set, a handover, `stop --handover-to`, health turnover's
  same-name replacement, and `--as-coordinator` — and the set rewires the
  reports the old generation's tokens prove before it writes the designation
  under the same locks. A lane from before a revive or a rename moves with
  the rest, stopped lanes included, while unowned and other-registry lanes,
  a sub-coordinator's reports, and the old coordinator itself keep their
  edges, and a replacement over the cap warns rather than refusing. Where
  the rewired edges would leave the new root in a raw cycle — a nested lane
  promoted over its own sub-coordinator — its own manager edge clears first,
  because the effective tree would hide the cycle while the split commands
  refused. `agentctl coordinator repair-reports [--from OLD] [--apply]`
  covers what is already stranded: the default is a dry-run audit that takes
  no lock and writes nothing, and `--apply` rewires only edges naming that
  coordinator and this registry with a token no readable record answers to,
  clearing the coordinator's own edge where the repair would close a cycle.
  `--apply` refuses while any record is unreadable, since that record might
  answer to a stale token; the audit still names the set beside it. Cap
  arithmetic still does not change, so a success also warns in both editions
  when at least three live tree children hang under a manager without
  counting, named whole with the repair commands where some are stranded. No
  harness cell moves.

## [0.30.1] - 2026-12-16

### Fixed

- `org move` no longer leaves a raw cycle the effective tree hides
  (#3135 org-move-team-speaker). Making the tree's own picture explicit
  could close a cycle through the coordinator's ignored manager while
  every effective parent already looked right, so the read-back passed
  and `manage`, `delegate`, and `--takes-reports` then refused the split
  the warnings print. Planning now stops only when the effective parents
  match and no requested or written chain reaches a cycle, pinning the
  wrong edge as `coordinator-edge` or `raw-cycle`; a reshaped cycle, a
  lane attached under one, and a repeat over the current root all come
  out normalized, while a disconnected cycle stays untouched. The
  read-back compares recorded managers and rejects a touched cycle
  directly, so a planner bug can't pass on the effective picture alone.
  Org writes also take the one global lock order — binding, designation,
  sorted lifecycle, identity, then the cap leaf — so a tree move can't
  deadlock against a coordinator replacement or report repair, and the
  shared designation write states that report rewiring belongs in a set,
  never there. The speaker guides now say plainly that the grant gate
  isn't a boundary against same-user processes, and that a stale grant
  becomes current again if the granting root generation returns. No
  harness cell moves.

## [0.30.0] - 2026-12-16

### Added

- `agentctl org` moves the control tree without losing who reports to
  whom, and it names team speakers (#3135 org-move-team-speaker).
  `org move --root NAME` inserts a new root above the current
  coordinator, which keeps every implicit and explicit report, while
  `org move NAME --under PARENT` moves one subtree; `--dry-run` prints
  the before and after trees and writes nothing at all, and a real run
  re-plans under its locks, writes pins first and the designation last,
  and reads the complete registry back before it calls the move done.
  Ambiguous cases refuse by name, a report the plan would pin over a
  manager in another registry is never pinned, and stale, malformed,
  self, and cycle-cut reports are pinned with their reason. The
  `--under` form follows manage on the direct-report cap, while pins
  and `--root` only warn because counted spans jump without the
  effective team growing; restore.json, chat bridges, and watcher units
  are warnings rather than edits. `org speaker grant|revoke|list` is the
  explicit, revocable, root-granted lieutenant who may speak for the
  team, shown in `tree` in text and JSON with stale grants marked stale.
  The grant names the root generation that made it, so a revive keeps it
  and a new root makes it not current, and the list agent-teams shells
  carries no raw token. Revocation does not recall mail already in an
  outbox. The Python edition refuses `org` by name, and MCP gains no
  control command. No harness cell moves: org reads and writes registry
  records without driving any harness, so every harness and mode takes
  the same path.
## [0.28.3] - 2026-12-16

### Fixed

- `!who` charts the current agent's subtree alone (#3197
  chat-who-subtree). Admission scoped a chart only from a thread
  binding, so a channel or an unbound thread printed the whole
  registry even though the bridge knows which agent a message there
  belongs to, and a bound thread carried the whole chain above its
  agent. Admission now always names a scope — the binding's stored
  name and token, else the bridge's own target — and the chart holds
  that agent and its subtree, with the this-thread marker only on a
  bound root. A binding nothing answers to still answers
  bound-missing rather than widening, while a bridge target that
  isn't registered keeps the whole registry and names the missing
  target first, since the owner still needs a chart to find agents
  in and a silent fallback would look like the old unscoped chart.
  A cycle inside the subtree keeps
  its header and back-edge leaf; one outside it doesn't print,
  though `!who NAME` still reaches it. The footnotes print as their
  own paragraph after a blank line, because prose written straight
  after a list continues its last item, which folded `Details:`
  into the final agent's line and did the same to the collapsed,
  unchecked-bridges, `Sub-team:` and `Inspect:` lines. Rust-only,
  as `!who` already was, and no harness cell moves.

## [0.28.2] - 2026-12-16

### Fixed

- `!who` places every lane by the control tree, so a manager edge
  that doesn't resolve no longer flattens the channel chart, empties
  the coordinator's own thread, or duplicates a coordinator who has
  a parent (#3127 chat-who-effective-tree). One display-parent map
  now feeds roots, bound scope and ancestors, report and collapse
  counts, team membership, and detail: the designated coordinator
  roots the chart, a lane with no usable edge hangs under it, and
  its former ancestors keep their chain below it. A disconnected
  `managed_by` cycle keeps its header and back-edge leaf and stays
  outside the coordinator's sub-team, a stopped manager whose
  record is still registered keeps its reports, and sibling order
  still ranks only resolved edges. `!who NAME` names the actual
  cause when an edge didn't count, a same-name different generation
  included, instead of claiming the manager is outside this
  registry or stopped; it prints no token and repairs nothing. The
  `· pinned` legend line is gone, since the marker says what it
  means. Pinned classification reads the display tree too,
  so a liaison whose only raw report is the coordinator no longer carries
  the manager marker; that's deliberate, since the marker describes the
  tree shown. Rust-only, as `!who` already was, and no harness cell moves.

## [0.28.1] - 2026-12-16

### Fixed

- The direct-report cap tells a full coordinator how to create the
  sub-coordinator that fixes the shape (#3129
  direct-report-cap-guidance). A refusal used to print only a
  `delegate --to SUB` command with the first one or two reports, yet no
  such agent need exist and a plain start of one refuses for the same
  reason, so the one command that could work was the one left out. Every
  cap refusal and the warning at 6, in both editions and on every path
  that warns, now print one start that creates a sub-coordinator taking
  a fitted counted subset, beside the same subset delegated to an
  existing live sub-coordinator with room. The start names its manager
  explicitly and leaves the launch choices to the operator, the subset
  is sized to leave both managers inside the cap and room for what was
  refused where one start can, and where no single start can fit it says
  so instead of printing another refusal. A refused
  `start --takes-reports` keeps the caller's names and corrects them to
  the nearest count that fits. The same text names the other way out,
  widening an existing lane whose context matches: `set-effort LANE
  ultra` for a Muse or Codex lane, then one bundled brief telling it to
  use its own internal subagents or dynamic workflows and report one
  summary, with no Claude Code ultracode switch printed while #2924 is
  open. Cap arithmetic does not change: unowned
  and stale-token lanes still count for nobody, and the issue records
  what that leaves uncounted after a coordinator is replaced. No harness
  cell moves.

## [0.28.0] - 2026-12-15

### Fixed

- `services team-pin` moves a bridge's outbound helper with the bridge,
  and only the pinned snapshot's canonical file counts as on the pin
  (#3109 team-pinned-agentctl). The census used to accept the team's
  `current` link and the guide told operators to point `bridge.json` at
  it once, but the bridge seals its helper at startup and refuses a path
  with a symlink in it, so that bridge read converged and couldn't
  restart; `current` flips after the restart in any case. A helper the
  snapshots own — a snapshot, this team's links, this unit's services
  link, a pruned old snapshot included — is now drift the apply repairs
  inside the bridge's transaction, backed up and checked against the
  census, changed under the state lock after a transient bridge stops or
  just before a unit-file bridge restarts, proved by the new bridge
  starting, and put back as a real file before the old unit starts when
  anything fails. A current bridge restarts for the helper alone, a skip
  writes nothing, and drift after the refresh holds `current`. Helpers
  the snapshots don't own stay uncovered with the canonical path named, a
  warm worker is named outside the pin, standing authority that pins
  `bridge.json` by digest blocks the move, and prune keeps the snapshot a
  helper names. **Breaking:** the team-pin report replaces
  `outbound_on_pin_or_current` with `outbound_on_pin`,
  `outbound_managed_drift`, `outbound_target`, `outbound_warm_socket`,
  and a top-level `outbound_drift`; helper arguments still never reach a
  report. No harness cell moves.

## [0.27.0] - 2026-12-15

### Added

- `agentctl services team-pin` deploys one registry from the commit
  its harness repository pins, without touching another team or the
  global binary (#3109 team-pinned-agentctl, first slice). The
  committed submodule gitlink is the only version it accepts, so
  there's no revision flag and a rollback is a committed gitlink
  revert, proved with replace refs off and submodule ignore settings
  overridden. Status is a census that writes nothing of its own,
  `--declare` writes `REGISTRY/team-pin.json` only, `--build` builds
  the exact snapshot, and `--apply` builds, re-proves the pin, the
  marker, and the snapshot under the refresh lock, declares,
  refreshes only that registry's units bound to this host, censuses
  again, and flips `ROOT/teams/KEY/current` last when every in-scope
  unit passes in process as well as definition. Turnover reads the
  marker in planning and in its fresh per-unit check, holds a
  `restore-teams` unit under any listed team's marker, and judges
  active daemons by their process, while watch repair keeps working,
  because the marker isn't `turnover.pin`. Snapshot reuse proves
  files and hashes, team links block before units move, and inactive,
  unreadable, cross-team, and unknown units block by name until
  `--allow-uncovered` names each one. Prune keeps every team's
  current and previous and fails closed on team state it can't prove. The snapshot
  still carries agentctl and Slack only, and every report names the
  other tools uncovered. Rust only, as with every services command.

## [0.26.0] - 2026-12-15

### Added

- In-place harness switch covers distinct local Muse, Claude, Codex and
  agy TUI pairs in the Rust edition (#3090 agentctl-harness-switch-in-place):
  exact token, journalled exit under the lifecycle lock, composer-draft
  refusal, observed fresh-session capture, and the same name, pane, queue,
  slot and chat bindings. Capture retries after the handoff under the
  lifecycle and identity locks, with the duplicate-owner guard the start
  path uses, so a late rollout a peer already binds isn't claimed; the
  handoff journal moves under the live token before any owed work starts.
  The draft refusal and exit lock also apply to plain restart and the
  gentle team shutdown. Agy directions are fake-tested only; no real agy
  proof exists yet.

## [0.25.1] - 2026-12-15

### Fixed

- `watch` and `watch-agents` drain a queue holding only `inflight/` items
  (#1434 inflight-only-queue-recovery). Every pass used to skip an agent
  with nothing pending, and recovery runs inside the drain, so an item a
  dead drainer claimed waited in flight until an unrelated send touched
  the same queue. The selection now lists `inflight/` too and lets the
  existing drain judge the claims under the delivery lock: a dead
  claimant's item is quarantined as possibly submitted and never retyped,
  a live claim stays with its owner, and an item whose stamps prove no
  input began returns to pending and is typed by the same pass. Each
  `queue_drains` row gains `inflight`, `inflight_remaining`,
  `quarantined`, and `reclassified`, and `--check-only` reports the
  inflight items without changing anything on disk. Rust edition; the
  Python edition refuses `watch` and `watch-agents` whole, as before. No
  harness cell moves.
- The row's `typed`, `quarantined`, and `reclassified` figures come from
  the drain results themselves, retry included, instead of filenames
  observed around the drain. A filename can't say which drain put it
  there, so a recovery the transcript then proved delivered used to count
  as typed by a pass that sent no input, and an earlier filing under the
  same id counted the same way. A drain result now names its
  reclassifications apart from what it typed, an item recovery quarantined
  and the transcript then proved leaves the quarantined list, and a drain
  that probes again keeps what its earlier probes settled.
- A remaining claim is judged by its age and by why the drain left it
  there, so a young live claim doesn't make its queue unhealthy while a
  stuck one does. Each row carries its remaining claims' ages, the bound
  those ages are judged against, and the reason — `check-only`, `drained`,
  `blocked`, `lock-held`, or `unjudged` — taken from the last drain the
  pass made, retry included. A claim fails its row past ten minutes
  whatever the reason was, so a blocked recovery and a lock another
  delivery kept are covered along with a stuck owner, and a claim the pass
  couldn't judge fails at once instead; a lock another operation kept
  isn't one of those, because the flock proves a live holder. Ten minutes
  isn't the pending stale threshold even though the two share a default,
  and the held-queue notices stay separate, so they don't fire for a claim
  that's simply in flight. The bound judges reports only, so recovery
  never takes a claim from its owner because of its age.

## [0.25.0] - 2026-12-15

### Added

- Bound-thread agents are harvested like the bridge target where the
  service has just proved a reader and a readable source (#3073
  bound-thread-reply-reader), so those prompts give the `CHAT_REPLY`
  marker lines. The service syncs before it composes prompts; a missing,
  unreadable, ambiguous, starting or over-limit agent, an incomplete
  registry, a stopped pane with no transcript, a conflicting headless
  log, and a refused screen and transcript each give the explicit `chat
  reply` command instead, never marker lines ahead of a reader. At most
  64 readers exist, a sync discovers eight transcripts, a poll or tick
  captures eight readers and a capture-miss step walks eight, each in
  round-robin order that survives a restart; one ten-second deadline ends
  a reader's lock, screen, history and queue waits, while typing, cloud
  sends, headless control calls and publishing keep their own timeouts. Capture is scoped to the
  binding each request held at sync and judged again under the state
  lock, transcript reads are bracketed by the record, and the manager
  refuses a replacement under the resolved name, so a rebind or
  replacement during a poll captures and types nothing for the wrong
  agent. Nothing is typed to a stopped or paused agent. Idle reminders
  and mid-turn notices stay target-only. A stale sources document is
  replaced on restart, unreadable requests stop the pass, and health
  degrades on unreadable sources and either conflict, with capture
  misses counted apart from late continuations. Operator-forced
  command-only replies still capture nothing. The Python edition has no
  bound threads, so only its version copy moves. No existing-thread bind
  command was added: `chat rebind-thread` (#3058 chat-rebind-thread)
  already covers it.

## [0.24.0] - 2026-12-15

### Added

- `chat deregister` silently archives one readable, stopped,
  discovered bridge on the same filesystem (#3085
  chat-bridge-deregister). A dry run creates nothing and proves a
  digest-pinned plan of claims, open work, queue rows, discovery
  evidence, restore units, and alert opt-out words; apply re-proves
  it under the runner lease, exclusive mutation gate, and state
  lock, journals before any queue write, tombstones only
  unprotected queue IDs, renames with no replacement to
  `REGISTRY/archive/bridges/BRIDGE-ID` by default, and removes only
  recorded claims. Every ambiguous queue refuses; there is no force
  and no undo, and nothing is posted or contacted. A journal fences
  mutations in both editions. While a claim stands, discovery and the
  watcher name an incomplete one as down and a complete or unreadable
  one as unchecked, claims naming two registries included; only a
  completed, unclaimed archive is quiet. A watcher episode is keyed
  by the deregistration ID, so an archive and a new bridge at its old
  place come due apart, and `list` and `!who` name the bridges their
  ordering could not judge as `unchecked_bridges`.
  The Python edition refuses the command with exit 2, but its chat
  mutations take the same shared gate for the whole operation. No
  harness cell moves.

### Changed

- `chat retire` now shares deregister's queue derivation, whose
  reachable tokens reach wider than the old display resolution
  (#3085 chat-bridge-deregister). Retire may therefore refuse a
  prompt as typed, demand `--force`, or tombstone a queue it
  previously did not see. Unreadable registry, archive, or journal
  evidence is an unknown queue row, so retire may demand `--force`
  where it previously saw absence. Archived headless, cloud, and
  single-file rows are unknown too, and the registration recheck
  before a tombstone compares the adapter as well as the token.
- Plain `chat alarm` status and ack separate a saved episode, no
  in-bridge warning episode saved, and a record that cannot be read,
  as `episode_state` `present`, `absent`, or `unreadable`. None of
  them says that no requests or messages are held. An unreadable
  status or ack exits 1, and an absent ack refuses at 1.

## [0.23.1] - 2026-12-15

### Fixed

- The chat capture-miss watch speaks only for a request its own bridge admitted and still retains, so a bridge no longer warns its owner that another bridge's reply was not sent when both read one agent's transcript (#3093 foreign-marker-miss). A marker naming no retained request, such as a foreign, retired, unknown or guessed ID, earns no warning, no coordinator notice and no health entry, with or without an alias range; an unassigned number outside the range also continues no transcript run here. A genuine miss for a retained request still posts from the transcript or warns once, including an answered request's continuation and a forced command-only block, and `chat reply` still refuses an ID no retained request was given. Rust chat only; the Python version copy moves with it.

## [0.23.0] - 2026-12-15

### Fixed

- Bridge units pin the absolute Herdr binary the installer resolved, and
  a permanent startup failure stops instead of looping (#3094
  bridge-herdr-path). `install-units --bridge` renders
  `--registry REGISTRY --herdr-bin PATH` through the same path validation
  as every sibling unit, so the user manager's `PATH` no longer decides
  whether a bridge starts or which client it drives. `chat run` exits 78
  by type when the binary an interactive target needs is proved absent or
  not executable by this user, or when its configured target's record
  directory is absent under a registry that lists, a dead alias included,
  after a waiting rebind and repoint. Both bridge templates carry
  `RestartPreventExitStatus=78`. The watch reports a 78 service failing
  with its manual remedy and makes no start that could clear its limit,
  under `Result=start-limit-hit` as well as `Result=exit-code`, since that
  is where a unit without the policy lands within about a minute; a
  schedule-broken timer and the herdr duty honour it beside unit repair. A
  down server, a gone pane, a corrupt record, an uninspectable binary, a
  registry or `agents/` directory that is absent or cannot be read, and a
  queue with no record yet stay exit 1, since a mount that is not up yet or
  a creation in flight looks that way. A binary swapped mid-run retries in
  process, and headless and cloud targets gain no new Herdr requirement.
  Boot restore still tries each configured unit once.

### Added

- A bridge install warns when the destination's services drop-in shadows
  the base command, on a dry run too, and names the one-line drop-in edit
  (#3094 bridge-herdr-path). Refresh preserves commands rather than
  inventing arguments, so a reinstalled base alone cannot migrate a
  refreshed bridge, and removing the drop-in would lose its services
  link and plugin home. A drop-in that cannot be read is named unchecked.

### Changed

- **Breaking Rust API** (#3094 bridge-herdr-path; minor below 1.0).
  `AdapterErrorKind::ExecutableMissing`, `AgentError::UnknownAgent` and
  `ChatServiceError::Config` are new variants, with `EXIT_CONFIG` and
  `ChatServiceError::exit_code` beside them. Ordinary commands keep
  their exit codes, and a registry that cannot prove a record absent
  now says so instead of calling the agent unknown. The Rust edition owns
  `install-units`, `watch` and this `chat run`; Python refuses the first
  two and only its version copy and shared guide move.

## [0.22.0] - 2026-12-15

### Added

- Budgeted cloud journal health (#3100 agentctl-rescue-agent):
  suspicious cloud lanes get at most two journal tails per pass,
  reported as turn and typed cause with no episode or effect. The
  tails run in the sweep itself under one shared budget, rotate
  across lanes from a stable order, and the cursor advances only
  for tails actually spent, so ordinary passes reserve no sweep
  time they won't use.

### Fixed

- Cloud health verdicts distinguish stopped, paused, failed and
  unknown lanes without duplicating the coordinator. An open cloud
  journal run wins over a stale outcome, only exact failed or
  error outcomes type a failure, a waiting journal stays unproven
  rather than working, and run closure uses only the validated
  run id from frames that carry their sequence and outcome.
- Cloud evidence decides cloud coordinators, while lifecycle
  observation states win the merge: stopped coordinators stay
  expected, stopping ones stay unproven and spend no tail, and
  turnover always needs typed journal or lifecycle proof, never
  unreachability alone. Cloud rows neither wake the monitor nor
  qualify it, a cloud coordinator wakes with its one row and earns
  the first journal tail, and record tokens never leave the health
  check.
- Journal tails recheck lifecycle and record session after
  reloading the record, and they run only for running or starting
  records. Assembly squashed the lane's eighteen intermediate
  version entries (0.10.4 through 0.11.16) into this one and
  renumbered it by landing order.

## [0.21.0] - 2026-12-15

### Changed

- Headless Muse honesty (#3091 headless-muse-honesty), the five
  misreports an audit found before any missing feature. **Breaking
  for exit-code readers:** a headless `send` exits 75 pending, 76
  possibly submitted, 65 cancelled and 1 unknown, where every one of
  those used to exit 0; `--queue-only` pending stays 0. `processed/`
  alone earns `delivered`, and `QueueResult` gains `cancelled` and
  `unknown` outcomes beside an `unknown` list, in both editions'
  document shape.
- An interrupt names the exact turn the harness reported started,
  and only that turn's completion ends it: compaction fabricates no
  turn, another turn's completion — a cancelled one included —
  clears nothing, a duplicate or unnamed completion while idle
  ends nothing, a turn that failed before it started files its
  written input at once with its typed reason, and an unnamed
  turn names none. No turn running refuses on every adapter, a host
  JSON-RPC refusal reaches the caller whole, and a refused console
  follow-up refuses the whole request before the interrupt is sent.
  Delivery waits for the answer: a refusal cancels the
  `/interrupt MSG` follow-up untyped and holds nothing, while a
  silent harness, or one that exits after the interrupt reached it,
  releases the durably queued follow-up as unknown (#3045). Claude
  Code's control request and the exec relay name no turn, as before;
  the relay refuses when no exec runs and carries its failure
  reason.
- A failed Muse turn keeps the typed `TurnError` the stable MSP
  schema declares: class, wire kind, message, `retryable`, and quota
  or HTTP detail when the harness gave it. `tail` prints it, the
  watcher raises `api-error` naming the class, and `doctor` reports
  `headless-turn-failed`. No transient recovery acts on it.
- The Muse journal search reads canonical, unlinked
  `sessions/YYYY/MM/DD/<id>` with no day cap, and an ambiguous
  session proves nothing, so a fresh wrapper resumes on evidence
  rather than on an exact conflict string. `doctor` in both
  editions probes a wrapper record's control socket, queue and
  event log across segment boundaries, proves its console viewer
  tab rather than a pane it does not have, and names unreadable
  evidence instead of counting it as zero, with the evidence under
  `headless`; a registry with nothing for Herdr to prove does not
  call it. The matrix's watcher cell is corrected in the same
  change, because headless episodes were already supported, and
  the designated headless coordinator's failures reach the hourly
  health sweep.
- The chat bridge's headless send keeps the same honesty: only an
  input the queue still holds fails as pending, where a vanished
  one is `Unknown` and a set-aside one `Cancelled`, neither still
  queued nor safe to retry, so a reminder counts neither typed.
- Chat consumers keep that honesty too: an `Unknown` reminder is
  uncertain rather than withdrawn and recomposed, and a request or
  fence-feedback prompt absent or unreadable after an uncertain
  outcome stays uncertain instead of being submitted again under
  the same ID — through a stop, a restart that forgot the
  in-memory note (the durable `submitting` phase is the note), and
  an in-flight input the chat drain now settles beside the inbox.
  A refused console `/interrupt MSG` keeps its line in the editor
  and gives an earlier bare interrupt's hold back, takeover asks
  again once a queued input starts, an unreadable event log
  proves nothing in the watcher or the sweep, doctor judges
  viewers from its one census and calls a live stale tail
  `viewer-stale-tail`, and a headless drain exits 65
  cancelled-only and 76 for a quarantine beside a remainder. A
  queue the settle cannot read is `unknown` with its error, never
  pending, and a transient duplicate keeps the wait running.
- Assembly renumbered this lane from its claimed 0.20.0 to 0.21.0 by
  landing order. Tests are written against a scripted MSP peer that stays
  busy, queues a mid-turn input, refuses an interrupt and fails
  typed. A disposable live drill passed end to end before the
  review fold; the fold's changes are covered by the scripted peer
  and the drill, whose cleanup now proves the lane stopped, has not
  rerun on them.

## [0.20.7] - 2026-12-15

### Fixed

- Fake Muse catalogue covers every fixture model.

## [0.20.6] - 2026-12-15

### Fixed

- Gate clippy, Python switch flags, and fake Muse catalogue.

## [0.20.5] - 2026-12-15

### Changed

- Failed revive stoppable (#3092).

## [0.20.4] - 2026-12-15

### Changed

- Terminal query draft (#3086).

## [0.20.3] - 2026-12-15

### Changed

- Muse identity launch.

## [0.20.2] - 2026-12-15

### Changed

- Codex spinner composer (#3089).

## [0.20.1] - 2026-12-15

### Changed

- Claude folder trust answer.

## [0.20.0] - 2026-12-15

### Changed

- In-place Muse and Claude switch (#3090).

## [0.19.0] - 2026-12-15

### Changed

- Tracked profiles, recovery turnover and cloud health (#3104, #3100).

## [0.18.2] - 2026-12-15

### Fixed

- A damaged chat sink dropped-count lock disables no queue cap: only a busy lock defers a wake's trim, and any other lock error still removes the excess oldest and logs that batch uncounted, so the count can understate a gap (#3060 chat-authorship-events).

## [0.18.1] - 2026-12-15

### Fixed

- Chat caller proof is checked over every record, ancestry before the cloud word, with errors unknown and restricted, and publisher, worker, and startup transport share one sink config, so a config edit alone wakes nobody; cap trims batch in one count rewrite and a wake never waits for the count lock (#3060 chat-authorship-events).

## [0.18.0] - 2026-12-15

### Added

- Chat event sinks name who was proved to have written a post, and a
  sink may ask for a binding-health wake (#3060
  chat-authorship-events, the agentctl proof, wire, and publisher
  slices). `message.posted` gains four additive keys in
  `agentctl.chat-event.v1`: `author`, `binding_id`, `reply_ordinal`,
  and `replied_to_message_id`. A new producer always sends all four,
  and absent keys read unknown. Kinds are `agent`, `bridge`,
  `operator`, `trace`, and `unknown`, under a closed origin table.
  Capture names the configured bridge target whose source was read,
  with no generation. `chat reply`, `chat publish`, and
  `chat open-thread` name only a caller proved as the bind guard
  proves one, never a routed target. A proved owner terminal is
  `operator`, and any other command caller is unknown with its
  proved origin kept. Proof is checked over every record, ancestry
  before the cloud word, no relay proof, and errors are unknown;
  nothing verifies the resolved registry is the bridge's. A
  generation marker rides only on a proved agent caller, from the
  same record. A binding id rides only on a notice whose exact row
  is in hand. No raw token, request key, path, or free-form word
  rides in the stamp. A standing Python notice file is unknown; a
  lost one regenerates as a binding notice. An edit emits no
  event, so a stamp never claims the current edited text.
- `binding.changed` is a publisher-only wake, opt-in per sink. The
  running bridge queues one after it writes a changed
  binding-health revision. No command queues one. The record holds
  only a fresh event id, time, bridge label, configured channels,
  and revision, so poll stays the truth. Latency is the 10 second
  check plus a round that may block, the worker poll, and one post.
  That sum is never a promise. A down or stuck bridge wakes nobody.
  Publisher and worker share startup config, so an edit alone
  wakes nobody. Upgrade the consumer first, then each bridge, then
  add the kind to a sink and restart that bridge. The guides
  state the other orders, the cloud session word limit, and no pane liveness. This
  change has no consumer stamp store, cache, wake consumer, or
  display. Rust chat only. Unverified at commit time: no cargo,
  build, or test ran for this slice.

### Changed

- **Breaking Rust API** (#3060 chat-authorship-events; minor below
  1.0). `ReplySubmission`, `RootMessageSubmission`, and
  `OpenBindPolicy` gain required `context`; `BangPost` gains
  `author` and `binding_id`; `TracePost` gains `omission_only`;
  `BindCallerProof::ProvedAgent` is now `{ name, generation }` and
  `decide` takes that pair; `chat_service` publish and reply entry
  points and `EventSink::record_posted` gain a `PostContext`, and
  `record_binding_changed` gains the written document's label;
  `BridgeState::submit_reply` is test-only, with
  `submit_reply_authored` in production. Chat lookup also takes
  ancestry before the cloud session word, and the bind guard now
  restricts a caller whose checked proof errors.

## [0.17.0] - 2026-12-15

### Added

- `daily_turnover_source_max_age_seconds` in `watch.json` guards the
  daily turnover's source age report-only (#3083
  turnover-source-staleness, the residual #3072 named). Default absent,
  with no row and no Git probe, because a mirror feed that froze and a
  quiet repository look alike; the operator who knows the cadence names
  positive seconds, as a timer's `max_age_seconds` is named per timer.
  An entry then gets a `daily-turnover-source` row beside the pair's,
  from one read-only `git log` in its one absolute `--from` at its
  `--revision` (`HEAD` when none), failing strictly over the bound by
  committer time and naming the commit, age and both remedies. A
  command naming no one candidate, or Git that cannot answer, is
  could-not-check; nothing is fetched, pulled, started or repaired, no
  entry gets no row, and the bound is startup configuration while the
  entry stays fresh each pass. Rust edition; the Python edition refuses
  `watch` whole, as before, and its configuration reading knows the key
  and rejects a bound that is not positive. No harness cell moves.

## [0.16.0] - 2026-12-15

### Added

- `watch-agents` alerts on a down chat bridge, notify only (#3059
  chat-bridge-down-alert). Every full pass checks its own
  registry's discovered bridges, even when the agent probe failed:
  a proved missing target at once, stopped and empty included,
  because never-admitted work is the incident; owner work held in
  bridge state past `--bridge-undelivered-minutes` (default 5, busy
  work later); and attributable unreadable state. Target truth is
  record state as binding health states it, with no pane, cloud,
  Herdr, or provider probe for any kind, so `chat health` may say
  DOWN sooner. One deduped episode per bridge in
  `bridge-alerts.json` goes to a proved-live agent, else the
  configured owner-alarm bridge, else a visibly failing
  `bridge_alerts` report under `agentctl-agent-watch/v1`; scope
  damage no one watcher owns fails the report and pages nobody.
  `--bridge-check-budget-seconds`, `--no-bridge-alerts`, the
  `bridge_alerts` and `bridge_alerts_opt_out` settings, and
  `chat alarm ack --bridge-down` are the controls. Guides state the
  one-watcher-per-registry scope and the limits. Rust only.
  Unverified at commit time: no cargo run, and the 20-second budget
  rests on the binding-health fixture number, not a new
  four-bridge measurement.

## [0.15.1] - 2026-12-14

### Fixed

- Binding health no longer calls a bridge missing when its
  configured target is a live rename alias (#3059
  chat-bridge-down-alert prerequisite, the #3057
  vibe-talk-binding-health producer slice). `chat run` and
  `chat health` resolve that kept old name, but the narrow
  registry read listed registered names only. An unregistered
  target now follows its alias chain read-only at `as_of_millis`,
  under the same bound: one generation token, ending at a
  readable record whose current token it is. Target health and
  lifecycle come from that record, while `target.agent_name` and
  every route stay the configured name and v1 gains no field. A
  registered target is never followed, readable or not. An
  expired or broken alias is not pruned and keeps `missing` on a
  complete read and `unknown` on a partial or unavailable one.
  This is target truth only, not an alert, a watcher row, or a
  route. Rust chat, as before; the alias record is the shared
  format either edition's rename writes.

## [0.15.0] - 2026-12-14

### Added

- `agentctl chat rebind-thread --bridge-state DIR --thread THREAD
  --agent NAME [--dry-run]` moves one existing thread to a live agent
  safely (#3058 chat-rebind-thread), so a thread whose agent is
  missing, stopped, renamed, name-only, ended, or never bound can be
  repaired without moving the bridge or editing a binding row by
  hand; `chat repoint` stays the tool when the bridge target or every
  unbound request must move. A dry run writes no logical bridge or
  queue state and withdraws, wakes, and posts nothing, and its request
  classes are predictions. An apply records one durable operation in
  `rebind.json`, wakes the running service, and is applied between
  passes, at startup, or in a tick, or by the command under the runner
  lease when no service runs. It rechecks every fact, journals the
  thread's exact retained requests in the same state-lock hold that
  ends the old row with reason `rebound` and appends the new one, and
  holds every typing pass until a prepared journal finishes. The new
  agent follows `open-thread` rules (registered and record-running or
  starting, not pane-proved; a restricted caller refuses beside its
  other active thread, a proved owner terminal replaces it), and
  rebinding to the same agent is a real rebind. Only that thread's
  retained permanent-owner work settles by queue evidence, raw and
  `/goal` included: never-queued work moves, queued work moves only
  when taken back provably, typed work stays delivered, and uncertain
  or unreadable work stays uncertain and listed, never typed again or
  dropped. One JSON object (`agentctl-chat-rebind-thread/v1`) names
  the operation, rows, true counts and bounded entries per class, and
  notice states, with no token, message text, or sender; exit 75
  while the operation stays pending within `--wait`. Rust edition; the
  Python edition has no chat rebind, as it has no bind guard commands.

## [0.14.2] - 2026-12-14

### Fixed

- The watch's daily-turnover guard reads the `restore.json` entry
  fresh on every pass, instead of the configuration the watch loaded
  at startup (#3072 daily-turnover-enablement). A reinstall while the
  watch ran rewrote the entry and the timer pair together, and the
  startup snapshot then reported the correct new pair as drift in
  both files, where a fresh `install-units --scheduled --dry-run`
  called both unchanged. A `restore.json` that cannot be read is
  could-not-check by name, never the stale entry and never silence;
  a removed entry is read fresh too, and everything else the watch
  does still follows its startup configuration. Rust edition; the
  Python edition refuses `watch` whole, as before.

## [0.14.1] - 2026-12-14

### Fixed

- Watch-agents tells agent-teams delivery outcomes as reported outcomes, never refusals; stranded may have been typed and overflow names notices-told (#904 agent-teams-delivery-outcome).

## [0.14.0] - 2026-12-14

### Added

- `services turnover --exclude-window 'HH:MM-HH:MM TIMEZONE'` and
  the same flag on `install-units --daily-turnover` (#3075
  turnover-exclusion-window), default none in both, so an unconfigured
  run and entry are unchanged. A named IANA wall-clock window such as
  `07:00-09:00 America/New_York` defers a run that starts inside it
  before any discovery, in every mode, a `Persistent=true` timer's
  boot catch-up included: `exclusion_window` names the reading and
  the exit is 74, a scheduled success, for the next run to retry. An
  applying run is judged again before its build, after it, before
  each registry and group, per service, and before the global move,
  so a build or service in hand finishes and nothing new starts
  inside; 1, 4 and 75 keep their code and alert. The install writes
  the window into the turnover command only when named. Rust edition;
  the Python edition refuses `services` and `install-units` whole, as
  before.

## [0.13.1] - 2026-12-14

### Fixed

- `services turnover` no longer fails at exit 75 for a legacy
  long-running unit systemd calls `inactive` whose binary reports no
  commit, or a commit the checkout cannot compare (#3074
  turnover-inactive-unknown). It is skipped untouched and named in the
  notes, with `active_state` on its JSON row, changes no exit code in a
  report, a dry run or an apply run, and joins no alert. An active or
  otherwise not proved inactive unknown, a restore oneshot, an
  unreadable unit and the global binary still exit 75 and alert. Rust
  edition; the Python edition refuses `services` whole, as before.

## [0.13.0] - 2026-12-14

### Added

- Doctor and single status name a harness orphaned by its dead pinned
  leader (#1603 agentctl-orphaned-harness): a strict pinned-group
  classifier in both editions, `harness-orphaned` in doctor and the same
  `orphaned_harness` row in single status. Unanchored, non-leader, relay
  and outside-group native-session shapes stay open on the issue rather
  than guessed.

## [0.12.0] - 2026-12-14

### Added

- One bridge publishes its binding truth without tokens
  (#3056 chat-binding-health), in the Rust edition that owns the chat
  bridge. `chat binding-health --bridge-state DIR [--json]` computes
  schema `agentctl-chat-binding-health/v1` fresh and read-only, and a
  running bridge publishes the same document atomically as
  `binding-health.json`: checked every 10 seconds of owner-loop
  progress, rewritten on a revision change and at the first check
  30 seconds or more after its last write, so staleness shows a stall.
  Rows are one current row per channel and thread, with token
  resolution kept in agentctl, missing only from a complete registry
  read, name-only rows unconfirmed, the route admission would choose,
  closed ended-reason codes, and request counts that follow
  `chat health`. Duplicate or unknown rows are anomalies, never a
  guessed row. No raw token appears even with `--show-tokens`, and no
  path, request key, text, error, actor, or free-form reason appears
  at all. Health is durable record state, not proved liveness, and
  thread-pinned under #2950 agentctl-tab-ordering-policy is not a
  synonym for healthy; routing and tab order do not change. Endings
  record advisory `ended_at_millis` in both editions that end a
  binding, and a replacement keeps `superseded_by_thread_id` after its
  notice; legacy and older-writer rows stay valid. No harness cell
  moves.

## [0.11.1] - 2026-12-14

### Fixed

- `--takes-reports` takes only counted recorded reports; an unowned lane
  no longer qualifies through the tree fallback (#3103
  direct-report-unowned).

## [0.11.0] - 2026-12-14

### Added

- An hourly dry-run health sweep in the watch report reads the
  coordinator first, one verdict row per agent with the rescue proof
  bundle named present or missing (#3100 agentctl-rescue-agent).
  --health-monitor NAME wakes that agent with sweep findings, off by
  default, rate-limited, and forbidden to stop or restart anyone.
  Nothing restarts anybody; no unattended mode exists.
- `agentctl tree` shows an owner-principal marker above the designated
  coordinator and status names the principal, display only (#2987
  owner-principal-marker).

### Fixed

- The direct-report cap counts only resolved in-registry edges, so unowned
  and other teams' lanes in a shared registry no longer fill a
  coordinator's span (#3103 direct-report-unowned).

## [0.10.0] - 2026-12-14

### Changed

- Marker lines are the chat reply default for every target the bridge reads
  (#3055 chat-reply-harvesting-default). Muse, Claude Code and Codex with a
  transcript found, not looked for yet, not found or lost, another named or
  an unknown harness, a headless agent with its event log followed or not
  followed yet, and an agentcloud session all get `CHAT_REPLY` markers, on
  Slack and Discord alike; the recorded reply path names the transcript,
  screen, session history, or headless log when it appears.
  `AGENTCTL_CHAT_REPLY_TEXT=screen` no longer removes a headless target's
  event-log reader: one is installed at start and on a repoint to a headless
  target that has none. A `--file` prompt is only a
  bound-thread agent (#3073 bound-thread-reply-reader) or operator-forced
  command-only replies. Breaking prompt change: `--offer-reply-command` is
  reminder-and-notice-only, so a marker prompt never names `chat reply`; a
  reminder and a mid-turn notice print the exact command only as a fallback,
  forced reminders and notices ask for no markers, and `chat help` with no
  recorded mode defaults to markers; a recorded command-only prompt keeps
  matching help where capture is on, and forced bridge configuration
  outranks a recorded marker mode. A never-printed capture-miss warning is
  rechecked against a fresh transcript poll before it is built and before
  the coordinator notice is typed, so a timed reply printed during a slow
  step is not called not sent and reprinted. A block with no time defers the
  warning by one grace for the screen, never erases it. The
  Python bridge was already tagged by default; `reply_mode: "file"` is now
  documented as the operator-forced exception.

## [0.9.1] - 2026-12-14

### Fixed

- MCP JSON tokens redacted (#2087 agentctl-token-redaction).

## [0.9.0] - 2026-12-14

### Added

- `agentctl install-units --daily-turnover --from CHECKOUT` writes the
  daily services-turnover `scheduled` entry into `restore.json` and
  only its persistent timer pair (#3072 daily-turnover-enablement).
  Before, no command wrote that entry, so a successor host that
  inherited the old host's units kept a pair `ConditionHost` held
  inert, installed nothing of its own, and was told nothing while its
  services drifted. `--from` is required, proved to hold `--revision`
  (default `main`) before anything is written, and never guessed:
  keeping a mirror or checkout current stays the host's feed or pull,
  ordered with `--after UNIT`. The entry is 05:30 America/New_York
  unless `--on-calendar`, a two-hour timeout, a built environment, the
  global binary a turnover moves rather than the installing snapshot,
  exits 0 and 74 as success, and `services turnover-notify` as the
  notify command, which a scheduled argument holding plain spaces now
  renders double-quoted where a host script was once the only way to
  name it. Configuration is written atomically with every other key
  and entry kept, a differing entry or pair refuses unless `--force`,
  an identical rerun changes no configuration, `--dry-run` writes
  neither, and nothing is enabled, started, or reloaded.
- The watch guards that timer report-only under `unit_repair`: an entry
  whose pair is absent, bound to another host, disabled, inactive,
  without a next elapse, failed on its last run, or different on disk
  from the entry rendered here is a failing `daily-turnover` finding
  naming the remedy, and so is a loaded pair naming this registry with
  no entry behind it. No entry and no pair of this registry's is
  silence, since one registry per host owns the host-wide timer, and
  whether the source is itself current is not judged. Rust edition;
  the Python edition refuses `install-units` and `watch` whole, as
  before, reads the entry its config validation already accepted, and
  no harness cell moves.

## [0.8.0] - 2026-12-14

### Added

- `agentctl restore --migrate-watch-settings` moves the watch
  settings (`duties`, `herdr_unit`, `timers`,
  `bare_shell_grace_seconds`, `close_bare_shells`) still in
  `restore.json` into `watch.json`, which the fallback warning now
  names (#3071 watch-settings-migration). It previews and changes
  nothing unless `--apply`, as `--migrate-reports` does, and
  restores nothing either way. Both files and the pair the move
  would leave are judged first, so differing values in both files,
  or a corrupt, wrong-schema, unknown-key or unusable file, refuse
  at exit 75 and write nothing, even when nothing would move; an
  identical copy is dropped. An apply backs the originals up under
  `REGISTRY/backups/watch-settings-<unix seconds>/`, writes
  `watch.json` atomically before trimming `restore.json`, proves
  each file unchanged before rewriting it, and keeps every other
  key's value, unknown keys and partial `duties` included; a rerun
  changes nothing. Restore, restore-teams and the team driver now
  read the effective configuration, because restore starts
  `herdr_unit` and follows the tab duty, the bare-shell switch and
  the grace: before, a duty turned off in `watch.json` came back on
  at boot, and a `watch.json` that cannot be read now refuses a
  restore instead. Move a registry only once every build that
  restores it is at this release or later, since an older restore
  ignores `watch.json`. Rust edition; the Python edition refuses
  `restore` whole, as before, and no harness cell moves.

## [0.7.0] - 2026-12-14

### Added

- Bridge logs one reply-to set/none line per sent reply, message id only (#2717 chat-reply-metadata-success-log).

## [0.6.1] - 2026-12-14

### Fixed

- A repeated change is new again, a token can run two sessions, and
  unreadable is not absent (#3053 lineage-state-failures). Rust session
  lineage judges a repeat against the latest state with no time window,
  so a concurrent end, resume, restore or turnover is written once, the
  first end's reason stands, and a rename or rebind there and back, or
  an end after a generation ran again, is recorded again. A generation
  is its token and session in the archive and live fill, statuses and
  dedupe included: only a recorded generation suppresses one, a
  failed-adoption diagnostic is none, the live copy outranks the
  archive and is current whatever `record_created_at` says, and that
  time is never a session start. One transition table writes only a
  proved change an action can cause, a named archived revive as
  `revived`, new `revive --all` and restore names left to another
  process, and a nonzero restore still recording its lanes; both
  layouts, corruption, a missing token, another name's record, a link,
  a pipe, an over-cap file and an unlistable registry warn and plan
  nothing they cannot prove. Append order, not the clock, chooses the
  current line; recorded files keep their order around derived records,
  a token-matched rename cut or a named missing away entry bounds a
  former file, an invalid rename end is not followed, and a 256-name
  walk bound is reported. Entries and records are 16 MiB regular files
  with no link below the registry and no pipe waited on, foreign and
  unknown lines are shown raw, only a usable v1 known kind decides
  anything, sequence addition is checked and a created file syncs its
  directory. History shows torn, damaged, archive and live damage in
  `problems` with terminal controls escaped, and `history --session`
  refuses a partial census by name rather than answer nobody. Advisory
  stays advisory, and no harness support cell moves.
## [0.6.0] - 2026-12-14

### Added

- The watcher recognises Muse context-length, provider-failure-chain and
  incomplete-response deaths, counts repeated model-failed rows, and the
  dedicated coordinator check notices them instead of prompts alone
  (#3100 agentctl-rescue-agent, notify-only first slice; nothing restarts
  anybody).

## [0.5.2] - 2026-12-14

### Fixed

- The coordinator-lean hook reads the plain forms as the tools read them
  (#3052 lean-hook-shell-escapes). The rendered settings pin one absolute
  `AGENTCTL_REGISTRY` and `GIT_OPTIONAL_LOCKS=0`, so a bare `agentctl`
  means the registry checked and a git read refreshes no index;
  `--registry` or `--state` stands only before the subcommand and names
  only that registry, where a global after the verb could interrupt, in
  another team, a lane proved in this one, and `--show-tokens` refuses.
  A custom Herdr, a tmux socket and the other value globals parse before
  the subcommand. GNU abbreviations (`sort --out=FILE`, `tail --fol`,
  `date --s`), `file -C`, `printf -v`, a `uniq` glob or unquoted
  expansion that could supply its output file, a `/dev/tcp/` input
  redirection and the program-naming git options refuse, exact where a
  tool takes no abbreviation, so `uniq -w 5 FILE`, `rg --pretty`, `sed
  -ne 1p FILE`, `agent-teams --json status` and a diff order file stay
  reads. An extra command is spelt as configured, and a queued bare slash
  command may name an own lane or the children, never the manager. It
  stays an opt-in guard for a cooperative coordinator, not a security
  boundary: the guide names expansion results, binary identity and
  unknown configuration as residuals. No profile key, harness cell or
  Bash ceiling moves.

## [0.5.1] - 2026-12-13

### Fixed

- A thread is not a process, an unproved unit list refuses, and the log
  opens before the signal (#3051 kill-pid-state-failures), in both
  editions. `kill-pid` reads its leader and signals through a pinned
  pidfd where the kernel has them, a numeric signal only where pidfds
  do not exist and never for a refused descriptor, and requires the
  host PID namespace, a canonical registry
  whose root is not `/`, and the registry facts it uses: restore schema,
  early and late units and `herdr_unit`, watch schema and `herdr_unit`,
  with stray and future keys granting and blocking nothing. One coherent
  snapshot is read, then the user-manager list in one bounded query,
  then the process again; a query that cannot run, times out, fails,
  runs past a cap or does not parse whole refuses `units-unproved`,
  never as no units, and a large valid list still works. The manager is
  its exact program and first argument or `init.scope` cgroup, a
  configured Herdr unit refuses however renamed, a nested marked team
  is another team, and a deleted directory follows the proved suffix
  rule. The private kill log is opened without following a link, proved
  and locked before the full identity recheck and signal, then one line
  is written in full and synced with its directory; `log-unproved` sent
  nothing and `log-failed` says the signal was sent. The v2 fields and
  lossy argv digest stand, no refusal echoes a command line or raw unit
  output, and a unit role can still change after the list is read.


## [0.5.0] - 2026-12-14

### Added

- A third tab-gardening runner, `foreground`, for hosts without systemd
  (#3208 tab-gardening-foreground-runner). A long-running
  `agentctl watch` under any supervisor records itself after each pass
  with the `tab_hygiene` duty on in `REGISTRY/tab-hygiene-foreground.json`
  (schema `agentctl-tab-hygiene-foreground/v1`: pid, its `/proc` start
  ticks, boot id, last pass, interval); a watch inside
  `agent-watch.service` records nothing. When neither the keeper nor the
  timer gardens, including when `systemctl` cannot run, `tabs check`,
  `status` and `list` read that record: a live, same-boot process with a
  pass within max(900 s, three intervals) is `on` via `foreground`; a
  dead, recycled, other-boot or stale record is `off` with the restart
  fix. A live foreground watch beside an active keeper or timer is the
  both-runners problem. With no record and no `systemctl`, the
  `runner-unproven` fix names the foreground option.

## [0.4.7] - 2026-12-14

### Fixed

- Bridge discovery proves its pool, a reply ID outranks liveness, and
  `migrate-state` leaves a working link (#3049
  chat-lookup-state-failures). In both editions absence alone is empty: a
  sealed, linked, file or crowded `bridges/` or bridge index, a corrupt,
  public, linked, pipe, relative, trailing or oversize entry, a gone or
  unreadable state, and one physical state claimed for two registries are
  named unchecked in rename and `chat bindings`, never empty and never
  raised; names sort before either 256-entry cap, every `bridges/` entry is
  evidence, index temporary names are noise, identity is physical across
  bind mounts and links, and registration reads its entry back before
  prompts print short commands. A lookup refuses on unchecked evidence that
  could target the caller, a proved-gone state alone excepted, asks every
  caller record and `AGENTCTL_AGENT` in the working registry, and asks the
  reply ID before an exclusive runner lease, so a stopped bridge's request
  answers beside a running one and corrupt aliases are their own error. The
  `PATH` probe drains bounded output in its own process group inside one
  deadline and refuses relative entries before the proved program, and
  `migrate-state` proves its dry run, creates nothing, renames without
  replacing, leaves an absolute canonical link for a relative registry, and
  reports a partial move or index failure where the state stands. A deleted
  working directory keeps explicit and environment registries, and a link
  to the home plugin home never joins it.

## [0.4.6] - 2026-12-13

### Fixed

- A half-stopped native record retires only on the dead proof (#3050
  stopping-recovery). A stop writes `stopping` before it ends the
  harness and closes the pane, so a self-stop or a crash there left a
  record every dead form refused by lifecycle alone. Under the
  lifecycle lock it now takes the same proofs as a running record in
  both editions: the exact idle shell with the token, closing only the
  recorded pane, or `--retire-dead-native` with the token and raw
  digest when Herdr reports the agent gone, the previous-boot proof
  holds, or a custom pane is a plain shell, closing nothing. Unknown
  status and the Rust tabs listing name that form, a coordinator
  handover made first stays on the new coordinator, and a live or
  unproved agent refuses unchanged. The Python edition gains the
  custom-shell leg only the Rust edition had. No flag, configuration
  key, record schema or harness support moves.

## [0.4.5] - 2026-12-13

### Fixed

- A work sample sees its own scope and counts only its own tools
  (#3048 work-state-state-failures). Background work re-parented out
  of a harness tree is looked for in every non-root cgroup a process
  still in the tree names, exact or a descendant — a sandbox scope or
  a gate sub-cgroup included — plus the harness session, with
  cgroups cached once a pass; the root cgroup is never membership, a
  root or unreadable cgroup in the tree makes the count unverified
  after any live evidence and suggests no restart, and a notice
  counts scoped processes and lists at most eight PIDs. A dagrun's
  non-zombie direct children are its gate steps in either edition,
  its journal only an unambiguous canonical naming hint for one of
  them, so a lost tail, a same-name end, a dead, foreign, harness or
  malformed PID and a journal another process holds neither lose a
  live step nor borrow another lane's counters, and one child keeps
  one key named or not. CPU includes waited children and tree sums
  saturate, a tool shell is read by its own arguments and options, a
  torn process cycle ends, a journal and a step history must be
  regular files with the history streamed, only measurement rows
  make a p95, a byte order mark counts, and a stopped process and a
  unix socket are named as what they are. No flag, configuration key
  or harness support moves; the watcher is Rust-only.

## [0.4.4] - 2026-12-13

### Fixed

- An event sink posts only a record it proved and counts a drop once (#3047
  chat-event-sink-state-failures, the #708 vt-live-push sinks). A carry
  brings a nested or shared token, proves the configuration and every
  present token once, refuses an unsafe or damaged token before writing a
  file and writes the configuration last, so its retry can succeed; a
  missing token is still named, and an existing configuration or token
  stands. Hostless or spaced URLs and an empty token path are refused,
  while a 0644 configuration and the operator's own links still load.
  Agentctl reads each canonical queued record through one descriptor and
  stages the proved bytes for `curl`, so a record gone from a snapshot is
  never empty-posted and a link, pipe, directory, sealed, corrupt or
  wrong-schema entry, or an unreadable or linked queue, is named once
  beside the good records behind it. A state path that is not UTF-8 or
  holds a newline, which a `curl` configuration cannot name exactly,
  retries by name and keeps its record. A nonzero `curl` exit retries
  whatever it printed, and the whole child group is bounded past
  `--max-time`. Drops count only on a removal that happened, under a
  short per-sink lock and saturating, with damaged counts left in place
  and pipes where the configuration, token, counts or a record belongs
  refusing promptly. The flags, configuration keys, record schema and
  backoff are unchanged.

## [0.4.3] - 2026-12-13

### Fixed

- A turn scan counts only input it can prove and sees a tall queue (#3046
  turn-state-state-failures). The agentctl queue is judged by the drain's own
  item reader, so a corrupt, linked, blank, sealed or pipe item, a damaged
  lane or root, an identifier in several phases after bounded settled looks,
  unreadable tombstone evidence and a 2,000-item read cap are named in
  `queue_errors` beside the proved items, never counted as waiting or
  deliverable and never as absence; names are sorted first and processed
  items pass their file-time filter before the cap, with legacy times placed
  by file time. A phantom prompt can therefore no longer press Escape, the
  proved deliverable part is an interrupt drain's typed limit, and turn,
  takeover, idle-queue and auto-interrupt findings name an incomplete scan
  when they fire, with no new episode for errors alone. On screen, one block
  parser counts and masks Codex's queues and Muse's `├`/`└` wrapped items
  whole when they end near the bottom, with the running row above a tall
  block, a Muse heading alone one or more, and an old block not revived;
  negated urgent markers do not shorten a wait, and token counters and ages
  must be finite and countable.

## [0.4.2] - 2026-12-13

### Fixed

- A headless control timeout is a verdict, never a stale request (#3045
  headless-control-stale-requests). A request the run loop has not taken
  up when its wait ends is cancelled `not_run` and retryable, inside the
  caller's own wait where the frame names a shorter one, so a hold,
  console line, approval or relaunch starved by exit handling never
  applies later; a claimed request that does not answer — an interrupt
  on a silent harness — is `outcome_unknown`, not retryable, and the
  console, takeover and CLI say only what was proved, a takeover
  refusing an unheld wrapper and releasing a hold that may stand.
  Thirty-two non-stop requests may wait at once and a stop bypasses the
  cap. One deadline reader serves both ends within separate 2 MiB
  request and response caps derived from the worst legal console and
  relaunch frames, the client refusing oversize before connecting and
  too-large, non-UTF-8, duplicate-key, incomplete and trailing bytes
  named rather than truncated; approval fields are bounded at ingestion
  and a backlog lists the oldest rows that fit, naming the rest omitted.
  An approval or console peer is the live generation proved at connect
  and again at execution, so a dead or reused process cannot answer.
  The recorded stop is a proved regular file or named damage, its write
  a private exclusive temp synced with its directory, and a clear that
  did not clear errors at consume, completion and explicit starts.

## [0.4.1] - 2026-12-13

### Fixed

- Repair is the canonical runtime, and a Herdr tab is proved (#3044
  worker-repair-registry-parity, the residual named by #3038
  worker-reset-registry-parity). A recorded headless Herdr target
  gets one bounded tab proof, where only canonical not-found text is
  absent and an empty or invalid read, an API error or a timeout
  stays an error, so status no longer calls a live tab degraded, a
  startup-grace worker with a real tab is live, and GC, down and
  migration restore close the tab that is there; GC names a probe
  error, preserves that worker and continues, and forced down still
  probes no tab. Repair refuses a TUI and a dead or reused runner
  before any backend call, answers a proved presentation
  `already_present` with no pane, launch, save or event, breaks a
  displaced tmux pane out or launches the exact transcript view,
  wraps only transcript launch errors, an invalid tmux target
  included, changes only the current row's target under the registry
  lock, writes the locked restored event and probes the final
  window again, so a turn no longer mints another tab each time.
  Top-level repair runs that runtime in process under the record's
  name, so a stripped TUI, the historical permission policy,
  duplicate and invalid rows and the sidecar boot identity are the
  canonical reader's, a corrupt or non-object `backend.json` refuses
  unchanged, missing tmux is a failed call, and the second row
  reader is gone. No schema, flag, lock or harness support moves.

## [0.4.0] - 2026-12-13

### Changed

- Breaking: `team_shepherd::restore_running` answers a `Result<bool>`
  instead of a `bool` (#3043 shepherd-state-failures), so a claim
  that cannot be proved is an error by path rather than a quiet
  `false`. The public library signature is why this is a minor bump
  below 1.0, not a patch.

### Fixed

- A corrupt recovery claim, state or stamp refuses instead of
  repeating or inventing recovery (#3043 shepherd-state-failures).
  The claim, state, stamp and alarm are read through one bounded
  private regular-file reader, so only an absent file is absent and
  a damaged, unreadable, linked, piped, oversized or foreign one
  errors by path, left byte for byte; state and stamp must match
  this boot and incident, a live claim from before the epoch key,
  pid ticks and pending flag still blocks, and every writer refuses
  past its reader's cap, the wrapper judge token bounded before it
  is recorded. Damaged state no longer resets the rounds, restore
  record or pages, a schema-less `YES` is no verdict, a supervisor
  failure whose state cannot be proved pages the restore as
  unknown, and `recovery status` proves and shows all four files,
  falling back beside the claim only when the incident alarm is
  absent. A run first proves a proved state still has room for its
  restore, judgement and pages, and a claim it would own for its
  heartbeat, so no restore spawns unrecorded and no claim is owned
  that its heartbeat cannot rewrite; loader errors echo no unproved
  value, so a damaged stamp's failure alarm still lands, and proved
  counts saturate instead of wrapping. The shared alarm cap also
  reaches the team driver: an undelivered detail past it fails the
  alarm effect and leaves it pending, instead of completing with an
  alarm no reader takes.

## [0.3.27] - 2026-12-13

### Fixed

- Status-file requests are read only on state a scan can prove (#3042
  status-request-state-failures, the #862 watch-status-requests reader).
  Agents come first by their oldest request on exact stamps, ties by
  name and section, never interleaved or reversed inside one displayed
  minute. A registry that cannot be listed errors whole; a layout
  conflict, a record that is not a private JSON object, or an
  unreadable status file makes only that agent unknown, named once
  beside the agents that were read. Skipped, stopped and unplaced
  agents' files are not read, and the configuration and each status
  file are regular-file snapshots through one descriptor, links
  followed, so a pipe cannot hang a scan or a coordinator send, a
  dangling link is not missing, and the write time is the bytes' own.
  The watcher keeps an unknown agent's page records, pending pages and
  digest records and names it under `errors`, with a configuration or
  listing error dropping or withdrawing none of it; `requests` keeps
  known and failed-queue rows and exits 1 for a partial or whole
  failure, and a coordinator send still delivers with an
  `incomplete:` line, never a plain `0 waiting`. The directory watch
  wakes for a delete or a move away, rewatches a directory replaced at
  the same path by device and inode, and settling stops at the caller
  deadline, on a stop, or one second after the first change.

## [0.3.26] - 2026-12-13

### Fixed

- A headless turnover acts only on state it can prove (#3041
  headless-turnover-state-failures). A kept old name resolves to the
  canonical record, one private per-agent try-lock refuses a concurrent
  turnover, and a journal an older build left in flight under a kept old
  name is moved to the canonical path, so aliases and racing commands no
  longer split, replace or begin again beside a journal. The request
  identifier is recorded before queueing and a lost
  request is repaired under it, a legacy waiting request is found by its
  exact nonce, a cancelled or failed one is named with its remedies, and
  the timeout's promised `--no-ask` and `--handoff-file` now cancel the
  known request and write a different handoff number in the asking phase,
  as an abort cancels it before removing the journal. The journal is one
  checked shape per phase, a paused or drifted record and a missing,
  changed, empty or unreadable handoff are refused before any effect, the
  turnover mark stands until the handoff prompt does, a cancelled or failed
  prompt, a truncated standing prompt and a wrapper on another session or
  refusing status no longer read as success, a queue item a wrapper is
  draining is read with bounded settled looks, and
  mechanical handoffs quote only the old session under bounded Git work.
  The schema, phases, CLI and wrapper protocol are unchanged.

## [0.3.25] - 2026-12-13

### Fixed

- `redact` never calls a scanned history clean while the literal stands
  (#3040 redact-false-clean). The agent is resolved under its lifecycle
  and queue locks and only a missing record is retired, so neither a
  corrupt live record nor a pending rename or revive cleans an archive
  in its place; a retired agent
  scans every generation, adopt-failed and stale-registration archive,
  an alias searches its own, and archived events clean while the live
  agent runs. String tokens are rewritten in place, so a shadowed
  duplicate is removed and order, numbers, whitespace and a missing
  final newline stand, a processed identifier stays bound to its file
  name, `left_behind.names` counts names and identifiers beside keys
  and unparseable lines, and `left_behind.raw` counts the literal still
  standing in a scanned file's final bytes outside decoded values —
  quotes, numbers, whitespace, keywords or a boundary a re-encoding
  recreated — so clean means it stands nowhere scanned. Wrong-shaped
  or unreadable state refuses by name instead of reading as empty, the
  literal appears in no row, alias note, error
  or audit line, and private synced backups are all made before the
  first rewrite. One plain ASCII decimal grammar governs both editions.

## [0.3.24] - 2026-12-13

### Fixed

- Restore messages belong to their epoch (#3039
  restore-epoch-message-ids). The coordinator notice, bridge summary,
  catch-ups and resume briefs key on the boot's first eight characters
  plus, when the user manager is known, a short hash of the full boot
  and manager, so a user-manager restart in the same boot sends its own
  text instead of being answered by an earlier epoch's delivered,
  pending, failed or cancelled item; an unknown manager keeps the
  boot-only ID, and verify and the team driver judge this epoch's
  notice, or the ID its own report records for a pre-upgrade one. A
  failed or cancelled brief refuses by name instead of reporting
  `already-queued`, the catch-up says what restarted, and a brief
  renders every legal template spacing in one pass. The driver
  incident ID stays boot-only.

## [0.3.23] - 2026-12-13

### Fixed

- `reset` is the canonical worker runtime in both editions, sees a
  claimed turn and marks only a regular transcript (#3038
  worker-reset-registry-parity). The Rust top-level command no longer
  keeps a second registry reader that flipped an old row's recorded
  Codex permission policy to false, inferred its backend from the
  wrong tab shape, destroyed a stripped TUI its presentation sidecar
  proved, even an unrelated one, ignored corrupt and stale sidecars
  and the runner boot identity, resaved invalid rows uncoerced, took
  the first duplicate where the runtime takes the last, counted an
  unreadable inbox empty and saved through a fixed temporary with no
  fsync. It runs the runtime's own reset in process, as `migrate`
  does, answering the sidecar-only boot identity in the response
  record and nowhere in `registry.json`. A turn claimed into
  `inflight/` before the runner loads the record or marks it busy now
  refuses reset in both editions -- inbox first, then inflight, under
  the registry lock, without taking the intake lock a runner holds for
  the whole turn -- and a queue that cannot be listed errors instead
  of counting shorter. The reset marker goes through a checked
  regular-file descriptor, so a transcript link never marks its target
  and a pipe never holds the registry lock. Repair still uses the old
  row reader, named in the issue as the following slice.

## [0.3.22] - 2026-12-13

### Fixed

- Masked paths fail closed on the ordinary paths that used to launch
  unmasked or refuse opaquely (#3036 masked-paths-fail-closed, under
  #2163 agentctl-profile-masked-paths). A shell or headless command
  whose working directory is inside a mask refuses by name in the
  namespace script itself, where a bind mount left the existing cwd
  dentry readable, and the Python edition refuses a masked record,
  override or newly masked profile on revive, restart and revive-all,
  not only at start, with a recorded empty override still the unmask.
  At a Rust launch masks are prepared before anything is typed or a
  wrapper spawns: existing directories other than `/`, canonicalized,
  aliases deduplicated, a child under its parent dropped and ASCII
  controls refused, while declared spellings stay in profiles, records
  and status, so a symlink, trailing slash or nested list no longer
  depends on spelling, order or a full timeout. The pane proof binds
  to the namespace -- the same shell, a changed mount-namespace
  identity and a read-only topmost mount at every prepared path -- and
  the empty source is one explicit `/tmp` directory removed after
  mounting, so `$TMPDIR` decides nothing and nothing leaks.
  Supplementary groups are not carried into the namespace, now
  documented in the harness matrix.

## [0.3.21] - 2026-12-13

### Fixed

- A stopping service ends its whole unit, bounded (#3035
  unit-cleanup-survivors). The cgroup and its subcgroups are rescanned
  at every phase, so a helper in a delegated cgroup or forked during a
  grace gets SIGTERM and, if needed, SIGKILL instead of holding the
  stop to systemd's timeout, and an unreadable cgroup, process or
  mount table is named rather than read as an empty unit, and the
  termination guard's cleanup and a clean stop's are serialised, so
  neither rescan signals the other's unmount tool. A FUSE daemon is a
  member that names a mount and holds the FUSE device, or whose
  descriptors cannot be read, so a readable client passed its mount
  directory takes the first SIGTERM; an unreadable member, or a daemon
  naming another mount, can still misattribute one. Each unmount phase
  shares one grace over distinct mounts, the tool is stopped past it
  with capped error text and a busy answer is never overwritten by a
  missing fallback, and any attributed mount still listed at the end
  is given a lazy detach under that budget, including one whose daemon
  died on SIGTERM after a busy clean unmount, with a mount the budget
  never reaches or the tool cannot take named. Signals go through a
  pidfd with a known start time re-checked, a stubborn client alone
  never waits a second grace, and the log says who it is killing and
  who is still present.

## [0.3.20] - 2026-12-13

### Fixed

- A failed-queue digest records exactly what its text names (#3034
  failed-digest-state-failures). The count and older-summary lines are
  reserved first and whole item lines fitted beside them, so long legal
  identifiers no longer record entries a delivered digest never named.
  Shown state is judged by filing, so an identifier that fails again
  digests again and an entry that ages past the window is summarised
  rather than dropped by a global flag; `review.error` and a raw slash
  filing under a digest-shaped identifier are listed again, and a
  summary digest left in a composer is agentctl's own draft. Present
  digest state a mutator cannot trust is refused with its bytes alone
  and nothing queued or moved, damaged failed items stay listed by
  identifier with no quoted text, and `failed ack` prechecks every
  target and destination under the digest and delivery locks instead of
  overwriting a same-day archive. The schema, cadence, labels and
  signatures are unchanged.

## [0.3.19] - 2026-12-13

### Fixed

- The stale-binary guard reads the checkout HEAD Git wrote
  (#3033 checkout-head-state-failures): a symbolic ref is followed,
  a present but unreadable or corrupt loose ref never revives the
  older packed commit, a linked worktree reads common and
  per-worktree refs from their own directories, and a ref name
  cannot leave the Git directory. Every Git file opens without
  waiting on a pipe, a first line is bounded, and `packed-refs`
  streams as bytes with no total cap, so no command hangs on a
  checkout file and a non-UTF-8 other branch hides nothing. It
  still reads files only, and an unreadable checkout still only
  warns.

## [0.3.18] - 2026-12-13

### Fixed

- `queue retire` lists in the queue order a drain takes and never
  calls incomplete or unreadable evidence settled (#3032
  queue-retire-state-failures). Untimed items come first and the exact
  fractional `queued_at` orders the rest by file name and lane, one
  row for an identifier in both lanes, so two prompts queued in one
  second no longer list backwards. A lane or root that is a link, not
  a directory or unlistable is an error by name instead of a shorter
  listing, and a pipe, link, directory or corrupt item lists untimed
  through the checked reader, so an unrelated pipe can no longer hang
  the cleanup tool. One strict inspection of an identifier's own
  artifacts stands behind a dry run and a whole-run preflight:
  inflight dry-runs inflight, a sole corrupt artifact and a damaged
  pending copy error dry and real, and a target the inspection
  refuses changes nothing rather than being found after a good item
  moved, while a failure after preflight names what already
  completed.
  Empty `--all-pending` is an empty answer. `pending_entries` returns
  a `Result`.

## [0.3.17] - 2026-12-13

### Fixed

- The headless event log keeps whole events at its window and write
  boundaries (#3031 headless-event-state-failures). A recent-events budget
  of exactly the last event reads it, where a nonzero window start was
  assumed to cut a line, and no segment is read past the length the budget
  sized. Only the canonical segment names the writer mints are segments,
  each read through a checked regular-file descriptor, so a pipe at a
  segment or index name no longer hangs the wrapper, a tail or a watch, a
  link's target is never truncated or adopted, `001.jsonl` cannot duplicate
  a segment key, and the index is renamed in through a unique private
  temporary instead of one predictable name. A write that fails or lands
  short ends that writer generation, so the next event cannot be
  concatenated onto a partial line or reuse its `seq`; a complete line
  whose sync, prune or index write then fails leaves the next append
  ordinary. Generation, `seq`, turn and segment counters at the limit
  refuse or saturate instead of panicking or wrapping, an offset past a
  shrunken segment says so instead of polling quiet, and rotation records
  the segment it actually holds before anything that can fail after it.

## [0.3.16] - 2026-12-13

### Fixed

- `chat health` and `chat latency` read the replies that were actually
  sent (#3030 chat-health-reply-evidence): the first and last sent replies
  of a request's terminal prefix, so a reply the provider permanently
  refused no longer erases or rewinds the replies beside it, unreadable
  reply evidence is an error naming it instead of no reply while a future
  phase past the send pointer still lists, and a top-level fallback still
  to send is stuck rather than never to be sent.
  The provider and owner-loop markers and the small alarm and reply-source
  documents are checked private regular files written whole, so a pipe
  hangs no worker, owner loop or report, a torn stall bound is no marker
  rather than no bound, and a small document is never written past the cap
  its reader takes. An operator's RFC 3339 time must be a real date with a
  digit offset, so 31 February is refused instead of moved. Signatures,
  persisted shapes and caps are unchanged.

## [0.3.15] - 2026-12-13

### Fixed

- Pane admission state can no longer hang, panic or lose its pacing
  (#3029 pane-admission-state-failures): the pane directory is private
  and the lock, pace stamp and audit log are checked regular files
  opened without following a link or waiting on a pipe, with a legacy
  public mode tightened in place, so a torn stamp waits one interval
  and is repaired instead of panicking for ever or admitting at once.
  Every failure before typing keeps the prompt pending rather than
  calling it possibly submitted (the unconfirmed direct path stamps
  typing only once admitted, still before the prompt command), an
  empty state value or pane id names
  no directory, and the best-effort audit line is valid JSON that can
  lose only itself. The interval, lock timeout and written shapes are
  unchanged.

## [0.3.14] - 2026-12-13

### Fixed

- The landing queue refuses state it cannot read back (#3028
  landing-queue-state-failures). A hold whose queue would pass the
  reader's 1 MiB cap is refused with the size and the cap named and
  the file left alone, where ordinary holds accumulating past a
  truncating reader used to poison the queue for `--list`, a drop and
  the watcher alike. A pipe, link, directory, public mode or hard
  link where the queue or its lock belongs is refused instead of
  hanging a finish pass or a writer, a lock replaced while a writer
  waits is refused by name, and the write is a unique private
  temporary renamed into place with its directory synced. A present
  queue is revalidated as one hold per valid agent with whole
  releases and finite times, a write returns the queue after the
  day-old prune, and dropping a hold from a queue that is not there
  creates nothing.

## [0.3.13] - 2026-12-13

### Fixed

- A declared progress file is judged whole, however large it grows
  (#3027 progress-metric). `watch-agents` streams the length it opened,
  in bounded memory, to a fingerprint of the whole file or of its
  matching lines, so an appended status file past the megabyte the
  reader used to take from its head moves on its count again, heartbeats
  still do not count, and one byte no encoding claims no longer blinds
  it. A pipe or directory where the metric or its declaration belongs is
  refused instead of holding the pass, a declaration is one bounded
  private regular file judged on load by the rules that wrote it, and a
  metric command's output past 64 KiB is refused with the limit named
  instead of being truncated or left to a `SIGPIPE`. A file reading's
  value is a fingerprint with its newest relevant line, so a file
  metric's clock restarts once on the first pass after this change.

## [0.3.12] - 2026-12-13

### Fixed

- Chat latency summaries now keep their profile and refuse corrupt state
  (#3026 chat-latency-state-failures). A summary directory carries a
  digest of every raw stamp in a name that always fits a path component,
  so two model names a slug would join no longer share one summary and a
  long-named profile folds; old directories still read and merge by the
  stamps in their files. A summary that is present but truncated, of
  another schema, profile or day, with a stage vector no fold wrote, or
  past 1 MiB is refused with its bytes left alone instead of being reset,
  and a pipe, link or directory where a summary, the jam file or a day's
  rows belong can no longer hang a fold under the state lock. The weekly
  export refuses an in-window summary it cannot read where a listing skips
  it, a pipe at the export's path no longer stops the upkeep, and a day is
  a real `YYYY-MM-DD` date, so 31 February is refused rather than read as
  March. `chat_latency::load` returns a `Result`.

## [0.3.11] - 2026-12-13

### Fixed

- Rust `chat context` now reads its bridge and saved request under the
  bounded private-artifact contract the writers enforce (#3025
  chat-context-artifact-parity), through the reader `chat history` already
  ships: the bridge is capped at 1 MiB and the request at 512 KiB, opened
  without following symlinks, and refused when they are not private
  regular files of the account, so a pipe can no longer hang the command
  an agent is told to run and the bridge that selects an adapter is not
  taken from a link. Duplicate keys, constants, a non-object document and
  a config that is not an object are refusals by name, and context
  timestamps must be real calendar dates with a digit offset, so 31
  February can no longer shift the strict cutoff. Context still takes no
  lock, and well-formed context is unchanged.

## [0.3.10] - 2026-12-13

### Fixed

- `health --blank-working` is not ok on episode state it could not trust
  (#3024 blank-working-state-failures): an episode that cannot be read,
  recorded or ended, or whose recorded sighting is after the pass, is
  named in the report and exits 1, so an unwritable first sight no longer
  stays green at 0 minutes for ever. A recorded episode at or past the
  threshold is red unprobed too, with no alert on no evidence, and the
  episode is one bounded private regular file, so a pipe or a link where
  it belongs is refused rather than waited on or followed. Recovery still
  clears an unreadable episode, and a probe failure by itself stays ok.

## [0.3.9] - 2026-12-13

### Fixed

- `services transients --check` never calls unreadable cgroup evidence
  ended (#3023 services-transients-fail-closed): a unit that was live in
  the record is LOST, with the reason named and exit 1, when its cgroup
  directory is still there but `cgroup.events` is missing, unreadable,
  malformed or not a regular file, when the recorded cgroup is gone
  while systemd still reports the unit alive, when the record names no
  cgroup, or when CPU accounting did not read at save time. A cgroup
  gone while the unit is absent, inactive or failed stays ended, a unit
  that was not live is not lost, the record is one bounded regular file
  with typed fields, and a control group cannot escape the cgroup root.

## [0.3.8] - 2026-12-13

### Fixed

- `services prune --apply` now deletes a snapshot only while it holds
  the services refresh lock, and only when every keep source it reads
  was read completely (#3022 services-prune-fail-closed). An unreadable
  rollback record, services link, or pin, and a global pin whose binary
  reports no commit, block the run with nothing deleted and exit status
  1, exactly as an unreadable unit and an empty pin already did, so a
  pipe or a torn record can no longer delete the snapshot a rollback
  needs and a refresh in hand can no longer have its target pruned on
  stale evidence. A live bridge whose binary and plugin home sit in two
  snapshots keeps both. A dry run still takes no lock, and a dangling
  services link still protects nothing.

## [0.3.7] - 2026-12-13

### Fixed

- Rust `chat history` now reads its state files under the bounded private
  artifact contract the writers enforce (#3021 chat-history-artifact-parity):
  the bridge, request and replies are capped at 1 MiB, 512 KiB and 256 KiB
  or 64 KiB by layout, opened without following symlinks, and refused when
  they are not private regular files of the account, so a pipe or a huge
  reply can no longer block history, or the bridge writers behind its shared
  lock, or grow it without bound. Duplicate keys, deep nesting, constants,
  a non-object document and a planted `.state.lock` are refusals, reply
  timestamps must be real calendar dates, and a `reserved_bytes` count past
  the record cap is refused by name. Well-formed history is unchanged.

## [0.3.6] - 2026-12-13

### Fixed

- Rust `chat context` over a configured `transport_socket` now keeps the
  socket contract the other edition tests (#3020 chat-context-socket-parity):
  responses may reach 8 MiB instead of 1 MiB, so a valid page of full-length
  messages is no longer refused, a symlinked socket parent is refused, the
  adapter peer's account is checked before the request is sent, and one
  60-second deadline covers every read and write instead of a fresh timeout
  per read. An unterminated response, a second frame already buffered, and
  an `error` field beside valid messages are failures, and the adapter's
  error text is never echoed. The request bound, the command transport, and
  context validation are unchanged.

## [0.3.5] - 2026-12-13

### Fixed

- A SIGINT or SIGTERM `chat run` had already recorded when its chat signal
  worker registers now begins the same service stop at once, before any
  reaction, provider or reply worker starts (#2377
  agentctl-chat-stop-during-reconnect-backoff, its first window only), instead
  of being lost by a signal iterator that registered after it and leaving the
  owner loop retrying until the termination guard abandoned the bridge. A
  signal in the pane check still ends startup with that cancelled call's error,
  a startup lock held past the grace is still abandoned by the guard, and the
  issue stays open for its second sighting's missing guard.

## [0.3.4] - 2026-12-13

### Fixed

- The Slack plugin's locks no longer read busy after their holder lets go
  while a child forked by any thread sits between fork and exec
  (chat-subscription-slack 0.1.1, #1032 flock-guards-unlock-on-drop): the
  rejection journal and the warm worker try-locks and the blocking listing
  budget lock unlock explicitly on drop instead of releasing by close
  alone, early error returns included, so a same-UUID rejection retry and
  a warm worker restart are refused only by a live holder. Lock lifetimes,
  messages and the one-call error behaviour are unchanged.

## [0.3.3] - 2026-12-13

### Fixed

- A unit file that provably names another registry is no longer
  overwritten (#2622 agentctl-unit-names-collide-across-registries, its
  refusal slice): the shared unit writer refuses in its preflight —
  `--force` and a dry run included, none of the set in that call
  written, the unit and both registries named — and likewise refuses
  a file that could not be read. Only the direct shape agentctl
  renders is provable (one effective `ExecStart`, `--registry` as its
  second word, an absolute value with no specifier or `$`); a
  hand-wrapped or otherwise unproven unit keeps the ordinary conflict
  rule. An automatic headless start writes through the same path
  before any reload or enable instead of writing the file itself, so
  a same-named start in a second registry is refused by name. The
  unit names still carry no registry key, so two teams still cannot
  both own one name; per-registry names and migration remain open.

## [0.3.2] - 2026-12-13

### Fixed

- Wake arguments reach the kick literal (#2358
  systemd-run-expand-environment-lint, the wake-timer site): every `$` in
  the wake command's arguments is doubled before the transient timer is
  armed, so the user manager hands a registry or state path holding
  `${HOME}`, `$team`, or `$$` back unchanged instead of expanding it at
  the deadline. The executable word, the timer options, and a `$`-free
  command stay byte-identical.

## [0.3.1] - 2026-12-13

### Fixed

- A released inbox lock no longer reads busy while a child forked by any
  thread sits between fork and exec (#2635
  agentctl-trylock-fork-window-audit, the inbox row): `.lock`,
  `.deliver.lock`, and `.watch.lock` unlock explicitly on drop instead of
  releasing by close alone, so the next delivery, release, or watcher start
  is refused only by a live holder.

## [0.3.0] - 2026-12-13

### Added

- `restore.json` `early_units`: optional user units restore resets and
  starts right after the Herdr wait, before any revive, recorded under
  `early_units` in the report (#1975 restore-boot-recovery). Late `units`
  are unchanged, and an early unit remains a configured team unit for watch
  repair, team verify, the manifest, the driver, tabs and kill-pid. An older
  agentctl ignores the key and does not start an early-only unit.

## [0.2.2] - 2026-12-13

### Fixed

- A console run by hand inside Herdr records its own tab as the headless
  agent's console viewer (#1225 workspace-goal-reconciler, Phase 1),
  best-effort and only when no viewer pass already holds the viewer lock.
  The wrapper ensure path keeps a recorded tab whose pane provably runs
  that agent's console, whatever its label says, and a viewer tab no
  longer carries the previous tab's creation grace.

## [0.2.1] - 2026-12-13

### Fixed

- `restore --dry-run`, and so each registry of `restore-teams --dry-run`, no
  longer parks behind a running restore or waits out the Herdr interval
  (#2893 recovery-reconciler): it try-locks the restore lock and refuses by
  name while a restore holds it (a teams error row, the rest still running),
  and its readiness gate samples Herdr once without starting its unit: a
  down Herdr is not probed again for the headless viewers, which read
  `unproven` with the sampled detail, while planning against a live Herdr
  queries it more. A real restore still
  waits for the lock and replays the completed report, still waits for
  Herdr, and still starts its configured unit.

## [0.2.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
