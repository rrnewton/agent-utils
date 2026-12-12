---
name: agentctl
description: Start, inspect, message, and retire persistent named coding-agent sessions, including owner-configured local launch profiles and agentcloud workers on their own nodes, and attach your own session to Herdr. Use when asked to create a managed Codex, Claude, Muse, agentcloud, or other configured subagent, or when the owner says "attach yourself to herdr" or "attach yourself to agentctl".
---

# agentctl

## Coordinators: stay light

Keep the big picture and stay responsive to the user and your subagents,
while reading deeply enough to understand what they do.
Delegate heavy or long work to external agents (`agentctl` lanes or agentcloud),
not in-process subagents, which can block you on permission prompts.
Keep your own tool calls minimal and short, always with timeouts.
Anything likely to take more than a few seconds (builds, long fetches,
multi-step investigations, or pushes in bulk) goes to a worker.
Answer the user within minutes, even partially, and come back with results.
Do not stay in long tool chains.

**Never park your turn on an in-TUI question.** If you coordinate over chat,
a blocking question tool (AskUserQuestion, `request_user_input`) waits for a
person at your terminal while every queued message sits unread behind it;
on unblock they all arrive at once. Ask the owner over chat instead and
keep working on everything the answer does not block. The same holds for
lanes you start unattended. Each harness disables its tool in a different
place (Claude: `permissions.deny`; Muse: `--disable-request-user-input` in
the profile's argv — `agentctl profiles` and `start` warn when it is
missing; Codex: `[tools.experimental_request_user_input] enabled = false`
in `~/.codex/config.toml`); `agentctl userguide` has the table. If you find
yourself facing such a prompt anyway, decline it and ask over chat.

Record tokens print as `sha256:<12 hex>` markers by default, never as
values: do not copy a token out of `status`/`list` output (there is none),
and pass the marker itself to `--expected-token` where a generation must
be pinned — it refuses after the record is replaced. `--show-tokens`
prints exact values for debugging only; never save or share that output.

Use the installed command as the authority:

- `agentctl quickstart`
- `agentctl start --help`
- `agentctl profiles --cwd WORKDIR`
- `agentctl status NAME`
- `agentctl send NAME --file PROMPT` (a `queued:` warning means the prompt waits behind a running
  turn; `status` shows the turn's age and queue, and `send NAME --urgent --file PROMPT` interrupts
  the turn and submits the queued input instead of anyone pressing Escape and Enter by hand; every
  prompt arrives opened with a sender header such as
  `[from cl-foo via agentctl · reply: agentctl send cl-foo]`, which no text shape suppresses:
  a message starting with `/` is delivered as attributed text, not run as a harness command)
- `agentctl send NAME '/compact' --raw-slash` (the compiled edition only; the other edition refuses it) delivers one
  trimmed slash line bare, idle-gated and proved by the harness's answer, only for a positively
  proved sender — the designated coordinator, a manager of the target at any depth, or an agent
  with a live direct report, by process ancestry or the host relay, or the owner console; never
  the environment or the text. Muse, Claude Code or Codex panes only (#2838
  agentctl-model-failure-idle); use `agentctl goal` and `compact` for those flows as before
- `agentctl send --queue-only NAME --file PROMPT` when messaging your coordinator (or any managed
  target where you do not need delivery proof in this turn): it returns at once, the prompt is
  durable in the queue and is delivered when the target is ready, and your own turn never runs a
  blocking send that the harness can move to its background and leave counted as running after it
  has ended (#2045 agentctl-muse-phantom-background-send). Use the blocking form above when you
  need delivery proof in this turn. Its JSON names the recipient (`agent`, `pane`) and the
  `receipt` command; `agentctl receipt NAME ID` later says delivered, pending, failed (with
  `reached_pane`: `yes` never resend, `no` resend) or set aside, and the watcher tells you once if
  it is filed failed (#2874 agentctl-send-pending-no-recipient).
- `agentctl send --to-manager --file PROMPT` / `agentctl send --to-children --file PROMPT`
  (relationship addressing: `--to-manager` delivers to your recorded
  `managed_by` without naming it — with no manager, to the designated coordinator, said so in the
  header; `--to-children` delivers one durable copy to each live agent you manage and prints who
  got it. The caller is proved by process ancestry, as with `agentctl manage`. A send to a
  grandparent or grandchild is marked `skip-level: SENDER -> TARGET via CHAIN` in its header;
  direct, peer and unrelated sends stay plain. `agentctl list` and `status` show `managed_by` and
  `children_count`)
- `agentctl progress NAME --file STATUS --matching TEXT --hours H` (declare what progress looks
  like, so `watch-agents` can tell activity from progress)
- `agentctl read NAME --lines 500`
- `agentctl prompts NAME` (reveal a collapsed question for inspection; never select or submit)
- `agentctl answer NAME --option N` or `--text TEXT` (recognized forms only)
- `agentctl move NAME`
- `agentctl tabs enable` (turn tab gardening on for the registry: dry run first, keeper by
  default, `--timer` fallback, verified before it reports success; `agentctl tabs check` proves
  the tab invariants read-only, and `status`/`list` carry the `tab_hygiene` state — when they warn
  it is off, run `tabs enable`)
- `agentctl userguide`

**Every agent launch and every agent inspection goes through agentctl.** Do not
start, split, move, message or read agent panes with raw `herdr agent start`,
`herdr pane split` or `herdr pane move`. Message another agent only with
`agentctl send`, never with `herdr pane send-text` or `herdr pane run`: a line
typed straight into a pane reaches its reader with no sign of who sent it. Raw `herdr agent start` without `--tab`
SPLITS the caller's current tab. It also skips the launch profile, so the new
agent comes up without its owner-configured flags. agentctl creates a labelled
tab in the configured workspace, and it moves a split agent into its own tab.
agentctl is beta software. If it fails or lacks a capability, do not route
around it with raw herdr calls. Fix it instead: file a bug report in agentctl's
issue tracker (the project repository named in its package metadata) with the
exact command, output, and `agentctl --version`; optionally open a pull request
with the fix; and meanwhile run your patched agentctl locally, telling the owner
that you are.
Exception: the owner explicitly asks for a raw operation.

To start a named local profile, first list the profiles in the intended working
directory, then select one exactly:

```sh
agentctl profiles --cwd /work/project
agentctl start reviewer --cwd /work/project --profile muse-watermelon
```

Profiles are owner-controlled launch policy. Never invent, add, remove, or
rewrite harness arguments, environment entries, trust flags, permission-bypass
flags, models, or reasoning effort. If the requested profile is absent or
refused, report that failure instead of approximating it with ad hoc flags.

A project may pin interactive agents to a Herdr workspace label with the
top-level `workspace` key in `.agentctl/profiles.json`. Configured policy wins
over an inherited `HERDR_WORKSPACE_ID`; do not add `--workspace-id` unless the
owner requested an exact destination that resolves to the configured label.
Automated input and terminal reads refuse a misplaced pane. Observational
`status`, `attach`, `goal` query, and `wait` remain available, as does `stop`
when no move is pending.

Use `agentctl move NAME` to move an existing running, agentctl-owned native
Herdr agent into the configured workspace without restarting its process or
conversation. The destination must already exist. Adopted and custom-pane
sessions cannot be moved. If status reports an incomplete move, rerun the same
move command; stop refuses until recovery commits the new pane identity. A
pending move remains recoverable even if the project `workspace` key was
removed: the rerun uses the exact destination workspace ID stored in the
durable intent and does not choose a new destination.

When a task needs its own machine, such as a checkout that must not be created
locally, and `agentctl capabilities` lists `agentcloud`, start an agentcloud
worker: an owner profile with harness `agentcloud`, or
`--harness agentcloud --cloud-harness claude-code --provision --envspec NAME`.
`agentctl` creates the session, records its ID, and opens `agentterm` in the
worker's tab. Read its reply with `agentctl read NAME --output last`; `stop`
halts and archives the session but does not release the node reservation.
An agentcloud profile's `title`, `workspace`, and `node_id` may contain `{name}`
(the agent name), `{host}` (this host's first label), `{fqdn}` (its full name),
and `{cwd}` (the agent's directory); `--cloud-title` sets the title on the
command line. The session title defaults to the agent name.

## Prepare a coordinator succession

For a named successor, use the journal before changing any lane or chat route.

```sh
agentctl --registry R coordinator handoff plan NEXT --profile PROFILE --cwd PROJECT
agentctl --registry R start NEXT --profile PROFILE --cwd PROJECT --no-edges --purpose 'PURPOSE FROM PLAN'
agentctl --registry R coordinator handoff prepare HANDOFF_ID
agentctl --registry R coordinator handoff status
agentctl --registry R coordinator handoff abort HANDOFF_ID
```

Use the exact purpose and ID printed by `plan`. Check the profile and its effective local
configuration before starting it. The successor must use an owned interactive Herdr launch
with chat and Discord disabled, a fresh conversation and no management edges. This command
checks the recorded managed-start arguments against the checked profile and refuses explicit
channel/plugin flags. This does not prove that ambient plugins are disabled or credentials
are fenced. Keep the new coordinator
idle and keep the outgoing coordinator in charge.

The private journal pins the designation, original lane inventory, and prepared successor
generation. An identical plan or prepare request can be repeated. Status rereads the evidence
and reports changed generations instead of accepting whichever agent now has the same name.
It exits 75 when an existing journal can no longer be verified. Use `abort HANDOFF_ID`
to archive a stale or unwanted preparation and allow a fresh plan. The abort is repeatable
and leaves any successor, lane, designation and chat route alone.

After preparation, the outgoing coordinator sends a handoff brief to the successor
with `agentctl send NEXT --file BRIEF`. Include the exact line `Handoff brief HANDOFF_ID`.
The prepared successor reads the brief, then runs
`agentctl coordinator handoff acknowledge HANDOFF_ID MESSAGE_ID` using the delivery ID.
This requires a verified processed delivery for that generation and a proved successor caller.

`agentctl coordinator handoff rehome HANDOFF_ID` rechecks that acknowledgement and moves the
original direct edges. It preserves nested managers. Retry the same ID after interruption.
The journal records an intent before each write, and the retry accepts only the preserved
original edge or the exact intended successor edge on the same lane generation. Once a move
intent exists, preparation abort refuses even when the receipt for that move is missing.
A successful re-home verifies the local registry manager routes. After a moved
direct lane's normal child-done notice or an explicitly addressed team message
is submitted to the successor, the successor can record that delivery:

```sh
agentctl --registry R coordinator handoff acknowledge-route HANDOFF_ID MESSAGE_ID
```

Use the queue ID from the actual notice or team message. The journal accepts one
proof of each kind after the re-home boundary. It requires a proved successor
caller and the verified submission's delivery-time generation and pane. Team
evidence also requires the original queue target and reply route in its ledger.
A duplicate acknowledgement is safe to repeat. If an older journal re-homed
lanes before this command existed, retry `rehome` to record the boundary
before collecting new receipts. If the old queue knows the same ID, or the
successor only has a pending or uncertain submission, inspect both queues with
`agentctl receipt`. Keep the original ID and queue state during reconciliation.

The inter-team queue deliverer supports explicitly named targets. The registry
route continues to target the outgoing designation until that designation
changes, and existing ledger claims retain their original target. The
acknowledgement does not change declarations, redirect existing claims or prove
the successor can send as the team coordinator. Keep the outgoing coordinator
running. Chat state, credential ownership, designation and exit require their
own proof. The independent legacy commands do not consult the journal.

## Coordinator handover: retire a coordinator without losing team messages

When the registry's designated coordinator changes (a session is retired and a successor takes over), inter-team delivery through `agent-teams` follows the designation — but only declarations that name the registry resolve it. A declaration pinned to the old coordinator's name keeps delivering into its unread queue while every listing shows the new coordinator as live. Hand over in this order:

1. **Designate the new coordinator first**, while the old one is still live: `agentctl coordinator set NEW`. The command checks every agent-teams declaration naming this registry: one pinned to the old name is fixed in place (the pin is dropped, so delivery resolves the designation at send time), and a pinned coordinator process that was the old coordinator's harness becomes the registry designation (in a declaration naming no registry, from `init --coordinator-self`, it moves to NEW's harness), so NEW's sends are not refused as sender-not-coordinator; any other pin is reported under `team_declarations.flagged` — fix it by hand with `agent-teams init TEAM --registry <registry>`.
2. **Check team declarations**: `agent-teams check` must be green. Every red flag names its fix (pinned agent, target not live, target missing or archived, target not the designated coordinator, target is a child tab, tree-root mismatch, designated coordinator not a root). Do not retire the old coordinator while any flag names it.
3. **Drain or forward the old inbox**: `agentctl drain OLD` (or read its queue) so nothing already accepted waits in the old queue; messages a sender still holds as `undeliverable` (stored as `deferred`) retry with `agent-teams pump` once step 1 lands, and each sending host's `watch-agents` runs that pump every 10 minutes.
4. **Retire the old one**: `agentctl stop OLD --handover-to NEW` (the designation moves first and stays on NEW even if the stop then fails; stopping the live designated coordinator is refused without `--handover-to` or an explicit `--force-coordinator`, which warns; a coordinator whose harness is gone and the `--retire-dead-*` paths are not refused). Only then archive or remove it.

Never stop or retire the designated coordinator first and designate the successor afterwards: sends in between answer `undeliverable` and sit in senders' outboxes until the designation exists.

## Rename an agent, keeping its old name for a while

`agentctl rename OLD NEW` moves the registry entry (and its queue), the
Herdr agent name and the tab label; the coordinator designation follows
by token. With `--keep-alias DURATION` (for example `14d`; no default —
without the flag the old name stops resolving at once):

- an alias record `REGISTRY/aliases/OLD.json` (old, new, token, created,
  expires) is written inside the rename journal, so a crash mid-rename
  leaves no alias or a complete one;
- every command addressed to OLD (send, read, status, drain, and the
  rest) reaches the agent now named NEW, printing one note on standard
  error (`'OLD' is an alias of 'NEW' until <date ET>; use NEW`) and
  carrying the resolved name plus an `alias` field in JSON output;
- the alias resolves only while NEW still carries the token it was
  renamed from: a replaced agent or an expired alias refuses, naming
  NEW, and an expired alias is removed the next time it is met;
- no new agent may register as OLD while the alias lives;
- `agentctl alias list` shows live aliases, `agentctl alias rm OLD`
  removes one early.

Things that name OLD in their own files (systemd units, `restore.json`,
chat bridge config, watcher state, slot records, scheduled dispatch
commands) are not rewritten by a rename; the alias covers only
name resolution through agentctl itself.

## "Attach yourself to Herdr" (or "to agentctl")

The owner wants to watch your session in Herdr, beside the agents you start.

- **`HERDR_PANE_ID` is set:** you already run in a Herdr pane, so you are
  already visible. Say which workspace and tab, and change nothing.
- **`$AGENTCLOUD_SESSION_ID` is set:** your session can be viewed from any
  terminal. Run, from your project directory,

  ```sh
  agentctl attach-self NAME --cwd .
  ```

  with a fresh NAME (your role, for example `coordinator`). It opens the
  session's viewer in a Herdr tab, in the configured project workspace or else
  the workspace named after the directory, and registers you, so
  `agentctl list` shows you and agents you start later open in the same
  workspace. Nothing changes in your session itself. `agentctl stop NAME`
  later closes that tab and archives the record; it never halts your session.
- **Neither is set:** a session in a local terminal cannot be moved into
  Herdr. Tell the owner, and offer to hand off to a successor started with
  `agentctl start` instead.

Report the workspace and tab that `attach-self` returns, so the owner can find
you.

Use a fresh name for a fresh task. A successful `start` returns durable session
identity; it does not prove the initial prompt completed. Use `wait`, `read`, and
`status` to inspect progress. Pause automation before a human types in the same
terminal.

Prompt delivery is conservative. Exit 75 means the message is safely pending
and may be retried with `agentctl drain NAME`. Exit 76 means delivery may have
crossed the submission boundary; inspect the pane and failed artifact before
doing anything. Never resubmit a possibly-submitted prompt automatically.

`agentctl stop NAME` retires only the exact owned runtime after identity checks.
Do not remove registry files or panes by hand to work around a refusal.
For a slotted lane whose slot must stay (handed to a successor, released, or
still holding work), `agentctl stop NAME --keep-slot` (#3000) closes the
recorded pane without consulting wrkslots at all and records the slot
awaiting a coordinator decision; every identity, sibling-pane, and
queued-input guard still applies, there is no idle check, and later
`wrkslots remove` judges the slot by its own rules. A pane returned to its
idle shell refuses with the exact `--expected-token=sha256:... --keep-slot`
retry printed; an unknown native's `agentctl status NAME` prints
`dead_native_recovery` with the marker, the raw record digest, and the whole
`--retire-dead-native ... --keep-slot` command (it archives and closes no
pane). The user guide's "Keep the slot" section is the exact sequence.

## Per-harness support differs; check the matrix

agentctl does not do the same things for every harness. Send follow-ups,
the stuck-paste backstop, form answering, approvals, headless mode, and
more each have a different truth for Claude Code, Codex, Muse, an
unrecognised TUI, and headless. Before relying on a capability for a
harness you have not used it with, read the harness support matrix in
this repository's agentctl reference documentation
(#1561 harness-support-matrix). If your change adds or removes support
for one harness, update that matrix in the same commit.

`agentctl set-model NAME MODEL --live` changes an idle local Muse pane
without restart and records it only after Muse's answer and footer prove
the switch. Other harnesses and AgentCloud refuse by name; check the matrix.

## Restart a session in place

`agentctl restart NAME --when-idle` restarts a live agent in its own pane
with its recorded session (same pane, tab, name, queue, and slot; slot
ownership is transferred to the new process). Declared profile settings
apply at that restart — and at a revive or restore — from the profile's
current definition, not the arguments recorded at launch (#1928); a
profile edit never restarts a running lane by itself, and `agentctl
status` shows `profile_drift` while one is pending. Before restarting, have the
agent finish or stop its background shells, monitors, internal subagents,
and session crons and note what to re-arm: none of them survive, and the
restarted agent gets a re-arm notice. A Muse panel still listing a
running shell, watching monitor, live sub-agent, or unrecognised
non-finished row refuses the restart before `/exit`, naming each item;
`--stop-background-tasks`, once the agent confirms them stale, stops
whatever is listed at the moment of exit and names it in the report
and re-arm notice (#2838). `agentctl restart --team
--when-idle` restarts every agent you manage, workers first, never
yourself; a coordinator that must restart itself needs an external helper
(another agent or a systemd-run unit) to run its own restart.
