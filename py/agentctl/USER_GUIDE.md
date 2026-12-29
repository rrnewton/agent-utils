# agentctl user guide

`agentctl` lets a person or coordinator agent manage persistent coding sessions:
start them, submit follow-up work, inspect results, and take over their terminals.
The sessions keep their own native tools, instructions, and conversation. This
is useful when one coordinator needs several long-lived workers that a human
can still examine and steer directly.

## Dependencies and available adapters

The core interactive adapter calls Herdr's public CLI directly. Install Herdr
and the selected Codex, Claude, or Muse harness separately, and authenticate the
harness before launching workers. The integration uses Herdr's pane, tab,
workspace, agent prompt, agent wait, and session inspection APIs.

The manager itself is a short-lived command. Herdr owns an interactive agent's
terminal process. There is no manager daemon or hosted coordination service to
keep alive. The manager is independent of shell-command execution utilities.

Run `agentctl capabilities` to inspect the modes, backends, harnesses, and
services present in this installation. **The Python distribution includes the
interactive core, headless workers, a polling Chat transport and launcher, and
MCP. The Rust distribution provides the interactive core plus a durable
event-driven Chat host, a provider-neutral inbound-subscription protocol, and
safe plugin discovery.** It does not ship a provider executable: an operator
installs an inbound plugin and separately selects any outbound helper. Headless
Codex, AGY and Muse workers and MCP remain bundled capabilities of the Python
distribution; the Rust distribution runs Claude, Codex, Muse, Pi and Antigravity headless
under one wrapper (see
[Headless Claude agents](#headless-claude-agents-rust-edition)). Those two
sentences name different machines, and Codex is where a reader is likeliest to
blur them: the Python worker is a turn-runner with a presentation terminal,
while the Rust lane is a wrapper with a durable queue and a typed event log.

`list` and `status NAME` retain the launch profile name, requested model and
reasoning effort, starting directory, and any slot, project and isolation
settings even when Herdr is unavailable. `native_session` records the native
conversation separately from the observed pane identity. New Claude launches
receive a generated UUID through `--session-id`; resumed launches retain the
explicit conversation. Codex and Muse record a conversation when their harness
reports it. Agentcloud retains its existing session ID. An unreported ID stays
unknown; agentctl does not guess from nearby transcripts or the current directory.
Environment metadata contains names only; values remain in private profiles.

| Mode or service | What it controls | Additional dependency |
| --- | --- | --- |
| Interactive | A native Codex, Claude, or Muse TUI that remains directly accessible | Herdr, or tmux in the Rust edition |
| Headless worker extension (Python edition) | Resumable Codex, AGY, or Muse structured turns from a turn-runner (`adapter: turn-runner`); a terminal shows the transcript. This isn't the Rust wrapper below, its Codex included | Herdr or tmux and the chosen harness |
| Headless Claude agent (Rust edition) | One persistent Claude Code stream-json process per agent, fed only from its durable queue; `agentctl tail` shows its typed event log | Claude Code; systemd to supervise it |
| Headless Muse agent (Rust edition) | One persistent `muse serve` MSP host per agent, fed only from its durable queue with approvals relayed to the owner; `agentctl tail` shows the same typed event log. Serve takes only its own options and the `muse` launcher's: approval flags (`--yolo`, `--disable-approval`, `--approval-mode`) select the session's approval mode on the wire, the declared effort is set on the session and every turn, and any other argument is left off and named in an `error` event at spawn | Muse; systemd to supervise it |
| Headless Codex agent (Rust edition) | One `codex exec --json` per turn under the same wrapper, resuming the thread Codex minted; `agentctl tail` shows the same typed event log. It can't be steered mid-turn, approvals and turnover refuse by name, and no live turn has completed under it yet | Codex; systemd to supervise it |
| Headless Antigravity agent (Rust edition) | One persistent print-mode stream under the same wrapper, one queued prompt per turn; restarts of the same record resume the bound conversation, while a new start can't be given one, and there's no interrupt, approval or compaction surface | Antigravity; systemd to supervise it |
| Chat service | Provider messages connected to an interactive coordinator | Herdr and either the Python Google Chat transport or a Rust subscription plugin |
| MCP extension | The same session operations over local MCP stdio | An MCP client |

### Terminal backends

The Rust edition reaches a terminal multiplexer through a backend-neutral
interface instead of calling one multiplexer everywhere. Two backends exist:
Herdr (the default, with its native per-agent status) and tmux (sessions act
as workspaces and windows as tabs; it tracks no per-agent status, so the
agent's state is inferred from its screen). Select one with
`--term-backend herdr|tmux`, the `AGENTCTL_TERM_BACKEND` environment
variable, or the `term_backend` key in `.agentctl/profiles.json` (checked in
that order). With no selection, Herdr is used when its executable is
available and tmux when only tmux exists. `--tmux-bin` names the tmux
executable and `--tmux-socket NAME` addresses a non-default tmux server
(passed as `-L NAME`). `agentctl capabilities` reports both backends and
which one is selected under `term_backends`.

In the Rust edition the tmux backend runs the full agent lifecycle —
start, adopt, send (including deliver-while-working), read, wait, rename,
anchor, promote, doctor, revive, and stop — plus the durable direct-pane
transport (the `herdr-agent` compatibility command's `send`, `drain`,
`status`, and `read` against an explicit `--pane PANE`, using tmux pane
identifiers such as `%1`). No Herdr installation is needed. The Python
edition drives only the direct-pane transport on tmux and refuses
lifecycle commands. The long-running Herdr services (chat, inbox,
restore, watch, watch-agents, install-units) are Herdr-only by design in
every edition: selecting tmux for them is refused, and they otherwise
always use Herdr. Lifecycle runs on tmux only when an operator selected
it (flag, environment, or the registry's profile config); when no backend
is selected anywhere and Herdr is simply absent, lifecycle commands keep
reporting Herdr's own not-found error, as before.

#### Running under tmux

Select tmux once per registry, then use the ordinary lifecycle commands.
Either pass `--term-backend tmux` on each command, or set the
`term_backend` key to `tmux` in the registry's `.agentctl/profiles.json`:

```sh
agentctl --term-backend tmux start reviewer --harness claude --cwd . \
  --brief 'Review the current changes and report concrete problems'
agentctl --term-backend tmux send reviewer 'Check restart behavior too'
agentctl --term-backend tmux wait reviewer
agentctl --term-backend tmux read reviewer
agentctl --term-backend tmux stop reviewer
```

Workspaces are tmux sessions, tabs are windows, and an owned agent's name
is its window label. Attach with `tmux attach` (or
`tmux -L NAME attach` with `--tmux-socket NAME`) to watch or take over.
Adopting works against a pane you started yourself, with the session name
as the workspace label:

```sh
tmux list-panes -a -F '#{pane_id} #{session_name} #{pane_current_path}'
agentctl --term-backend tmux adopt reviewer --pane %2 --workspace project \
  --cwd /work/project --harness claude
```

Differences from Herdr to know before relying on them:

- tmux tracks no per-agent status or native conversation, so status is
  inferred from the agent's screen and a conversation is recorded only
  when agentctl assigned or was told its ID (new Claude launches still
  receive a generated `--session-id`, which is what revive resumes).
  A tmux Codex or Muse agent is revivable only once a conversation ID
  is recorded — from `--resume` at start, or later with `bind-session`;
  without one revive refuses and says so.
  Harness detection reads the process tree under the pane's shell, so a
  harness started through a wrapper script still reports its kind.
- agentctl launches the harness executable itself. It resolves Codex,
  Claude, and Muse from an override, then `PATH`, then fixed install locations, or from
  `AGENTCTL_CODEX_BIN`, `AGENTCTL_CLAUDE_BIN`, or `AGENTCTL_MUSE_BIN`
  when those absolute paths are set.
- The process proofs behind send, adopt, stop, and revive read `/proc`
  (Linux): the harness is pinned by kernel process generation in the
  pane's foreground job, exactly as the Herdr path pins it from Herdr's
  process report.
- Not available on tmux: `--slot` boxing, `move`, agentcloud sessions
  (their viewer opens in a Herdr tab), `attach-self`, and the Herdr
  services listed above. Each refuses with that reason instead of
  guessing.

### Rust subscription plugin discovery

The Rust command inspects `~/.agentctl/plugins/` when `agentctl capabilities`,
`adv chat init`, or `adv chat run` needs plugin inventory. Ordinary session-control
commands do not scan the plugin directory. This installation provides the
protocol, safe discovery, process supervision, and durable subscription host;
it does not provide a provider executable. Set `AGENTCTL_HOME` to an absolute
directory to use an isolated user-level home.
This home is separate from the project-local session registry selected by
`--registry`; installing a backend cannot change or acquire a project session.
Manifests are discovered automatically in deterministic filename order; there
is no registration command and no project-local plugin registry to update.

Discovery is manifest-only and never executes every file in a directory. One
plugin occupies `plugins/NAME/`, with a private `manifest.json` and the contained
direct-child executable named by that manifest:

See the [normative version 1 process
protocol](https://docs.rs/chat-subscription-plugin/0.1.0/chat_subscription_plugin/) for exact frame
shapes, ordering, durable Commit semantics, and canonical bounds.

```json
{
  "schema": "agentctl-plugin-manifest/v1alpha1",
  "name": "example-chat",
  "capability": "chat-subscription.example",
  "executable": "backend",
  "protocol": {"name": "agentctl-chat-subscription", "min": 1, "max": 1},
  "implementation": "implemented"
}
```

`process_phase_timeouts` is an optional manifest object for a plugin whose
bounded provider operations cannot use the default host deadlines. When present,
all five members are required and their units are seconds:

```json
{
  "process_phase_timeouts": {
    "hello_seconds": 20,
    "start_seconds": 130,
    "commit_seconds": 45,
    "close_seconds": 57,
    "shutdown_grace_seconds": 0
  }
}
```

Omitting the object preserves the exact default Hello, Start, Commit, Close, and
shutdown-grace values of 10, 30, 30, 10, and 2 seconds. Required protocol phases
must be positive and are capped at 30, 180, 60, and 120 seconds respectively;
shutdown grace may be zero and is capped at 10 seconds. Discovery refuses an
incomplete object or a value outside those bounds before it spawns the
executable. A manifest key this agentctl does not know, at any level (a newer
plugin's), is ignored, warned about once, and listed under the plugin's
`ignored_manifest_keys` in `agentctl capabilities`; it can neither select
environment variables nor claim runtime status.

The home, plugin directory, manifest, and executable must be owned by the
current account and must not be group/world writable. Symlinks, hard-linked
files, path traversal, oversized manifests, manifests whose known fields change after discovery, duplicate capability
identities, and incompatible protocol ranges are refused. `agentctl
capabilities` lists safe compatible entries under `discovered` and rejected
entries under `refused`; it distinguishes these from the built-in subscription
core.

Installers should assemble and validate a complete private staging directory on
the same filesystem, with real single-link `manifest.json` and executable
files, then atomically rename it into `plugins/NAME/`. Upgrades may use an
atomic directory exchange before retiring the old directory. A versioned store
may live outside `plugins/`, but activation must copy real files rather than
symlink or hard-link them into the discovery tree. This keeps discovery from
observing a partial install. Launch reopens every path through pinned directory
descriptors, requires the exact executable identity discovered earlier, and
executes through that pinned descriptor; exchanging the activation directory
before or after command construction cannot redirect execution. Provider
plugins are native executables rather than interpreter scripts, because the
pinned executable descriptor is close-on-exec.

Capability identities name both provider and implementation so alternatives
can coexist, for example `chat-subscription.google-chat.workspace-events` and
`chat-subscription.google-chat.polling`. Reusing the exact capability identity
is a collision: every colliding entry is refused rather than selecting a
filename-order winner.

When a subscription host launches an accepted plugin, it clears the inherited
environment first. Only a small non-secret process baseline (`HOME`, `USER`,
`LOGNAME`, `PATH`, locale variables, `TMPDIR`, and `XDG_RUNTIME_DIR`) is copied.
The manifest cannot request environment names, arguments, or credentials and
cannot self-authorize access to unrelated API keys. Provider credentials belong
to an explicit host-controlled mechanism or to the provider's ambient user
credential service.

The Rust `adv chat run` host connects the returned process supervisor with explicit
Hello, Start, Commit, Close, and shutdown-grace deadlines. Blocking protocol I/O
runs on an owned worker. Before Hello begins, the host publishes the selected
generation's complete shutdown budget. After Hello, it installs the separately
retained cancellation handle before Start begins, so a blocked Start is
interruptible and its full independent phase deadline is not additive during
shutdown. The handle serializes Close while `next_item` is blocked. Success
requires that exact read to observe post-Close EOF, semantic backend cleanup to
finish, and the pidfd-owned child to exit zero. The configured Close deadline is
followed by the chosen process-exit grace and only then forced process-group
termination. Leader exit uses event-driven Linux pidfd notification rather than
periodic process polling, with a fixed two-second post-kill bound. Launch
preflights both atomic clone3 pidfd creation
and `waitid(P_PIDFD)`, and the non-execing process-group supervisor closes all
inherited host descriptors through `close_range` or `/proc/self/fd` before it
waits. The launch thread masks the complete kernel signal set only across
`clone3` and restores its exact prior mask; the sentinel permanently retains
that mask so inherited handlers and blockable group signals cannot terminate
it. A parent-death signal and one-byte release handshake keep the raw sentinel
from surviving a fatal parent mask-restoration failure before tracked pidfd
ownership is established. Reaping uses only the pidfd identity, never a
numeric-PID wait fallback. A host without those supervision primitives refuses
before spawning the plugin executable. Cleanup ownership is globally capped at
32 admissions, so a stuck reap or join makes later launches fail closed instead
of growing threads or processes without bound. Unexpected pidfd-reap errors
retain that admission and tracked cleanup thread until an explicit later retry
succeeds. If the plugin
pidfd transfer fails, the host kills the pinned group and permanently retains the
identity resources plus one admission instead of using numeric `Child::kill` or
`Child::wait`. Launch also requires the default `SIGCHLD` disposition because an
auto-reaper makes status ownership unsafe. The process
group is a cleanup boundary for trusted same-user plugins, not security
containment—a malicious plugin can escape it with `setsid`. Untrusted plugins
need a launcher-owned sandbox or cgroup. The Rust CLI exposes this runtime as
`adv chat init`, `chat status`, `adv chat inspect`, `adv chat tick`, `adv chat run`, and `chat close`; use
`chat quickstart` and `chat userguide` for its configuration and operations.

Derive the service-manager stop interval from the manifest selected by that
service; 75 seconds is not a protocol-wide value. The Rust host's worst-case
provider window before Hello completes is
`hello_seconds + close_seconds + shutdown_grace_seconds + 7`; after Hello it is
`close_seconds + shutdown_grace_seconds + 7`. An admitted reaction or reply
helper independently owns
`outbound_command.timeout_millis + outbound_command.shutdown_grace_millis +
7000` milliseconds. The hard service window is the maximum of the applicable
provider window and that outbound window, plus measured service-manager
scheduling margin. The final seven seconds reserve two seconds for forced pidfd
reap and five seconds for host reconciliation and worker joins. At startup the
service pins the complete selected provider timeout tuple; a later generation
whose manifest differs is rejected and requires a service restart, so the
configured outer bound cannot silently become stale. The accepted manifest
maxima require up to 167 seconds during Hello and 137 seconds afterward; the
maximum accepted outbound window is 67 seconds. A deployment-local 75-second
setting with `close_seconds=60` and `shutdown_grace_seconds=2` is safe only if
its selected `hello_seconds` is at most 6; the default 10-second Hello requires
at least 79 seconds before additional service-manager scheduling margin.

With systemd `KillMode=control-group`, use the same binary's hidden
`chat graceful-stop-main --main-pid "$MAINPID" --main-pidfd-id "$MAINPIDFDID"`
as synchronous `ExecStop`. It opens a fresh pidfd, requires its inode to equal
systemd's `MAINPIDFDID`, signals only that stable identity, and waits on the
pidfd. `MAINPIDFDID` in service-manager commands requires systemd 258 or newer.
Pair the helper with the derived `TimeoutStopSec`, plus
`TimeoutStopFailureMode=kill`. After its 70-second diagnostic threshold the
helper deliberately remains blocked: returning would start a second systemd
stop interval instead of letting the original window kill the complete control
group.

A manifest can report only static implementation maturity. Discovery always
reports `configured`, `connected`, and `live_verified` as false. Those are
runtime facts requiring separate evidence; installing a manifest cannot claim a
live provider connection. The reference inventory reports Google Workspace
Events design material with no Rust provider, cloud topic, pull
subscription, application-default credentials, or live end-to-end verification.
It reports Discord request/response support separately from the absent Gateway
subscription. Those reference entries are design inventory, not working inbound
backends; installed plugin manifests appear separately.

Extension commands are not available in every installation. An interactive
agent's lifecycle runs on Herdr, or on tmux in the Rust edition as
described under "Terminal backends"; the Python edition provides only the
direct-pane message transport on tmux.
A headless transcript view is not a native interactive harness interface.

## Names, state, and shared workspaces

Commands use a human-readable session `NAME`, made of lowercase letters, digits,
and hyphens. You rarely name the registry at all: without `--registry` or
`$AGENTCTL_REGISTRY`, agentctl walks up from the working directory to the
nearest `.agentctl`, stopping before your home directory, so a command
anywhere inside a project means that project's agents. `-C DIR` (also
`--chdir`, before the command only, repeatable and cumulative, as `git -C`
works) changes directory for real before the parser runs, so discovery, a
relative `--registry`, `--cwd .` and a brief file all start there; a
directory that can't be entered is named with exit 2 instead of
`quickstart`, `--help`, `--version` or a parse error about some later
word, as `git -C /nope --help` has it. That ordering holds for the words
the prefix scan can place: an unknown option, a value that's missing, a
`--` or a combined short like `-hC` ahead of the `-C` leaves the whole
line to the parser, so `--bogus -C missing` answers with usage and
`-hC missing` with help, in both editions. Use `--registry
/absolute/path` when several callers must share one registry
regardless of where they stand. The `--state` spelling is an alias for the
session registry. Chat has a separate state directory: the polling edition
names it with `--state`, while the subscription-plugin edition uses the
unambiguous `--bridge-state`.

`agentctl --help` groups the daily commands by job — work with an agent,
look at what's happening, coordinate, names and harnesses, learn more —
with a one-sentence summary read from the parser itself, and it lists only
`-C`, `--help` and `--version`, because `--registry` and the other shared
options live in each command's own help. The commands you reach for less
often sit under `agentctl adv`, in five groups, so the top level stays the
coordination surface a lane types all day:

| Group | What it holds in the Rust edition |
| --- | --- |
| `adv delivery` | Delivery evidence: `failed`, `queue`, `receipt`, `prompts`, `answer`, `cancel`, `requests`, `pacing` |
| `adv session` | Naming internals: `anchor`, `promote`, `bind-session`, `bind-profile`, `rebind-slot` |
| `adv ops` | Operations: `watch`, `watch-agents`, `tabs`, `health`, `services`, `install-units`, `turnover`, `run-headless`, `shutdown`, `redact`, `kill-pid`, `migrate`, `migrate-layout`, `retire-stale-registration` |
| `adv recovery` | Recovery: `restore`, `restore-teams`, `team`, `recovery`, `start-recovery`, `takeover`, `handback`, `handover`, `reset`, `repair` |
| `adv chat` | Chat administration: `init`, `grant`, `grants`, `revoke`, `grant-limit`, the gap repairs, `repoint`, `health`, `latency`, `jam`, `inspect`, `stranded`, `settle`, `retire`, `late-blocks`, `held`, `alarm`, `publish`, `open-thread`, the binding commands, `tick`, `run`, `migrate-state`, `deregister`, `launch` |

A family moves with its verbs intact, so `agentctl adv ops tabs --dry-run`
is still the bare listing beside `tabs enable`, and `services` keeps its
own `--root`, `--systemctl` and `--systemd-run` after `services` and before
its verb. `chat` itself keeps the reply loop and the reads around it —
`reply`, `sent`, `thread`, `status`, `history`, `context`, `close`, plus
`help`, `quickstart` and `userguide` — because a guide you have to know
`adv` to find isn't a guide. Bare `agentctl adv` lists the five groups, a
bare group lists its verbs from the parser's own summaries, and `--help`
says the same thing at each level.

The Python edition isn't a mirror, so its `adv` lists only what it
registers: `receipt`, `prompts` and `answer` under delivery; `anchor`,
`promote`, `bind-session` and `bind-profile` under session; `watch`,
`watch-agents`, `install-units`, `redact`, `kill-pid`, `migrate` and
`migrate-layout` under ops; `restore`, `restore-teams`, `reset` and
`repair` under recovery; and `launch`, `init`, `tick`, `run` and
`deregister` under chat administration, beside a `chat` that keeps
`status`, `history`, `context`, `reply`, `close` and the guides. Receipt
is a real command here too (see below), while summaries that still say
the edition refuses a command mean what they say.
The four names it refuses by name without registering — `pacing`, `tabs`,
`services`, `team` — refuse the same way under `adv`, exit 2 with nothing
on stdout, and no listing promises them; names it doesn't know at all gain
nothing from the tiering.

Inside `adv`, and nowhere else, a token may be the shortest unambiguous
prefix of the group or the verb at its own level. An exact name always
wins, so typing the whole word `watch` isn't punished by `watch-agents`
sitting beside it; an ambiguous prefix lists its candidates and exits 2
rather than guessing, and an unknown one names the group it searched.
Prefixes are for a person at a terminal. Scripts, skills and this guide
spell commands in full, and the top level and the old spellings never take
a prefix at all.

Every moved command keeps its old spelling as a hidden alias, so nothing
broke on the day the tiers landed. An alias prints nothing extra on stdout,
ever; the note naming the new spelling goes to stderr only when stderr is
a terminal, because a caller capturing both streams didn't ask for it.
Aliases stay for at least one release cycle past a clean grep of their
callers, and this change removes none of them. Hidden protocol didn't move
either — the hooks, the relay and runner modes, and the `ExecStop` helper
keep the argv that rendered settings and units already spell.

Globals keep their positions around the new words. `-C` stands only before
the command, which now means before `adv`, and `--registry` and the other
shared options work before `adv` or after the full verb; an option in the
middle, between `adv`, its group and its verb, is a usage error rather
than a command run from the wrong registry. Nothing about output changed:
defaults stay byte-identical, `--json` documents keep their schemas, an
`agentctl-error/v1` document still names the canonical verb rather than
its tier, and exit codes keep their meanings.

Two kinds of spelling in this guide stay old on purpose. Rendered and
installed units keep the old form, because a unit outlives a binary
upgrade and discovery reads its command line back to classify it, and the
exact commands agentctl prints — a bridge prompt's reply and `sent`
commands, the `receipt` field of a send, a `fix` or remedy field — keep it
too, since a prompt sitting in a queue may be read by an older binary than
the one that wrote it. The programs that read somebody else's command line
learned both forms in the same change: services discovery classifies a
hand-written `adv` unit beside the rendered old ones (the bridge's
`--state` still means bridge state there), a lock report names the
canonical verb for an `adv` holder, and the lean hook allows the exact
full-name `adv` equivalents of what it already allowed, never a prefix.

The core reads also answer `--json` with a versioned document, while their
default output hasn't changed at all, since scripts parse it. `list --json`
prints `agentctl-list/v1` (`registry` naming the registry that answered,
`agents` holding today's array, an incomplete listing still exiting 1);
`status`, `doctor`, `profiles` and `capabilities` keep their object and
carry `agentctl-status/v1`, `agentctl-doctor/v1`,
`agentctl-profiles-listing/v1` and `agentctl-capabilities/v1` (for status
that schema replaces the record's storage schema, which the stored record
keeps); `status --message --json` and `receipt --json` share
`agentctl-receipt/v1`; `read --json` wraps the text as `agentctl-read/v1`,
with token-shaped strings in the terminal text masked unless
`--show-tokens` is given. That scan has a cost worth knowing: a message
id sitting in pane text has a token's shape, and the read document
carries no id of its own to protect it, so the id masks too; the plain
`read` still prints the raw text, and an id in a document that names it
under its own key stays exact. Doctor's archived report, `tree`,
`history` and `requests` carry their own schemas the same
way. A runtime failure under `--json` prints one `agentctl-error/v1`
document (`command`, `error`, `exit_code`) on stdout beside the same
message on stderr and the same exit; a document that exits nonzero on its
own terms, like an unclean doctor or an undelivered receipt, prints itself,
and parse errors stay prose.

A name identifies one generation of a session. The registry also records its
runtime identity, selected adapter, native conversation when known, and delivery
artifacts. Reusing a name requires stopping its current session first. The tool
refuses a changed or unverified owner rather than treating a matching directory
or pane title as proof that it found the same agent.

`agentctl list` probes every agent's live state in parallel (at most 8 at
once). A probe is bounded by a 15-second deadline, checked between its
stages and before every pane read of its session scan: a probe stopped
that way reports `unknown` with a `probe_error` naming the timeout and
`probe_timed_out: true`, while one Herdr call already in flight can add
its own bound (the client's 30-second control timeout) past the
deadline. A probe that finishes late keeps its real state, marked
`probe_late: true`, instead of being replaced by `unknown`.
`agentctl list --no-probe` skips the live probe entirely and prints each
agent's registry record only, with no Herdr call; those record-only rows
carry `probe: "skipped"` and no live status fields.

Every status, list, and tabs row carries `last_turn_end_at`,
`last_turn_end_outcome`, `idle_seconds`, and `idle_source` (#2990).
Interactive agents measure their own transcript turn ends and headless
agents their exact event log. `idle_seconds` is set only when no turn,
request, or foreground tool is open and status is idle or done. Unknown
clocks stay null with source `unknown`; tab bare-shell and orphan clocks
keep those sources. `agentctl idle` prints the bounded turn-end timeline;
see `agentctl idle --help`. Measurement is Rust-only.

### Registry layout

The registry keeps its few fixed files at the top and gives every collection
that grows with the number of agents a subdirectory of its own, so the fixed
files stay easy to find however many agents have come and gone (layout 2):

```text
REGISTRY/
  profiles.json  settings.json  coordinator.json  restore.json  landing-queue.json
  .identity.lock  .coordinator.lock  .restore.lock  .chat_binding.lock
  .direct_reports.lock
  agents/NAME/           one directory per active agent: agent.json, queue/, logs
  agents/agent.json      the layout tripwire; not an agent
  locks/NAME.lock        the agent's lifecycle lock (and NAME.rank.lock,
                          NAME.watcher.lock, NAME.typing.lock and NAME.intake.lock for
                          queue-only sends, NAME.viewer.lock for its headless viewer,
                          NAME.turnover.lock for its headless turnover)
  archive/NAME-TOKEN/    retired agents
  bridges/NAME/          chat bridges (a state directory, or a link to one)
  .progress/  .waiting/  .renames/  .revives/  .inbox/
```

`archive`, `agents`, `locks` and `bridges` are therefore reserved and cannot name an
agent.

Builds before layout 2 kept each agent at `REGISTRY/NAME/` and its locks at
`REGISTRY/.NAME.lock` and `REGISTRY/.NAME.rank.lock`, with
`REGISTRY/.NAME.watcher.lock` beside them since the lock ranks below; the newer viewer and
turnover locks have no old form, so they are always in `locks/`. Both editions still read
that layout until 2026-11-26 (#593 registry-agents-subdir; its removal is
tracked as #597 registry-old-layout-removal), and always create new agents in
layout 2. `agentctl adv ops migrate-layout` reports what it would move;
`agentctl adv ops migrate-layout --apply` moves every agent, one at a time, each by one
atomic rename while it holds that agent's old and new lifecycle locks and the
registry's identity lock. Every command that changes an agent (`start`,
`adopt`, `stop`, `send`, `rename`, `revive`, and the like) runs the same
migration first, without waiting for any lock, and prints one notice on
standard error when it moved anything; `AGENTCTL_LAYOUT_AUTO_MIGRATE=0` turns
that off. Reads, dry runs, and the chat and inbox services never migrate.

An agent stays where it is, and is listed under `left`, while another process
works in its directory or holds a lock file there (a headless wrapper, a
drain), while its record names a path inside that directory (a turn runner's
runtime home), or when the migration's one ordinary-rank acquisition
cannot take both lifecycle locks within `--wait` seconds (default 10); a
later run moves it. The migration takes each lock file in the agent's
directory itself, without waiting, and holds them all through the move: a
headless wrapper or a drain that starts meanwhile is refused (a wrapper exits
75) instead of running in a directory that is moving. Before it moves an
agent, it creates the lock files a starting wrapper or queue would create
(`headless.lock`, `queue/.delivery.lock`, `queue/.binding.lock`) inside the
directory being moved; a dry run creates nothing. A dry run, and an automatic
migration that leaves an agent where it is, also take its lock files for a few
milliseconds: a headless wrapper starting in that moment exits 75, and a
supervised wrapper's unit starts it again, which counts toward the unit's start
limit. An agent whose directory, `queue/` or `queue/inflight/` cannot be listed
is left too ("cannot list its lock files"). A symlinked `queue/` is an
unsupported layout and is not descended: lock files behind it are not taken. A name with an agent in both layouts is listed under
`conflicts` and never touched: every command that uses that name refuses it
until a person keeps one copy and moves the other aside. Only a directory
holding an agent record ever moves: a top-level directory without one is
listed under `strays`, reported and left in place — a queue-by-path leftover
from an older program (an agent-teams build before layout 2) is one, and its
queued items need moving into the agent's queue by hand; an unknown
directory a newer build created is another. Known registry directories
(`restore/`, `locks/`, `archive/`, `bridges/`, ...) are reserved names and
never agents at all.
Running the migration again changes nothing.

A build older than layout 2 cannot see moved agents, and two tripwires make it
refuse the registry instead of misreading it. Before it starts, adopts, loads,
or renames an agent it lists `.renames/`, and stops at the file
`.renames/upgrade-agentctl-registry-layout-2` with an error naming it, before
it has done anything. `agents/agent.json` holds a JSON string, which such a
build reads as the unreadable record of an agent named `agents`, so its listing
and doctor report an error row, and the wrkslots liveness probe answers
`unverifiable` instead of calling a live agent dead. An older agent-teams is
not stopped by either: it writes into the coordinator's queue by path and
leaves a stray. So upgrade every program that uses a registry (each agentctl
copy, including pinned chat bridge and watcher binaries, agent-teams, and
copies of the liveness probe) before migrating it.
Even before any migration, the first new agent a layout-2 build creates puts
the tripwires in place.

#### Lifecycle lock ranks

Senders to one agent wait for its lifecycle lock at three ranks, by operation
rather than by process (#2834 agentctl-delivery-lag). In the Rust edition,
urgent covers the chat bridge and a chat repoint, interactive `send --urgent`,
and a headless send whose urgent flag is set — including the handoff request
of `turnover --interrupt`, which sets that flag for the request, so the
request waits urgent rather than as ordinary lifecycle work and the rise ends
with that send. Watcher covers only the urgent watch-agents notices that must
not wait behind the jam they report. Ordinary covers everything else:
child-done, batch, and status watcher notices, watcher drains, compact,
restore, drains, lifecycle work apart from that request, and plain sends,
including `--deliver-while-working` without `--urgent` — and every Python
lifecycle lock and layout migration, because the Python edition has no urgent
or watcher sender. A console line takes no
lifecycle lock, so it has no rank. So, within the bounds below, a peer STOP
no longer waits behind a watcher notice for the lock, and a watcher notice
no longer waits behind ordinary sends. This ranks
the lock only; what an agent reads next is the queue's own order.

`NAME.rank.lock` is the urgent gate, under its old name, and
`NAME.watcher.lock` is the watcher gate. Every participant takes its locks in
one acquisition: both layouts' locks for a layout-1 agent, the layout-2 lock
alone otherwise. A ranked waiter holds its own gate of every lock in its set
shared while it waits. A watcher attempt holds every urgent gate exclusive
across its lock attempts, and an ordinary attempt every urgent and then every
watcher gate, so no registered higher waiter exists at the instant of a lower
attempt; a failed attempt releases the gates and any lock it took before
sleeping, so nobody holds one layout's lock while waiting on the other. The
guarantee covers current ranked participants, after registration on every
gate of the waiter's set and before a deference cap of 300 s: a waiter that
has deferred that long without a break tries the locks anyway, so a stopped
gate holder cannot hold lower work off free locks for ever. No
first-in-first-out order is promised inside one rank. A layout migration is
inside the rule, not an exception to it: a waiter that resolved layout 1 is
registered on the layout-2 gates too, so neither the migration nor ordinary
work that resolves layout 2 after the move can pass it before the cap, and
when the move went first the waiter already holds the layout-2 lock, so there
is no retake to slip into. A Rust drain yields between probes only to a ranked
waiter at or above its own rank, a Rust try-only session follow or bind makes
the same one ordinary attempt on the whole set and is retried at a later scan,
and layout migration in either edition waits as ordinary work within its own
`--wait`, removing the layout-1 watcher companion with the other layout-1
locks. A Python holder never yields between probes, which the guarantee
allows: it binds new waiters, not holders. An ordinary rename is the one
stall worth naming, in either edition: holding the chat-binding lock and the
first agent's lifecycle lock, it can defer on the second agent's gates until
the 300 s cap if a ranked waiter is registered there.

A Rust waiter record and every lock report name the waiter's `rank` (`urgent`,
`watcher`, or `ordinary`); `priority` stays true only for urgent, and an
older record with no `rank` reads as urgent when its `priority` is true. The
guarantee is complete for both current editions within those bounds. Python
deference is ordinary only, and it adds no waiter record and no deadline to
the main lock: a contended Python lifecycle lock polls every 10 ms with no
total bound (the cap bounds deference only), where it once blocked in the
kernel. On the same files, mixed
builds are weaker in the same named ways: an old ordinary Rust sender defers
to a new urgent waiter apart from its old race and cap, an old watcher or chat
priority sender shares the urgent gate and can race a new urgent waiter while
a new watcher defers to it, an old ordinary sender ignores the watcher gate,
and an old Python build can race everyone. A program that flocks the lifecycle
file directly stays outside the guarantee. Upgrade every bridge, watcher, and
sender that shares a registry to get the whole rule.

The registry's `.direct_reports.lock` is a leaf in this order (#3015
agentctl-direct-report-cap): it is taken only after any lifecycle locks and
the identity lock a path already holds, and no lifecycle, identity, queue,
pane, or designation lock is taken inside it. A real Rust `delegate` first
takes the chat-binding lock a rename holds, re-canonicalises its target and
lanes under it, then takes the sorted lifecycle locks and this leaf, so a
rename's aliases cannot reorder the lifecycle locks part way. A real
`org move` or speaker grant or revoke (#3135) takes the chat-binding lock,
the designation lock, every record's lifecycle lock sorted by exact name,
identity, and then this leaf, while a coordinator replacement or a repair
apply (#3129) takes chat-binding and designation the same way, then its
target and lanes in sorted lifecycle order and the cap, without identity.
That is the one global order — binding, designation, sorted lifecycle,
identity where a path takes it, then the cap leaf — so a tree move holding
binding while it waits for designation cannot deadlock against a set holding
designation while it waits for binding, and a concurrent set and org move
simply take turns. Clearing a designation, and a rename following one after
dropping its own locks, take the designation lock alone. A replacement's or
repair's lane set is dynamic, so a set that changed while its locks were
taken drops them and plans again, bounded, rather than locking a new name
out of sorted order. A replacement drops it with its binding lock once the
designation lands, before declarations work, while an org move keeps its
whole set through its read-back. It is dropped before any launch, brief
delivery, or delegate send, and no pane lock ever stands beside it.

A finished-stamp round is the path that does hold the cap leaf under a queue
delivery lock, because scanning a queue a drain is moving work through would
stamp a lane that's working again. That round takes its whole set differently,
and the difference is what makes the combination safe rather than a new
deadlock. Every lock in the set is a nonblocking try in the global order —
binding, designation, the named lifecycle locks, identity, the subject's queue
delivery lock, then the cap leaf — so the round never waits on a later lock
while holding an earlier one, and it adds no wait edge in either direction. A
busy lock makes it drop everything and come back, and so does a judgement that
moved under the locks: if rejudging needs a name the round didn't lock, or a
queue it didn't lock, the round starts over instead of writing from a plan its
locks don't cover. Two minutes of rounds is the bound, after which the
transaction refuses and changes nothing. Drainers release delivery across their
readiness and typing waits, so the holds a try can meet are claims, commits,
and cancels. That's a reason a round usually gets in, not a guarantee that it
will: a queue somebody keeps busy for the whole bound leaves the stamp for a
later pass.

A drain's delivery yield and
pane retake, a countermand's second pane, per-item claim tries, and layout
migration's tries inside an agent directory still add no blocking edge to or
from the cap. A cap waiter therefore waits only on a holder doing registry
reads, a queue scan, and record
saves, plus an org move's designation side effects and read-back, and that
holder itself waits for no lock. The direct-report cap section below
says what it serialises and what can still change the tree outside it.

Workers run in the directory given by `--cwd` (default: the current directory).
They share its files and credentials. Separate Git worktrees are an operator
choice when simultaneous edits need isolation; agent control does not require
creating worktrees.

#### Queueing beside a delivery

`send --queue-only` stores a prompt and never waits for typing (#699). A delivery holds the
lifecycle lock while it types, up to minutes on a busy pane. In the Rust edition it also
holds `NAME.typing.lock` for that time, which says that the agent is only being typed to. A
queue-only send that finds it held stores its prompt at once, holding `NAME.intake.lock`
shared while it writes; the delivery waits for that lock before it lets go, so no rename,
revive, stop or replace can begin in between. Every other holder of the lifecycle lock makes
the send wait, and so do a raw slash command, an agent whose finished mark must be cleared,
and a failed prompt sent again under its id. An older build or the Python edition sets no
such mark: a queue-only send waits behind its deliveries as before.

## Private launch profiles and harness skills

Shared launch profiles may live in tracked `agentctl-profiles.json` at the
project root (#3104): only `schema` and `profiles`, never environment
values, host paths, masked paths or registry policy. The ignored private
file below overrides shared profiles field by field, so a fleet model
change is one reviewed commit. A declared Muse model is checked against
`muse exec --list-models` before a pane or record exists; an unlisted model
or failed probe refuses. The `muse-next` alias moves, so pin an explicit
model unless following its newest target is intended.

Repeated harness policy can live in `.agentctl/profiles.json` under the working
directory. When `--cwd` has no profile file, `start --profile` and `profiles`
use the one beside the registry, when the registry directory is named
`.agentctl`: an agent started in a worktree outside the project (for example a
slot directory) still uses the project's profiles. The file is deliberately
project-local and untracked. `agentctl`
requires `.agentctl/` to match a Git ignore rule, requires the directory and
file to be owned by the current user with no group or other permissions, and
refuses symlinks, hard links, malformed text, NUL, and credential-shaped
environment or argument names. A key it does not know is not refused, at the top,
inside a profile or inside its `agentcloud` settings: `agentctl` prints one
warning naming each such key by its path (`profiles.worker.surprise`) and
ignores it, so a key added by a newer `agentctl` never stops an older one that
reads the same file. Check that warning after editing the file: a misspelt key
is reported there, not refused.

```json
{
  "schema": "agentctl-profiles/v1",
  "workspace": "project-agents",
  "profiles": {
    "preferred-reviewer": {
      "harness": "muse",
      "mode": "interactive",
      "model": "provider-model-id",
      "reasoning_effort": "high",
      "argv": ["--approval-mode=never"],
      "env": {"ROUTING_SELECTOR": "provider-route"}
    }
  }
}
```

Every interactive profile must carry its harness's permission-bypass flag
in `argv`, and a profile without one refuses to load; an ad-hoc start
(`--harness` with `--harness-arg`) without one refuses the same way, as
does a revive, restart, restore, or turnover relaunch from recorded
arguments that lack it. The refusal names the profile (or agent), the
harness, and the exact flag to add: Claude Code takes
`--dangerously-skip-permissions` (or `--permission-mode bypassPermissions`),
Codex takes `--dangerously-bypass-approvals-and-sandbox` (or `--yolo`), and
Muse takes `--approval-mode never` (or `--yolo`). Headless profiles load without a
flag (their argv is empty by rule for codex/agy), but a headless Claude
start or wrapper launch refuses unless its harness args carry
`--permission-mode bypassPermissions` (or `--dangerously-skip-permissions`);
`--permission-prompts host` keeps routing hook "ask" decisions to the
wrapper alongside it. A headless Codex lane in the Rust edition has no
carve-out either: its start and every wrapper launch or relaunch require
`--dangerously-bypass-approvals-and-sandbox` or `--yolo`, since `codex exec`
gives the wrapper no prompt to hold. That flag can't come from a headless
profile, whose argv stays empty, so start the lane from an interactive
Codex profile with `--mode headless`, or name the harness and flag yourself.
agentcloud profiles
cannot carry one: agentcloudctl has no permission-bypass option, so the
profile listing reports `permission_bypass_warning` ("no bypass flag
known") instead of refusing.

The top-level `workspace` is optional. When present, it is the required Herdr
workspace label for every interactive session in the project. Starts resolve or
create that label, ignore an ambient `HERDR_WORKSPACE_ID`, and refuse an explicit
workspace ID that does not resolve to it. Automated input and reads refuse a pane
in any other workspace. Status, attach, goal queries, and wait remain available
for diagnosis; stop remains available for safe retirement unless a durable move
is incomplete. When the key is absent, starts use `HERDR_WORKSPACE_ID` when set,
otherwise the shared `subagents` workspace.
The label must be 1–128 UTF-8 bytes, have no surrounding whitespace, and contain
no control characters.

The top-level `launch_env` is optional. It gives every interactive agent this
registry starts or revives the team's own environment, whatever the profile:

```json
{
  "schema": "agentctl-profiles/v1",
  "launch_env": {
    "env_file": "/srv/team/agent-env.sh",
    "path_prepend": ["/srv/team/bin"]
  },
  "profiles": {}
}
```

Before typing the harness command, `agentctl` types one line into the new
pane's shell (and inside the slot box, after `--slot` enters it):
`export BASH_ENV='<env_file>' PATH='<path_prepend joined by :>':"$PATH"`. The
line runs after that shell's startup files, so the directories stay first on
the harness `PATH` even when `~/.bashrc` reorders `PATH`, and it works the same
under Herdr and tmux. `BASH_ENV` makes every non-interactive `bash -c` tool
shell of Claude, Codex, and Muse source `env_file` before each command, so
editing that file reaches running agents on their next tool call. Write it
idempotently, for example
`TEAM_BIN=/srv/team/bin; PATH="$TEAM_BIN:${PATH//$TEAM_BIN:/}"; export PATH`.
With `path_prepend`, Codex starts with `-c allow_login_shell=false` unless
your arguments already set that key, because its login-shell snapshot would
otherwise put startup-file directories first. Either key may be omitted, but
not both. Paths must be absolute, directories may not contain `:`, and at most
16 directories are accepted. A start or revive refuses when `env_file` is not a
regular file or a directory is missing, and refuses root slot isolation, whose
relay runs the harness without an interactive shell. The pane shell must accept
`export NAME=value` (bash, zsh, or another POSIX-style shell).

The top-level `required_env` is optional. It names, per harness, environment
variables that must be present and nonempty in a launched process's
environment, so a profile-less launch cannot silently miss a mandatory
setting:

```json
{
  "schema": "agentctl-profiles/v1",
  "required_env": {"codex": ["EXAMPLE_GATEWAY"]},
  "profiles": {
    "gw": {
      "harness": "codex",
      "mode": "interactive",
      "env": {"EXAMPLE_GATEWAY": "https://gateway.example.invalid"}
    }
  }
}
```

Every launch path (`start`, `run-headless`, `revive`, `restore`, `restart`,
and turnover relaunch) refuses when a required variable is missing or empty.
The refusal names the variable, whether the registry `required_env` or a
profile declared it, and a profile that sets it when one exists. A profile
may also carry its own `required_env` list, which adds to the registry's for
that profile's harness. Registries with no `required_env` behave exactly as
before.

The top-level `required_env` is optional. It names, per harness, environment
variables that must be present and nonempty in a launched process's
environment, so a profile-less launch cannot silently miss a mandatory
setting:

```json
{
  "schema": "agentctl-profiles/v1",
  "required_env": {"codex": ["EXAMPLE_GATEWAY"]},
  "profiles": {
    "gw": {
      "harness": "codex",
      "mode": "interactive",
      "env": {"EXAMPLE_GATEWAY": "https://gateway.example.invalid"}
    }
  }
}
```

Every launch path (`start`, `run-headless`, `revive`, `restore`, `restart`,
and turnover relaunch) refuses when a required variable is missing or empty.
The refusal names the variable, whether the registry `required_env` or a
profile declared it, and a profile that sets it when one exists. A profile
may also carry its own `required_env` list, which adds to the registry's for
that profile's harness. Registries with no `required_env` behave exactly as
before.

A team that runs agentctl from its own pinned build can tell which source a
binary came from, and catch a build left behind when the pin moves. Build with
`AGENTCTL_SOURCE_COMMIT` (the 40-character commit of the checkout),
`AGENTCTL_SOURCE_DIRTY` (`0` or `1`) and, optionally, `AGENTCTL_SOURCE_FP` set in
the build environment, for example from
`git -C CHECKOUT rev-parse HEAD` and
`git -C CHECKOUT diff --quiet HEAD && echo 0 || echo 1`.

Such a binary prints `commit <sha>` (with `(dirty)` when set) on the line after
its version, and `capabilities` reports `build.commit` and `build.dirty`. When
`AGENT_UTILS_CHECKOUT` names the team's checkout (the team env file is a good
place to export it), every command compares the binary's commit with that
checkout's `HEAD`, reading Git's files directly without running Git. On a
mismatch it prints a warning, and commands that change agents' state (`start`,
`stop`, `send`, `revive`, and the like) refuse with exit status 75 unless
`AGENTCTL_ALLOW_STALE=1` is set. A build that names no commit is never checked.

Within each profile, `harness` and `mode` are required. `model`,
`reasoning_effort`, `argv`, and `env` are optional, and so is `record_edges`:
`false` makes `start` with this profile record no `created_by` or `managed_by`
edge (see [The coordinator and the control tree](#the-coordinator-and-the-control-tree-rust-edition)).
`role` (`coordinator`, `liaison`, `coordinator-hands` or `worker`) and `protocol`
(`self-tooling` or `hands-delegating`) are optional too: they launch nothing,
and the Rust chat bridge stamps each request delivered to an agent of this
profile with them (#897 chat-latency-stamps; see `agentctl chat userguide`).
Values are parsed as JSON strings and passed as literal
arguments or environment entries; they are never shell-expanded. A profile
cannot specify the model or effort both structurally and in `argv`. When
`--profile NAME` is present, explicit `--harness`, `--mode`, `--model`,
`--reasoning-effort`, `--harness-arg`, and `--env` are refused instead of
silently winning or losing. The one exception is the Rust wrapper's
`--mode headless` on an interactive profile, which is how a headless lane
gets the argv, model and effort a headless profile can't carry; the profile
still selects everything else. The config is not a credential store. Environment
values are not written to session records or profile-list output; raw arguments
are launch policy and therefore must not contain secrets. Raw Codex
`-c`/`--config` and `-p`/`--profile` arguments cannot accompany a structured
model or effort because those opaque settings could override the structured
selection.

A chat-driven coordinator must never park its turn on an in-TUI question
(#1158 coordinator-never-blocks): while it waits for a person at its own
terminal, nothing queued to it is read, and on unblock it all arrives at
once. It should ask the owner over chat and keep working. Each harness's
blocking question tool is disabled in a different place:

| Harness | Blocking tool | Disable it |
| --- | --- | --- |
| Claude Code | AskUserQuestion | `"AskUserQuestion"` in `permissions.deny` (`~/.claude/settings.json` or the project's `.claude/settings.local.json`) |
| Muse | `request_user_input` | pass `--disable-request-user-input` in the profile's `argv`; Muse has no persistent settings key for it. `agentctl profiles` shows `blocking_question_warning` on a Muse profile missing the flag, and `start` warns the same way |
| Codex | `request_user_input` (Plan mode) | `[tools.experimental_request_user_input] enabled = false` in `~/.codex/config.toml`; the `features.default_mode_request_user_input` pin alone leaves Plan mode exposed, and a profile with a structured model/effort cannot carry the raw `-c` form |

Interactive profiles support Codex, Claude, and Muse, plus `agentcloud` in the
Rust distribution (see [Agentcloud sessions](#agentcloud-sessions)). Headless profiles support
Codex, AGY, and Muse in installations that include the worker extension, and a
headless Codex or AGY profile carries neither argv nor an effort. The Rust
wrapper's Codex lane therefore doesn't start from one of those profiles: it
starts from an interactive Codex profile with `--mode headless`, which is where
its bypass flag, model and effort live, or from an ad-hoc start. A profile
carrying `env` entries can't run headless in either case, because a wrapper
refuses profile environment outright, so a Codex profile that selects its
gateway through `env` stays interactive.
Headless Muse keeps `exec`, `--json`, `--session-id`, and the prompt under the
runner's control. Extra options with values use one literal `--option=value`
entry; repeatable options such as `--image=...` may be repeated.

```sh
chmod 700 .agentctl
chmod 600 .agentctl/profiles.json
agentctl profiles --cwd .
agentctl start reviewer --cwd . --profile preferred-reviewer
```

To resume a saved local interactive Claude, Codex, Muse, agy, or Pi conversation with
a project profile's launch settings, combine `--profile` with `--resume`:

```sh
agentctl start reviewer-again --cwd . --profile preferred-reviewer --resume SESSION
```

The profile still selects the harness, model, effort, arguments, and environment.
Its raw arguments cannot repeat the resume selector. A conversation already
registered under another agent name is refused. Headless and agentcloud profiles
do not accept `--resume`.

**Antigravity CLI (`agy`), Rust edition.** An interactive `agy` profile needs
`--dangerously-skip-permissions` in its argv and a `model`. Every agy model id
carries its reasoning effort as a suffix (`gemini-4-neon-high`), and agy refuses
`--effort` beside it, so the profile's `reasoning_effort` must name that suffix:
agentctl checks the two agree and passes no effort flag.

```json
"agy-neon-high": {
  "harness": "agy",
  "mode": "interactive",
  "model": "gemini-4-neon-high",
  "reasoning_effort": "high",
  "argv": ["--dangerously-skip-permissions"]
}
```

agentctl adds session-only settings that trust the launch directory
(`--settings {"trustedWorkspaces":[CWD]}`, never written to agy's settings
file), unless the argv already passes `--settings`. For `start --slot`
that directory is the resolved slot, not the directory the caller stood in.
agy mints each new conversation's id itself; agentctl reads it from the
conversation files the running process holds, so `--resume`, `restart` and
`revive` replay it with `--conversation ID`.

**Pi (`pi`), Rust edition.** A Pi profile needs no permission flag, because
Pi doesn't ask before tool calls. agentctl assigns the session, trusts the
launch directory for that run, and maps `reasoning_effort` to `--thinking`.
Exclude the question tool for an unattended lane, since agentctl doesn't
answer Pi forms and a question in a pane waits for a person:

```json
"pi-lane": {
  "harness": "pi",
  "mode": "interactive",
  "model": "provider/model-id",
  "reasoning_effort": "high",
  "argv": ["--exclude-tools", "ask_question"]
}
```

`agentctl start NAME --mode headless --harness pi` runs the same harness
over RPC through the headless wrapper. Approvals never wait there: extension
dialogs are cancelled at once, so the default unit needs no
`--no-approvals`. Cloud profiles can also name `"harness": "pi"` in their
`agentcloud` block. The harness support matrix's Pi section says which
rows a live pane, a live wrapper turn, and a live cloud session still owe.

`agentctl skill install` installs the bundled `agentctl` skill for Codex,
Claude, Muse, and Pi (with `--harness pi`). A byte-identical installation is left unchanged. Divergent
content and symlink destinations are refused unless a regular file is replaced
with explicit `--force`; symlinks are never followed. Select one or more targets
with repeatable `--harness`. Codex and Claude receive the file directly in
their configured skill roots. Muse is installed through its native
`muse skills install --scope user` command and managed XDG skill store; the
command is skipped when that managed copy is already byte-identical.

## Start and delegate

```sh
agentctl start reviewer --harness codex --cwd /work/project \
  --brief 'Review the current changes and report actionable findings'
agentctl start implementer --harness claude --cwd /work/project \
  --file /tmp/implementation-task.txt
agentctl start gateway-worker --harness codex --cwd /work/project \
  --env ROUTING_SELECTOR=provider-route \
  --brief 'Use the configured gateway for this task'
agentctl list
agentctl status reviewer
agentctl send reviewer 'Focus on cancellation and restart behavior'
```

Every record-creating `start` in either edition first passes the registry's
direct-report cap: a manager already full refuses the start before any pane,
record, slot claim, or brief, and the Rust edition's `delegate` and
`start --takes-reports` are the way to split the team instead. See "The
coordinator, the control tree, and the direct-report cap" below.

Past that check, an interactive start asks whether the backend could
launch the harness at all, in both editions (#3402). A Herdr executable
that isn't there refuses by name, and so does a Muse pane harness
nothing resolves, before any slot query, workspace probe, pane or
record — and, in the Rust edition, before any settings render — so
`list` and `doctor` don't trip over a lane nothing could have started.
Herdr starts its native Claude Code and Codex kinds by name, so their
binaries aren't the preflight's business, and only presence is proved:
a server that isn't answering still fails the launch, and that record
stays, because a tab may exist. A harness agentctl launches itself
resolves from an `AGENTCTL_<KIND>_BIN` override first, for any harness,
then from `PATH`, then from the fixed install locations a unit with a
bare `PATH` depends on, with the named home before the account home. A
`PATH` entry counts only where it's absolute and its directory isn't
group- or other-writable, and the binary itself must be a regular,
executable file nobody else can rewrite, so the working directory
can't choose a harness and neither can somebody who can plant one. An
entry that fails either check is skipped rather than refused, because
the next entry or the fixed locations may hold the real install.

### One orientation for a fresh conversation

A brief doesn't need to teach the shared rules, because agentctl puts a
short orientation above a fresh conversation's brief and leaves your
words verbatim below it. The text names the agent and who it answers
to, says which verdict words may open a reply when work stops — waiting
counts as blocked, with the wait named in the same line — and explains
messaging: `agentctl send` rather than a typed terminal, `--queue-only`
toward a manager unless delivery proof is needed that turn, and no
completion message where `watch-agents` runs. One renderer per edition
serves the injected text and `agentctl orientation`, and the local text
matches byte for byte across editions for the same inputs. The command
renders that template from the registry's *current* settings, though,
so a lane taught before you changed the words or the manager keeps
what it was taught, and the command won't reproduce it. It fills in
the calling agent where ancestry proves it, else `$AGENTCTL_AGENT`
where a record answers to it; an unknown caller gets blanks rather
than an error, and the command writes and migrates nothing, a registry
that doesn't exist yet included.

Who the text names as the manager takes some care, because naming an
agent nothing can reach helps nobody. It's the nearest reachable agent
up the recorded `managed_by` chain — reachable means the record says
running or starting, and a paused manager stays named, since pausing
doesn't change who a lane answers to — else the designated coordinator
where that's reachable too, else nobody. A dead coordinator yields
nobody rather than a stale name, and cycles and self-edges end the
walk. Both editions see the same records here, headless wrapper and
cloud lanes included, so a headless coordinator can be named. A start
composes its orientation at the direct-report cap check, so the
manager and the words are the ones that stood then, not the ones a
slow launch might find later.

Which paths teach is deliberately narrow:

- A fresh start **with a brief** teaches once: an interactive lane in
  either edition, a Rust headless wrapper lane, a Python turn-runner
  lane, and a cloud session, whose paragraph admits that no watcher
  reads its verdict and puts the whole report in the reply a person
  reads. An ordinary brief carries the teaching in its own queue item;
  a slash brief is the exception below. Purpose, the direct-report
  cap, and the roster still read your pristine brief, and a sender
  header you wrote by hand still stamps the queue item's sender. A
  whitespace-only brief refuses on its own bytes, because an
  orientation above blank work isn't blank.
- In Rust, a fresh revive or harness switch queues the orientation
  alone as a barrier (see "Delivery order" below) before the carried
  queue, with the auto-fresh notice as the barrier behind it where one
  applies, and it does both inside the journal, before the journal
  goes. A crash therefore leaves a journal a rerun finishes rather
  than a queue nobody revisits. That isn't true of either edition
  alike, though: Python can finish a revive journal Rust wrote
  where no restart journal or coordination makes the lane Rust's,
  while a switch or replace journal is Rust's alone, since Python
  has neither verb and refuses the pair instead. Restore rides
  that revive and adds
  nothing of its own. A replace carries the teaching inside its
  journalled first prompt, under the new name, and that prompt is a
  barrier of sequence 0, so work arriving during the relaunch can't
  go first. A replace journal an older build left in flight gets a
  teaching barrier of sequence 0 in front of its brief at sequence 1
  where the brief is still undelivered, pending or failed alike. A
  brief an older build already delivered gets no late barrier, since
  none can stand in front of a delivered prompt: the brief carries
  whole to `processed/`, and the result and its warnings carry
  `orientation_gap`, saying the fresh conversation finished untaught.
  A turnover successor gets the teaching in the prompt its journal
  records word for word, so a rerun can't refuse its own text after a
  manager or settings change.
- A single-line slash brief travels bare, because prose above a `/goal`
  would turn it into ordinary text, and the orientation follows as its
  own message, ordered after the brief by name. Both queue before
  either drains. That order has honest edges, and they're worth
  knowing rather than papering over. Ordinary work may pass a slash
  the pane is holding for an idle moment; only its teaching waits. If
  the brief is filed failed, cancelled, expired, superseded or simply
  missing — a crash between the two writes leaves the teaching alone,
  for instance — the teaching is released, because teaching a fresh
  lane beats wedging it on a brief that isn't coming. So outside the
  cloud, a refused goal doesn't necessarily teach nobody. On a
  headless lane, an owner request that arrives before the wrapper's
  first pickup can still run before the brief, as it always could;
  what can't happen is the teaching running before the slash it
  follows. The cloud is the strict one: a goal there keeps its
  orientation separate even when the goal runs to several lines, and
  a withheld or failed goal sends no orientation after it.
- Nothing routine repeats it. A resumed conversation already holds it,
  whether the resume came through `--resume` or through the harness's
  own raw selector in a profile or `--harness-arg` (Codex and Muse
  `resume`, Claude Code `--resume`/`--continue`, and the Antigravity
  and Pi selectors; a Pi run with `--no-session` is ephemeral rather
  than resumed, so it stays fresh). The turn-runner needs no such
  check, since its runner owns Muse's session identity and refuses a
  raw selector outright. Ordinary sends, batches, and chat requests
  carry no teaching at all. The chat bridge's silence reminders and
  notices about real failures stay as they were, since those are news
  rather than a refresher.

Size checks run on the text that will actually travel, before anything
exists to clean up. An interactive start in either edition checks the
composed prompt — orientation included, control characters shown as
escapes, a resumed brief included — against the 120 KiB typed limit
while the name is still free. That start limit is new in the Python
edition, whose enqueue never had one, so a Python start used to queue
a prompt a Rust drain later refused; it's scoped to start briefs,
because this edition's turn-runner hands numbered turns to its runner
and has no typed limit to apply. A cloud start counts the orientation
in its first input before any session exists, a replace checks its
whole composed first prompt in the plan and the run alike, and a
headless harness reads a pipe, so no size limit applies there at all.

The gaps are just as plain. A start with no brief sends nothing, rather
than waking a turn just to teach, so give a lane a brief when you want
it oriented. `chat launch`, adopt and attach-self, a turn-runner
`reset`, `anchor --new-conversation`, and `herdr-subagents` stay
untaught too, because none of them hands a fresh conversation a brief
through a registry that can name its manager and its words; point such
an agent at `agentctl orientation` when it matters.

The registry owns the verdict words. `done_markers` in
`REGISTRY/settings.json` holds 1 to 16 markers of 1 to 64 bytes each,
with no duplicates, no leading or trailing whitespace, no control,
direction, line-separator, default-ignorable or
interlinear-annotation character anywhere, and
no first character the verdict parsers strip (whitespace, `*`, `_`,
`#` or a reply bullet). Those refusals aren't fussiness: a marker a
parser strips, or one the queue's text rule rewrites on its way to the
screen, can never match what a watcher listens for. With exactly two
the order is finished, then blocked, and any other count renders the
exact prefixes without inventing meanings for them. A missing key or a
damaged file is the `DONE:` and `BLOCKED:` default without comment,
because damaged settings must never stop a start, while a value that's
present but unusable is the default *whole*, with a warning naming
why. `watch-agents` re-reads the same key at the top of every pass, so
changing the words needs no watcher restart and a pass and its quick
checks share one set. That still isn't agreement by construction,
though: lanes taught before the change keep the older words in their
conversations, and only a fresh conversation learns the new ones. A
command line that pins `--done-marker` wins for that watcher only,
warns on stderr that orientations render the registry's words, and
takes the registry's rule as a usage error rather than a fallback;
move the words into settings to bring the two back together.

Custom words carry one real cost. A verdict bypasses the watcher's
routine notice interval only when the exact marker `BLOCKED:` is in
the configured set and opens the verdict, never by free text after
another marker. A registry that renames its blocked word therefore
gets blocked verdicts at routine digest speed, however the new word
reads, while a blocked *agent* (an approval prompt or a guardrail
refusal), a dead agent and a red alert stay urgent as before. The
permission-denial note a lane receives uses the configured words, so
nothing tells it to say a word no watcher reads.

`--model` selects an accessible model; omission preserves the harness default.
`--reasoning-effort` maps to the selected harness's structured effort option.
`--harness-arg=ARG` passes a literal argument to an interactive harness and may
be repeated. `--resume SESSION` resumes an explicitly identified conversation.
When `--resume` is set, raw Codex `resume` and Claude
`--resume`/`--continue` selectors are refused before registry state is created.
Use `--workspace-id` to choose an exact Herdr workspace. Its default is the
configured project workspace, then `HERDR_WORKSPACE_ID`, then the shared
`subagents` workspace. When project config contains `workspace`, an explicit ID
must resolve to the same label. Adoption's `--workspace` assertion must also
equal that configured label. To migrate an existing agentctl-owned native Herdr agent without
restarting its process or native conversation, run:

```sh
agentctl move reviewer
```

The configured destination workspace must already exist. Move accepts only a
running owned native Herdr agent. It verifies the source pane, one-pane tab,
agent name, harness, working directory, destination label, and Herdr's returned replacement IDs.
It then rebinds the durable delivery queue and commits the new pane/tab/workspace
identity. Adopted and custom-pane sessions are refused because they do not have
the native name-based recovery identity required after a cross-workspace move.
If the process is interrupted after Herdr moves the pane, status reports the
pending destination and instructs the operator to rerun `agentctl move NAME`.
That repeat recovers and commits the new identity. Stop refuses while such a
move intent is pending so it cannot archive the old record and orphan the moved
pane. If project configuration no longer contains `workspace`, the repeat uses
the exact destination workspace ID already stored in the intent; it never
retargets the move from ambient state. A repeat after the record was committed
but before intent cleanup recognizes the completed destination and removes the
stale intent.

Interactive Herdr starts also accept repeatable `--env KEY=VALUE`. Each entry is
passed as one literal argument to Herdr when it creates the tab, before the
harness starts; spaces, shell characters, additional `=` characters, Unicode,
and an empty value are not expanded or rewritten. Names must match
`[A-Za-z_][A-Za-z0-9_]*`, and neither names nor values may contain NUL. This
option does not apply to headless workers.

Herdr 0.9.3 can report Codex as `unknown` while its composer is idle. For
startup and durable drain, agentctl can prove readiness from an empty Codex
composer with a recognized idle footer, checking the same foreground process,
terminal, and native identity before and after reading the screen. Busy input,
drafts, menus, and trust prompts still block delivery. The reported status
remains `unknown`. A startup timeout is accepted only for Herdr's exact startup
timeout response and this positive readiness proof; other launch errors remain
failures. Codex can still be drawing its composer when Herdr gives up (a startup
hook, a slow gateway), so after that timeout agentctl keeps looking for up to the
startup timeout again, at most 15 seconds more. Herdr 0.9.3 also drops the name
of an agent whose startup wait timed out, though Codex keeps running in the
pane; once the pane is proved ready, agentctl names its agent with `herdr agent
rename` and checks that the name resolves to the same pane and terminal. Any
`agent start` that still times out reports what it observed: Herdr's agent kind
and status, its screen-rule verdict, whether the name was applied, and the last
six non-blank screen rows (an argument error or a stuck startup screen shows up
there).

Muse is launched through Herdr's generic `pane run` interface. `agentctl`
resolves the installed executable, launches a shell-quoted literal argv,
verifies its kernel `/proc/PID/exe` identity and any supplied foreground argv
in the allocated pane, and then publishes pane-local agent
status. New owned sessions persist the Linux boot ID, PID, process start time,
and executable device/inode before readiness checks. Subsequent operations bind
to that tuple and intentionally do not consult the installation pathname, so
an atomic package upgrade may leave `/proc/PID/exe` marked `(deleted)` without
invalidating the still-running session; the new image applies only to future
sessions. Interactive shebang scripts and other binfmt wrappers are refused
because their kernel executable identity belongs to the interpreter rather
than the configured harness. Records without the tuple retain strict
current-path verification and are not auto-migrated after their image is
already deleted. It never resolves this adapter with `agent get NAME`. A visible
workspace-trust prompt fails startup and leaves the pane for a human; only an
owner-configured literal `--trust-workspace` argument bypasses that refusal.
Herdr may omit foreground argv. A new launch can still be pinned only when its
kernel executable matches the already-opened launch image; names and command
text cannot substitute for that proof. Malformed supplied argv is refused.
For delivery, the adapter verifies the same foreground Muse process and a bare
idle composer, inserts the prompt as one bracketed literal paste with Herdr's
`pane send-text` (so embedded newlines cannot submit it), proves the draft is
visibly present in the bottom composer, re-verifies the recorded process, and
only then sends `Enter`. It marks
the queue item delivered only after the same literal prompt has moved out of
the composer into Muse's transcript. A redraw or error that leaves the draft in
the composer is not acceptance. Failure
after either input boundary remains `possibly_submitted`; it is never replayed
automatically. Every refusal before the paste (a draft or menu in the editor, a
prompt containing NUL or an escape character, a changed process) leaves the
message pending, exit 75. A Muse pane that is running a turn takes ordinary
follow-ups in the Rust edition, as described under `send`.
In the Rust edition, a draft left in the Muse editor no longer holds every later
prompt when agentctl typed it itself. Muse can put a prompt back in its editor
after agentctl proved it delivered: a prompt steered into a running turn shows at
once as a user turn, and when the steer fails later (around a context compaction,
for one) Muse returns it to the editor unsent, where it would refuse every later
delivery, the owner's chat requests included. So a steer proved only by the screen
(a user turn, or Muse's `◆ Queued input`) counts only once it has held for 3
seconds without the prompt coming back; one that comes back has Enter pressed
again. Muse's journal recording the prompt as an accepted intent is proof at
once, since Muse never records a steer it refuses. A prompt typed into an idle
Muse whose Enter Muse missed, so that it is still the whole editor, has Enter
pressed again, at most four times in all, with a doubling wait. And a delivery
that finds the editor holding a draft (a working pane, or an idle one that reads
`staged`) asks whether agentctl typed it: the draft must match, as Muse draws it
(whitespace aside, and the `sent:` field of a chat prompt's header aside), the
text of one of the last five prompts (a batch counts as one) this agent's queue
records as typed (in `processed/` or `failed/`, within 48 hours), and that text
must open with a sender header or be a batch of queued messages. A prompt Muse
puts back comes back soon after it was typed, and every later delivery is
refused while it is there, so it is among the last few; an older prompt a person
recalled into the editor is not. A draft Muse shows only as its `[Pasted Content
N chars]` placeholder, which a person's paste of the same length would also
show, matches only the very last prompt typed, if that has exactly N characters
and was typed within 6 hours. Such a draft is submitted with Enter (pressed
again, at most three times, while the same draft stays) and counts as submitted
once the editor has stayed empty for 3 seconds, since its steer can fail again;
only then does the delivery carry on. The draft's queue record gains
`draft_recovered_at` and `draft_recovered_evidence`. Any other draft may be a person typing: it is
never submitted or cleared, and the delivery stays pending: a working pane's
refusal names the draft by its length only (`the Muse editor holds a draft that
agentctl did not type (41 characters on 1 row(s)); a person may be typing it`),
and an idle pane is refused as `staged`, worded as in every edition. Either way
`watch-agents` and the chat bridge's owner alarm report it. The owner's requests
therefore wait behind an agent's stuck message only as long as that recovery
takes; the owner-first order of the queue and the bridge's lock priority cover
prompts agentctl has not typed yet, and cannot reach one already in the editor.
The same recovery covers Claude Code and Codex in the Rust edition, more
narrowly, since in both Up on an empty composer recalls the newest prompt, which
for a managed agent is the one agentctl last delivered, and a person who recalls
it means to edit it. A delivery that finds their composer holding a draft
submits it, with the key a prompt typed then would get, when it is one prompt
agentctl quarantined rather than proved delivered (one still staged when its key
was given up on, say), or a run of two or more of the latest prompts in the order
they were typed, as Codex moves the inputs it held for a turn back into its
composer when the turn is interrupted. A prompt quarantined as typed into the
wrong program never counts, for any harness. The key is never pressed while a
question, a menu or a picker shows, where it would choose an option. A turn the
submitted draft starts in Claude Code makes the prompt being delivered wait for
the next delivery unless the sender opted in to typing into a working Claude
Code. An idle Codex reads `unknown` rather than `staged`, so its readiness wait
looks at its composer once. A draft agentctl cannot submit is refused with the
same wording as any other draft, so the chat bridge's
`--stale-composer-clear-after` still sees it. A draft shown only as a paste
placeholder matches by what the placeholder tells:
`[Pasted Content N chars]` (Muse, Codex) the very last prompt of exactly N
characters, and `[Pasted text #K +M lines]` (Claude Code) only the prompt whose
queue record holds that very label as `paste_label`, recorded when agentctl saw
the harness draw it, since the paste number names one paste and a person's paste
of the same size gets another. A placeholder left in the composer counts as a
draft even where a harness draws it faint (as some Codex builds do), so it is
never typed after. agentctl never clears a draft: a placeholder stands for text
the harness keeps (one Backspace deletes it whole in Claude Code and Codex), and
deleting it would lose a prompt that Enter delivers. A spare Enter on an empty,
idle composer redraws nothing and submits nothing in Claude Code and Codex
(observed on both), and does nothing in the Muse model the tests use, so a press
that meets a draft just as it leaves does no harm. An Enter is never sent blind,
though: on a question, a menu or a picker it would choose the highlighted
option.
Each screen is read between two checks of the pinned process, which is what
identifies it as Muse's once Muse 1.4 has scrolled its `Muse Code X.Y.Z` header
away. A long paste that Muse collapses to `[Pasted Content N chars]` counts as
the draft only when N is the prompt's exact length in code points, with CRLF
counted once. A paste Muse wraps over several rows counts when its text matches
with or without a space at each row break, since Muse wraps inside words and
paths as well as after hyphens. In the Rust edition, a paste that never shows as
the whole editor is taken back out of it before any Enter instead of being left
there; the message is still quarantined as possibly submitted, since a paste
Muse did not take as one paste can submit a line at each newline. Of the text
Muse prints at the end of its status footer after
three or more spaces, only its two known notices, `Paste again to expand for
editing` and `Hook · ...`, are ignored; anything else there, or Muse's progress
line (`◇ Thinking (3s · esc to interrupt)`) as the last line above the editor,
keeps the pane working.
An owned session takes input at any one status-footer mode: `Auto-review`,
`YOLO`, the three-field standard footer, or `Launch overrides`, which Muse shows
when launch arguments such as `--trust-workspace` or `--approval-mode` override
saved settings. Its approval mode is the one its launch profile chose. The
footer mode does not limit where a misrouted prompt lands, since a program that
takes over the pane between a check and a write is not the one whose footer was
read; the process checks around every effect are the defense against that.
Requested reasoning effort is launch intent, not proof of the provider's
resolved effort. In deployments where an `ultra` gate is closed, Muse can
visibly resolve the request to `xhigh`. `start` and `status` preserve that
bounded sentence as `startup_warning` and report the explicitly selected
`effective_reasoning_effort`; they do not relabel requested `ultra` as the
effective setting. The live footer remains the primary UI evidence.

Environment values are launch-only input. `agentctl` does not write them to the
session registry or return them from `status` or `list`. They still become part
of the launched process environment and are not a credential vault; use the
host's ordinary credential facilities for secrets. If a launch using `--env`
fails, its retained status record uses a generic diagnostic so terminal-control
errors cannot copy a value into later status output; the immediate command still
reports the launch failure to its caller.

### Change a Muse pane model live (Rust edition)

```bash
agentctl set-model worker model-second --live
```

Plain `set-model` records a relaunch override. `--live` changes a local
interactive Muse pane now, without restart. The pane must be verified idle,
with an empty editor and no agentctl or Muse queued input. Agentctl pastes
`/model MODEL` once and presses Enter once. It updates the override, resolved
model, and effective effort only after Muse's strict answer and footer prove
the switch, so `status` and `list` agree at once.

Busy, staged, queued, paused, unreachable, and truncated-footer cases refuse
before typing. Uncertain input updates no metadata and is never retried
automatically. Inspect the pane before a deliberate rerun. Muse may also save
a catalogued model as the user's saved default.

Claude Code and Codex refuse `--live` by name and name restart, because only
their pickers are proved here. Headless, relay, and adopted foreign records
refuse too. Plain and live `set-model` refuse AgentCloud, because recording
and restart do not patch the cloud session model.

A probed interactive row also reports the model the harness runs now
(#2838). `status` and `list` read the bounded, stamp-cached tail of the
agent's own session transcript — the same read as the idle clock in the
Rust edition — and report its latest model as `resolved_model` and
`effective_model`: Muse's last per-run model configuration, Claude
Code's last assistant model of its own (never a sidechain or the
synthetic error entry), Codex's last turn-context model. So a lane
switched by an in-session `/model` shows the new model on the next probe.
The probe writes no record, `model_source` still names where the
*declared* model comes from (`override`, `profile`, or `none`), and the
stored fields stand when the transcript cannot be read, the tail names no
model, the probe timed out or was skipped, and for cloud, headless, and
unknown agents. A recorded `set-model` override is visible before it
applies: `effective_args` carries it (launch values stay redacted without
`--show-argv`), the relaunch launches it, and the stale resolved model is
cleared before launch capture reads the harness's record again. A failed
Muse run's turn error also carries the HTTP status its task status
record named, correlated by run id, and the terminal's retryable flag, so
the watcher names the status.

### The sender header on every prompt

Every prompt `agentctl send` delivers opens with one line naming who sent it
and how, whatever the path (queued, typed at once, headless, agentcloud, or
`--urgent` where the edition offers it) — the one exception is a proved
`--raw-slash` command, below — and so does every prompt
`herdr-agent send` delivers:

```text
[from cl-foo via agentctl · reply: agentctl send cl-foo]
Please also check the cancellation path.
```

The grammar is `[from SENDER via ROUTE( · KEY: VALUE)*]` on a line of its own.
SENDER holds no white space, `·` or `]`; ROUTE and each VALUE hold no `·` or
`]`; readers ignore keys they do not know. ROUTE is `agentctl`, or
`agentctl --urgent` for an urgent send. SENDER is, from the first source that
names one:

1. the registered agent whose pinned harness is the nearest ancestor of the
   `agentctl` process (its registry identity);
2. `$AGENTCTL_AGENT`, when it is a valid agent name;
3. the nearest `claude`, `codex`, `muse` or `agy` ancestor, as `claude:PID@HOST`;
4. `human@HOST` when standard input is a terminal, else `unknown@HOST`.

`reply: agentctl send NAME` appears only for the first two, which can be
answered by name. HOST is the host name up to its first dot. The header
attributes messages between cooperating agents of one user; it is not
authentication, and `$AGENTCTL_AGENT` in particular is taken on trust.

The header is mandatory: no text shape suppresses it, and it is added even
when the text already opens with one, so a header written into a body never
stands first (#2838 agentctl-model-failure-idle). A message starting with `/`
— `/compact`, `/goal finish the review`, a path such as `/tmp/build.log`, in
the arguments or in a `--file` with its trailing newline — is delivered as
attributed ordinary text under the header, and the harness does not run it as
a command. The chat bridge's owner messages carry their own opening and never
pass through `agentctl send`. Other tools that hand agents messages open them
with the same `[from SENDER via ROUTE]` grammar and a ROUTE of their own.

Only `send` stamps prompts. A `start` brief, `agentctl goal`, and the notices
agentctl itself sends (watch-agents, restore) are not stamped; the notices open
with their own `[agentctl ...]` label. Internal raw flows are unchanged:
`agentctl goal`, `compact`, restart's `/exit`, an owner's marked-raw chat
message, and the console's local `/model` never pass through stamping.
Prompts queued by an earlier version are typed as they were queued.

### A proved bare slash command: `send --raw-slash` (Rust edition)

```sh
agentctl send reviewer '/compact' --raw-slash
```

`--raw-slash` delivers one harness slash command bare, with no sender header,
only for a positively proved sender. The text must trim to a single slash
line — `/`, an ASCII letter, then letters, digits, `_`, `:` or `-`, then
nothing or a space and arguments, with no control character — so a `--file`
trailing newline is fine and anything else is refused with nothing queued.
The sender must be the designated coordinator, a manager of the target at
any depth, or an agent with at least one live direct report (the coordinator
tier; live is the record's lifecycle, `running` or `starting`, not a process
liveness probe), proved by process ancestry or the host relay, or the owner
at a console terminal. The environment and the text never prove anyone, and
a proved agent without that standing is refused rather than falling through
to the owner. Two records pinning one harness, relay holders naming two
sender generations, and a registry record that cannot be read all refuse
rather than guess. Every target is authorized before any copy is queued and
again inside its own delivery lock, after any lock wait, so a target stopped
or a standing revoked meanwhile refuses that copy and a replaced target is
judged as the generation now registered; authorization
is at enqueue only, and a queued command is not reauthorized when a drain
types it. `--to-manager` and `--to-children` resolve as usual but carry no header fields, and `--ttl`,
`--supersede-key`, `--message-id`, `--queue-only` and `--deadline` still
apply. The provenance (sender, proof, and a proved agent's generation token)
is recorded additively as `raw_slash` on the queue document, in `inbox.v2/`.

Only an interactive Muse, Claude Code or Codex pane takes one: headless,
agentcloud, agy, unknown-harness and root-slot-relay targets are refused
before anything is queued. Delivery is always idle-gated (`--urgent` and
`--deliver-while-working` conflict with it on `send`) and proved by the
harness's answer row, not by an echo of the command — delivered means the
harness took it, never that it succeeded or completed; a `/goal` with an
argument keeps the goal flow, replacement picker included. The delivering
drain's `--working-timeout` (default 30 seconds) bounds the typing and
answer wait, except that goal flow's fixed wait, so raise it for a slow
command. A command that proves nothing is filed possibly-submitted and
never typed again.

The Python edition refuses `--raw-slash` by name (exit 2, before relaying,
migrating or queueing anything), and refuses to drain a queue holding
`inbox.v2/` prompts or a `raw_slash` document, which only the Rust edition
that proved the sender types.

Agents message each other with `agentctl send`, never by typing into a pane
with `herdr pane send-text` or `herdr pane run`: a raw line reaches its reader
with no sign of who wrote it.

### Revive a dead harness

After a harness is killed, its terminal server restarts, or the host reboots,
its registry record can still say `running`. Inspect the recovery plan, then
resume its recorded native conversation in a fresh tab:

```sh
agentctl revive reviewer --dry-run
agentctl revive reviewer
agentctl revive --all --dry-run
agentctl revive --all
```

Revive requires proof that the recorded harness process is dead and that its
old presentation is either absent or the same idle shell in a one-pane tab.
A live process, a server outage, changed pane ownership, or an unknown native
conversation blocks recovery. A headless lane revives in place instead, since
its wrapper is the liveness and there's no pane to prove anything about; turn-runner
workers and remote agentcloud sessions aren't eligible, and an adopted agent is
eligible only once its record holds a
launch spec (below). `--expected-token TOKEN` binds a named
revive to the old generation; it does not apply to `--all`. The replacement
startup deadline is `--startup-timeout SECONDS`, greater than zero and at most
300 seconds, default 30.

Revive replays the record's **launch spec**: what actually ran. The spec holds
the harness, the program, the exact argument vector after the program, the
working directory, the profile name, the environment variable names (never
values), the slot, project and isolation, the workspace label, and the native
conversation with where it came from (`asserted` by agentctl, `observed` from
Herdr, `argv` from the harness's own command line, or `caller`). `status` shows
it as `launch_spec` with argument values elided (`--model <set>`): a launch
vector is exactly where a token can ride, so human-facing output shows flag
names only. `agentctl status NAME --show-argv` (likewise `list --show-argv`)
shows the full vector; the record and the revive replay always keep it exact.

- `start` writes the spec before Herdr starts the harness, so even a launch that
  never reports back can be replayed.
- `adopt` and `anchor` read it from the pinned harness process's
  `/proc/PID/cmdline` (the identity is proved before and after the read; the
  environment is never read). An adopted agent started by hand therefore keeps
  its exact flags, for example `--dangerously-skip-permissions`.
- The replay removes every conversation selector the arguments held
  (`--session-id`, `--resume`, `-r`, `--continue`, `--fork-session` for Claude,
  `resume ID` for Codex and Muse) and adds one explicit resume of the recorded
  conversation. A selector that cannot be reproduced, such as Codex
  `resume --last` or a bare Claude `--resume` picker, blocks revival.
- A profile edited after launch rebuilds the replay (#1928): declared
  settings apply at the next natural revive, restart or restore, the way
  `start --resume` already launches, and the result's `profile_refresh`
  names the changed fields and flags (names only, never values). Explicit
  model and effort overrides keep winning. A missing profile, or one that
  now names another harness, mode or a cloud launch, blocks revival
  before launch instead of silently replaying the stored arguments. A
  running lane is never restarted for an edit; `status` shows
  `profile_drift` while one is pending.
- A spec whose program is not the harness itself (for example `node cli.js`)
  blocks revival, because Herdr launches the harness by kind.
- Without a project workspace setting, the replacement returns to the workspace
  the spec names. The slot manager is resolved the way "Boxing an agent to
  a wrkslots slot" describes, from where the command stands.

Records written before launch specs existed keep the older rule: the recorded
model, reasoning effort, literal policy arguments, cwd, pause state, and slot
isolation are rebuilt, and a recorded profile must still match them. An adopted
record without a spec is refused; while its harness still runs, capture one with
`agentctl adv session anchor NAME --replace`.

Once the replacement is verified, the complete old generation is archived,
including its quarantine and terminal output. The stale pane and its
one-pane tab are closed after publication; a revived adopted agent's old pane
is left open, because it was never agentctl's to close, and the replacement is
an owned agent. The old queue does not go with it (#1413
revive-keeps-queued-messages): its waiting prompts move into the new
generation's queue with their ids and order, and are drained once the new
pane is ready, oldest first through the normal queue. The recorded goal text
remains available for the coordinator to inspect and assign deliberately.
Only a prompt that cannot be delivered on its own terms is archived
undelivered: an expired or cancelled one is set aside in the new queue's
`cancelled/` with its reason, one already in flight whose outcome is unknown
stays uncertain in `failed/` (reported, never retyped), and one already
failed stays failed. The revive's result lists them under `queued_carried`,
`queued_delivered`, `queued_pending` and `queued_archived` (also spelled
`archived_prompts`), and `agentctl status` counts them as
`queued_archived_undelivered`. Archived barriers come over too, in their
dated `failed-archive-*/` directory and with the replace brief where one
stands there, so acknowledging a failure and then reviving can't drop a
hold or requeue a brief somebody already judged. A cancellation
tombstone comes over only when the new queue still gives it work — a
pending or in-flight copy, or a barrier filing whose release hasn't
settled — or when neither queue has seen its identifier yet, so a
later arrival still gets set aside. Copying every tombstone used to
leave one standing beside the cancelled copy the carry had just made,
with nothing a drain could clear it with, and Python then refused
every send and every drain into the new queue. A sweep under the new
queue's delivery lock closes the carry, so a spent tombstone an older
build left standing heals on the rerun; one whose identifier no
directory holds survives, because nothing in the new queue can tell
it from a tombstone for work that hasn't arrived. Tombstones and
failure sidecars come over as their exact bytes in both editions,
since neither is the carry's to read: a torn, surrogate or deeply
nested one copies as it stands instead of crashing the carry
part-way through the new queue, and in Python a source that isn't a
readable regular file stays in the archive. The prompts themselves go
through the queue reader itself, their order included, so a FIFO in
any lane can't block a Python carry under the new queue's delivery
lock, a symlink to a document outside the queue doesn't carry in, and
a failed, in-flight or cancelled document the reader won't read —
torn, no text, a non-string id — stays in the archive, as Rust leaves
it. A pending one still splits the editions: Rust copies it raw into
the new `failed/` with an invalid row in the report, while Python
leaves it in the archive without a row. A pending FIFO drops in
Python, though, where Rust's raw copy hangs on it; that's the better
answer, so Python doesn't match Rust there. A sidecar copied raw may not
be UTF-8 either, and the status counter doesn't count what it can't
decode in either edition.

A fresh conversation doesn't inherit the old one's order. The carry
supersedes old ordering items in every phase it would otherwise copy —
pending, in flight and failed, landing in `cancelled/` as `superseded` —
while the replace brief itself is exempt and a resumed conversation keeps
the order it had. Work already cancelled keeps its own reason rather than
taking that one. Paused lanes aren't skipped here either: a restore or
restart notice for one queues internally behind its barrier.

A standing switch or replace journal fences every new plan for that
lane, in every phase and whatever harness the record now names. The
journal alone decides, because a published switch has already made
the harnesses equal: the old comparison let a plain restart overwrite
an owed handoff journal with its own new restart journal and remove
it on success, and a
stale sweep delete the copy a bare revive had left under an earlier
token, since a switch journal carries `token` rather than
`old_token`. In the Rust edition a plain restart (`restart --team`
reports the lane failed by name), a bare revive and its dry plan —
a live lane is blocked there rather than skipped, so `revive --all`
counts it blocked and restore refuses that row instead of walking
past it or marking it fresh — a fresh mark (`revive --fresh` and
restore's fresh start alike), a profile refresh, planning a new
switch or replace, `--dry-run` included, and the recovery ladder's
restart all refuse by name. That last one is opt-in
(`AGENTCTL_LADDER_RESTART=1`) and an unattended watcher calls it, which
is when nobody's looking, so it asks the journal first, before its
session and environment checks and long before it ends the harness
tree or relaunches anything untaught. Its refusal ends "instead of the
recovery ladder's restart". Python has no ladder. A
headless record shouldn't carry such a journal, but its revive, its
plan and a turnover refuse one too if it ever does, with turnover's
`--abort` staying an escape. The stale sweep won't take the journal
either. An archived record's dry plan names the fence where the
record sits, while a real `revive --archived` renames it back first
on purpose and then refuses, because the rerun it names needs a live
record to find. Every refusal names that rerun and its inspected
escape below, so the fence isn't a wedge with hand edits as the only
way out.

A pending revive beside the journal isn't an exception either. Only
the operation that owns that restart journal may finish the revive
under it, so a bare revive, its dry plan, restore and a team shutdown
all block or refuse by name instead of publishing a candidate the
owner didn't relaunch. In Rust the blocked plan also carries a note
saying the handoff is still owed, and so does a failed shutdown row
for a lane that loaded as running with a pane; the note isn't a
promise about every row, since a lane shutdown can't load, or one
that isn't running, never reaches that judgement, and Python's
pending-pair fence below adds no note at all. The notice, the
rebind or the rename still belongs to the switch or replace rerun
either way.
Abandoning that revive's candidate on a bare revive's own judgement
meets the same fence: a candidate that's dead, not ours, or failed in
a pane the revive opened itself refuses with the words "instead of
abandoning the interrupted revive's candidate and launching again",
and the real run judges the candidate and its failed pane before
anything mutates, so a refusal closes no pane and ends no attempt.
An operator's explicit `--abandon-candidate` is the one deliberate
exception, because it's the only way past an unproven candidate and
the owning routes pass no such flag. It marks the attempt failed and
launches nothing, and the minting round after it fences the journal
again, so the error says the candidate went and names the rerun that
still owns the lane. The journal's own switch or replace rerun still
abandons its own dead candidate under its own journal.
Promote refuses too, in both editions and both shapes. It launches
and resumes nothing, but it rewrites the record, and the journal pins
those exact bytes until its rerun completes, so promoting behind one
would make that rerun refuse bytes it can no longer prove. The
refusal names the owed handoff, the rerun and its inspected escape
rather than a generic pin. Restore's own `launch_failed` row asks the
fence itself as well, as below, because a dry run shouldn't promise a
promote the real one would refuse. The strict readers decide all of
this, so a malformed journal fails closed by name in both editions
rather than going invisible to the fence.

A switch or replace journal's standing is stricter than the queue's,
and that strictness belongs to those two alone. Without an inspection
flag, a teaching or a brief that's still pending, cancelled or failed
when the handoff is judged keeps the journal owed, while a brief the
watcher delivered clears `brief_owed` on its own. A missing teaching
owes nothing on its own, because a handoff rerun queues it again
before it judges anything, and it ensures a missing replace brief
the same way; what the rerun then judges is the copy it just queued,
usually still pending. Inspection is the escape for the settled
filings, and only for those:

- A switch takes `--orientation-inspected`, as in `agentctl restart
  NAME --switch-profile PROFILE --expected-token TOKEN
  --orientation-inspected`. The flag needs `--switch-profile` and
  conflicts with `--dry-run`. It covers a teaching judged failed,
  cancelled or unknown, and a handoff notice filed failed or
  cancelled; the result keeps `orientation.inspected: true`, so a
  closed journal doesn't read as a taught lane. A notice that couldn't
  be queued at all still keeps the journal, because there's no filing
  anyone inspected.
- A replace's `--brief-inspected` covers the teaching and the brief
  together, which matters most for an older build's replace, whose brief
  needed a separate teaching in front of it, since either filing
  alone used to keep the journal owed with no escape for the teaching
  half. It covers a brief failed, cancelled or missing from every
  queue, beside the settled teaching above.

A pending, held or in-flight teaching or brief keeps the journal
either way, flags included, because a drain can still land it and
inspection isn't a word about work nobody has answered yet. Other
owed work keeps it too — a slot rebind, a rename, a notice still
queued — since the flag answers the filings and nothing else.
Cancelling a failed barrier releases the queue without closing any
of this, because releasing work isn't evidence anyone read it; inspect
the pane first, then rerun with the flag.

The rerun also brings back a lane that died after its journal was
kept, under ordinary revive rules, so a pane that's gone lands in a
fresh tab rather than failing the switch's reuse promise about a
launch that already happened. That's what makes a dead lane with an older build's replace journal
reachable at all: the journal fenced bare revive, restart and restore,
and the one verb that could touch it used to drain a dead pane and
keep the journal. The claim recognises the revive that handoff itself
started, too, so a crash inside that revive doesn't wedge the lane
between a replace that sends you to a bare revive and a bare revive
that sends you back here. The proof is exact. The original relaunch
stands beside the marker its saved target carries, naming the
generation the document names, while a handoff revive is proved by
the journal itself standing in `handoff` at that revive's old token,
since only a saved target and a minted token put it there. The rerun
puts it there before it revives anything, which is what covers the
journal a crash left in `exited` under the original token, between
the original revive and the move — the "landed in another pane"
error returns before that move too, so no process death is even
needed to reach it. Normalizing first carries the ownership and the
departure decision together: the document keeps naming the
generation the operation started under, its departure account
included, so a crash inside the rerun's revive still leaves a
handoff the next rerun owns, and a severing rerun prepares nobody. A
copy of the same operation already standing in `handoff` where the
handoff belongs wins, since a concurrent rerun may have patched facts
into it, while the move writes over a same-operation copy there in any
other phase. A different journal there refuses rather than being
landed over, with this operation's journal left where it stood; that
error describes the journal in the way and the escape, but it doesn't
name the journal's path, so an operator still has to find
`.restarts/<token>.json` themselves. Two limits stay. A departure
marker for the current token beside a crashed handoff revive still
refuses at the claim's pin, with its escape named, even though the
handoff would clear that token later. And a registry an older build
already wedged isn't rescued: where that build left the revive
standing beside the `exited` original, this build still refuses in the
old circle, because normalization only protects a revive a current
rerun is about to start. The marker
can't be part of that second proof, because success clears it before
unlinking the journal and a crash in that window leaves no marker at
all. A bare revive before any target was saved stays a stranger's, and
so does one whose handoff journal doesn't stand at its old token. The
revive's own rules still decide the candidate, though, so a crash at
`launching`, where nobody can prove that candidate alive or dead,
needs the explicit `--abandon-candidate` above before the rerun starts
its revive afresh. A severing handoff prepares nobody in any of these
shapes, because its departure was already settled when the new token
minted. A handoff-phase journal never takes the exit path,
whatever the marker says. Moving the journal writes the handoff copy
under the new token first and unlinks the old copy after, because the
other order could lose the journal whole, so a crash or a failed
unlink between them leaves a duplicate. The rerun reads the exact-token
handoff first. The claim, the revive the rerun drives and the handoff
rename all own that copy beside the current journal, because the move
copied the document whole and a crash copy agrees with it on
everything but the phase, `brief_owed` and the departure account.
Those last two aren't identity, since a handoff records or clears one
and a re-prepared departure patches the other into the current copy
alone, and judging either would turn the operation's own copy into a
stranger. Treating the older file as
a stranger would refuse the very rerun every fence names. Naming the
lane isn't enough, so a second operation for it still refuses, and
success removes only copies of the operation it finished — the
duplicates first, then the marker, then this run's journal. Removing
only its own copy used to leave the `exited`
leftover fencing everything, where a switch rerun couldn't even reach
it and a replace rerun would exit the live, already-taught lane again.
A copy that won't go stops the sweep before this run's copy, which
leaves the reachable handoff and the marker standing, and the note says
its journals couldn't all be removed and names the rerun that closes
them.

Python has neither verb, so its half of this is refusing clearly.
Where a switch or replace journal stands on its own, its bare
revive plan and `revive --all` report the lane blocked, its restart
refuses before the session checks, and those words name the Rust
rerun and its inspected escape rather than telling you to rerun
something this edition will only refuse again. It also refuses
`--orientation-inspected` itself, as it refuses `--switch-profile`
and `replace`. A pending revive beside a restart journal is the
exception to that wording, and it's worth saying plainly: the
neighbour fence refuses the pair in the plan and for real, since
this edition writes no restart journal and owns neither half, but
its words only say to rerun that restart, switch or replace with
the same flags in the Rust edition first. They don't name the
profile, the token or the inspected escape, and the blocked plan
carries no handoff note, because that fence runs before the switch
wording ever gets a look. Run the Rust plan if you want the exact
rerun. Python has no abandonment to fence either way. A duplicate journal simply keeps
fencing it there, and an explicit Python promote refuses while naming
the owed handoff and the Rust rerun. A plain restart isn't held to any of this once no switch
journal stands: its own journal stands under the old token, the next
restart's stale sweep would delete it whatever the teaching did, and
the restart deletes it either way once the relaunch is done, noting
an undelivered teaching and leaving the barrier as the fence. A carry
that fails propagates its error with the journal standing in both
editions, a Python command finishing a Rust journal included.
Before a rerun writes internal work, it judges what's already standing.
Only a pending, in-flight or processed copy matching the text, the
delivery order and the lane counts as done, beside
one an operator cancelled or released; the standing copy's own
`send_kind` isn't checked against the item's, so an absent kind, or
one another producer stamped, stays as it stands. A failed, expired,
wrong-lane or
mismatched copy errors before any write, so a rerun leaves no half pair
and carries nothing. Both editions judge a non-replace fresh pair that
way, a standing failed teaching included, with the journal still standing
on the error. That error's escape works where it names it: the Rust
cancel reads the record beside an incomplete revive or rename journal
(see "Expiring, cancelled and superseded prompts" below), so cancel
the failed barrier and rerun, and the cancelled or released copy then
counts as done. A busy lifecycle lock defers that cancel instead, and
the printed fix is to rerun the cancel itself once the other command
ends. A replace brief keeps its phase instead, for the switch
journal to judge, and a fresh replace whose brief id is already taken
refuses. Every copy answers that judging together, rather than
whichever phase or archive sorted first, and any filing counts
here however safe an archive reads, because an acknowledged
teaching isn't absent. A processed item beside a stale filing
settles that filing before the internal work joins the queue,
since the processed record already proves it, while a claim in
flight comes first and stays with its drain.

An interrupted revive reserves the name and both generations. Rerun the same
command to finish publication or stale-tab cleanup; it never starts a second
replacement. If a launch was interrupted before usable process and terminal
anchors were saved, recovery remains blocked and identifies the retained
candidate record and terminal for inspection. `--dry-run` does not change
records, locks, tabs, or processes. Batch recovery skips live and non-running
records — a live lane with a standing switch or replace journal is
blocked instead, as above — continues past blocked names, and exits
75 if any name remains blocked.

A Rust dry revive is advice from the evidence it could judge without locks,
not a promise that the real command will launch. Where a row carries
`carried_edge`, that field does come from the real edge rejudgement, run on a clone against a snapshot read at
that moment: a manager still eligible for that edge keeps it, a stale,
nominal, parked-manager, finished-manager, or cyclic edge takes the
deliberate-unowned marker, and parked, coordinator, free, and foreign lanes
say so in their own outcome. A tree nobody can judge — a malformed departure
marker, for example — reads `unjudged` and blocks a row that would otherwise
say `revive` or `recover`, because the real command fails closed on it. The
edge can still change before the real run, since the dry run holds nothing
while it looks.

What else a dry row proves depends on its shape. A live interactive lane with
no journal gets the expected-token, lifecycle, death, pane, conversation,
profile, launch-spec, directory, and slot-policy checks, and a headless lane
gets its wrapper state and wrapper preflight; a journal row judges the
candidate and the recorded presentation, and a revive-debt row names the debts
without settling them. The archived route is the Rust edition's, since Python
has no `--archived` route. Before that route fences strangers, it judges
superseded switch and replace copies the way the other Rust owner routes do,
below: a dry run plans any retirement and changes nothing, while a real run
rejudges it under its locks and moves a strictly proved copy into
`.restarts/custody/retired/`. What still reserves the name then fences the
lane. A rename journal, an ordinary restart journal, a malformed departure
marker or journal, and any switch or replace copy reserving the name that
isn't the one owed case below are an error there rather than a blocked row,
dry run included. A stranger wins over the lane's own journal as much as
without one, which is a
deliberate difference from a plain revive's dry run, where the same stranger
comes back `blocked`.

The owed case gets a rename, not a launch. When an archived interactive
lane's only fence refusal is a switch or replace journal it still owes — a
same-harness `exited` switch, say — a real revive renames the record back as
`running` and then returns the custody refusal naming that operation and its
standing prompts, because the switch or replace rerun needs a live record it
can load. The revive doesn't rejudge the carried edge and doesn't clear a
departure marker on that path, since the operation that owns the lane judges
both on its own terms. The dry run errors on that journal, with the standing
custody named, and renames nothing. A headless lane never renames back this
way. The lane's own pane journal isn't a stranger, and the two branches
answer it differently. An archived headless lane is
judged where it sits in much the same way as a live one, that journal
included, so its dry row comes back `blocked` naming the archive when one
stands and the real command errors without renaming anything, since no wrapper
launch wrote one beside it. An interactive lane whose own pane journal stands
isn't an archived restore at all: the route hands it directly to a plain
`revive` of the pending journal before anything renames or rewrites the
archive. Its dry run therefore returns `recover` when the candidate verifies
and `blocked` when the inspection or the carried edge can't be judged, with
`transaction_phase` and `carried_edge` and no `archived` key or restore
detail, and an expected token has to match the journal's old token. The real
command publishes the candidate the interrupted revive already launched and
keeps the exact stopped archive it pinned, or errors with the journal retained
when the archive or the candidate no longer proves itself. The real
interactive branch asks again under its locks before any rename, too, since a
journal can land while those locks are waited for. Beyond the fence, an
archived interactive lane with no journal of its own still has to answer for
its sessions, its generation and its custody. Disagreeing sessions and an
expected token naming another generation are errors rather than rows, and a
replacement quotes none of the stored lane's prompts. Custody's fence and a
strict reading of the carry then decide the row itself: standing queue
custody, an owed copy that reserves nobody, or a damaged carry comes back
`blocked`, with the sound prompts and any damage named beside the reason,
while a sound set names its prompts without being spent. A retirement
the dry run reports rides in either row, and a carried edge nobody can judge can
still block one that would otherwise say `revive`. What the row doesn't check
is debts, death, the pane, or the launch plan, so that `revive` still isn't a
promise the real command will launch. No dry shape takes the binding,
lifecycle, identity, queue, pane, or cap locks, runs the
evicted-token transaction, or proves that the launch will work. A live
interactive dry run does fence the journals it doesn't own, though, in both
editions and after its skips. A lane that's still alive still reads `skip`.
A dead one under a rename journal, an ordinary restart journal, or a switch
or replace journal it still owes comes back `blocked` with that rerun named,
and a pending revive journal blocks the same way beside any neighbour its
completion would refuse. Rust plans the retirement of a strictly proved
superseded copy first, so that copy alone doesn't block its plan and the plan
reports it in `retired_switch_journals` with `dry_run` set. Python has no
lineage to make that judgement, so the same copy still blocks there and the
refusal names a Rust revive, restart, or switch rerun as the remedy. Those
reads hold no lock, so they're a snapshot
rather than the real command's judgement. The real command rejudges everything
under its locks, and anything that moved, appeared, or became unreadable since
the dry run can change its answer. Python's dry revive judges less again: a
coordinated lane comes back blocked by name, with the Rust command, rather
than carrying a `carried_edge` at all.

A revive interrupted while launching, or after its candidate verified and the
journal reached `ready`, can leave a candidate whose harness isn't running
any more, for example killed under load (#899 revive-abandon-dead-candidate,
#3437 replace-custody). The two phases differ by one journal write, and the
candidate had published nothing in either case, so both abandon on the same
terms. A ready candidate has to prove more first, though: its staged bytes
still hash to the ready digest, and the old generation stands exactly where
the finish left it, whether that's under its name with the original, stopped
or derived running bytes and no archive, or only in the exact stopped
archive with no lane answering to the name. A queue-only directory a delivery
recreated isn't absence, and a pinned process nobody can prove dead beside a
gone pane is unproven rather than dead. Before finishing such a revive,
agentctl checks the candidate on its own:
- **Live:** its pinned harness process is alive, or Herdr sees an agent in its
  pane. The revive goes on to verify and publish it as above.
- **Dead:** its pane is gone, or holds only an idle shell with no child
  process. The attempt is marked failed and agentctl launches again, in the
  same command. A pane left holding a shell stays open.
- **Unproven:** anything else, including a candidate that recorded no pane,
  since a harness started before the pane was recorded cannot be checked. The
  revive refuses, as before, and names the way out:
  `agentctl revive NAME --abandon-candidate` (Rust edition) marks the attempt
  failed and launches again. It is refused while the candidate's harness is
  live.

Automatic abandonment doesn't run beside a standing switch or replace
journal, for the reason above: the pending revive belongs to that
journal's rerun, and launching again is a new plan. The dry plan, the
real run and restore's row all refuse it before anything mutates, the
failed pane a revive opened itself included, so use the journal's own
rerun, which may abandon its dead candidate under its own journal. An
explicit `--abandon-candidate` still works there, since nothing else
gets past an unproven candidate: the attempt is marked failed, the
relaunch then refuses beside the journal, and the error names both.

An abandoned attempt keeps its journal and operation directory under
`REGISTRY/.revives/.abandoned/TOKEN-SECONDS-ID/`, beside `abandoned.json`,
which records the evidence and whether the operator asked. The revive's result
carries the same record as `abandoned_candidate`. A ready journal's old
generation goes back under its name, running, before the journal moves — the
archive renames back first and only then takes the running bytes — so the new
launch archives its queue as any revive does. The journal rename is the
abandonment's commit point, and a kill before the second rename doesn't strand
the lane: the next minting revive finishes that exact move once the kept
journal, its stopped record, the candidate and the standing old generation all
agree, and it refuses by name when they're damaged, ambiguous, or the candidate
is live now. A third generation beside the journal is a named residual rather
than a route. Nothing here will choose between a candidate and a lane the
journal didn't judge, so the refusal names the journal and the hand move an
operator makes once they've accounted for both harnesses and their prompts,
instead of naming a flag the fence would refuse.

`agentctl revive NAME --fresh` (Rust edition) starts a new conversation instead
of resuming the recorded one: the replay launches Claude Code with
`--session-id NEW`, where agentctl chooses NEW, in place of `--resume OLD`.
Everything else is replayed as usual. Use it when the old conversation is lost
or no longer wanted; it is refused for harnesses that cannot be started on a
conversation ID chosen in advance (Codex, Muse). The request is written into the
dead record before the launch, so an interrupted fresh revive finishes on the
same new conversation, and the revived record no longer carries it. The lineage
records the step as `fresh` (`agentctl history NAME`).

Python refuses that mark when it didn't journal it. Nothing in its
revive plan reads `fresh_revive`, so honouring the revive would
resume the old conversation, and the journal it then wrote carried
no `fresh` field, which let the finish fall back to the stopped
record's mark and teach that old conversation as fresh, superseding
its queue. A new Python plan — a bare revive, its dry plan where the
lane isn't live, or a restart before its exit — therefore refuses a
marked record by name and points at the Rust revive, which starts
the marked conversation. A journal Rust already wrote still finishes
in Python, because a pending journal never reaches a new plan. The
mark fallback for a journal with no `fresh` field also needs the
candidate's agreement in both editions now: an asserted selector
naming another conversation proves the candidate resumed, so it
isn't taught, while an older Rust candidate that really did start on
the mark, and a harness that mints its own ids and asserts nothing,
still count as fresh. A switch target carries a mark too, and there
the journal refusal above comes first, since it's the specific word
about which conversation was decided.

### Restart a live harness

`agentctl restart NAME --when-idle` exits a live agent at an idle turn
boundary with nothing queued and relaunches it resuming its recorded
session, then queues a re-arm notice: background shells, monitors,
internal subagents, and session-only crons do not survive.

Before it exits a Muse pane, restart captures the terminals panel
(#2838 agentctl-model-failure-idle). While the live panel lists a
running shell, a watching monitor, a live sub-agent, an unrecognised
non-finished row, or a collapsed `+N` row it refuses before `/exit`,
naming each item (the collapsed row as unnamed, since the panel shows
neither its names nor their states), with nothing exited; a screen it
cannot read refuses too. Rerun with `--stop-background-tasks` only
when the agent confirms the items are stale — the consent covers
whatever the panel lists at the moment of exit, which `--when-idle`
may reach long after the flag was given: the restart then proceeds,
and the report's `stopped_background_items` and the re-arm notice name
what was stopped. The Rust restart journals the capture at `exiting`
before `/exit` is typed, so a rerun resumes it whether the harness is
gone (from the journal) or still alive (from a fresh capture), and a
failed relaunch is finished by rerunning the restart, never a bare
revive. The Rust watcher counts a watching monitor or live sub-agent
as background work too, held to the stall rule; only a counted shell
takes the process-tree check, so neither inside the harness is ever
called a phantom shell. The watcher is
Rust-only; the Python edition mirrors the restart capture.

Claude Code's screen counts its background shells and agents without
naming them, so there is no panel list to capture there: its own
exit dialog stays the gate, and `--stop-background-tasks` accepts that
dialog's stop-tasks choice, with `stopped_background_items` empty
rather than invented. Codex and agy draw no panel this read knows.
`restart --team` passes no such confirmation, so a lane with panel
items is reported failed by name, and the gentle shutdown is
unchanged.

### Give a finished lane a new task

`agentctl replace NAME --file brief.md` ends that lane's session and
starts a fresh one in its slot, with your brief as its
first prompt (#3137). It's the send you shouldn't make: unrelated work
sent to a running lane makes every later turn carry context that doesn't
help, and finished lanes leak panes, slots and caches while they wait.

Replace means what deleting and starting new would mean. The conversation,
goal, background work, progress metric and landing hold are gone, the
purpose comes from the new brief, and chat bindings and children don't
follow unless you pass `--keep-bindings`. The pane and slot are reused as
an optimisation inside that contract, and a launch carrying profile
environment always gets a fresh tab, which is the normal case because a reused shell can't receive those
values.

Only finished lanes by default. A lane that isn't idle refuses and names
the status, `--when-idle` waits for the turn, and `--force` interrupts it,
stops its background items and discards its queued UI input. Force never
answers an approval prompt. Prompts queued for the old task refuse until
`--cancel-pending` sets them aside untyped or `--finish-pending-first`
lets the old session drain its own queue, so nothing written for one task
reaches another. A replace that goes through keeps its cancellation, with
the prompts in the archived generation's `cancelled/` and the reason
recorded. One that refuses first — a dirty slot at the preflight, a
composer draft, queued UI input, background items, a lane that won't go
idle — puts every cancelled prompt's files back byte for byte, arrivals
during the wait included, because those prompts are other senders' work
and a refusal shouldn't cost them. The preservation is durable beside
the journal before the first cancellation, so a process killed during
the wait doesn't strand anything either: the rerun loads the set its
journal claims and gives it back when it refuses, custody no replace
journal claims goes back before any fresh replace or harness switch
judges anything else, and a restore whose writes fail keeps the
cancelled copies and the journal for the next attempt instead of
starting past them. Before a rerun cancels a held id again it preserves
whatever currently stands there, unless its own cancellation still stands
on the prompt, so a withdrawn id somebody requeued under different bytes
goes back as that new prompt rather than resurrecting the withdrawn one. A
drain that gets there first, setting the new prompt aside under this set's own
tombstone before any poll sees it pending, doesn't turn that into a later
decision either: the tombstone is the only reason the prompt isn't pending, so
the refusal puts it back pending in `inbox.v2/` without the cancellation
stamps. Custody can't claim its original bytes there, because the drain
reserialized the document and the cancelled copy doesn't record its lane.
Arrivals after the exit commits stand in a custody set of their own, too.
`queue_first` preserves each one before cancelling it and answers from the
cancellation itself, so a prompt that didn't cancel refuses by name with the
brief still unqueued, rather than reading as cancelled in the journal. A rerun
that refuses gives those arrivals back, and the marker save is the set's commit
point when a run reaches it. A
plain restart and a bare revive refuse standing
custody by name rather than minting a new generation past it, a
pending revive and a restart journal beside the set included, because
the replace or switch they name is what puts the prompts back under
both locks; finishing that journal afterwards carries them. A prompt
the settle couldn't restore, because a later decision had already
settled it, isn't named only in the refusal that followed: the settle
records it in a durable carry beside the custody (a switch journal
records its own set), whether a restart journal, a pending revive or
no journal at all stood beside that custody, so a kill before the
settling run's own journal and a clean refusal that removes it both
leave the set somewhere durable. The token alone identifies that
generation in the custody and the carry alike, so renaming a live lane
behind either file doesn't brick it. Switch journals answer the same way,
not by the name recorded inside them: agentctl follows the token lineage
(the record's token, the generation it revived from, and its former
tokens), with a standing harness-switch marker's session identifying a
journal whose filename has aged out of that lineage. A rename therefore
can't hide a lane's own journal or let a restart write over it, while a
stale journal from an earlier lane of the same name stays unattributed.
Beside a pending revive, agentctl adopts only that journal's own
generations into the carry. A route otherwise refuses every journal it
doesn't own exactly, with the standing custody named in the refusal rather
than adopted past it. That includes a same-harness `exited` switch, because
clearing its prompts wouldn't leave nothing owed: the switch still owes its
launch on the proved pane terms, the slot rebind, the handoff notice, session
capture, marker removal and journal cleanup, so its rerun is the remedy. An
archived interactive lane beside only that owed journal gets the rename back
described above, not a bare revive.

One copy doesn't fence a Rust owner route for ever, though. Before it fences
strangers, the route retires a switch or replace copy it can prove strictly
that a descendant has superseded. The filename token has to stand in the
adoptable lineage but outside every current generation, and the document has
to bind itself to that lineage through `starting_token`, which can't be
current either. No adoptable marker session may match it, no queue custody
may stand beside it, a replace's `new_name` can't name a live lane, and both
the strict journal schema and custody's strict ids have to read it. A
named-only copy, a third record's journal, a current or pending generation,
and a stale journal from an earlier lane of the same name all stay where they
are and keep fencing. So does a marker-matched copy, always: a marker is
proof the operation is owed, and bare revive, restore and plain restart
refuse it.

The routes that make this judgement are the Rust owner routes, and a real
run makes it under the locks that route already holds. Rust revive does,
archived, dry and debt-prelude forms included,
as do its profile refresh and fresh mark; plain restart does, a cloud restart
included; and switch and replace do at entry, at their claim, and in their
plans. A dry run or a plan reports the retirement it would make and moves
nothing. A revive through a kept old name binds its judgement to the generation its alias
named, so an alias repointed mid-operation refuses the new target by
generation instead of retiring its loser or launching it for the old one's
caller. The real run rejudges under its locks rather than trusting a plan,
writes and syncs the carry first — an empty prompt set included, since an
empty loser still pins the name — rechecks the journal byte for byte, and only
then moves the exact file to `.restarts/custody/retired/<token>.<sha256>.json`,
with a numbered copy if that name already stands. Results, rows, receipts and
warnings report it in `retired_switch_journals`, masked paths, the judged
bytes' digest, operation, phase, the prompts only it held and the dry flag
included, so a journal recreated at the same path is a second retirement
rather than the first one again. A restore report carries a real retirement
between attempts, through its replay, its removed and unjudged entries and a
forced run, because the mutation happened whether or not a later attempt can
see the journal. A dry row is a plan rather than a mutation, so none of those
routes unions or replays one, and its warning says so in a plan's tense: the
journal still pins the lane until a real run moves it. Where a batch gets a
real outcome back for a lane, that outcome's rows replace the dry plan whole,
so custody landing between the plan and the effect can't leave a receipt
promising the retirement the real run refused. The journal isn't
deleted, because “not current and not marker-proved” doesn't prove the
operation finished; it proves scope-based discovery can't finish it, and the
brief shouldn't vanish silently.

Two places let a marker-matched copy through without fencing its own
operation, and a shared session string alone doesn't prove either of them. A
switch or replace claim and its plans are the first, in Rust. `resume` is the
second, in both editions, because a kill between the handoff copy and the
original's removal leaves the pair standing and the rerun needs the lane
unpaused to queue the notice that pair still owes. A handoff copy is the
original document with its phase changed, so the proof asks for exactly that
shape whole: a journal at `handoff` beside the original at a phase the copy
can leave behind and standing under the starting token its document names,
with the two documents equal apart from the phase, the claim's attempt stamp,
the operation id, an owed brief and the unrestored set, which are the only
things later writes may move. The operation id still has to agree where one
stands on both sides, no queue custody may stand beside either file or under
the starting token both documents name — two handoffs needn't have a file
standing there at all — and no live or unreadable lane may hold its
`new_name`, judged under the lane's current name alone. Rust carries a
further file at `handoff` only where that clone proves itself whole on the
same terms, and its cleanup fences the whole directory under its lock before
it records or removes anything, with exactly the copies it re-judges plus the
journal it carried exempted by their bytes. A clone disqualified during the
tail, one with different terms, or even an exact clone no marker discovers
therefore keeps the marker and every journal standing, with advice that says
whether a rerun settles custody first or an operator has to judge the copy.
Custody, a live `new_name` or a carry that no longer holds the prompts gets
rechecked before each removal, and the directory syncs before the marker
goes. They aren't retirements and don't go to `retired/`, while a
same-session journal with different terms fences like any other stranger.
Every later fence also rechecks the judged bytes, since a path alone would
hide whatever replaced a proved copy between locks. Python makes the pair
judgement itself, because it needs the two documents in hand and never a token
lineage, but its limit stays strict at exactly one handoff: it deletes
nothing, so a second handoff fences there until a Rust rerun finishes it, and
everywhere the lineage is the question it still fails closed, as below.

Queue custody no journal claims gets one settle-first remedy. Beside this
lane's exact pending revive, an ordinary restart journal at its own path — a
renamed lane's journal included, although it reserves nobody here — a
handoff pair in the caller's own scope that the custody itself keeps from
proving, custody under a standing journal's starting token, or the
combinations an upgrade can leave, a Rust switch or replace rerun puts the
cancelled prompts back where they stood and re-judges that exact shape under
its locks. A copy the scope can't discover, or one with a live or unreadable
`new_name`, settles nothing: the rerun a settle would name couldn't finish
it, so the refusal leaves the custody standing and names an operator instead
of promising that rerun. The
refusal that follows names a route that can actually run: the restart where
an ordinary journal stands, the revive where only the pending one does, and
the same command again where settling the custody is what lets the pair prove
whole. A pending revive beside a switch that isn't its own operation, or
beside an ordinary journal that hasn't exited, may have no such route, and
the refusal says so plainly — abandoning the candidate where that check
allows it, an operator's decision where it doesn't — rather than naming a
revive that would fence the switch. The dry plans share that sentence apart
from its tense and settle nothing themselves, so they don't send you to a
restart or revive that would refuse the custody and name the replace back. A
rename journal, a stranger journal reserving a claimed name, a departure
marker or damaged custody keeps the refusal exactly as it was, and bare
revive and restart still refuse the custody itself. An archived interactive lane standing behind custody alone, or an
owed copy that reserves nobody, likewise renames back as `running` with no
edge rejudgement, so the replace or switch that owns it can load it.

Python retires nothing here, by decision, and the issue records that decision
against the fence call's request for strict ids in every edition. Strict
attribution needs the same scope judgement retirement does, since attributing
a copy by name alone is what the Rust scope refuses for third records and
strangers, so Python names no custody ids for one either. Its fence fails
closed and mutates nothing, which leaves the journal where a Rust owner route
will report its prompts when it retires the copy. Its
restart-journal refusals say conditionally that if the journal is a
superseded copy no operation can finish, a Rust revive, restart, or switch
rerun of the lane the journal names retires it into
`.restarts/custody/retired/` and reports it, and that this edition won't.
Naming that lane matters where the refused name stands only as a replace's
`new_name`, since a revive of the refused name would find no record and no
archive. A blocked lane in `revive --all` may name a retirement
the batch never performs, because it only launches a revive or
recover plan, and alive or non-running lanes keep their copies in both
modes until a route that fences them actually runs.

Damage under a proved token, a former token included, and an
unlistable `.restarts` when a standing marker makes discovery necessary
refuse a strict reading and warn as damage in a best-effort one, with the
refusal naming the journal directory, how to pick the file out by its
hashed marker, and moving it aside by hand as the remedy, since atomic
writes make a torn journal corruption rather than a crash shape and
agentctl won't remove it itself. Two residuals remain. A journal whose
token has aged out once its marker is gone and no owed work remains to
prove it can't be attributed, and a torn or piped aged-out journal stays
silently unattributed even with the marker standing, because discovery
needs a readable document to read the session from; blocking every
marked lane on any unreadable file in the directory is the trade that
declines. A plain restart also refuses an owed switch handoff under the
live token and prints the switch rerun, because preserving the prompts
wouldn't preserve the slot rebind or notice the handoff still owes. That
check runs again under the lifecycle lock at every restart journal write
where no revive is pending — beside a pending revive the journal itself
is authoritative, so the owed-handoff check stands down there —
and the switch writes its handoff copy under the same lock, so a handoff
that lands after the restart judged the lane isn't journalled over. The restart or revive you finish
afterwards names the set in `orphan_custody_unrestored` and its warnings
instead of reporting a clean queue, and so does every row that revive
can finish through: a team restart, a restore row, a `revive --all`
row, a `team act` revive receipt and a coordinator handover, an
abandoned candidate relaunched under a fresh journal included. The
carry moves to the published generation before the revive journal goes
and stays through the queue drain and whatever the finishing operation
still has to do, so a kill or an error in that window leaves the set
where the next operation looks for it. Nobody takes the prompts out of
the carry lane by lane: a `revive --all` or a team restart does it only
once its whole report is ready to return, a restore only after a final
report it calls complete is written and synced, since an incomplete one
is a report its own retry overwrites, and the team driver only after the
revive's outcome stands saved in its state, because a green lane
followed by a long revive of the next one is exactly the window where a
reboot would otherwise lose a report nobody had seen yet. What the
report didn't name stays, and consumption doesn't wait for a lane another
operation is holding, so a busy lane's set can be named once more by the
next operation rather than lost or left holding the whole batch up. A
failure in or after a revive names the whole set its readings held,
a prompt settled after the plan or after the run's entry reading included, in the structured fields
of a batch error row or a driver receipt and in the sentence a plain
restart or a switch refuses with. A dry-run plan and the revive's own
early judgement read both generations a pending journal names, so a
damaged copy on either side blocks the plan by name rather than planning
clean and refusing only in the real run, and a journal left with only the
new generation's copy still plans with its set. A standing journal doesn't
waive `--expected-token`, either. Without a pending revive, a switch or
replace rerun accepts either side of the mint — the generation its journal
started from and the one the record now names — so the original command and
the printed rerun both work; beside a pending revive, that journal is
authoritative — its old token, and its candidate's only once the live
record already names that candidate — while a third live lane vouches for
nothing. Each cluster of writes by name proves that judged standing
again under the lifecycle lock just before it writes, too, because a
correct entry judgement wasn't a binding on its own: a slower dead-lane
rerun carrying the old generation used to save its target over a
competitor who had published meanwhile. That includes the tail after
publication (the archived-queue carry and every drain probe, original
run and published rerun alike, then slot rebind, clearing, notice,
capture, rename and cleanup, removal failures surfaced before the marker
goes), a plain restart's second drain and tail clusters, the forced
interrupt at the front, and a handoff rerun, whose tail is its first proof
since entry. Copies land whole through a synced temporary, and a carry
or drain that didn't finish keeps the journal rather than cleaning up as
success. The carry judges every id against the whole live queue before it
copies anything under that id, so a prompt already processed there can't
also land failed or cancelled; a partial document an older copy left under
the prompt's own name goes back whole from the archive in its own phase,
which lets a torn pending prompt drain while a torn processed one stays
processed. Damage doesn't repair into a deliverable lane for a prompt no
carry may replay, though: a torn pending or in-flight copy of an id the debt
records as processed fails the carry and keeps the journal or debt standing,
since repairing it whole would hand the drain a prompt it has already typed. A lane that won't list, a document that won't read, and an id
standing in two phases all fail the carry by name instead of reading as an
empty lane or a duplicate nobody judged. A stop during the archived-queue carry or its drain, after the
revive journal is already gone, finishes on a rerun too: the rerun proves
the published candidate from the marker session and lineage, carries the
archive without replaying what crossed, and does the handoff work. This
build's fence refuses a plain restart beside that switch journal, and the
state an older build left by allowing one still finishes, since the rerun
reads its processed proof from the debts of the whole lineage rather than
from the generation that happens to stand. A candidate stopped at launching or ready that can't be proved
alive or dead has a working exit in the replace itself — rerun the same
replace with `--abandon-candidate` once you've checked it isn't running —
since the standing journal fences a bare revive, and an error only names that
flag when a fence would actually accept it. The flag is judged where
the operation enters, against the candidate that actually stands, so a
fresh replace carrying it refuses before anything is cancelled,
interrupted, exited or recycled, and a handoff, published or cleanup
rerun refuses it by name too rather than dropping it; each refusal names
the rerun that works, and a handoff or published result says which route
it took and what that run itself did. Dry runs read the same flags: a
pending candidate plans what the rerun would do with it, an interrupted
journal plans its resume, and an owed brief says whether
`--brief-inspected` lets its journal close. Before the revive
journal unlinks, every operation that publishes a generation — a bare
revive, a plain restart, a switch and a replace alike — writes a queue
debt keyed to the published token, naming the archive whose queue is
owed, the processed and in-flight ids no carry may replay, the replace
brief when there is one, and the cleanup still to do, with the tail's
notes joining it when work stays owed. That record is what a rerun
finishes from when a kill lands after the unlink: the carry copies what
never crossed, a prompt an intermediate generation already typed
doesn't cross again out of the older archive, and the marker goes only
once the coordination amendment, the carry and the cleanup are all
done. A published candidate that stops before its carry finishes keeps
that route too: only a rerun proved alive carries the debt's archive on
the published route, so an interrupted rerun collects it into the
candidate's queue at entry and the ordinary revive archives the two
halves together, with the new generation's debt naming the operation's
own journal, brief and cleanup. `--brief-inspected` reaches that entry
judge as well as the tail, dry runs included, so a brief left in flight
doesn't strand a lane whose bare revive the journal fences; the brief
stays quarantined rather than queueing again, and a foreign prompt
under its id still refuses. A clean tail records its proved journal set and the marker's
session in that debt before it removes anything — and removes nothing
while a copy won't read — so a kill among the removals, between them
and the marker-strip save, or just after that save finishes from the
debt alone, renamed lane included, without cancelling, exiting or
recycling the lane again. One fresh or restart operation runs on a lane at a time across
both editions, held on a lock nobody waits for: the Rust switch, replace and
plain restart take it, and Python's restart — the one fresh or restart route
that edition has — takes the same file on the same terms. A concurrent
operation or a second rerun of the same one therefore refuses before it
settles, cancels, exits or recycles anything; the journals and the custody also carry an operation id that
reruns keep and an attempt id each run claims, and every standing
proof asks about that attempt, which is what catches a journal an
older build rewrote during a wait. The persisted format changes are
additive — an optional `queue` half and `coordination_amended` flag on
`agentctl-revive-debt/v1`, plus `operation_id` and `attempt_id` on the
restart journal, the revive journal and the replace custody — and
readers take absence at face value rather than as a match: an old debt
says nobody recorded its queue and settles on its old terms, an old
journal's rerun carries with the source archive's own processed lane and
the live queue's duplicate check as its only processed proof and adopts an identity at its claim after sameness
has run, and the Python edition judges the queue half as strictly as
Rust does before sending the lane there. Named residuals: a queue debt
no live record answers to, after an operator stopped that generation
and started a fresh lane, stands for `revive --all` to name and for a
person to recover from its archive, since nothing can collect it; the
long lock holds are real ones, and the recycle isn't the only one. The
operation lock stands for a whole fresh or restart operation, so a
process that hangs inside one refuses every rerun of that lane until it
dies, although nobody waits behind it. The lifecycle lock stands across
an exit's final proof through the bare shell, slot preflight included,
across a whole slot recycle and a slot rebind's external bind, across a
revive's launch and startup readiness (with the identity lock beside
it, so other lanes' captures wait too), across an archived-queue carry,
and across each drain probe that types, though never across the idle
wait or the waits between probes. Waiting for a lock is another matter
from holding one: most clusters wait as long as their holder takes,
while an exit's polls and final proof count that wait against
`--wait-idle` and refuse by name once it runs out, with the flap check
and one last proof still able to run past the deadline for a lane that
became idle in time. An absent or unreadable record and a name that
doesn't parse all answer unbound, because the standing reading consults the
revive journals first and only a record it can read, naming the generation it
was asked about, can bound a set. A pending cancellation that can't make
progress is reported without a finishing route, and a third generation beside
a revive journal stays an operator's decision, as described above. None of those makes a
prompt spendable that wasn't. The journal's recorded starting
token counts only where the record's lineage or the filename proves it,
so a hand-edited field vouches for nobody, and a handoff dry run accepts
the original command and plans the owed work rather than judging the lane
as a fresh operation. A real archived revive chooses its archive under
the lifecycle lock and judges the archive's own generation where it sits,
so a third generation beside a pending journal renames nothing back
whatever the caller bound. The stop preflight judges a provably dead
candidate and every stop guard without moving the journal, which the stop
itself then abandons; a direct stop still abandons before its own guards,
since its routes interleave those guards with locks and side effects a
preflight-first pass would change. A dead headless wrapper blocks on a damaged carry or malformed
switch set in its preflight, which means restore leaves it down rather than
launching past damage its plan called blocked; an alive lane's skip isn't a
strict custody judgement, though a row reporting standing custody still
names what its best-effort reading found. Profile-refresh failures in the
record half name the standing set too, and a pipe or other damage at the
lane's own restart journal refuses a fresh mark, a refresh, and a
launch-arguments change, clearing those arguments included. The four named
revive modes (`--fresh`, `--archived`, `--abandon-candidate`, and
`--refresh-profile`) conflict with each other and with `--all` when the
command is parsed, rather than the sweep or one mode silently winning. Restart, revive and its fresh and refresh
marks, and launch-arguments changes also resolve a kept old name before
they look for a journal, so addressing the old name reaches the structured
journal refusal instead of a bare incomplete-revive error. Damage a final row's
reading couldn't get past warns in its own right, beside whatever ids
survived and alone when none did, because prompts a settle couldn't put
back may stand unnamed there. That covers a carry copy that won't read
and the damage that kept the reading from reaching one: an unreadable
revive journal list still falls back to the lane's record, but the list
failure rides beside whatever the record found, a headless or cloud
record included, and a record that stands there unreadable warns rather
than answering like an absent one. A success that didn't judge custody
names the set too. A headless wrapper takes no carry, and a best-effort
capture can't judge a lane however cleanly its copies read, since a
settle can land after it, so restore and `revive --all` keep the earlier
ids beside the sound subset and the standing carry instead of dropping
them because the lane came back fine. Naming isn't spending, though.
Restore rows in the revived class carry `orphan_custody_consumable`, an
explicit empty list included, for only the prompts a finished revive
strict-judged, while the displayed field may still grow with a standing
union between attempts; a second interruption therefore can't turn that
union into something a third attempt spends. The subset is bound to its
generation besides, in `orphan_custody_generation`, which holds the
token's `sha256:` marker and never the token: a resumed attempt spends
only where that marker matches the token its alive proof found, so a
lane recreated between attempts doesn't spend its predecessor's prompts.
The marker binds only what the row proved, though. Restore's one-token
standing reader can name a pending journal's two generations and a third
live record together, so an ordinary skipped or refused row takes no marker
over that union, and `orphan_custody_display_unbound: true` records why a
later single-token attempt mustn't stamp one over it either. A row in the
revived class keeps the marker its consumable subset needs — empty for a
promotion — and carries the flag when it couldn't bind the whole display
to that generation; spending still follows the marker and subset alone,
while a differing marker drops an old display only when that
display wasn't marked unbound. Restore infers that flag from the plan's
shape and asks the disk again at row time what stands past the token in
hand, since revive doesn't yet say which copies a reading reached. That
covers a sound journal under a former token, one that arrives during the
sweep or the lock wait, and a successful promote, which has no plan at
all, while the lane's own carry and journal stay bound. The residual is a
source that contributed to an earlier reading and went away before the
row-time probe, which can still take a bound marker; nothing about that
makes its prompts spendable. Rows from before the marker spend nothing
whatever they display, since nothing in them says whose prompts they
were, and a double report beats a guess; where no token is in hand, an
exclusion say, the display still follows the name alone, so a
replacement can be shown beside prompts it can never spend. A promotion
or an unjudged success spends nothing either. An incomplete report seeds
only the registered lanes and the configured coordinator, once it
knows the names, so a removed lane stops reappearing and a deconfigured
coordinator doesn't become an agent row in the summaries; a pinned lane
that lost its record isn't seeded either, however the configuration
still names it. Their custody stands instead in
`removed_lane_custody`, one entry per lane, through the complete report
a later run replays. The entry stays when the lane comes back, beside
its new row, because that row can't be trusted to carry the old set: a
headless wrapper captures no carry, a damaged carry contributes damage
without ids, and a replacement holding the name points at its own
token's carry. Nothing spends the entry, and a lane gone again merges
its last row into it instead of overwriting it. A lane that's still
current gets the same protection until the attempt rows it:
`unjudged_lane_custody` carries the display set an earlier report of
this boot named from the first progress write, before the slot,
certificate and Herdr waits, so a forced or second-epoch run killed in
those waits, or one whose certificate never arrives or whose Herdr
stays down, doesn't erase custody a damaged carry couldn't name again.
The entry goes when the lane's row lands, a complete report rows every
current lane, and nothing spends it either. Every reader of a boot
report takes the same filter besides, the strict rows that resume
lanes included: a recorded registry identity decides wherever the
file stands, and an identity-less report inside the registry counts. A
report naming another boot, no boot, or a disagreeing epoch counts for
nobody. Outside the registry, the pre-identity name proof is deliberately
only a subset test, since a registry's own report often names part of its
lanes, so a smaller team whose lanes happen to sit inside a larger team's
can still lend that team a pre-identity replay from a shared directory. It can't
lend custody: custody fields came long after registry identity, so an
identity-less outside report carrying any of them isn't a pre-identity report and
counts for nobody, however well its names fit. Locations answer one
lane at a time in read order, so an earlier report can't resurrect a
candidate the current one retracted, while a lane an incomplete
current report never reached still falls through to the earlier
location. Read order isn't recency, though: a same-boot downgrade that
writes an older location after a current report exists can leave the
stale current row answering, since no field older builds wrote orders
attempts durably. An abandoned
candidate retracts the prompts only its copy held, so no saved plan, row
or receipt quotes the dead candidate again, while the old generation's
set stands beside any settle that landed after the abandonment — named
without being spent when the relaunch was a headless wrapper, a
coordinator handover's result and its later errors included. Rows carry
that damage and those retractions structured, in `orphan_custody_damage`
and `orphan_custody_retracted`, wherever they stand, so an incomplete
restore report keeps a lane's whole custody when its row leaves the
revived class and a deleted damaged copy still warns on the next attempt
instead of reading clean. A candidate id somebody queued again and
settled into the old copy during the abandonment is neither named nor
spent by that operation, since the id alone can't tell the reuse from
the dead candidate's prompt; the carry keeps it for whoever judges the
lane next, which is the same rule every caller follows when it trims a
sidecar to the ids its row actually names. That next judgement really
does name it: an unjudged step still filters a retracted id, because it
can't tell the reuse from the candidate, but a strict reading answers
from the carry as it stands and the row stops carrying the retraction,
rather than the id staying suppressed for a whole incomplete epoch. A
driver receipt keeps its own retractions, since that receipt is one
operation. A generation that moved
during an operation doesn't lend or lose anything the caller can bind:
`revive --all`, a team restart and a shutdown snapshot both the record
and the journal per lane, so a replacement landing beside a standing
journal lends the loser nothing. A team restart's snapshot fences the
restart itself, not just its custody reading — its stale sweep proves the
judged standing under the lifecycle lock before it deletes by recorded
name, so a winner keeps its restart journal — while still letting a
journal anchored to the snapshotted record finish; which lanes belong to
the team still comes from the opening control view, so a membership change
after that view is a residual the snapshot doesn't settle. A coordinator
handover likewise proves the exact record, journal and custody files it
judged again before designation, including under the target's lock,
rather than designating a lane that moved or gained a carry or a readable
journal meanwhile, an empty journal included. A plain `coordinator set`
reads no custody, so it still proves only the record and journal it
judged.
Restore hasn't made that snapshot migration. It binds its standing readings
to the one token its plan holds — a replacement beside a standing journal
can still be named in that row, though nothing there becomes spendable —
and rows nobody holds a token for answer by name.
A restart or a replace
whose lane answers under another generation at the end names its set
without spending it. Two warnings can't be bound that way and stay: a
journal list that won't list is registry-wide, because the journal it
may be hiding could be this lane's, and an unreadable record names no
token at all. The `exiting` journal is the commit point,
so a failure past it leaves a replace a rerun finishes instead. A brief id the queue already knows,
whether you supplied `--message-id` or the fresh session derived one,
also refuses before anything is cancelled, and a prompt that takes that
id during the wait, the recycle or a marker rerun is never adopted as
the brief. That rerun treats a brief already delivered as success,
queues an absent one again, and refuses a cancelled, failed or
tombstoned brief by name with the journal still standing. It also
finishes a replace interrupted during its own revive, judging the brief
in the queue the old generation occupies — the active queue until the
revive retires it, the archive's afterwards — and it queues an absent
brief by the journal record's token alone, so a rename, a pane re-pin or
a changed working directory doesn't brick the lane behind the old queue
binding. A cancel
that lands after that judge and before the revive's queue carry is
named as owed work in the result and the journal, rather than leaving
a fresh session with no brief and nothing recording it.

`--profile` changes harness or model, `--model` and `--effort` set the new
session's overrides, and `--handoff-file` carries a handoff you already
have. Without one the old conversation is discarded. A slotted lane's slot is
recycled through wrkslots by default, caches kept and a fresh branch at
the landed ref, though that path still needs its real-lane proof. A
recycle that crashed halfway recovers on a rerun only when its journal
matches the plan the replace recorded, so somebody else's interrupted
recycle of the same slot refuses by name instead of being finished for
them, and a journal status couldn't read refuses too. A fresh,
harness-prefixed lane is for a different repository set or a second lane.

### Promote a launch that timed out but runs

Herdr's startup wait expects an idle prompt. A Codex harness resuming a
conversation with an active goal starts working at once, so the wait can time
out on a harness that runs fine. After Herdr's exact startup-timeout error, a
resumed Codex launch (`resume ID`) is accepted when Herdr reports Codex working
in the launched pane, any native session Herdr reports is the resumed one, and
the same pinned harness process stays the pane's only foreground process.

A Muse pane launch takes its identity and screen looks until the
startup bound, in both editions (#3087 muse-identity-launch-failed).
One torn process snapshot, one look whose foreground group disagrees,
or one failed screen read did not settle, so none of them ends the
launch; a pinned process the kernel proves dead still fails at once,
and a bound that expires on an unsettled look reports that look
instead of a missing composer. A record whose launch carried caller
or profile environment still omits the raw error, but it now keeps a
fixed reason label — readiness timeout, process identity, native
session identity, and the like — so `launch_failed` is never the
whole story.

For a record that still ended as `launch_failed` while its harness runs:

```sh
agentctl adv session promote reviewer --expected-token TOKEN
```

For a root slot relay, which Herdr cannot see through, `promote` instead
requires the process pinned at launch to be alive, the relay pane to still run
it, and Herdr's screen rules to read the launched harness there.

Otherwise `promote` requires Herdr to report the launched harness in the recorded pane,
tab, workspace and cwd, the Herdr agent name to still point there, any native
session to agree with the record and belong to no other record, and the harness
to be the pane's only foreground process. It pins that process and terminal and
marks the record `running`; it never touches the tab, pane, or process. A
harness busy running a tool has several foreground processes; rerun at a quiet
moment. A standing switch or replace journal fences this verb, in the
native and relay shapes and in both editions. Promote launches and
resumes nothing, but it rewrites a record whose exact bytes that
journal pins, so the refusal says the handoff is still owed and names
the rerun and its inspected escape; Python's refusal names the Rust
rerun, since it has neither verb.

### Session lineage and history (Rust edition)

One agent name can run several harness sessions over its life. A revive resumes
the same conversation, and a fresh start under a reused name begins another.
`agentctl history` lists them, oldest first:

```sh
agentctl history reviewer               # the current line of work
agentctl history reviewer --all --json  # every line, as JSON
agentctl history --session 10154bdf-b1c8-411a-80b2-55d024f32713   # who ran it
```

Each generation shows how it began (`relation`), its session, its record token,
its status (`live`, `live as NEW` after a rename, how it ended, or `archived`),
and its transcript when the harness keeps one. Relations are `start`, `adopt`,
`resume` (revived on the same session), `fresh` (revived on another or no
session), `revived` (a named revive brought an absent name back, with no
predecessor proved), `rebound` (the record's session changed in place),
`turnover` (a fresh session fed a handoff, below), `fresh-after-restore`
(restore could not resume the conversation), `session-transferred`, `takeover`,
`handback` and `unknown` for an unrecorded generation. A *line* groups one
continuous piece of work. `start` begins a new line, so a reused name never runs
two unrelated agents together, and without `--all` only the current line is
shown. The current line follows append order and not the clock, so a boot clock
set back cannot make an old line current. `rename` links the two names, and
`history NEW` includes what the agent ran as OLD up to the away entry matching
that token; a missing away entry is named in `problems` instead of taking a
reused name's later agent, a rename end that is no agent name is not followed,
and the walk loads at most 256 names and says so when that bound bites. A
status follows place as well: an end ends the occurrence before it, so a
revival that is live, under this name or a renamed one, never makes the ended
occurrence before it live too.

`start`, `adopt`, `attach-self`, `stop`, `retire-stale-registration`, `revive`,
`rename`, `restore`, `takeover`, `handback`, `bind-session`, `bind-profile`,
`rebind-slot` and `anchor` append entries to
`REGISTRY/.lineage/NAME/entries.jsonl` after they run. The file is append-only,
one JSON object per line, schema `agentctl-lineage/v1`. The leading dot keeps
the directory out of every build's scan for agents. The lineage is advisory:
routing, liveness and locks read `agent.json` only, and an entry that cannot be
written is a warning that changes no command's outcome. Only a proved change of
a shape the action can cause is written: start and adopt take absent to present,
stop and retire present to absent, a bind a session change on one token,
takeover and handback the same token and session on success, and revive and
restore the token and session changes of a name they saw, on a nonzero exit too,
with new names in `revive --all` and restore left to another process. Rename
requires the target absent before and the same token after. An unreadable
record is not an absent one: both layouts, corruption, a missing token, another
name's record, a link, a pipe or an over-cap file plans nothing for that name and
warns, and an unlistable registry plans nothing at all. A concurrent change of a
shape the action could have caused can still be attributed to it, and a command
with no observation relies on the fill below.

A change two commands record at once (a boot restore and a manual revive) is
written once, judged against the latest state with no time window, so a repeated
rename or rebind is recorded again, an end is new after its token and session
ran again, and a concurrent end keeps the first writer's reason. A generation is
its token and session. Generations that nothing recorded are filled in from
`REGISTRY/archive/` and the live record and shown as unrecorded, so a token that
changed session without an entry is filled in live; only a recorded generation
suppresses one, archive copies dedupe with the live record outranking them, and a
failed-adoption diagnostic is none. A derived live generation is current
whatever its record's clock says. In the default view an archived one appears
when its record is no older than the start of the current line. That time stands
as `record_created_at`, never as when the session began, and a time that cannot
be read is a problem, not zero.

Entries and records are regular files of at most 16 MiB, with no link followed
below the registry and no pipe waited on. Readers ignore keys and kinds they do
not know: foreign and unknown lines are shown raw and decide nothing, and only a
usable v1 entry of a known kind decides a repeat, line, end, gap or session
owner. History keeps showing what it can, with torn, damaged, archive and live
damage in `problems` and terminal controls escaped in text. A session search
that cannot read everything says so by name instead of naming nobody; a
recordless archive entry is not damage. A writer refuses to add to a file that
holds entries of a newer major schema or no next sequence, never renumbers a
damaged one, and gives up with a warning after waiting 5 seconds for another
writer's lock.

### Turn an agent over to a fresh session (Rust edition)

A long-running agent's context fills up, or its harness gets into a state it
cannot leave. `agentctl adv ops turnover` continues the same agent in a fresh harness
session that starts from a handoff written by the old one:

```sh
agentctl adv ops turnover reviewer                        # ask for a handoff, then switch
agentctl adv ops turnover reviewer --handoff-timeout 1800 # give it 30 minutes to write
agentctl adv ops turnover reviewer --no-ask               # wedged harness: a mechanical handoff
agentctl adv ops turnover reviewer --handoff-file notes.md
agentctl adv ops turnover reviewer --abort                # give up before the switch
```

The agent is asked, through its queue, to write ONE self-contained handoff to
`REGISTRY/.lineage/NAME/handoffs/<n>.md`: the lane's current purpose, the
state of the work, and every standing rule it works under (slot protocol, gate
and landing rules, constraints it picked up along the way). The successor
reads only that handoff, not the original brief, followed by the messages that
were still waiting. The handoff is complete when it ends with the nonce line
the request names and the agent is idle. With no complete handoff by the
timeout (default 900 seconds) the command exits 75 and changes nothing. Rerun
it to wait again, pass `--no-ask` for a handoff assembled from the event log,
queue and working tree, pass `--handoff-file`, or pass `--abort`. The journal
records the request's queue identifier before anything is queued, so a request
lost to a crash is repaired under that identifier (one an older build queued
without recording it is found by its exact nonce among the waiting items), a
cancelled or failed request is named with its remedies instead of waited on,
and `--no-ask`, `--handoff-file` and `--abort` cancel the known request first.
A replacement handoff takes a different number, so a turn still writing the
old file cannot land in it. Every handoff needs a body, an agent's its final
nonce line too, and a mechanical one quotes only the old session's messages
and names evidence it could not read or had to truncate.

With `--interrupt`, the handoff request is a headless send whose urgent flag
is set, so it waits for the lifecycle lock at urgent rank (see Lifecycle lock
ranks). Then the wrapper stops at a turn boundary (`--interrupt` ends a
running turn instead, where the harness takes an interrupt; an Antigravity
lane refuses that interrupt, so its turnover still waits for the turn or for
`--wait` to run out), the record switches to a new session ID, the handoff
is queued as the new session's first input, and the wrapper starts again
(through its systemd
unit when it ran in one). The name, record token, queue and slot stay the
same, and messages sent meanwhile are never refused. While the record holds the
turnover mark, `status` reports `turning-over`, `stop` refuses, and a wrapper
that a supervisor starts exits at once. The mark stands through the switch
until the handoff prompt is pending, in flight or processed and the starting
phase is durable, so no supervisor can drain waiting messages into the fresh
session first; a cancelled or failed prompt, and a wrapper proved to run
another session, are refused with the journal intact. The journal
`REGISTRY/.lineage/NAME/turnover.json` records the phase, so rerunning the
command finishes an interrupted turnover; `--abort` works only until the
wrapper is asked to stop. A kept old name resolves to the canonical record
first, one private per-agent try-lock (`locks/NAME.turnover.lock`) refuses a
concurrent turnover by name, a journal an older build left under a kept old
name is proved and moved to the canonical path (two journals of one record
are refused by name), and the journal is proved as one shape per phase
before any effect: an unknown phase, another name or session, a bad nonce,
digest, queue identifier, unit or handoff path, a paused record, and a
missing, changed or unreadable handoff are refused where they stand, unknown
journal keys kept. The lineage records the old session as ended
(`turned-over`) and the new one with relation `turnover` and its handoff.
Headless agents only in this build, and a Codex lane refuses by name: the
journal records a new session the caller chose before the switch, while Codex
mints its own thread on the first turn, so there's no session for the journal
to name yet. Stop the lane and start a fresh one from a handoff you keep.

### Restore a team after the host restarts (Rust edition)

After a reboot every harness is gone, the Herdr server may not be running, and
a chat bridge that started before Herdr may have given up. `agentctl adv recovery restore`
brings a coordinator and its agents back in one idempotent command:

```sh
agentctl --registry ~/project/.agentctl adv recovery restore --dry-run
agentctl --registry ~/project/.agentctl adv recovery restore
```

In order, it:

1. holds `REGISTRY/.restore.lock`, so a boot unit and a manual run never overlap:
   the second real run waits for the first, then finds its completed report.
   A dry run never waits for the lock: while a restore holds it, the dry run
   refuses by name (`restore already running`, exit 75) instead of parking
   behind that restore or planning from records it is rewriting;
2. exits 0 at once when this epoch's report already says the restore completed
   (`--force` runs it again) — the epoch is the kernel boot plus the user
   manager's identity, so a user-manager restart in the same boot runs a real
   restore instead of replaying the earlier epoch's report;
3. runs `wrkslots image status` once per project and manager, before any agent
   starts, because every wrkslots command remounts image-backed slots. Records
   settle their managers one by one — a caller-named manager, then the pin on
   the record, then the registry's — so a lane started from a shell-only
   `AGENTCTL_WRKSLOTS_BIN` remounts through its pin even when that pin is the
   only manager there is, and a mixed registry asks each lane's own. The Eden
   restart, reboot hold, bind check, transfer and hold release all ask that
   same manager, and so does the watch's slot-image duty. A mount failure is
   only a warning with exit status 0, so the report records the warning lines,
   with one `slot_images_by_project` row per check, naming its `wrkslots`.
   After a
   detected restart it also runs `wrkslots hold SLOT --reason "reboot: agent NAME
   waits for agentctl restore"` for the slot of every running agent that
   isn't proved back in it, so no cleanup can retire one while its agent
   is down. Back takes all three halves: a live harness, the slot's bind
   verified, and a fresh status row naming that harness as the owner. A
   headless wrapper waiting out a restart backoff names no harness, so
   its slot is held however promptly the wrapper answers;
4. when `certificate_file` is configured, waits bounded for a usable user
   certificate there (`certificate_wait_seconds`, default
   `herdr_wait_seconds`): a parseable, unexpired PEM certificate. Still
   unusable at the deadline, it revives nothing, names `certificate_fetch`
   as the remedy, and the boot stays incomplete so the unit retry can
   succeed once the certificate lands;
5. waits for the Herdr server (`herdr_wait_seconds`, default 300), starting
   its configured `herdr_unit` and waiting again when it is still down. A dry
   run's readiness gate samples Herdr once, as it samples the certificate,
   and starts no unit: the report says how Herdr is now, so a down Herdr is
   a sample a real run may still repair, not a prediction that it would
   fail, and that down Herdr is not probed again for the headless viewers,
   which read `unproven` with the sampled detail. Planning against a live
   Herdr queries it more, as it must;
6. runs `systemctl --user reset-failed` and `start` for each `early_units`
   entry, before any revive, and records the rows under `early_units`;
7. revives the coordinator (`coordinator` in `restore.json`, else the registry's
   designated coordinator; when the two disagree, or the designation cannot be
   read, it keeps `restore.json`'s and records `designation_problem` in the
   report) from its launch spec, then makes every registry in
   `also_registered` name its new pane: the same pane has its anchors replaced,
   and an adopted record left on the old pane is retired (bound to its exact
   token and bytes) and the live pane adopted under the same name;
8. revives every other dead agent one at a time, managers before the agents
   they manage at every depth of the control tree, waiting
   `startup_delay_seconds` (default 20) after each launch, promotes each live
   `launch_failed` record, and records every refusal with its reason; a live
   harness is left alone, which is what makes reruns safe. Before a slot
   agent (the coordinator included) is revived, its slot bind is verified:
   the `wrkslots image status` record plus `findmnt` must show the bind
   mounted at the slot's location, with the recorded working directory
   inside it; a lane whose bind is missing is refused (it would otherwise
   start in the bare mount-point directory), while non-slot agents still
   revive. For each revived, revived-fresh, or promoted agent boxed to a
   slot it runs `wrkslots transfer-owner` with the new harness's process ID
   (accepted because that harness runs inside the slot's box) and then
   releases its own reboot hold, judged on a row read again after the
   transfer, since the attempts behind it can run for minutes and an
   operator's hold may have replaced restore's meanwhile; a refused
   transfer leaves the lane up, is recorded with the remedy (`agentctl
   rebind-slot NAME`), and counts toward exit 74. A lane that came back
   without a transfer — resumed, skipped as alive, or refused at the
   bind check — loses a standing reboot hold only when wrkslots judges
   its live harness the slot's live owner generation, missing bind
   mount or not. A pid match alone isn't that proof, because a harness
   can reuse the previous boot's owner pid before its bind lands, and
   the same judgement decides whether a slot needs holding at all.
   Anything else reads
   `slot_hold: kept` with both process IDs: a wrapper naming no harness
   binds the one it spawns next, which drops the hold, while a live
   harness somebody else's row doesn't name needs `agentctl rebind-slot
   NAME`. A hold with another reason is never touched. A Claude Code agent (the coordinator included) whose
   conversation cannot be resumed, because its transcript is in none of the
   configuration directories that exist (`$CLAUDE_CONFIG_DIR`, `~/.claude`),
   does not block the restore: it is revived fresh, as `revive --fresh` does,
   unless a standing switch or replace journal already blocked its plan.
   The restore then says so loudly: the report's row has action `revived-fresh`
   with the reason and a warning, the report lists every such warning under
   `fresh_starts` and prints each one to standard error, the recovery notice
   names these agents under "STARTED FRESH", and the agent's first prompt warns
   it that it remembers nothing. The lineage records `fresh-after-restore` with
   the reason. When agentctl cannot tell (no configuration directory, or a
   launch profile that sets `CLAUDE_CONFIG_DIR`), it resumes as before.
   Before the boot is called restored, every lane this run launched is
   resolved again: a harness already gone is reported `died-after-launch`
   and the boot stays incomplete, so a retry attempts it again instead of
   a rerun reading already-restored;
9. runs `systemctl --user reset-failed` and `start` for each of `units`;
10. queues one recovery notice for the coordinator (message ID
   `restore-` and this epoch's key: the first 8 characters of the boot ID,
   plus a short hash of the full boot and the user manager when the manager
   is known, so it is sent once per epoch and a user-manager restart in the
   same boot gets its own; an unknown manager keeps the boot-only ID): what
   was revived and where, what started fresh and why, what was
   promoted or refused and why, the units, the slot images, and the report path.

Names in `exclude` are left alone and not counted (the coordinator cannot be
excluded); use it for a record that is not meant to come back, or stop that
record instead. The desired set is registry-derived by default: with no
`agents` key in `restore.json`, every record that was running at shutdown is
restored (the coordinator first), stopped records are reported as skipped, and
a record whose shutdown liveness cannot be decided (unreadable, unparseable,
or with no recorded lifecycle) is refused with its evidence. A lane with a
standing switch or replace journal is refused too, live or dead, because
its revive plan is blocked rather than skipped and restore acts on that
plan; the row names the Rust rerun and its inspected escape, which is the
command that revives such a lane. A `launch_failed` record is the one row
restore judges before that plan, through `promote`, so restore asks the
journal fence itself there rather than inheriting it from the plan: a lane
whose handoff is owed is refused with the same rerun named, in a dry run
and a real one alike, instead of coming back promoted with nothing said
about what it still owes. That row carries the rerun in its reason
alone, though, since it never reached a plan to take a note from.
A pending revive beside the journal isn't an exception either:
only the operation that owns that journal may finish the revive
under it, so where restore does reach the plan, the plan blocks by
name and the refused row copies its note saying the handoff is
still owed. Restore is Rust's alone here, so Python's note-free
pending-pair fence above isn't a row this command can produce.
It doesn't abandon
a candidate there either, because a plan that would abandon a dead,
not-ours or failed-in-its-own-pane candidate answers blocked beside a
switch or replace journal, and no pane closes and no attempt ends on the
way to that refusal. An explicit promote by an operator refuses for the
same pinned bytes, naming the owed handoff and the rerun. An explicit
`agents` list is an opt-in pin instead: only those agents, plus the
coordinator, are restored. The report and the coordinator's notice name the
choice under `desired_state_source` (`registry-derived` or `pinned-list`).
`restore --write-agents` materialises a pin from the live records; it is never
a step a correct reboot requires. It re-reads `restore.json` before it writes,
and a configuration it can't re-read then — a pipe, a dangling link, invalid
JSON, or a file that disappeared during the census — refuses by name and
writes nothing, rather than replacing `exclude`, the units and any other keys
with a fallback; a valid concurrent edit survives beside the new list. A dry run never completes; its
`would_complete` follows the certificate and the Herdr its readiness gate
sampled once, so a Herdr down now reads false even though a real run might
start its unit and succeed.

With a `resume_brief` template in `restore.json`, every revived,
revived-fresh, or promoted lane also gets its rendered copy queued once per
epoch (message ID `restore-brief-EPOCH-NAME`; a same-epoch rerun reports
`already-queued` while the brief is in transit, held, or delivered, and
`refused` when it failed or was set aside). The bridge summary and each
catch-up carry the same epoch key, and the catch-up says what restarted.
Skipped, excluded, and refused lanes get none, and the
coordinator gets the recovery notice instead, which lists the briefed and
unbriefed lanes; the report records each brief under `resume_briefs`.
Variables are written with double curly braces around the name (this guide
cannot print that literally, so they are written `{name}` below; copy the
exact suggested text from `agentctl adv recovery restore --help`). The only variables
are `{boot_id}`, `{boot_time}` and `{finished_at}` (kernel boot and
restore-finish Unix seconds), `{agent}`, `{coordinator}`, `{slot}`,
`{slot_outcome}` (rebind done, or its refusal with the remedy), and
`{report}` (the report path); an unknown variable refuses the configuration
at load, and an absent or blank template sends no briefs, as before. A
useful default to copy from the help text and adapt:

```
[agentctl restore] {agent}: restore ran for this epoch (boot {boot_id},
kernel boot at Unix time {boot_time}; restore finished at {finished_at}).
Slot {slot}: {slot_outcome}. Check wrkslots status and your slot tip
against your notes, restart only the step the restart interrupted, and
leave earlier admission tickets to their reaper — never delete them by
hand. Coordinator: {coordinator}. Report: {report}.
```

The report is `REPORT_DIR/BOOT_ID.json` (default
`REGISTRY/restore/reports`). Reports recorded at the old locations
(`REGISTRY/restore-reports`, `REGISTRY/agents/restore-reports`, and the
shared state directory) are still read until 2027-02-12, and
`agentctl adv recovery restore --migrate-reports` moves them into the default location
(it only previews unless `--apply` is also given, and never overwrites a
report already there). Run it only after every agentctl that touches the
registry is at the build that moved reports (b73d2163) or later: an older
build's layout migration does not know `restore/` and moves the whole
directory into `agents/`. Exit status is 0 when the restore completed
with no refusal, 74 when it completed except for refused lanes (named in
`refused_lanes`; not a failure a boot unit should retry), 75 otherwise.
`--boot` marks the report as the boot unit's run.

The configuration is `REGISTRY/restore.json`; every key is optional except the
schema. A key it does not know, at the top or inside an `also_registered`,
`scheduled` or `timers` entry, is named by its path in a warning and ignored, so a key added by
a newer `agentctl` does not stop an older one:

```json
{
  "schema": "agentctl-restore/v1",
  "coordinator": "coordinator",
  "also_registered": [{"registry": "/home/me/.local/state/bridge/registry", "name": "coordinator"}],
  "early_units": ["chat-bridge.service"],
  "units": ["agent-watch.service"],
  "exclude": ["stale-record"],
  "startup_delay_seconds": 20,
  "herdr_wait_seconds": 300,
  "certificate_file": "/path/to/user-certificate.pem",
  "certificate_fetch": "fetch-cert --user",
  "certificate_wait_seconds": 300,
  "report_dir": "/home/me/.local/state/agentctl/restore",
  "scheduled": [{"name": "nightly-backup", "on_calendar": "daily", "command": ["/home/me/bin/backup", "--quiet"]}]
}
```

The watch settings (`duties`, `herdr_unit`, `timers`,
`bare_shell_grace_seconds`, `close_bare_shells`,
`daily_turnover_source_max_age_seconds`) live in
`REGISTRY/watch.json`, below; restore reads both files, because it starts
`herdr_unit` and follows the tab duty. Keys still in `restore.json` keep
working with a warning, and `agentctl adv recovery restore --migrate-watch-settings`
moves them.

`early_units` is for a unit that must not wait for each serial revive, such
as an owner-facing bridge; name only a unit that tolerates dead lanes,
because restore proves only whether systemd accepted the start, and a hung
start can delay revives by its 90-second `systemctl` bound. Early units are
attempted even when Herdr or the certificate failed, as late units are, and
no turnover pin gates either restore start. A failed start is a report row
only; it stops no revive and changes neither completion nor the exit class.
A dry run records both lists and runs no unit command, and a completed-epoch
replay starts nothing. A name in both lists gets an attempt in both, while
watch repair, team verify, the manifest and the driver check it once. An
older agentctl warns about and ignores `early_units`, so it does not start an
early-only unit at all.

The report records its epoch under `epoch` (`boot_id` plus the user manager's
identity, also shown by a replay as `replayed_epoch` beside `replayed_report`).
A report written before epochs were recorded still counts for the current
epoch when the current user manager had already started when it finished
(proving it was written under this manager); when nothing proves that either
way, the watch says it cannot prove the report for this epoch instead of alarming
that no restore completed.
The report's `restart_detected` is true when a running agent's pinned process
belongs to an earlier boot, or when the recorded report it supersedes belongs
to an earlier epoch of the same boot (`manager_restart_detected`). Only then
does the notice say the host (or the user manager) restarted and warn that
session-scoped crons and background shells did not survive; a run on the boot
the agents were pinned on says "no restart detected" instead, so a
coordinator does not rebuild crons that are still running.

`agentctl adv ops install-units --dest ~/.config/systemd/user` writes the units that run
this at boot, rendering absolute paths for this executable (`--agentctl`), Herdr
(`--herdr-bin`), and the registry: `herdr-server.service` (the Herdr server in a
login shell, `KillMode=process` so a server restart keeps agents running),
`agent-restore.service` (a oneshot after the server that runs `restore --boot`),
`agent-watch.service`, and, with `--bridge-unit UNIT`, a drop-in that orders the
bridge after the server (`After=`, `Wants=`) and restarts it on failure every 10
seconds, named `zz-agentctl-after-herdr.conf` so it sorts after numbered drop-ins.
It sets no start limit: a low burst in the bridge's own policy keeps a
crash-looping bridge from re-sending replies, and ordering after the server is
what fixes the boot race. Both bridge templates carry
`RestartPreventExitStatus=78` (#3094 bridge-herdr-path), because a hand-made
unit may carry no start limit at all: `adv chat run` exits 78 when the Herdr
binary an interactive target needs is proved absent or not executable by
this user, or when its configured target's record directory is absent under
a registry that lists, a target renamed with an alias and later removed
included. Restarting the same unit cannot heal either, so fix the cause its
log names, then run `systemctl --user reset-failed UNIT` and
`systemctl --user start UNIT` deliberately. A down server, a timeout, a gone
pane, a corrupt record, a pending rename, an uninspectable binary or
registry, and a registry or `agents/` directory that is absent or cannot be
read stay exit 1, since boot recovery can heal them and a mount that is not
up yet looks that way. A directory holding a queue but no record yet stays
exit 1 too, because a creation still in flight looks exactly like a queue
somebody left behind. A binary that vanishes while the bridge runs still
retries in process. The drop-in cannot fix a hand-made command, so that command still needs its own absolute
`--herdr-bin`. With `--bridge NAME` (repeatable) it writes only
`agentctl-bridge-NAME.service`, a persistent unit that runs
`--registry REGISTRY --herdr-bin PATH chat run --bridge-state REGISTRY/bridges/NAME`
after the server, with the absolute Herdr path the installer resolved (the
user manager's `PATH` need not hold a home or team directory, and a bare name
could also find a different client than the pinned server), so a bridge
installed this way survives a reboot instead of vanishing with the
`systemd-run` transient it replaces, and `agentctl adv ops services refresh` then
updates it in place like any other unit file; the bridge's old transient must
be stopped before the unit is enabled, so the two never serve one channel.
Refresh and turnover preserve the effective command and invent no Herdr
path, which is why a bridge installed with the flag keeps it through every
refresh, and why a reinstalled base alone cannot migrate a refreshed one.
When the destination holds `UNIT.d/zz-agentctl-services.conf` setting
`ExecStart=`, the install report warns under `warnings`, on a dry run too
and beside a refusal; an apply run still writes the fixed base a later
drop-in removal should find. A drop-in that cannot be read is named
unchecked, and only the destination is looked in. A fixed base carries the
exit-78 restart policy, but it alone does not change the command that runs:
the drop-in command still runs, or, where the drop-in only resets
`ExecStart=`, the unit has no command at all and the warning says so.
Migrate that one command instead: insert
`--herdr-bin /absolute/path` after the registry in the drop-in, reload,
restart, and check `systemctl --user cat` plus `adv chat health`. Do not remove
the drop-in, because the base would lose the services link, the snapshot
plugin home and any extra chat flags. A transient bridge changes only when
it is recreated, and a hand-made unit needs the flag in its own command.
With `--scheduled` it writes only the
timer pairs the spec's `scheduled` list names: each entry renders as
`agentctl-scheduled-NAME.service` (a oneshot running the entry's `command`
argv, whose first element is an absolute path) and
`agentctl-scheduled-NAME.timer` (`OnCalendar` from the entry, `Persistent=true`
so a period missed while the host was off fires at the next boot), both with
`ConditionHost` set to the installing host so a unit directory shared with
another host stays inert there. Enable the timers with
`systemctl --user enable --now agentctl-scheduled-NAME.timer`. A command argument holding plain
spaces is double-quoted, so a `--notify` value holding a command renders as written. With
`--daily-turnover --from CHECKOUT` (#3072 daily-turnover-enablement) it writes the daily
services-turnover entry itself, the one a successor host otherwise had to hand-edit while the old
host's `ConditionHost` pair stood inert: `--from` names the checkout or bare mirror turnover
builds from, proved to hold `--revision` (default `main`) first, and keeping it current stays the
host's step (its own mirror feed, ordered with `--after UNIT`, or a pull), since no source is
guessed. The `scheduled` entry named `turnover` (05:30 America/New_York unless `--on-calendar`, a
two-hour timeout, `HOME`, a built `PATH`, the installing shell's XDG roots and
`AGENTCTL_AGENT=turnover-timer`, exits 0 and 74 as success, `services turnover-notify` as the
notify command, and the global `~/.local/bin/agentctl` turnover moves rather than the snapshot
running the install) goes into `restore.json` atomically, every other key and entry kept, and
only its pair is written, bound to this host. A differing entry or pair refuses unless `--force`,
an identical rerun changes no configuration, and `--dry-run` writes neither. One registry per
host schedules it. `--exclude-window '07:00-09:00 America/New_York'` (#3075
turnover-exclusion-window; default none, so the entry is otherwise the one every earlier install
wrote) writes that IANA wall-clock window into the installed `services turnover` command: the
timer stays `Persistent=true`, and a missed run caught up at boot inside the window discovers,
builds, notifies and moves nothing, names `exclusion_window` in its report, and exits 74, a success
the entry already names, for the next scheduled run to retry. An applying run is judged again
before each build, registry, group, service and global move, so a service in hand finishes and
nothing new starts inside, exit 74 unless a harder failure decided the code; the services guide
has the boundary and DST rules. The watch guards it report-only under `unit_repair`: an entry whose pair is
absent, bound to another host, disabled, inactive, without a next elapse, failed on its last run,
or different on disk from the entry rendered here is a failing `daily-turnover` finding naming
the remedy, and so is a loaded pair naming this registry with no entry behind it; nothing is
repaired or started from a pass, and no entry and no pair of this registry's is silence. The
source age is judged only under `daily_turnover_source_max_age_seconds` (#3083
turnover-source-staleness, positive seconds in `watch.json`, default absent: no row and no
Git probe, because a frozen feed and a quiet repository look alike): an entry then also gets
a `daily-turnover-source` row from one read-only `git log` in its `--from` at its `--revision`
(`HEAD` when none), failing strictly over the bound by committer time with both remedies,
could-not-check where the command names no one absolute candidate or Git cannot answer.
Nothing is fetched or pulled, and the bound is startup configuration. The entry is read
fresh on every pass, never from the watch's startup configuration, so a reinstall while the
watch runs is judged as written, and a `restore.json` that cannot be read is could-not-check.
The services guide has the example and the boundary rules.
It refuses to replace a file that
differs unless `--force`, supports `--dry-run`, and never enables, starts, or
reloads anything; its output lists the `systemctl --user` commands to run after
review. `--force` never overrides a unit whose one direct `ExecStart` names
another registry (the shape agentctl renders: `--registry` as the second word,
an absolute value with no specifier or `$`), or a file that could not be read.
The other-registry refusal names the unit and both registries; either refusal
applies on a dry run too and writes none of that unit set (repeated
`--bridge` names are installed one at a time). The
headless, bridge, restore and watch unit names still carry no registry key
(#2622 agentctl-unit-names-collide-across-registries), so two teams on one
host still cannot both own one name, but the second is refused by name instead
of taking the first team's rendered unit over — including an automatic
headless start, which writes its unit through the same path before any reload
or enable. A hand-wrapped, specifier, or otherwise unproven unit stays under
the ordinary conflict rule, so `--force` remains the recovery tool for a
corrupted unit of unproven ownership. Keep `resume_agents_on_restore = false`
in Herdr's configuration: Herdr knows each agent's kind and session, never its flags.

`agentctl adv recovery restore-teams` restores every team on the host in one idempotent
command, sequencing the per-registry restores above:

```sh
agentctl adv recovery restore-teams --config ~/.config/agentctl/teams.json
agentctl adv recovery restore-teams --registry ~/project/.agentctl
agentctl adv recovery restore-teams --config ~/.config/agentctl/teams.json --registry ~/project/.agentctl --dry-run
```

The registries are always named explicitly; there is no host-wide discovery,
and with neither `--config` nor `--registry` the command is a usage error.
With `--config`, each repeated `--registry` only limits the config's list, so
one value confines a live run to that registry alone — its records, panes and
reports; nothing beyond that registry's own restore effects (its agents and
its configured units) is touched. Spell a registry in the current directory
`./.agentctl`: a bare `.agentctl` is the unset global default and selects
nothing. The teams file names no team, host, certificate or fetch command of
its own — each registry's `restore.json` still names its own:

```json
{
  "schema": "agentctl-restore-teams/v1",
  "registries": [
    "/home/me/project/.agentctl",
    {"registry": "/home/me/other/.agentctl", "herdr_bin": "/home/me/bin/herdr"}
  ]
}
```

For each registry in order, a configured `certificate_file` is waited for up
to `--cert-wait-seconds` (default 600, and 0 checks once); on timeout that
registry launches nothing, is recorded `certificate-timeout` with its remedy
(the registry's `certificate_fetch`), and registries without a certificate
requirement still run. `restore-teams` never starts the terminal server
itself: each registry's restore waits for Herdr and starts its configured
`herdr_unit` itself, exactly as it does standalone. The aggregated report
(schema `agentctl-restore-teams-report/v1`) is printed as JSON on stdout,
with the per-registry reports, one row per agent, `refused_lanes` and the
aggregate `complete`/`refused`/`exit_code`; the same rows are printed as a
human table on stderr, one `agentctl restore-teams:` line per agent. Recorded
reports are read from each registry's configured `report_dir` or its own
`restore/reports/` subdirectory first, then the old locations
(`restore-reports/`, `agents/restore-reports/`), then the shared default. An
immediate rerun in the same boot replays the recorded per-agent outcomes —
labelled `(replayed)` in the table and `replayed: true` in the rows — at the
recorded exit class, never as a fresh empty success. Exit status is 0 when
every registry completed with no refusal, 74 when every registry finished but
some lanes were refused (named in `refused_lanes`; a boot unit must not retry
it), and 75 when any registry is incomplete or certificate-gated; `--dry-run`
exits 0 and waits for no certificate, restore lock, or Herdr interval: a
registry whose restore is running is its error row and the rest still run,
and each registry's readiness gate samples Herdr once (a down Herdr is
not probed again for its viewers; planning against a live one queries it
more). `agentctl adv ops install-units --teams-config
PATH` writes only `agent-restore-teams.service`, a oneshot after
`herdr-server.service` that runs `restore-teams --config PATH --boot` with
`SuccessExitStatus=74` and bounded `Restart=on-failure` retries for 75. The
certificate fetch itself stays a host step before this command: a thin host
shim may refresh the certificate and then run `restore-teams`, but holds no
restore logic of its own.

`agentctl adv recovery team verify` says whether a restored team really came back, for any
human or agent to run after an outage:

```sh
agentctl --registry ~/project/.agentctl adv recovery team verify
agentctl --registry ~/project/.agentctl adv recovery team verify --check-only
```

It prints schema `agentctl-team-verify/v1` and exits 0 only when no check
failed. The checks, each with subject, evidence, and fix: `desired-live`
(every restore-desired agent live, no profile drift), `units-bridges` (each
`restore.json` unit active; each bridge under `REGISTRY/bridges` passing
`adv chat health` with its target present; a unit held by a turnover pin reports
`held` with the pin's reason, never unhealthy), `queued-not-archived`
(status `queued_archived_undelivered` plus this boot's restore-report
queued counts; anything archived undelivered fails),
`watcher-dead-agents` (watch
health fresh this boot and ok), `pane-at-prompt` (no revived pane stuck
behind a dialog; the one allowlisted dialog is dismissed and re-read,
`--check-only` only reports it; agentcloud and headless agents are skipped
by record backend, viewer pane or not), and `coordinator-ack` (this epoch's restore notice processed in
the coordinator's queue). A check that cannot apply is `skipped` and says
why; missing evidence fails. Apart from that one dialog dismiss it writes
nothing. The team driver runs the same checks as its VERIFY state.

`agentctl adv recovery team manifest` prints the recovery facts as schema
`agentctl-team-manifest/v1` for humans, the later `team act`, and the
recovery shepherd (#1559 restore-recovery-agent-plan):

```sh
agentctl --registry ~/project/.agentctl adv recovery team manifest
```

For each desired agent it projects only allowlisted status facts (harness,
profile, declared/effective model and effort, liveness, pane, slot, whether
a native session is recorded, queued pending/inflight/archived-undelivered
counts) — record tokens and launch arguments never appear. `record_gaps`
names every record missing a profile, a permission-bypass flag, a declared
effort, or a recorded session; the report is the fix list, because recovery
reports such records and never rewrites them. A session-less interactive
record also gets report-only `session_candidates` from its harness store
(the newest 16 matches for its cwd within a bounded newest-first scan,
each with `id`, the store's own `cwd`, a bounded one-line
`first_prompt`, and `last_activity` in Unix seconds) plus
`session_candidate_count` for every match that scan found; the session
gap row mirrors `candidate_count`/`candidate_ids`. A Codex
`first_prompt` is often null, because wrapped instruction/context
messages are skipped and can fill the bounded head. Candidates are
evidence for a human or lead to disambiguate after handoff — listing
them never binds, picks, or revives one. It also carries unit
active/held booleans, `lost` in-session work no restore can bring back, one
`errors` line per failed fact, and a bounded projection of the verify
report embedded (closed fields and evidence classes, alarm
present/absent only; the tab-hygiene row is classes and check names with a
static fix, while the remaining `fix` lines and two count/state evidence
lines stay bounded text generated from counts, names, and queue states. A
watch configuration that won't load appears there only as `the watch
configuration cannot be read; no live tabs judged`, because the loader can
quote the file's own keys and values; standalone verify keeps the file and
reason an operator needs. Checks run with check-only semantics: manifest
never dismisses even the allowlisted
dialog). Exit 0 means the manifest was built — its `ok` field mirrors team
verify — and 1 means the registry could not be read at all. Manifest
rewrites no record, driver state, or pane; it is not literally
write-free, because status probing may tighten an existing queue
subdirectory to private `0700` permissions and current-profile reading
may run git, exactly as `status` already does. Status rows and units
come from the one verify snapshot; the raw-record facts behind
`record_gaps` are read immediately after it, so on a live registry they
can describe the instant just after the `agents[]` rows they sit beside.

`agentctl adv recovery team act` queues one allowlisted recovery action for that
driver — the only effect owner — and polls its persisted receipt:

```sh
agentctl --registry ~/project/.agentctl adv recovery team act --incident INCIDENT --request-id shepherd-1 revive lane
agentctl --registry ~/project/.agentctl adv recovery team act --incident INCIDENT --request-id check-1 declare-done
```

Actions are `facts`, `revive AGENT` (recorded session only; listed
candidates are never bound or picked), `start-unit UNIT`, `reset-unit
UNIT` (configured units only, turnover pins refused, a bridge only with
its coordinator explicitly live), `drain AGENT` (bounded), `kill-pid PID
--expect-cmdline TEXT --expect-start TICKS --boot-id ID [--signal NAME]`
(the guarded-kill checks: a thread, an unproved registry, configuration,
process or unit list and a descendant PID namespace refuse before any
signal, and the kill log opens and locks first), `declare-done` (full verify plus
the explicit lead/bridge/ack YES judgement), and `escalate TEXT`
(1000 chars at most, through the usual routes, once per incident). A
request is a create-only file bound to the incident, driver epoch, and
the SHA-256 of its fields: repeating `--request-id` with identical
fields returns the recorded receipt and its exit without re-running or
even kicking, `--enqueue-only` included, different fields are refused,
and a stale epoch never executes. `--dry-run` validates against a fresh
manifest and runs nothing, and a revive plan that comes back blocked
refuses rather than reporting a validation it never got. `--wait-seconds`
bounds the poll (default 600; 0 enqueues, kicks and checks once), which
reads the driver state merged with the request file, its running marker
and its receipt, so a driver that died after writing the receipt still
answers terminal and `--enqueue-only` reports a request's actual queued
or running status. Prints schema `agentctl-team-act/v1`; exit 0 when done
and verified (or delivered, or a dry run whose plan isn't blocked), 75
while queued/running or done with recovery still pending, 1 refused, a
blocked dry run included, failed, or unknown. The requester is proved from
process ancestry when an agent, never from an environment claim. The
driver record gains the latest manifest and an actions ledger mirrored
from the request files; older readers ignore both fields. A performed
kill-pid action's evidence in that ledger and its request receipt is the
matched comm plus a SHA-256 of the verified command line, never the
command line itself. A revive whose orphan queue custody couldn't go
back whole names the prompts a later decision had settled in
`orphan_custody_unrestored` and its warnings, in the printed report,
the ledger, and the request receipt when that copy can land, and a report that's still
pending when the wait runs out names whatever the driver has saved so
far instead of answering with the status alone. The driver saves the
plan's set in its state before the revive runs and the outcome there
before the verify-after, with a second copy in the request file whose
failure doesn't stop the action, and it takes the prompts out of the
carry only once the state save has landed. A revive error with a prompt
settled after the plan, a blocked dry run, a verify-after that couldn't
run and a driver crash in either window therefore all leave a receipt
naming them, and a state file that lost the entry rebuilds it from that
request copy rather than empty, when that copy landed. Revives that
finish early — a manifest failure, a validation refusal, a stale
epoch, an expired request, or a running marker already standing —
plan and save the custody they could read before their receipt, so
the receipt is never its first durable copy; only an invalid action
has no plan. An epoch closeout is no exception, and it prunes only what
the ledger provably holds. A terminal entry whose request file is
missing, unreadable or another request's stays in state, since state
holds its only receipt — custody and kill evidence alike — and the
closeout folds the files again after each pass, so a different request
that was blocked beside live work under one id still gets its own
receipt. A user-manager restart in the same boot closes stale work the
same way a reboot does, although the incident itself is boot-scoped:
queued work refuses for its stale epoch, and work that was running
closes `unknown`, because nobody can prove its effect didn't fire. Status decides whether a request is terminal, with
the exit recomputed from it, and the request's hash decides identity,
so a different request that reuses an id after the old file was lost
still runs beside the old terminal entry. Missing driver state
doesn't kick the driver before the ledger is read, and unreadable
state leaves the request file and its receipt to answer. A driver
configuration that won't load doesn't stop the command reaching the
ledger either, which matters most when that configuration is the thing
that's broken: `--enqueue-only` still records the request, a terminal
receipt still replays, and a waiting call says the preparation error
on standard error and reports the request pending with its kick
failed, rather than aborting with no JSON at all. A pipe where
`restore.json`, `watch.json` or the escalation file belongs is a
configuration that won't load in exactly that sense, not a hang, and a
dangling link refuses by name instead of reading as absent; custody and
its carry answer on the same terms, while the `alarm.json` a kick reads
degrades to no usable alarm rather than making a waiting call wait on a
pipe. A running marker counts whether or not its request file can be
read, so marked work closes `unknown` instead of refusing for a stale
epoch or expiry, while fresh rerunnable work still requeues and runs.
Every driver run also closes work left under older incidents, and a
waiting caller kicks again while no driver holds the lock, at most once
every 2 seconds, which is how a request enqueued from state a transition
had already moved past gets its receipt without depending on a run
nobody scheduled, as long as the wait outlasts that cadence and a kick
works — a very short wait or `--enqueue-only` still leaves it for the next
driver run. A re-kick carries only the elapsed time the wait has left, on
the same monotonic clock, so a backward wall-clock jump can't extend the
foreground driver; that driver starts no closeout or queued action,
effect, resident sleep or verify past that deadline, although the one
unit already in flight — a restore, a queued revive with its
verify-after, one ledger fold, an epoch prune, a verify, a detect, a
wake arming, an escalation — can still overrun it, an epoch probe still
takes its own short bound, a re-kick that starts the systemd unit hands
off to a driver the wait doesn't bound, and the first kick stands
outside the wait altogether. Work a bounded run leaves pending resumes
on the next kick. Repeating it after the incident moved reads a
terminal receipt back, unless the canonical request file stands there
unreadable or naming another incident or id, when the report stays
pending and names that file rather than printing an older receipt for
its id. A readable file for this incident and id whose visible fields
differ is a different request, though, not damage: retained state can
still answer the repeat, but only when those visible fields name exactly
one hash. An invalid request
id and a descendant PID namespace still refuse before anything
enqueues. Custody one poll proved stays in later reports, except a
prompt an abandoned candidate retracted, which no stale copy quotes
again, and damage a custody reading couldn't get past warns even when
no ids remain beside it, since that lane isn't a clean queue. Its `expect_cmdline` match text stays in state and
the request file, where a queued request needs it; the records kick,
kick-all and restore-driver print omit it.

`agentctl adv recovery team kick` starts or reports that driver, and
`agentctl adv recovery team restore-driver` runs it in the foreground:

```sh
agentctl --registry ~/project/.agentctl adv recovery team kick
agentctl adv recovery team kick --all --config ~/.config/agentctl/teams.json
agentctl --registry ~/project/.agentctl adv recovery team restore-driver
```

One driver per registry runs DETECT (desired agents and units), restore
with the recorded launch specs, VERIFY (the checks above), then HANDOFF
(one durable checklist to the lead until `--handoff-timeout-seconds`,
default 1800) or ESCALATE. A lone unprocessed coordinator notice waits
in VERIFY until `--ack-timeout-seconds` (default 1800) from the restore
report, then counts as failed. State (schema `agentctl-team-driver/v1`)
lives at `<state root>/team-drivers/<key>/state.json` under its own lock
and is written before every effect, so a crash repeats at most one
idempotent step; readers need its uppercase `state`, `incident`, and
`held` fields. The driver exits only healthy, with an escalation
delivered, or with a wake armed to re-enter it at the deadline (in
process when no timer can be armed), and refuses to run outside the
host PID namespace. Kick exits 0 healthy or delivered, 75 while
recovery is pending, 1 refused, and prints schema
`agentctl-team-kick/v1`. Escalation routes are plain commands in
`escalation.toml` in the synced configuration directory — the exact
default is in `team restore-driver --help` (`[[route]]` entries with an
`argv` list and optional `timeout_seconds`), tried in order with the
incident text on stdin and `{host}`, `{team}`, and `{incident}`
substituted in argv; the first exit 0 delivers, every route failing
writes `alarm.json` beside the state and retries on backoff
(60/300/900 seconds), reminders are at most hourly, and one resolved
notice follows a delivered incident that later verifies healthy.

Recovery after a boot is started with the one trigger-neutral entry
point, callable by hand, from a script, as a supervised foreground
process, or from the optional boot unit — no service manager is
assumed, and the host PID namespace is required:

```sh
agentctl --registry ~/project/.agentctl adv recovery start-recovery
agentctl --registry ~/project/.agentctl adv recovery start-recovery --foreground
agentctl --registry ~/project/.agentctl adv recovery recovery status
```

`start-recovery` claims one incident per restore epoch (a claim from
a previous boot never blocks), launches the recovery supervisor, which
spawns and owns the deterministic restore child itself, and joins
instead of starting a second restorer when one is live (exit 75). The supervisor judges `team
manifest` facts with stateless one-shot calls and effects only
through `team act`, until the deterministic YES (lead running, bridge
healthy, handoff acked) or bounded give-up escalates and stamps under
`<state root>/shepherd/<team-key>/<boot-id>@<manager-start-ticks>/`. Its judgement profiles are the
team's ordered harness/model list in
`REGISTRY/recovery-profiles.toml` (schema
`agentctl-recovery-profiles/v1`: ordered `[[profile]]` entries with
`name`, `harness`, and optional `model`, `effort`, `timeout_seconds`,
absolute `command`, and `disabled`; the file order is the attempt
order, and no secrets belong in it). Configure and smoke-test them at
install time:

```sh
agentctl --registry ~/project/.agentctl adv recovery recovery install --write-unit --unit-dest ~/.config/systemd/user
agentctl --registry ~/project/.agentctl adv recovery recovery smoke
```

Pages on give-up, a wedged restore, or claim loss are delivered by
the shepherd itself through the escalation routes
(`escalation.toml`: ordered `[[route]]` argv commands, incident on
stdin, first exit 0 delivers; configure at least one route that does
not depend on this team, for example a peer team's coordinator).
`recovery status` headlines the verdict and page result, shows the
claim, state, stamp and alarm, and exits non-zero when a page failed
or is unconfigured. Those four incident files are proved before any
of them is believed (#3043 shepherd-state-failures): only an absent
file is absent, and a present one must be a bounded private regular
file carrying its schema, with state and stamp matching this boot
and incident. A damaged, unreadable, linked, piped, oversized or
foreign file refuses by path and is left byte for byte, so a live
claim is never taken because it could not be read, damaged state
never resets the rounds, restore record or pages, a schema-less
`YES` is no verdict, and a damaged incident alarm never falls back
to the one beside the claim. A live claim from before the epoch key,
pid ticks and pending flag still blocks, a heartbeat read failure
stays transient, and a supervisor failure whose state cannot be
proved pages that the restore is unknown. A run also refuses, before
it acts, a proved state with no room left to record its restore,
judgement and pages, and a claim it would own with no room for its
heartbeat; the errors name the path without echoing the damaged
value, so the failure alarm still lands.

`recovery install` validates the profile file, renders the optional
`start-recovery` boot unit without enabling it (the operator enables
it deliberately), and runs one real tiny structured round trip per
enabled profile plus one whole-chain run, recorded in
`<state root>/recovery/<key>/install-smoke.json` (no prompt, answer,
or secret is recorded). Judgement runs only on a current all-pass
smoke record for the file; deterministic recovery never waits on it.

`agentctl adv ops watch` runs as a service and, every `--interval` seconds (default 60),
checks and repairs:

| check | repair |
|---|---|
| the Herdr server answers | `systemctl --user start` the `herdr_unit`, unless it failed with 78 or could not be checked |
| each early or late unit is active, once each | `reset-failed`, then `start`, unless a turnover pin holds it or a failed service exited 78 |
| each of `timers` is active, will fire again (a timer whose service is running, `SubState=running`, has no next elapse until it stops, and passes), and fired within `max_age_seconds` | `restart` the timer; if it still never fires, start the service it triggers once, which gives a timer that counts from its service's last run a base again. A timer an operator stopped (`ActiveState=inactive`) is never started: it is reported once per stop as stopped by the operator, unless its entry sets `"repair_stopped": true`. Turnover pins hold timers and the services they trigger, below |
| the service each timer triggers did not fail on its last run (`Result=`, which honours `SuccessExitStatus=`) | none: restarting cannot fix a service that fails on every run, so this is only reported |
| the daily turnover pair this registry schedules is loaded, enabled, active and as rendered, and, only under `daily_turnover_source_max_age_seconds`, its source candidate is within that age (`daily-turnover-source`, #3083) | none: report-only, never enabled, started, fetched or pulled |
| slot images are mounted (first pass, then every tenth) | `wrkslots image status` |
| this boot's restore completed (after 15 minutes of uptime) | none |
| the coordinator's harness is alive | none; reviving is restore's job |

Only a problem the service manager confirmed is repaired. A unit is looked at
twice, 5 seconds apart, before it is started, so a unit that is only activating
is left alone. A timer that is not active is looked at again 5 seconds later,
and one the manager calls not loaded must also be missing from
`systemctl --user list-timers --all`. When `systemctl --user show` gives no
usable answer (a nonzero exit, a timeout, or a missing property; for example
"Failed to connect to user scope bus" while a package update reloads or
re-executes the user service manager), it is retried once 5 seconds later; if
that fails too, the finding has `"ok": null` and
`"warning": "could-not-check"`, nothing is started or restarted for it, the
coordinator is not told, and it is listed under `warnings` in `health.json`.

A failed service that exited 78 is reported and never repaired (#3094
bridge-herdr-path). The watch reads `Result` and `ExecMainStatus` for a
`.service` only, since a timer carries no main-process status, and status
78 under either `Result=exit-code` or `Result=start-limit-hit` gets a
failing finding naming the manual remedy, on a check-only pass too. The
second result matters most in practice: a unit with no
`RestartPreventExitStatus=78` reaches its start limit within about a minute,
and systemd keeps the main process's last status there, so judging only
`exit-code` would clear exactly that limit with `reset-failed` on every pass
and turn one bad path into hundreds of restarts. A signal or any other
result keeps its ordinary repair, and so does a start limit reached at
exit 1.

Every start a pass can make honours the status. A configured unit gets no
`reset-failed` and no `start`; a schedule-broken timer gets neither its
restart, which a `Persistent=true` catch-up can turn into a service start,
nor the direct start that follows a schedule still broken, and no cooldown
is spent, so the timer repairs at once once an operator fixes the service.
The herdr duty does not start its own unit either, though no pin gates that
start, and its row stays failing because the server is confirmed down. A
stale timer needs no query of its own, since a failed service is reported
rather than called stale. Where a pin applies it still decides first,
because the properties are read before the fresh pin read (the query can
sleep, and no query may sit between a pin and the mutation it gates), and a
query that cannot answer repairs nothing. Boot restore still tries each
configured unit once, because a reboot is when a mount, a binary or a record
may have returned.

Unit repair honours turnover pins: `REGISTRY/turnover.pin` or
`REGISTRY/turnover-pins/<unit>.pin`, the per-unit pin winning (the services
`global.pin` pins only the global binary, so it is not read here). Each pin
is read fresh at its subject's turn, after probing, so one written during a
confirmation pause is caught. A confirmed problem whose only repair is
pinned is a held finding: the facts stay, but `"ok": true`, with `pinned`,
`pin_path`, and the pin's reason on one bounded line, so health does not
fail and the coordinator is not alerted about a deliberate hold. The first
held row for a pin carries `pin_notice` and goes to standard error once;
`pin_noted` in `health.json` (the pin path plus a digest of its reason)
keeps later passes and restarts from repeating it, and removing, re-adding,
or changing a pin notices again. An active or healthy pin is named without
consuming that notice, a timer's failed service stays failing beside its
pin, and could-not-check stays could-not-check. An empty or unreadable pin
is not a pin, but it fails the row, healthy ones included, and starts
nothing it gates rather than repairing anyway. A pinned timer consumes no
operator-stop report or repair cooldown. A timer restart is itself a start
of its service — a `Persistent=true` calendar timer triggers a missed
service immediately on activation — so a stale or schedule-broken timer's
`Triggers` is resolved before any pin read, and a pinned triggered service
holds the whole repair in every form (active with no next elapse, inactive
with `repair_stopped`, or failed), with no restart, no cooldown spent, and
the usual one `pin_notice`; an invalid service pin likewise fails closed
before any mutation. For a schedule-broken timer whose `Triggers` gives
no usable answer, nothing is restarted: unpinned it is could-not-check, a
valid timer pin holds it, and an invalid one fails the row. A stale timer
whose `Triggers` cannot be read is could-not-check before any pin read, so
no pin holds it. An answer naming no one checkable unit (empty, as a
not-found timer answers, or several or malformed units) keeps the confirmed
problem failing and alerting, unrepaired and with no cooldown spent, rather
than restarting on the assumption there is no service.
`--check-only` shows held rows and mutates no pin state. Only the
`unit_repair` duty is gated: the `herdr` duty's start and restore's boot
unit starts do not read these pins.

Each pass writes `health.json` (default `$XDG_STATE_HOME/agentctl/watch`) and
logs every unrepaired finding, and every `warning: ... could not check` line,
to standard error, which the service journal keeps. When the coordinator can hear, the watch also queues it one message per
pass listing unrepaired findings it has not reported in the last hour.
`--once` runs a single pass and exits 0 when every check passed, 1 otherwise;
`--check-only` repairs, remounts, and sends nothing.

Watch settings, loaded when the watch starts, live in `REGISTRY/watch.json` (schema
`agentctl-watch/v1`): `duties`, `herdr_unit`, `timers`,
`bare_shell_grace_seconds` (default 600), `close_bare_shells` (default
true), and `daily_turnover_source_max_age_seconds` (positive seconds,
default absent, so no daily-turnover source age is judged; #3083). The
same keys in `restore.json` still work as a fallback with a
warning naming the command that moves them; a key set in both files is
refused naming both paths. `restore` reads both files at boot (#3071),
because it starts `herdr_unit` when Herdr is down and follows the tab duty,
the bare-shell switch and the grace, so a setting that moved home does not
change what a boot does, and a `watch.json` that cannot be read refuses a
restore as a broken `restore.json` does rather than closing tabs under
defaults an operator turned off. `restore.json` still gives watch its
`coordinator`, `early_units` and `units`. Each duty
— `notify`, `status_requests`, `tab_hygiene`, `unit_repair`, `herdr`,
`slot_images`, `restore_check`, `queue_drain` — defaults on, exactly as
before duties existed. An off duty is `skipped-by-config` in every pass
(including `--check-only`), never healthy and never repaired or alerted;
`status_requests` is owned by the notifier (`watch-agents`) in this phase
and gates nothing watch itself does yet. `--duty NAME=on|off` (repeatable)
overrides config for one run; an unknown duty name is refused. For example,
`--duty unit_repair=off` keeps tab hygiene and notices while never
restarting an owner-managed bridge unit (units and timers); a turnover pin,
above, holds one unit or timer without turning the duty off, and the duty
off reads no pin. `health.json`
includes the effective `duties`, and a config-level `half-duty` warning
names a missing `unit_repair`/`notify` half with its remedy; unit presence
is not probed for that warning.

```json
{
  "schema": "agentctl-watch/v1",
  "duties": {"unit_repair": false},
  "herdr_unit": "herdr-server.service",
  "timers": [{"unit": "health-tick.timer", "max_age_seconds": 5400}]
}
```

`agentctl adv recovery restore --migrate-watch-settings` is the supported move for keys
still in `restore.json`, and it restores nothing. It previews the keys it
would move and the identical copies it would drop, and changes nothing,
unless `--apply` is also given, as `--migrate-reports` does. Both files and
the pair the move would leave are judged first, in a preview as on an apply,
so a key set in both files with differing values, or a corrupt,
wrong-schema, unknown-key or unusable file, refuses at exit 75 and writes
nothing, even when nothing would move. An apply backs every file that
stands up under `REGISTRY/backups/watch-settings-<unix seconds>/` (private,
the original bytes), writes `watch.json` atomically before it trims
`restore.json`, and proves each file unchanged before rewriting it, so a
setting is never in neither file: a crash between the writes leaves it in
both with one value, and a rerun finishes that state; between the two
writes a watch pass can refuse the doubled keys, and its next pass reads the finished pair. Values move as
written, so a partial `duties` object stays partial and a key this build
does not know, at the top or inside a timer, is kept, and every other key
keeps its value in both files. The rewritten files are pretty JSON, so their
formatting and key order are not kept. Running it again changes nothing and
backs nothing up. Run it only after every agentctl that restores the registry
is at 0.8.0 or later: an older restore ignores `watch.json`, so it would
start no `herdr_unit` and follow the default duties. Nothing moves a live
registry by itself; the fallback and its warning stand until an operator
runs this.

### Refresh long-running services onto a compiled build (Rust edition)

A chat bridge (`adv chat run`), the agent watcher (`watch-agents`), and a headless
wrapper (`run-headless`) run for days as systemd user units, load their binary
once, and start helpers that must match it, so they run a fixed, compiled
binary rather than a source checkout. `agentctl adv ops services` builds such binaries
and moves the services onto them:

```sh
agentctl --registry ~/project/.agentctl adv ops services list
agentctl adv ops services build --from ~/project/tools-checkout
agentctl --registry ~/project/.agentctl adv ops services refresh --dry-run
agentctl --registry ~/project/.agentctl adv ops services refresh
```

`list` shows each unit whose agentctl command uses this registry: its binary
and the commit that binary reports, the plugin home, state directories, and
whether it runs the newest snapshot. `build` makes a locked release build of a
clean `git archive` of one commit, into its own snapshot
directory with the Slack plugin home and manifest. `refresh` handles one
service at a time: it backs up the unit, writes rollback commands, restarts the
service on the snapshot with every other argument and variable unchanged,
checks its health, and rolls it back if the check fails. Neither `refresh` nor
`turnover` runs a user-manager daemon-reload unless `--allow-reload`: a unit
file whose move needs one is skipped and named. `agentctl adv ops services
userguide` documents the whole flow.

### The coordinator, the control tree, and the direct-report cap

The direct-report cap is in both editions, because a start that ignored it
would be the bypass. Designation, the control commands (`coordinator`,
`tree`, `manage`), `delegate`, `manager`, `park`, `unpark`, `org`, and
`start --takes-reports` are Rust edition
only; the Python edition refuses them by name and records no control edge,
role, or park. The one coordination field it writes is the
deliberate-unowned marker on its own starts, so a lane it creates keeps
counting instead of spending a span only in its own check. What it does
share is the reading: the Python edition derives the same role-effective
tree from the recorded fields, so its cap, its `children_count`, and its
list ordering don't believe a nominal manager the Rust edition already
rolled up. Both editions stamp `send_kind` on the queue documents they
write, too. The editions still differ; the residuals are named where they bite
below: a coordinated lane is Rust's to stop, revive, and restart, work
Python queues doesn't itself clear a finished stamp, a turn-runner's turns
aren't queue documents at all, and Python's `restart --team` still walks
the raw recorded subtree into refusals for the managed lanes it finds.

One agent of a registry can be designated its coordinator, and in the Rust
edition every agent records who started it and who controls it now:

```sh
agentctl coordinator set coordinator
agentctl coordinator show
agentctl coordinator repair-reports
agentctl coordinator repair-reports --apply
agentctl tree
agentctl manage worker-1 --by lieutenant
```

The designation is `REGISTRY/coordinator.json` (schema
`agentctl-coordinator/v1`: `name`, `token`, `set_at`, `set_by`). It names one
agent generation by its token, so it follows the agent through `rename` and
`revive`; once that agent is stopped, `coordinator show` reports
`coordinator-stopped`, and it reports `replaced` when the name now belongs to
another agent. `show` prints JSON and exits 1 when none is designated; its
`harness_pid` is the coordinator's pinned harness process when it belongs to
the current boot (else null), the process ID a slot manager such as wrkslots
takes as the coordinator's. `adopt
--as-coordinator` and `attach-self --as-coordinator` designate the agent in the
same step, and `coordinator clear` removes the designation. `watch-agents` and
`restore` use it when they are given no coordinator of their own.

A set that replaces one generation with another keeps the team attached to it
(#3129 direct-report-cap-guidance). Every replacement reaches the same set — a
plain `coordinator set`, `handover`, `stop --handover-to`, health turnover's
same-name replacement, and `--as-coordinator` — and the set first rewires the
reports the old generation's tokens prove, then writes the designation under
the same locks. The token is the proof, so a lane from before a revive or a
rename moves with the rest; a coordinator revived after its designation and
then stopped leaves both tokens in its archive, and lanes carrying either one
move. Health turnover needs one more shape of that proof, because it stops
the dead coordinator before a replacement exists. Where that stop finds no
eligible destination, the marker it writes names the generation whose report
each lane was, and the replacement's set rewires those markers by the same
tokens, including on a retry after a failed start. That's the ordinary shape,
but it isn't every report in every registry. A coordinator whose own recorded
edge rolls its span up to an eligible granted ancestor — a coordinator
recorded under a granted manager, say — leaves its reports with that ancestor
instead, because the stop had a real manager to hand them to and wrote no
marker for a replacement to claim. The replacement then rewires only what a
standing edge or a departure marker still proves was the old coordinator's,
and the ancestor keeps the span it was handed. A report a journal or its own
departure pins doesn't move in the set either; it rides in
`direct_reports.skipped` with a warning, exact bytes intact, while the rest
of the team moves. Subject to those two qualifications, every readable
lifecycle moves, a stopped lane included, rather than a
revive bringing the stale edge back. Nothing else does: a lane un-owned any
other way, another registry's lane, a lane stranded on some other name, a
sub-coordinator's own reports, the new root, and the old coordinator itself
keep the edges they have, because a shared registry never charges one
coordinator for another team's lanes. Where the rewired edges would leave the
new root in a raw cycle — a nested lane promoted over its own
sub-coordinator is the ordinary shape — the set clears the root's own manager
edge first, under the same locks, because the effective tree would hide the
cycle while the strict checks in `start --takes-reports` and `delegate`
refused the very split the warnings print. A root in no cycle keeps its edge.
Edges land with proof `assigned`, `created_by` never changes, and the cap
refuses nothing here — a replacement that leaves the root over it warns, as
an adopt does, rather than stranding a team on a coordinator it cannot
replace. The report names the moved lanes in `direct_reports.rewired`, says
whether it cleared that edge in `direct_reports.coordinator_edge_cleared`,
and carries the new root's span warnings on standard
error and in `direct_report_warnings`. A record that cannot be written stops
the set before the designation moves, naming who moved and who did not, so
repeating the same command still knows the old generation and finishes the
rest. Designating the generation already designated, a rename or revive
included, rewires nothing, because its edges resolve as they stand.

Reports an earlier replacement already stranded have a supported repair, and
the audit comes first because it is the default:

```sh
agentctl --registry ~/project/.agentctl coordinator repair-reports
agentctl --registry ~/project/.agentctl coordinator repair-reports --apply
agentctl --registry ~/project/.agentctl coordinator repair-reports --from coord-old --apply
```

Without `--apply` the command is a dry-run audit that takes no lock and writes
nothing, lock files included, as `coordinator prune-index` previews. A
stranded report names `--from` — the designated coordinator's own name unless
you name the coordinator a different-name handover left behind — and this
registry, with a token no readable record here answers to. The name and the
registry are the whole proof, not a designation history, so lanes that
reported to an earlier ordinary agent of that name are in the set too; the
audit shows them, and the operator decides. `--from OLD` is the literal name
the edges were written with, never an alias lookup, and `OLD` need not be
registered any more; the report's warning is about that name's set, not
another one standing in the same tree. That narrow set is the whole of it: an
unowned lane, another registry's lane, a lane stranded on some other name,
and a token some readable record still answers to are never claimed, so a
shared registry stays safe to repair, while the report still names the live
tree children the cap does not count.

`--apply` refuses while any record stands unreadable, naming it and writing
nothing. The audit can only say that no readable record answers to a stale
token, and the corrupt record might be the very manager that does, former
tokens included, so claiming the set would guess about it. The audit stays
useful beside it; make the record readable again, then repeat `--apply`.
Otherwise `--apply` rewires the set to the designated coordinator in name
order, every readable lifecycle included, and the cap refuses nothing. A
stranded lane a journal or a departure pins stays in the stranded rows but out
of `would_rewire` and `rewired`, named in `skipped` with a warning, and a
pinned coordinator refuses the apply whole; the audit says so rather than
promising a repair that won't run. Where
the repair would leave the coordinator in a raw cycle — its recorded manager
is one of the stranded lanes, say — its own manager edge clears first under
the same locks, as a replacement does, and a standing cycle clears on a
repeat even when no lane is stranded any more. One JSON document either way
(schema `agentctl-coordinator-repair-reports/v1`) carries the stranded rows
with token markers and a proof bounded to `assigned`, `harness-ancestry`, or
`unknown`, `would_rewire` or `rewired`, `would_clear_coordinator_edge` or
`coordinator_edge_cleared`, `failed`, the unreadable records, counted and
tree counts before and after, the warnings, and `repair_command`, the exact
`--apply` command for this registry. A record that cannot be written is
named in `failed` while the rest still move, and exit 1 says so; repeating
the command finishes what is left. No designated coordinator, a `--from`
that is not an agent name, or an unreadable record under `--apply` also exits
1.

`coordinator set` also refreshes this host's coordinator index
(`$AGENTCTL_COORDINATOR_INDEX_DIR` when set, else
`$XDG_STATE_HOME/agentctl/coordinators`, else
`~/.local/state/agentctl/coordinators`), one discovery entry per designated
registry, so an entry is left behind when its registry is deleted.
`agentctl coordinator prune-index` previews those stale entries and changes
nothing; `--apply` deletes only proved v1 entries whose registry no longer
exists, re-proving each one first. Everything else is named and kept: live
registries (a designation gone is still live), unproved registries and
entries, future schemas, and non-entry names. It is host-wide, so
`--registry` is ignored and no Herdr is needed.

Agents and their tabs order by one owner policy everywhere agentctl lists
them (`list`, the `tabs` listing, the control tree, team reports and the
chat bridge's `!who` siblings) and wherever
it syncs Herdr tabs: first the lead — the designated coordinator
and the liaison seats (the agent a chat bridge targets, and explicitly
marked liaisons) — then coordinators, then workers pinned to a live chat
thread, then other workers, with unmanaged tabs last. A coordinator is an
agent with direct children in the role-effective tree, not the raw
`managed_by` edges, so a nominal manager ranks as the worker it is and a
granted or creating manager keeps its span. The counts read readable
records in every lifecycle — a stopped child still nests, a corrupt one
counts for nobody — and coordinators order by transitive count
descending, every descendant counted once, so a coordinator leading a
deeper tree comes before a shallower one.

The root fallback decides the top of that order, and it's worth saying
plainly. When a designation resolves, every parentless readable agent
hangs directly under the coordinator and every authorized subtree ends
there too, so the coordinator's transitive count is every other readable
agent. Lead members order by that count before seat, which means a
designated coordinator always comes first, however much of the team a
bridge target or a marked liaison leads: the seat rule (a bridge target
before a marked liaison before a designated coordinator holding neither
seat) only separates lead members whose counts tie, which in practice
means liaison seats beside each other, or a registry with no designation
at all. Free-floating, stale-token, other-registry, and parked lanes all
swell the coordinator's ordering count even though several of them spend
no cap span, because display hangs them there and counting is a separate
fact about the lane. Take the designation away and the fallback goes with
it: granted and creation reports still resolve, while a former
coordinator nobody granted holds nothing and ranks as a worker.

A worker is pinned when an active chat thread binding in a
discovered bridge's `thread-bindings.json` names it, resolved through
rename and revive by token; an ended binding does not pin. Everywhere the
final tie-break is agent name ascending, and unmanaged tabs sort by label,
then by their current position. A coordinator profile or role mark with
zero reports no longer ranks an agent as a coordinator: it ranks pinned or
worker by binding. The order is computed fresh on every pass and is never
stored. Chat scope and root groups are specific to `!who`: the current agent
(a bound thread's agent, else the channel's own) shows its sub-team
alone, while the shared policy orders siblings inside the chart.
Persistent lanes carry `· pinned` there; that marker is not the
thread-pinned ordering class. A chart line also carries `· departing` when a
departure marker names the lane's current token and `· finished (KIND)` after
it when a finished stamp stands, since a span rolled up past a finished
manager needs that fact to explain its shape. `!who NAME` says the same thing
in detail as `- finished: KIND`. A manager cycle gets no header of its own in
a chart agentctl derived, because the derivation cuts an authorized cycle at
its first member and a nominal one finds nobody; the detail view still calls
the cut lane's control `cycle`.

After `start`, `revive`, `adopt`, `attach-self` or `coordinator set`, when
the agent is a coordinator or liaison under this policy, agentctl moves its
tab to its canonical index in its workspace: bring-forward canonicalises
the workspace's tab order (one `tab.list`, then each misplaced tab moves
once), so the tab ends at its true canonical index even when a tab it
outranks sat before a tab that outranks it. Herdr's command line cannot
move a tab, so agentctl asks Herdr's socket (`$HERDR_SOCKET_PATH`, else
`~/.config/herdr/herdr.sock`) with `tab.list` and `tab.move`. It does so only
when the Herdr program agentctl calls is the one serving that socket (inside a
Herdr pane, the program `HERDR_BIN_PATH` names; elsewhere, a compiled program
rather than a script), so a stand-in Herdr never moves the real server's tabs.
The move is best-effort: with no socket nothing happens, and a failure is
reported on standard error and never fails the command. A plain
`restart` and a `replace` move their lane's tab the same way, once
their report has printed, and they name the lane that actually stands
rather than the word you typed. That distinction is the whole of the
renaming case, because `replace --name` kept no alias for the old
name, so looking the typed name up found no record and quietly moved
nothing; a rename that's still owed keeps the old name, which is the
tab that should move, and a name you typed through a kept alias
follows that alias unless the command renamed the lane again.

**Control edges (Rust edition).** Each agent record can carry two edges,
each `{"agent", "registry", "token", "proof"}`:

- `created_by`, provenance: the agent that ran `agentctl start`, set once and
  never changed.
- `managed_by`, the agent that controls it now: set by `start` to the same
  agent, set by `adopt` to the adopting agent, and changed by `agentctl manage
  NAME` (the calling agent takes over), `manage NAME --by MANAGER`, or `manage
  NAME --clear`. A manager that would make a cycle is refused.

`start` and `adopt` record an edge only when the caller is proved to be a
registered agent of this registry: agentctl walks its own process ancestry to
the nearest pinned harness process of a registered agent (`proof:
harness-ancestry`). A human at a shell, a timer, or a process whose ancestry
stops at a box relay records nothing, marker included, because nobody
chose to un-own that lane. `start --no-edges`, `adopt --no-edges`, or
`"record_edges": false` in a launch profile turn the edges off on purpose,
and those three do stamp the deliberate-unowned marker below. Edges name a
token too, so a renamed agent keeps its workers and a revived one answers to its
earlier tokens, which it lists in `former_tokens`.

Control is a tree, not a star: the designated coordinator is the root, a
lieutenant manages workers, and so on to any depth. `agentctl tree`
prints it, with `--json` for tokens, edges and each agent's `harness_pid`.
Which tree it prints matters, and that's the next section: one
role-effective tree decides whom `watch-agents` tells about an agent, what
the cap counts, where a lane nests, and the order in which `restore`
revives agents, while the recorded edges stay visible as annotations
rather than as its shape. One reader hasn't moved: Python's
`restart --team` still walks each record's raw `managed_by` edge by name,
so it restarts a nominal manager's recorded subtree where the Rust
edition restarts the caller's role-effective descendants.

#### Manager roles, parking, and the role-effective tree (Rust verbs, both editions read)

Management beyond the helpers an agent created itself is a granted role
with a charter. It isn't a side effect of moving an edge, because that's
exactly how a cap under pressure manufactures a nominal manager: finished
seats get delegated to a slice worker for span relief, its brief says the
lead owns everything, and the watcher, the tree, and the cap all believe
the edge anyway while the one party who doesn't refuses in prose nobody's
routing can read.

```sh
agentctl manager grant lieutenant --brief-file brief.md
agentctl manager list
agentctl manager decline
agentctl park lane-a lane-b --reason 'finished; awaiting retirement' --review-in 2
agentctl unpark lane-a
agentctl org audit
agentctl org audit --json
agentctl org departure cancel lane-a
```

A recorded edge is authorized when the manager is the designated
coordinator, when the manager holds a current explicit grant, or when the
edge is a creation edge for that lane, which the records already prove.
Creation authority is edge-scoped and nothing writes it down, so starting
a helper makes you that helper's manager and can't manufacture authority
over anyone else. A manager whose role is declined or revoked, or who is
parked, finished, or departing, authorizes nothing, creation edges
included. Everyone else walks the recorded chain past the edges nobody
authorized, and the first real manager the walk reaches is where the lane
nests, counts, and routes. A lane under a nominal manager therefore
reaches the coordinator only when there isn't a real manager in between,
and the nominal manager's line says how many recorded reports it doesn't
hold. There's no limit on how deep that walk goes. A set of the names one
walk has already seen is what ends it, never a depth bound, so a nominal
chain reaches a granted ancestor however far away it stands, while a nominal
cycle finds nobody and the coordinator fallback claims the lane for display.
The ancestor, notice-routing, and team-declaration walks end the same way,
and the Python tree mirrors the roll-up and the authorized-cycle cut. An
arbitrary bound would strand a lane whose real manager was merely far away,
which is why nobody should add one back.

**Decision: placement, proof, and counting are three sets.** The tree hangs
every parentless lane under the designated coordinator, because a lane nobody
proved still needs somewhere to sit in `tree`, tab order, and
`children_count`, and its notices still need somebody to tell. Hanging there
proves nothing, though. A free-floating, stale-token, other-registry,
malformed-edge, or self-edge lane has no proved parent and counts for nobody,
however the tree displays it. A resolved edge in this registry (an
unclassified roll-up and a cycle cut included), a deliberate-unowned marker,
and a park each prove the parent the derivation landed on instead. Counting
narrows that set once more: the lane must be live and not the coordinator,
and a parked lane spends no span until its review passes.

The reason for the split is what the root fallback would otherwise mail.
`send --to-children` from the coordinator reads proved children, since
placement alone would broadcast to another team's free lanes in a shared
registry, and a team restart would restart them. Skip-level marks, raw-slash
standing, and the coordinator-lean hook's own-lanes test read proved parents
for the same reason. Parked lanes need one more sentence, because they aren't
fallback lanes: a park is the coordinator's own list, so a parked lane still
answers to the coordinator in the proved set, and an overdue park counts
again. Broadcasts and team restarts drop parked lanes themselves, all the
same, since parking already decided that finished work may sit until its
review. A reader that wants a span therefore has to say which set it means,
and `children_count` is never the answer to that question.

**A finished worker never holds reports.** A `DONE:` or `BLOCKED:` verdict
stamps the finish on the first watcher pass that proves it, a dead harness
stamps when its episode is due, and the same transaction rehomes the recorded
reports it may rewrite to the nearest authorized ancestor, then an eligible
coordinator, then the deliberate-unowned marker. Real work cancels that stamp
whether it's still waiting or was already delivered after the verdict's turn.
The transaction holds the queue's delivery lock while one scan places every
document in its phase — waiting, claimed, processed, and failed — because a
headless wrapper or a drain can start work during a pass without ever taking
a lifecycle lock, and the stamp, the notice-only clearing, and the withdrawal
below all need the same answer rather than three readings of one queue.

The phases aren't interchangeable evidence, and the scan says so. Waiting
work nobody claimed is set aside by a tombstone or a deadline, since it will
never type. A stranded paste that no tombstone recalled is the one pending
shape that already crossed the barrier: recovery can strip its claim
stamps when the text may sit in the composer, so the scan carries
`stranded_at` and dates the item by its newest typing stamp, never by a
queueing that can fall long before the paste. A proven-not-arrived requeue and
a never-typed repend carry no such stamp, so they stay ordinary waiting
work. Claimed work takes the opposite rule: a cancel writes its
tombstone without a lock and already admits the prompt may be typing, and a
deadline can pass after the claim, so neither recalls work whose claim or
paste stamp stands, however it's spelled. A failed filing counts where
typing may have reached the pane, which is where an acknowledgement deadline
files work that's running and will never be replayed; a filing proved never
to have reached its pane doesn't, since a blocked prompt started no turn.
A verdict doesn't date claimed work at all, because it may be typing now, and
a stale claim only defers the stamp until recovery files or repends it.
Processed work is dated by its confirmation or start, and failed work by the
newest stamp that proves it crossed the barrier, with its filing time only
where no barrier stamp stands.

A dead stamp answers a narrower question. Work that's merely waiting and
input the harness holds don't cancel one, since a gone harness runs neither
and its reports still need to move, and neither does work that crossed the
barrier before the pass, because the pass re-proved the harness gone after
it. Work whose newest barrier stamp — its claim, typing, or delivery, with a
failed filing's own time only where no barrier stamp stands, and a stranded
paste dated by its typing included — landed after the pass's own clock does
cancel it: a harness that took real work while the pass judged it
dead either came back or was never gone, so the next pass judges it afresh. A
stale claim that a deadline only filed failed during the pass doesn't cancel
one, because the work crossed long before the pass re-proved the harness
gone, however fresh the filing looks. Dating that work by its newest barrier
stamp is conservative in the other direction: a stale claim whose typing or
start landed during the pass can spare a lane that's gone until the next
pass.

Work typed at the pane leaves no queue document, so the watcher looks again
just before each stamp, with no lock held: status, screen or event log,
transcript, and held input. A turn no document explains defers the stamp, a
dead stamp needs the harness still gone, and a lane nobody could read again
waits for the next pass rather than stamping on a classification minutes old.
A verdict whose lane reads gone on the fresh look stamps only where the
backend proved that lane itself gone: a headless wrapper proved not running,
or Herdr or tmux naming the row's own pane, tab, or workspace missing, with
the identifier standing whole rather than as a prefix of a neighbour's.
Panes close around a live lane all the time, so the session scan skips a
missing neighbour, and a refusal that names another lane or nobody at all
proves nothing here; a timeout, a server that didn't answer, a refused
recipient, and a session scan that found no match are all a lane nobody
could read. A dead stamp keeps its wider gone reading instead, since its
episode already proved the absence sustained past its window.
What remains is the window between that fresh read and the stamp write,
because none of the transaction's locks stops somebody typing at the terminal.
The read happens once, before the transaction, rather than once per round.
Ordinarily the window is a filesystem judgement and one round of nonblocking
tries, and a busy lock can send those rounds around again for two minutes;
that bound governs the rounds rather than the whole window, since the last
judgement, the queue scan, and the writes sit outside it. Work typed inside it
can still take a stamp. A later pass clears that stamp once it proves the newer
turn — work still running takes sustained proof, and a screen-only turn that
finished between passes may prove nothing — and clearing doesn't bring the span
back. Reading the pane under the global lock set would only shrink the window.
Closing it whole would need terminal input excluded across the stamp.

The pass also withdraws a pending finish notice when work crossed the barrier
after classification, claimed work, a paste stranded in the composer, and
failed filings included, so the recipient isn't told a working lane finished;
a copy already standing in somebody's queue can't be unsent. The stranded
paste counts by its typing stamp even where recovery repended it and stripped
its claim stamps, once that move has settled, while work that's merely
waiting doesn't, a proven-not-arrived requeue included. A second scan runs
only where the first found nothing, since listing the queue again can't
unfind work; it catches the ordinary move that settles into a counted phase
between the listings, while an item still moving through both scans, one that
moves again during the second, and one a tombstone sets aside on its way back
to the inbox stay the residual the next pass reads under its locks. An
unreadable queue document the scan examines names itself in the pass report beside the ones that read, since it neither proves
work nor hides a document that does, so the withdrawal leaves a finish standing
on an unknown alone. The stamp asks the opposite question and answers it the
other way: it reports `unjudged` rather than stamping over something nobody
could read that could be work. A broken waiting or claimed document blocks a
verdict at any age, exactly as the readable kind would, while one that's
already crossed the barrier is dated by its file time against the same anchor,
so a corrupt filing from months ago doesn't strand a span the queue was never
going to prune. Because every stamp inside a filing was captured before
some writer wrote the filing, the scan doesn't even read crossed documents whose file time
puts them before its anchor; it reads waiting and claimed documents whole,
and the recent crossed ones beside them, instead of a queue's whole history
under the stamp's locks. An old corrupt filing therefore stops naming itself
in every pass, too. A lane directory that won't list has no documents to date and blocks
any stamp its phase could cancel. A dead stamp still ignores an unknown
pending document outright, since waiting work is what that lane ordinarily
holds and a harness that's gone runs none of it; a readable stranded paste
dated after the pass is the narrower proof, and the transaction counts that
one. Proven work wins over a
broken document either way, so the report names work where work is what it found.

Stops, retirements, and severing replaces prepare their departure before any
route takes a lock, so a report never lands on a lane that's leaving. One pin
rule covers the records those transactions mustn't touch. A pending revive,
rename, or restart journal — `.restarts/` included, so a replace that crashed
after its harness exited keeps the span it meant to keep — reserves the name.
Only the revive journal pins exact record bytes by digest, though. A rename
journal still owes the move it recorded, a restart, switch or replace journal
still owes its target, queue policy, slot plan, departure and tail, and a
departure marker owns the record for its exact current token. A
transaction that sweeps a span therefore skips a pinned report with a named
warning and moves the rest, while a command that named the pinned lane or its
target refuses whole before it changes anything. An unreadable
journal or a malformed departure marker fails closed, since nobody can say
which record it pins. That bargain is deliberately broad, and it's worth
knowing its price: every guarded record save — the ordinary form that
refuses and the automatic form that skips alike — scans all the journals
and departure markers, so one corrupt journal anywhere in the registry
refuses named writes to lanes it never mentioned and makes every
automatic write skip until an operator removes or repairs it. A superseded
switch or replace copy still pins an ordinary guarded save, too. The save
retires nothing and judges no lineage, so a purpose change, a doctor repair
or a session follow beside one refuses or skips until a Rust owner route — a
revive, restart, or switch rerun, say — retires the copy and reports it. The
owner
form checks no pin and scans nothing, since the judgement that earned it
— an owner route fencing the journals it doesn't own, or the resume
below proving its exact handoff shapes — already happened under
that route's locks. That's where a corrupt journal meets such a route,
rather than at its save. Nothing is rewritten on a guess in the
meantime, and the refusal says which journal or marker nobody could judge. An
ordinary restart journal in its first phase, where nothing has been typed,
pins nobody, and neither does one a newer generation has left stale, since its
own route ignores or drops it. A switch or replace journal pins in every
phase while it stands in `.restarts/`; retirement into `custody/retired/` is
what takes a strictly proved loser out of that set, and a marker-matched copy
never goes there. Completion rejudges the carried edge when it resumes,
which is what makes leaving the record alone safe rather than merely careful.
Rewrites never refuse for the cap, because a finish and a stop happen whether
or not the coordinator has room.

**Decision: the pin lives in the record save, not in a list of callers.** A
list is only as good as the last writer somebody remembered to add, and the
writers that walked past it were the automatic ones nobody was looking at: a
watcher's session follow, a bridge's session bind, a doctor repair, a cloud
send recording an endpoint. The ordinary save therefore refuses a record a
journal reserves or a departure marker pins for its current token, as
`record write refused: {reason}; nothing was changed`. The reason names the
journal kind and the rerun that finishes it, or the departure with its two
exits — rerun its stop, or clear the marker with
`agentctl org departure cancel NAME`. A restart-journal reason also names the
loser remedy conditionally, since the save can't tell an owed journal from a
superseded copy: if no operation can finish it, a Rust revive, restart, or
switch rerun retires it and reports it, and Python's reason names the lane the
journal itself names, since the refused name may stand only as its
`new_name`. Commands that check the pin before their
own side effects use a shorter form instead, `{what} refused: {reason};
nothing was changed`, with the same reason inside it. Snapshot planners still
have a generic form of their own, so not every pin refusal names the rerun.
Apart from the resume
below, a route writes without the check only for the pin it owns exactly —
revive, rename, restart, stop, and departure preparation or settlement — and
each of those fences the journals it doesn't own under the locks that exclude
the other claimants. Archived backfill and session transfer still write records
directly under their own pin reads, so the save isn't quite the only writer.
Loading a record knows only revive and rename journals, by design now that the
save carries the pin: those two make the generation itself unsure, while a
departing or restart-held lane still has to list, chart, and answer status. A
cloud restart and a same-pane restart write no journal of their own, so
neither owns a standing journal and both meet the pin before anything ends
rather than half way through. The Rust restart's prelude still retires a
strictly proved loser before that check, a cloud lane included, because a
cloud lane never reaches the locked journal block and its pin would otherwise
refuse the loser for good; an owed journal still refuses.

`resume` beside a proved handoff pin is the one exception, and it lives in
the pause command rather than in the save. A switch or replace whose handoff
owes its notice because the lane was paused would otherwise be stuck in a
circle, since the rerun can't queue the notice while the lane is paused and a
guarded resume couldn't unpause it while the journal stands. By `handoff` the
live harness is published and the journal owes only work beside it, none of
which judges the live record by digest, so an explicit resume can clear the
pause there. A handoff qualifies alone or beside the one original the
whole-document proof above proves, because a kill between the copy and the
original's removal leaves that marker-matched pair standing and resume is the
second place it doesn't fence its own operation. Rust also carries a further
handoff that proves itself an exact clone, since its cleanup finishes that
copy prompts-first, while Python deletes nothing and keeps its allowance at
exactly one handoff. A clone with different terms, custody beside either
file of a pair, and every unproved earlier journal refuse in both editions,
as do a revive or rename journal and a departure, and
pausing the lane again refuses too, because only resuming earns the exception.
Python's turn-runner pause takes the same rule, since two documents in hand
need no token lineage.

What a caller does with a pin depends on who asked. A command somebody typed
refuses, since they need to know their change didn't land. An automatic pass
skips that one lane and reports why where the pass reports things, since one
pinned lane shouldn't stop it judging the rest and shouldn't go unmentioned
either. Doctor carries `repair_skipped` on the lane's row, a session follow
ends as `session follow skipped, because {reason}`, and a session re-pin warns
`agentctl: warning: session re-pin skipped, because {reason}`. A cloud send
still goes to the endpoint it resolved and warns that it didn't record it,
while a wrapper's bookkeeping stays owed so its retry loop pins the harness
identity later. The check binds while the writer holds the lane's lifecycle
lock, which is the lock a journal owner takes before it writes a pin. The
slot-owner note takes a short lifecycle wait for exactly that binding,
since a stop can hold the lock while it waits for the wrapper whose bind
thread is calling, and a note that can't lock in time skips with a warning
rather than writing unbound. The one remaining writer that can't hold the
lock is a wrapper launch's record update, which would deadlock its
launcher by taking it before `headless.lock` stands. It still skips a pin
that stands when it asks, with the update owed, and a pin written between
its check and its write isn't excluded. That window is that route's to
close with the lock, not the save's to hide.

Creation meets the same name reservation, so it meets the same pin
before any side effect, as `{what} refused: the name is reserved, because
{reason}; nothing was created`. That covers a start, adopt, cloud start,
attach-self, or registration under a replace's `new_name`, a rename's new
name, or a revive journal's name, since a fresh lane taking that name would
leave a standing operation finishing over the wrong record. A malformed
departure marker refuses creation too, adopt included, in both editions.
Adopt used to warn and proceed in Python, and recovery doesn't earn that
exception any more, because the corrupt marker may pin the very caller an
adopt edge would name and the refusal already names the operator action that
clears it. That's separate from the cap, where adopt still warns. Stopping a
lane a journal holds refuses for the mirror reason: the stop would archive it
out from under an interrupted restart, switch, or replace without saying
anything superseded it, so the preflight names that rerun and prepares no
departure. A departure marker isn't checked there, because a repeat stop has
to converge its own marker. A rename refuses at both ends, the lane it would
move and the name it would move to, and a rename rerun that finds a revive
journal, a restart journal it doesn't own, or a departure standing beside
its own journal stops rather than moving the record out from under any of
them, in both editions. Creation, stop and rename retire no loser either, so
they still refuse beside one; the restart-journal reason names the Rust
owner route that can clear it.

The owner routes claim their journals rather than sampling them, and in Rust
they judge strictly proved losers before they fence strangers, as described
with replace custody above. A switch or replace does that at entry and again
at its claim, and its plans report the retirement without making it; the claim
and the plans also own the handoff copies the whole-document proof
above proves, whose prompts its cleanup records before deleting exactly
those copies. It takes chat-binding and then the sorted locks of
every name its journal reserves, rejudges the record, the aliases, the
bindings, and every journal it doesn't own there, and writes the journal's
opening phase before it cancels a prompt or interrupts a turn. A clean refusal
after that removes the journal it wrote. A plain restart retires losers in its
prelude, before a revive debt can answer for the lane, claims its journal under
the lifecycle lock, sweeps only ordinary journals a newer generation left
stale, and fences strangers again in the exit's before-exit hook, since an
ordinary journal still in that opening phase pins nobody across the idle wait.
Departure preparation judges the subject's journals inside its own transaction,
so a journal landing after a stop's preflight costs nobody their span. The
handoff rename owns its replace journal's path and a crash copy of that same
operation, where a boolean used to skip every restart journal. Custody beside
either file, or under the starting token both documents name, is the one
exception: the pair can't prove itself over prompts nobody put back, so the
settle above runs first and the rerun it names finishes the pair. After
retirement, a bare revive refuses every
journal it doesn't own in every phase — an ordinary `exiting`, a same-harness
`handoff`, a marker-matched copy, a malformed document, a second journal beside
the first — in its pending, minting, headless and archived branches alike, the
archived interactive rename-back for an owed switch or replace apart. A lane a
reboot left mid-restart therefore waits for that restart's rerun instead of
coming back through restore. An explicit `--abandon-candidate` still abandons
an unproven candidate beside an owning journal, since abandoning launches
nothing and the mint after it fences again.

Departures divide by what the route is doing, and the code says so beside each
one. Bringing a lane back from dead or archived deliberately supersedes its
departure, with the rejudgement or the debt amendment clearing the old markers.
The archived rename-back beside an owed switch or replace is the exception: it
launches nothing, rejudges no edge and clears no marker, because the owning
operation judges the departure itself. A severing replace owns its marker
across a crash that fell before the
journal recorded the nonce. Keeping a live lane alive doesn't earn that: a
plain restart, a switch, a replace that keeps its bindings, a fresh severing
replace, and the gentle shutdown all refuse a standing marker, because a stop
already moved that lane's reports and relaunching it would say nothing about
the span that's gone. Python writes no restart journal, so its restart holds
the lifecycle lock from the final idle proof through the bare shell and the
revive instead, and its pending revive fences a rename journal, a restart
journal, and a departure it doesn't own. It also has no token lineage, so it
retires no superseded copy and names no custody ids for one; its refusals name
a Rust owner route on the lane the journal itself names.

A lane doesn't lose its stamp for reading its own mail, and the accounting
matches deliveries to turns one by one instead of counting notices against
them. Only a confirmed digest explains a turn at all: a claimed one may carry
nothing but a claim written before any typing, and a failed one is filed
precisely because nobody proved whether it arrived, so neither can explain a
turn that definitely ran. Members of one combined prompt are one delivery,
input the harness still holds comes off the newest deliveries because a queued
digest hasn't run yet, and each turn since the stamp needs its own delivery.
A held count the screen can't make exact explains nothing, since Claude Code's
hint proves only that one or more inputs wait and every confirmed digest could
be among them. The
transcript tail also has to reach the stamped turn before any of it counts,
since a handful of digests shouldn't explain turns nobody can see any more.
Two calls are worth knowing before you meet them. A digest queued during one
digest turn and run as the next is explained only within thirty seconds of
slack, equality included; one begun more than thirty seconds before the
previous turn ended explains neither turn, and the stamp
clears once a pass proves the turn. Clearing raises no notice by itself, but
the lane's later idle or stalled episodes can alarm for reading its own mail. The accounting can't tell that queued digest from work typed at the
pane with a digest queued behind it, and digests are spaced far wider than a
digest turn runs, which is why the rule takes the alarm. A screen-only
interactive lane has no notice-only rule at all, since it offers no transcript
tail and nothing bounds what somebody typed there; a stamp it would otherwise
lose clears rather than trusting the queue alone for ever.

Two watcher guards keep the notices honest beside those writes. A headless
verdict doesn't swallow its queue: work the wrapper still hasn't delivered
raises its own `stalled` notice, timed from the oldest deliverable item, while
the finish keeps its stamp proof and idle escalations. And a pass that stamps
finishes and then can't rebuild the control view flushes nothing by the old
recipients — not in that pass, not in the quick check or the rest between
passes, batches already formed included — until a later pass reads a tree it
can trust and re-decides the recipients from it. Clearing a stamp brings no
reports back. In the
Rust edition, work a send newly lands clears it, while notices, charters,
status requests, and a duplicate of a prompt already queued don't, so a
coordinator who wants a lane managing again sends it work first and
delegates after. The kind that decides that is the `send_kind` both
editions stamp on every queue document they write — ordinary sends, owner
prompts, briefs, goals, handoffs, and recovery continues are work, the
rest isn't — rather than a guess at message IDs, though a document an
older build left unstamped still reads by its old shape. Teaching
that queues as its own item is `orientation` and isn't work, while
teaching above a brief or a handoff rides that prompt's kind and
the auto-fresh notice behind a teaching barrier stays `brief`,
because it tells the lane to continue its previous task. Two paths sit
outside that sentence. Work the Python edition queues carries the kind
and still leaves the stamp standing, because only the Rust send path and
a watcher pass that proves the lane working again, or idle on a newer
turn, clear one; delegating straight after a Python send can therefore
meet a lane agentctl still calls finished. And a turn-runner's turns live
in its own runtime format, not as queue documents, so they carry no
`send_kind` and no stamp judgment reads them as queued work. Idle without a
verdict, an API error, a stall, and a prompt prove nothing, since nobody
showed the work ended. A standing agent and the designated coordinator
don't finish this way, and a cloud lane's finish is unproved until
somebody stops it.

Those transactions are the Rust edition's, and Python says so instead of
bypassing them. A Python `stop`, `revive`, or `restart` refuses a lane
that holds recorded reports (a parked lane's remembered edge included),
carries `managed_by`, `created_by`, `manager_role`, `parked`, `finished`,
`standing`, or `former_tokens`, is the designated coordinator, or stands
under a departure marker or a revive debt. The refusal prints the exact Rust
command to repeat, and nothing changes. Python fails closed where it can't
judge that state, too: a departures directory it can't open or scan, a file
standing where that directory belongs, a revive-debts directory that isn't
private or won't scan, and any standing debt entry it can't decode as a
well-formed debt each count as malformed rather than as nothing standing,
because a permissions problem shouldn't read more kindly than a malformed
marker. Only an absent directory is no markers or no debts. The cap stops on
the same malformed departures, cap off included. A dry revive
reports that lane blocked, `--all` carries the blocked row past the lanes
it can still judge, and a journal doesn't make the tree Python's to
settle. The judgement runs under the cap lock, so a coordination writer
can't land in the middle of the reading; a report recorded after that
lock drops, during a long stop, is the one race only the Rust departure
marker closes. A valid deliberate-unowned marker alone doesn't refuse,
though, since it carries no edge to rejudge, and that's what lets Python
stop and revive the lanes its own starts create.

Standing is required where authority is created, and today's caller model
stands where it isn't. The owner at a console and the designated
coordinator may grant or revoke anyone but the coordinator itself, and a
granted manager may do the same inside its own role-effective subtree,
which is how a real sub-coordinator delegates further down without
reaching across the tree. A creation-only manager may grant nobody.
`manager decline` is the proved caller giving its own role back, so it
takes no name. Decline and revoke are states rather than deletions, which
is what makes them stick through restarts, revives, and helper starts;
only a fresh grant, with a new charter, clears one. A grant also survives
a coordinator change, since managing a span shouldn't flood a new root with
notices from managers who are still doing the job, and revoke is how a new
coordinator ends one it doesn't want. None of this is an access-control
system, and it doesn't claim to be one: every process here runs as one
user, and what the standing rule stops is a brief or a script creating
management authority as a side effect of relieving a cap.

The charter goes last and says it wins. Granting queues one message
agentctl generates — you own your reports, you contact them, you
disposition their notices, you send your manager one summary per work
cycle, and a brief that tells you otherwise doesn't change the record —
and it names the decline command. Your brief can add scope, area, and
cadence. It can't subtract duties, because the duties aren't in the brief
any more. `delegate` still sends one message, brief and roster and charter
together, and a target with no role gets the grant in that same command
when the caller has standing over the target and the reports' source.
`start --takes-reports` always creates a grant, judged authoritatively
after the launch, and a decline that landed while the launch ran leaves
the lane started with no reports moved and the finishing command named.

Parking is a field on the lane, not an edge to a worker. A parked lane
reports to the real coordinator, visibly, with a reason and a date by
which somebody looks again; `--reason` and `--review-in DAYS` are both
required, and a review is more than 0 and at most 7 days out. Only the
designated coordinator or the owner console parks and unparks, because the
parked set is one person's list rather than everybody's overflow. The
coordinator can't be parked, a lane with live reports can't be parked
until its reports move or park first, and a stopped lane spends no span so
it isn't parkable. An unexpired park doesn't count. Expiry makes it count
again instead of leaving it unmanaged and free, and parking an
already-parked lane re-parks it, since a coordinator who looked and
decided again is the review working.

Routine notices about an unexpired parked lane wait for the review and go
out together, marked as the parked review for that lane. Idle escalations
wait with the rest, red alert included, because parking is an explicit
decision that this lane may sit. A blocked prompt, a blocked verdict, and
a dead harness never wait. Parking quiets bookkeeping, never alarms. A
send to a parked lane doesn't unpark it either, since silent unparking on
somebody else's send is how a list stops being trustworthy.

Deliberate un-owning counts, and pre-existing free lanes stay free. In the
Rust edition a `manage --clear` of a resolved in-registry edge,
unclassified included, a CLI `start --no-edges`, a profile's
`record_edges: false` with no explicit manager to win over it, and
`adopt --no-edges` all stamp the marker, so a live lane counts against
the coordinator in every later check. A clear that would increase a full
root past the cap therefore refuses, naming the park command, rather
than relieving the span it lands on. Clearing a foreign, stale, or
malformed edge is a repair and stamps nothing, and an unproved Rust caller
stamps nothing either, since nobody chose to un-own that lane. A Python
start is a different choice: that edition records no edge at all, so every
start there stamps the same `no-edges` marker before its first save, cap
off and no root included, and the lane counts at the coordinator until a
manager is recorded or it's parked. Lanes that were
already free-floating at upgrade stay free until somebody records a
manager, parks them, or un-owns them on purpose, because the cap won't
claim another team's lanes in a shared registry to close a loophole it
didn't open. Adopt and bare `manage` get no creation credit, since neither
created anything; adopt still warns rather than refusing, while bare
`manage` takes the same role check as `--by` apart from a creator
reclaiming its own lane.

Existing assigned edges can't all be classified honestly by a program, so
nothing is guessed and nothing is rewritten. An edge nobody authorized
reads as **unclassified**, whatever wrote it, and `agentctl org audit`
lists every unclassified manager with its recorded reports, where each one
rolls up to, and the two commands that settle each. The audit is partial
on purpose, because the registries that need it most are the ones with
something wrong in them: unreadable records, a designation that doesn't
resolve, cycles, foreign and stale edges, malformed coordination fields,
reports still pointing at a finished agent, grants under a previous root,
overdue parks, standing departures, and managers the roll-up left past the
cap all sit beside the tree it could derive, every row with its remedy and
the document saying when that tree is partial. It's a read, so it writes
nothing and creates no lock file, and `--json` carries the same rows.

**Decision: the shared archived-record scan reads privately, for all its
callers.** Session ownership and its back-fill,
working-directory neighbours, duplicate sessions, and the org audit all take
that one scan rather than keeping a coordination-only copy with a stricter
read. A generation directory that's a symlink is skipped,
and its `agent.json` has to pass the same private read a live record does: a
regular file, owned by the caller, no group or other permissions, no symlink
in the final component. The nested decoder still answers first and the flat
shape still answers the rest, and a record this build can't decode is skipped
rather than failing the scan. Only the bytes the scan is willing to look at
changed. That's deliberate, because a loose or symlinked archive record isn't
a record agentctl wrote, and it shouldn't bind a session for one caller while
the audit distrusts it.

An archived departure repeat is the one caller that doesn't belong there, and
it deliberately doesn't scan. The stale route already judged exact bytes under
the operator's digest, in a directory it pinned, and a scan by name and token
could only lose that judgement: it might call a legitimate repeat ambiguous
beside a same-token copy nobody judged, or move a span from bytes that replaced
the judged ones. The repeat therefore rejudges the one pinned directory in every
round, through the same private read, and the record answers only while its
bytes still match the judged bytes word for word. A same-token copy elsewhere in
the archive changes nothing, while a rewrite inside the pinned directory refuses
the repeat. The repeat also locks the name itself, successor or no successor,
as the stale route does. Without that lock a concurrent archived revive could
rename a successor back into the name mid-transaction, and the span would move
from a tree nobody judged; with it, the replan either sees the successor whole
or doesn't run. A crash that archived the lane before any departure marker
existed therefore converges on the retry, reports and all, rather than leaving
them pointing at a generation that's gone.

The upgrade order matters. Run the audit and grant the real lieutenants
**before** restarting the watcher on the new build, or one pass routes a
whole team's routine notices up to whoever holds the spans now. That flood
is bounded, since digests coalesce per recipient, but there's no reason to
take it. Work already in flight keeps the recipient it was queued to: a
batch already formed, a live tier-0 copy, and a digest sitting unread in a
nominal manager's queue all stay there, because a copy that may have been
typed can't be un-sent. The audit names the managers whose queues may hold
them, and one pass of stale digests is the cost.

`agentctl org departure cancel NAME [--token TOKEN]` settles a departure a
crash or an irreversible act left standing. Reports the preparation
already rehomed stay where they landed, a cancel that waited behind a long
slot removal and finds no record reports that the stop already finished,
and `--token` reaches an older generation's marker once a successor has
replaced it. Org pins, replacement rewires, and `repair-reports` skip
parked lanes and plan over the effective tree, so a pin points at the
coordinator or a granted manager by construction and never manufactures a
nominal one. A root move preserves the previous coordinator's span under a
`previous-coordinator` grant, while a declined or revoked previous
coordinator stays that way and its reports roll up.

Each verb prints one JSON document: `agentctl-manager-grant/v1`,
`agentctl-manager-role-change/v1` for a decline or revoke,
`agentctl-managers/v1`, `agentctl-park/v1`, `agentctl-unpark/v1`, and
`agentctl-org-audit/v1` under `--json`, with
warnings on standard error beside the document.

The four record fields are additive, so a mixed fleet degrades to a finding
instead of a second tree: an older build keeps them through its rewrites and
routes by recorded edge as it does today, and where an older build manages a
parked lane, parking wins in the derivation and the audit flags the conflict.

#### The direct-report cap (both editions, #3015 agentctl-direct-report-cap)

Nothing else bounds how flat a team gets, so one manager's live direct
reports are capped. The `direct_report_cap` default is 8, and a span
warning prints at 6 or more effective direct reports after a change, so a
split can be arranged before the cap forces one. The setting is
`direct_report_cap` in `REGISTRY/settings.json`:

```json
{"direct_report_cap": 8}
```

Only a JSON integer from 0 to 1000000 is usable, and 0 turns the cap off.
A missing file, a missing key, or `null` is the default without comment.
An unreadable, oversized (over 64 KiB), non-JSON, or non-object file, or an
unusable value — a boolean, `8.0`, a string, a negative or too-large
integer — warns and uses the default. Both editions judge the file itself
the same way: nesting past 127 containers, a lone surrogate escape, or a
number outside the finite `f64` range anywhere in it, an unknown key
included, is unusable in either, so one registry never reads as two caps.
The warning at 6 is fixed: it prints
whatever enabled cap is set, a larger cap included. With the cap off, no
span, wider-tree, or snapshot warning prints for a plain `start`,
`manage`, or `adopt`, though a Rust role warning still can — who owns a
helper just created, say, or an adopt edge nobody authorized
— since those are about authority rather than about a span nobody is
capping. `delegate` and `start --takes-reports` still name an unreadable
record or an unresolved designation, because they judge a move in a tree
read without it.

Counting is a fact about the lane, read from the role-effective tree above
rather than from raw edges. A live lane counts against its role-effective
parent when it carries a resolved in-registry edge, unclassified ones
included, a deliberate-unowned marker, or an expired park (#3103
direct-report-unowned). It doesn't count while parked and unexpired, and it
doesn't count when it's free-floating in the older sense. An edge resolves only in this registry, by
the manager's current or former token, and never to the agent itself. The
marker is what separates the two unowned shapes: a deliberately unowned
lane counts at the root, while a free-floating one — no edge and no
marker, a stale token or other edge no record here answers to, another
registry's edge — counts for nobody, so a shared registry never charges
one coordinator for another team's lanes. Both hang under the coordinator
in the tree either way, which is why the ordering count above and the cap
count here aren't the same number. The member an authorized cycle is cut
at still counts at the root (the first member in name order; an agent
that merely leads into a cycle keeps its parent), and
the agent a start or adopt itself adds counts once for its own check. The
coordinator never counts under itself, and a real
sub-coordinator's reports do not count at the root, where a nominal one's
roll up and relieve nobody. A finished, stopped, or departing manager holds
nothing, since its reports were rehomed and the derivation would roll them up
either way.
Stopped, stopping, and launch-failed records count nowhere. An unreadable
record counts for nobody and is named in a warning rather than guessed. A
designation file that exists but does not resolve to a readable record is
named in a warning and designates nobody for the cap. A Rust tree change
is judged on the whole simulated graph, because moving one lane can move
a cycle cut and other lanes with it; a Python create adds no edge, so
there's nothing about its own lane to simulate beyond the root's span.

A Rust create records an explicit `--managed-by`, else the
ancestry-proved caller when edges are recorded, else nothing, and the
role-effective tree then says whose span the new lane spends. `--no-edges`
and `"record_edges": false` stamp the deliberate-unowned marker, so the
lane counts at the root for its own check and in every later one. An
unproved caller is the looser case: the new agent still counts once at
the root for that check, and then it stays free-floating, because nobody
chose to un-own it. A caller who declined, was revoked, or is parked
gets a warning instead of authority: the creation edges are recorded,
they authorize nothing, and the helper counts against whoever the walk
reaches. An explicit manager whose token no longer resolves refuses the
start rather than counting it at the root. With no proved or explicit
manager and no root there is nobody to cap. The Python edition records
no edge, and it never consults caller ancestry to place a lane, so its
start always counts at the designated coordinator, with no root nobody
to cap. It stamps the deliberate-unowned marker under the cap lock,
though, with the caller as proof when ancestry proves one, so the lane
keeps counting in every later check and concurrent starts at the
boundary count each other. Its adopt still leaves a free-floating shape,
because adopt recovers a live pane and this edition offers no
`adopt --no-edges` to choose. The known cost is stated in the refusal: a
Python start can refuse where a Rust start under a sub-coordinator would
allow, until a manager is recorded with the Rust
`agentctl manage NAME --by MANAGER`.

A plain `start` is strict: the effective manager must stay at or below the
cap after the create, in every mode that creates a record (interactive,
headless, and, in the Rust edition, cloud). An unlocked preflight runs
before slot and settings effects where feasible, and the authoritative
check runs again under the cap lock; an over-cap start refuses with exit 1
before any pane, record, slot claim, or brief. An already-registered name
is no create, so that error stands instead. There is no per-start bypass
flag. The refusal names the manager, its reports, the count now and the
count the start would make, the cap, and the settings file. Both editions
name parking and retiring finished reports first, since a span full of
finished work doesn't need a sub-coordinator, and a span far past the cap
says several moves or parks will be needed. Either edition then prints
that split (#3129 direct-report-cap-guidance), because a `delegate`
command alone assumed a sub-coordinator already existed and a full
coordinator often has not got one, while a plain start of one refuses too.
The first command creates that sub-coordinator in one start —
`agentctl --registry REGISTRY start SUB --cwd DIR --profile PROFILE
--managed-by MANAGER --file BRIEF_FILE --takes-reports A,B,…` — and the
second delegates the same subset to an existing live sub-coordinator with
room. The registry, manager, and report names are filled in; `SUB`, `DIR`,
an existing `PROFILE`, and a nonempty `BRIEF_FILE` are the operator's to
choose, since agentctl invents no profile. Naming the manager explicitly
makes the start work from any caller and past a profile that records no
edges. A `--takes-reports` start adds the sub-coordinator to the manager it
relieves, so the subset is sized to leave both managers inside the cap and,
where one start can, room for what was refused: twelve reports at a cap of
8 names six, not two. The names are a counted subset that fits, so one
area's reports can be swapped in at the same count. Where no single start
can fit both managers — the manager and a sub-coordinator together exceed
two caps, or the cap cannot hold the two reports a split start requires —
the refusal says so and names what an existing sub-coordinator could take
first, rather than printing a start the cap would refuse again. A `stop`
command with a report filled in and the setting to change deliberately
follow. It claims no lane is finished or idle, because a record alone does
not prove that.

The warning at 6 carries the fitted split in both editions, parking
first in both, and on every path that warns — a
start or an adopt in either, plus a `manage`, `delegate`, or `org move`
and a root just designated with `--as-coordinator` in the Rust edition —
so the split can be arranged before the cap forces one. An `org move`
warning about a span already over the cap carries it too, as the adopt
and replacement warnings do. The split names counted reports only,
because a lane that counted for its own check and left neither an edge
nor a marker isn't in the counted set the subset draws from. A root just
designated by any `coordinator set` carries the same warnings too, and so
does a repair.

The counted span still leaves load no refusal will name, so a success
warns when the tree is materially wider than it (#3129): at least three
live tree children hang under the manager without counting, named whole
beside both counts. In this tree only the root collects those children,
since every lane under a real manager reached it through a resolved
edge. They aren't one kind of lane, either. Free-floating lanes — a lane
that was already standing, an unproved Rust caller's lane, a Python
adopt, a stale token, another registry's edge — sit there beside
unexpired parks, which spend no span
on purpose until their review passes. The warning is judged on the tree
the change leaves — a delegate that moves the free-floating lanes away
doesn't warn about the tree it started from — and it never refuses,
because none of those lanes is load the cap may charge yet. Where some of
them name this coordinator and this registry with a stale token, the
warning names that stranded set with its `coordinator repair-reports`
audit and `--apply` commands.

Counted isn't movable, and the split guidance knows it in both editions, for
the spans each edition can reach. Python's cap judges the root alone, because
its starts and adopts record no manager, so its guidance is that root span
judged by the same rules — a parked or departing root gets no `--managed-by`
start, since an explicit destination has to hold reports at all — rather than
a second implementation of every span Rust can move. A creation-only manager
full of helpers, a delegate's fallback pool, and a sub-coordinator's own span
are shapes only Rust commands produce, and only Rust guidance answers for them.
Where the editions do meet, the arithmetic reads every counted report, while
the subset it names comes
only from lanes `delegate` or `--takes-reports` would accept; an overdue park
gets the re-park that relieves it, a departing or journalled lane is named as
one that can't move yet, and a span with nothing movable prints no delegate
or split start at all rather than a command that would refuse. The parking
command also keys on who's calling, since only the coordinator or the owner
parks: another lane is told to ask. Grant guidance keys on the caller the same way wherever Rust prints it —
the audit, a cap split, a refused destination, an adopt warning, and an org
move included. Python's split prints no grant at all, because its only
manager is the root and a root that isn't real can't take one. A caller who may grant that target, or an
unregistered operator process, reads `grant the role with …` in its own
voice. Anybody else reads `have the coordinator, the owner, or a granted
manager above "NAME" grant the role with …` instead, with the command present
either way, since the reader may be the one carrying it to whoever can run
it. An ambiguous or stale caller gets the attributed form, because guidance
shouldn't hand out authority on a guess. A refusal doesn't
carry the wider-tree warning, because that change didn't happen, and with
the cap turned off that warning doesn't print at all. An `org move` plan
carries the same warning for every manager it touches, judged on the tree the move leaves and with the coordinator that
tree designates, so a dry run shows it before anything is written. A refused
`start --takes-reports` keeps the caller's own names and corrects the
subset to the nearest count that fits, spelled as `--takes-reports …` on
the same start command, so the launch choices already made are not
restated. Success warnings print on standard error and as
`direct_report_warnings` in the JSON when there are any.

`adopt` warns instead of refusing, because it is often recovery of a live
pane: at 6 or more reports, and also when it leaves the manager over a
smaller cap. `restore`, `revive`, `rename`, `stop`, `promote`, and
`attach-self` are not cap-checked. A `manage` move to a manager (caller
or `--by`) and a `delegate` refuse with exit 1 only when the destination
would both exceed the cap and increase. `--clear` takes that same check
against the root, because the marker it stamps on a resolved edge is
exactly what makes the lane count there: clearing a lane off a
sub-coordinator into a root the clear would increase past the cap
refuses, and parking the lane is the exit the refusal names. A clear
that increases nothing still passes — the lane already counted at the
root through the roll-up, it's stopped, there's no edge or the edge was
foreign, stale, or malformed and stamps nothing, or no designation
resolves to land on. A
retry and any other no-increase move are allowed even while the
destination is over the cap; `manage --pin` and `--unpin` are exempt.

**Serialisation, and the race that remains.** The cap check and the change
it judges run under `REGISTRY/.direct_reports.lock`, the leaf lock above,
in both editions. A start holds it from the authoritative check through its
first record save, then drops it before launch and brief, so the new
record is visible to the next participant, so two starts at the boundary
can't both pass on the same tree when the first one left something the
cap counts: a recorded edge, or the marker a deliberate `--no-edges`, a
`record_edges: false`, or any Python start stamps. A free-floating record
counts for nobody, which is where the race survives. A Rust start whose
caller couldn't be proved leaves that shape, so several of them at the
boundary can each count themselves once against the same root and all
pass. The wider-tree warning is the only signal that load gets. `manage` holds it through its
save. `delegate` takes the chat-binding lock a rename holds and
re-canonicalises its target and lanes under it, then their lifecycle locks
in name order, then the cap lock, revalidates in full, writes the edges, and
drops every lock before it sends the brief. A dry run takes no lock and
prunes no expired alias. A coordinator replacement and a repair apply take
the chat-binding lock before the designation lock, then that same sorted
lifecycle and cap order — the one global order, so a tree move cannot
deadlock against a set — holding the cap through the edge writes and, for a
replacement, the designation write itself, so no start can record a lane under the old
coordinator in between; a repair audit takes no lock at all. A real
`org move` takes binding and designation in that same order, then every
record's lifecycle lock, identity, and the cap, and it holds the set through
its pins, the designation and its side effects, and the read-back, so a set
and an org move that meet simply take turns and the later one re-plans, or
reads the designation, on the tree the earlier one left. Its dry run and the
speaker list take no lock. That serialises cap participants only: `stop`,
`rename` outside a delegate, rewire, or org window, clearing a designation,
`adopt`, and `restore` can still change the tree outside the lock, and adopt,
restore, a replacement, a repair, and an org move's pins or root may exceed
the cap by design. The sentence above is about starts, not those paths: `adopt` does not
hold the cap lock through its save, so an adoption during a replacement can
still record an edge to the old coordinator, and because that edge resolves,
a later repair does not call the lane stranded. Record its manager again with
`manage` where that happens. The bound is narrower than it sounds: the
next participant reads the records the earlier commands left, and counts
the ones counting recognizes, so a free-floating lane is visible in that
tree and still spends no span.

#### Delegate a subset, or create the exit while full (Rust edition)

```sh
agentctl delegate --to lieutenant lane-a lane-b --brief-file brief.md --dry-run
agentctl delegate --to lieutenant lane-a lane-b --brief-file brief.md
agentctl start lieutenant --cwd /work/project --profile coordinator \
  --file brief.md --takes-reports lane-a,lane-b,lane-c
```

`delegate --to SUB NAME... --brief-file PATH [--dry-run]` moves a subset
under an existing agent in one command. `SUB` is a live, sendable agent of
this registry in any mode — interactive with a confirmed pane, headless and
running, or cloud with a recorded session — and not paused; creating one
stays `start`. The brief file is required, UTF-8, and nonempty, and at
least one name is given. Every name is validated before any write, by name
or kept alias: a readable record, no duplicate, neither the root nor the
target, no cycle, not parked or departing, and the target not increasing
past the cap. Reports not
already under the target by a resolved edge must share one effective
parent, so a free-floating lane can be delegated from the root without
recording an edge by hand, and a lane with no effective parent refuses.
Stopped lanes may move; they count nowhere, but their edge and roster row
still move. One bad name refuses the whole command with exit 1 and moves
nothing. Edges are written in name order with proof `assigned`, and
`created_by` never changes. A write failure part way exits 75, reports
exactly who moved and who did not, sends no brief, and prints the command
to repeat; a send failure exits 75 and names who moved and the message id.
Repeating the command accepts lanes already under the target.

One sender-stamped message is queued to the target only, through its mode's
durable queue: the caller's brief, then a generated roster (name, purpose
when recorded, lifecycle, and slot or directory), then what the
sub-coordinator owns — its reports' digests and questions, retirement, and
a summary to its manager instead of lane traffic. Moved lanes get no
prompt; their next watcher notice and `agentctl send --to-manager` resolve
the new edge. The message id derives from the target, the sorted report
names, and the raw brief only, and a headless or cloud copy the receipt
already shows is never sent again, so a retry briefs nobody twice and an
intentional later repeat of the same brief is the same message. A failed or
cancelled headless copy is an error, not a success: change the brief file to
send a new roster. The cloud residual is an attempt whose outcome was
unknown and that the session history does not show, because agentcloud
deduplicates its idempotency key only for the same sender and verb:
repeating that attempt from the same sender is deduplicated, from another
sender it may journal a second brief. `--dry-run` prints the validated move
and writes and sends nothing, lock files included. Output is one JSON
document either way:
`dry_run`, `to`, `source`, `reports`, `moving`, `moved`, `already`,
`counts` (`source` and `target`, each `name`, `before`, and `after`;
`source` is null when every lane was already under the target),
`direct_report_cap` (0 when off), `roster` rows (`name`, `purpose`,
`lifecycle`, `slot`, `directory`), `message_id`, `message` (null on a dry
run), and `warnings`, which also print on standard error.

`start SUB --takes-reports A,B,C` is the exit for a coordinator already
full or over the cap, who could not plain-start the agent that fixes the
shape. It requires at least two counted live effective direct reports of
the new agent's effective manager — stopped lanes do not qualify here, and
one lane cannot become a bypass that adds a layer — and it is judged
strictly on the tree after the move: both managers at or below the cap. A
coordinator with 9 counted reports at a cap of 8 can start a
sub-coordinator taking two: the check counts the new agent once, so
9 - 2 + 1 = 8 passes. The counts afterwards depend on what the start
recorded, since a recorded edge and a deliberate-unowned marker both keep
the sub-coordinator in the root's span at 8, while an unproved caller
leaves it free-floating and the delegation counts read 7 at the root and
2 under the sub-coordinator. The subset is validated before launch, in the
preflight and again under the cap lock. `--file PATH` is required and must
be nonempty; `--brief` or no brief refuses, because the file's content
identifies the roster message and its path is named in the finishing
`delegate` command if the move fails. A launch failure moves nothing; a
live agent retained beside a start error is named with that finishing
command. After a successful start the subset is revalidated (source and
lane generations included), moved, and sent the roster message, whose
opening says the start brief was already delivered or queued and does not
repeat it. The start JSON carries the delegate document as `delegation`. A
move or send failure after launch exits 75 and names the started agent, who
is under it now, and the `delegate` command that finishes the job.

Pacing is guidance, not code. Start nothing new at the cap or while three
or more finished direct reports are unretired and unparked; a notice digest is a work
list, acted on, retired, or delegated line by line first. Arrange the split
at 6 reports and add or promote a sibling sub-coordinator by area at 8,
with its own digest and tick config, so the top reads summaries rather than
lane traffic. Widen a lane before adding one where the context matches,
and the warning and refusal print that path beside the split. For a Muse
or Codex lane, `agentctl set-effort LANE ultra` turns an existing
subagent into the wide lane for a bundle of related work; `ultra` is for
real parallel work, not a default, and the change is recorded rather than
forced mid-turn, so a TUI lane takes it at a safe point or on restart and
a headless lane at its next wrapper launch. Then one
`agentctl send LANE --file LANE_BRIEF_FILE` bundles the related issues and
tells the lane to use its own internal subagents or dynamic workflows,
integrate their results itself, and report one summary, so the coordinator
still reads one lane. Claude Code has no agentctl `ultra` level and no
agentctl ultracode switch yet (#2924, open), so no such command is printed
for it: `max` is the highest level `set-effort` can record there, while a
Claude lane already running ultracode can still take the same bundled
brief. A wide lane's internal subagents are not registry records and the
cap does not count them, which is the point — the span does not grow — but
the work still costs what it costs, and the brief still names every write
destination, with separate worktrees for writers that run in parallel and
a shared checkout only for read-only fan-out. Queue same-workstream
follow-ups to the warm lane, give one reviewer a stack where independence
allows, and batch validation. Fresh context stays the rule for unrelated
work and an independent review, and a long-term lane is not diverted to
interrupt work.

#### Move the tree, and name a team speaker (Rust edition, #3135)

```sh
agentctl org move --root liaison --dry-run
agentctl org move --root liaison
agentctl org move lane-a --under lieutenant --dry-run
agentctl org speaker grant lieutenant
agentctl org speaker list
agentctl org speaker revoke lieutenant
```

The tree forces the designated coordinator to no parent, and it hangs
every other parentless agent under that root for display. Hanging there
isn't reporting there, though. An agent can look like the coordinator's
report while recording no manager at all, or a stale token, a malformed
edge, itself, a manager in another registry, or one end of a cycle, and
the planner doesn't claim any of those lanes for anybody. `org move` is
not `coordinator set` either: a set is a replacement, so it first rewires
the reports the old generation's tokens prove to the new coordinator,
while a root move leaves the previous coordinator holding the span its
authorized edges prove. The shared designation write does neither,
because either command reaching it has already put the edges where its
own plan wants them.

`org move --root NAME` inserts NAME above the current coordinator and
writes the new root, the previous coordinator, and the designation, and
nobody else. The plan takes its desired parents from the simulated state
with the previous coordinator's preservation grant already in it, because
the designation already proved that span. A coordinator who holds a
current grant keeps it, while one who declined or lost the role, or can't
hold reports now, gets no grant and its reports roll up to the new root,
with a warning saying so. Parked and deliberate-unowned lanes follow the
designation. Free, stale, malformed, self, foreign, and cycle-cut lanes
display under whichever root stands, records untouched, because a lane
that only looked like the old team was never a report anybody proved. A
manager in another registry is a real manager elsewhere, so no plan pins
over it; moving that agent itself is the explicit way to change it.

`org move NAME --under PARENT` is the other shape. It moves one agent and
its subtree, and it keeps every other effective parent it was not asked
to change, pinning a roll-up the move would otherwise carry with it and
naming each pin with its reason. A pin never touches a parked lane or an
authorized edge the tree already uses, and it never lands as an assigned
edge on a parent who holds the lane only by creation. A move no honest
pin can preserve therefore refuses rather than destroying an edge in use,
and a creation-only destination names the grant to make first. Run
`--dry-run` before either form: text is the default, with a summary, the
Before and After trees, every write with its reason, warnings, and the
read-back line, while `--json` prints one `agentctl-org-move/v1` document
with the same facts and both parent maps. A dry run takes no locks and
writes nothing at all, including no alias prune, layout migration, host
index, team declaration, or tab.

A real run re-canonicalises and re-plans in full under its locks, so the
dry run is advice rather than a promise about a tree that moved since.
Those locks cover every record, so a busy send or revive can make the
real run wait; the dry run never does. It writes a preservation grant
first where one is owed, then any pins and the edges you asked for, and
the designation last, with the team-declaration fixes and host index
`coordinator set` makes. A preservation grant's charter queues after the
locks drop, with any queue error reported in the document rather than
undoing the role. The command reads the complete registry back before
letting the locks go, and a mismatch is exit 75 rather than a quiet
success. A partial write failure is also exit 75: the error names who
moved, who did not, and the command to repeat, and the repeat accepts
edges that are already right.

Ambiguous cases refuse by name with exit 1 and change nothing. That
covers an unreadable record, any pending rename, revive, or restart journal
(the snapshot reads the whole registry, so a journal on a lane the plan
wouldn't write still refuses it), an
unresolved designation, two records answering to a token an edge or the
designation names, a name that is both a live alias and a live record, a
new root that's stopped, parked, finished, departing, or launch-failed, a
parked or departing subject, a plan whose pin or root edge would have to
rewrite a departing lane, a self-move, a descendant cycle, moving the
designated root with `--under` instead of `--root`, and an `--under`
parent who isn't the coordinator or a granted manager who can hold
reports. An effective match isn't enough to stop planning, because the
tree can hide a raw cycle through the coordinator's ignored manager while
every parent already looks right. The planner therefore pins that cycle's
wrong edge too (`coordinator-edge` or `raw-cycle`), whether the move
created it, reshaped it, attached a lane under it, or merely repeated
the current root over it; a disconnected cycle stays untouched. That
matters beyond tidiness, since `manage`, `delegate`, and
`--takes-reports` walk the raw chain and would refuse the split the
warnings print. The read-back compares recorded managers as well as
effective parents, and it rejects a raw cycle through any chain the
move asked for or wrote.

The cap treats the two forms differently, on purpose. `--under` follows
`manage`, so a destination the asked move would increase past
`direct_report_cap` refuses before any write, while a pin doesn't count
as the increase the operator asked for. `--root` only warns, because
refusing it would strand the team on a coordinator it can't replace.
Free and stranded lanes follow the root in display and still count for
nobody, since no pin made them explicit. The warnings are the cap's own
ones: the warning at 6 and an over-cap span each print the fitted
sub-coordinator split, and a manager whose live tree children are at
least three wider than its counted span is named with the uncounted
lanes, plus the repair commands where some are stranded on the
coordinator the move leaves designated.

Restore gets warnings, not edits. The dry run and the result name a
`restore.json` that names a different coordinator, excludes the new
root, or holds an agents list that would now leave the old coordinator
out. Chat bridges and watcher units do not follow an org move either,
and the result says so. Handover is not this command, because handover
stops the old coordinator.

A team speaker is a named lieutenant the root has explicitly allowed
to speak for the team through `agent-teams`, with the speaker's own
name on the mail. `org speaker grant NAME` and `revoke NAME` need the
proved designated coordinator or the owner console, and a proved lane
cannot borrow the owner's terminal. The speaker needs a live effective
direct report when the grant is made, because a speaker with no team
is not a lieutenant; eligibility is judged then only, so the grant
does not flicker as reports move. The grant lives on the speaker's
record and names the root generation that made it, so a revive keeps
it, while a new root or the speaker becoming coordinator makes it not
current. If that same root generation later becomes coordinator again,
the grant becomes current again with it, without anyone re-granting it;
revoke it first when that isn't wanted. `org speaker list` prints
`agentctl-team-speakers/v1` with no raw token, and `tree` shows a
current speaker in text and JSON and a stale grant as stale with its
reason. Revocation stops new sends and speaker delivery of new
arrivals. It does not recall mail already in an outbox, because the
pump re-proves nobody.

The grant gate isn't a security boundary against same-user processes.
`org move` and `coordinator set` take no caller proof at all, so a
local process that can run agentctl can designate itself and then
grant; the gate guards against accidents and confused lanes, inside
the same-user trust model the rest of the registry already lives under.

Until a team has this build deployed, the supported interim route is a
local handoff. The lieutenant sends the exact text to the root with
`agentctl send`, the root sends it through `agent-teams`, and the root
forwards replies and receipts back. A registered service is not a
workaround for an agent, and nobody should rename the lieutenant or
edit declarations to get around the gate.

**Messaging by relationship (Rust edition only, #1904).** `agentctl send
--to-manager [--file F | TEXT]` delivers to the nearest reachable manager in
the role-effective tree without naming it, since a lane whose manager stopped
or finished should reach somebody reachable rather than a recorded name; the
caller is proved by process ancestry exactly as `agentctl manage` proves its
caller, an unproved caller is refused, and the header says when the answer
isn't the proved direct parent, whether the walk skipped an unreachable
manager or nobody proved a parent at all. With nobody real above it the
prompt goes to the designated coordinator as the sink; with neither, the
send is refused.
`agentctl send --to-children [--file F | TEXT]` delivers one durable copy to
each live agent (running or starting) somebody proved the caller manages,
through the same per-target delivery path as a named send. Fallback lanes
the tree only hung under the coordinator take no broadcast, and neither do
parked lanes, since parking already decided that finished work may sit
until its review. The command
prints a summary naming who got it; with no live children it refuses, and an
explicit `--message-id` is suffixed per child (`ID-CHILD`). With either flag
the positional is the prompt text, not a recipient; naming a recipient beside
a flag is refused. A named send to an ancestor that is not the sender's
direct manager, or a descendant that is not a direct child, is marked in the
delivered header `skip-level: SENDER -> TARGET via CHAIN` (the role-effective
chain between them, since a header naming a nominal manager as the
intermediate would be the original lie in a smaller font); direct manager/child sends and peer or unrelated sends
stay plain. The mark is computed at send time and no record field is added,
so pinned older builds keep reading the records and ignore the header field.
`agentctl list` and `agentctl status` rows in both editions carry the
recorded `managed_by` edge beside `children_count`, and the two answer
different questions. The count is direct children in the role-effective
tree over readable records in every lifecycle, so a nominal manager
shows 0 however many edges name it, a stopped child still counts, and a
corrupt record counts for nobody. At the root it also includes everything
the fallback hung there, parked and free-floating lanes included, which
means it isn't the coordinator's cap span and it isn't the live set
`--to-children` delivers to. Read it as where lanes nest; the cap
section says which of them spend a span.

**Handing the coordinator role over.** When the old coordinator should
stay and keep its team, use `agentctl org move --root NEW --dry-run`
first and then the real move above; the steps below are for retiring
it. Inter-team delivery (`agent-teams`)
follows the designation, but only through declarations that name the
registry; one pinned to the old coordinator's name keeps delivering into its
unread queue. So: designate the successor first (`agentctl coordinator set
NEW` — it fixes declarations pinned to the old name; a pinned coordinator
process that was the old coordinator's harness (or, in a declaration naming
the registry, is gone) becomes the registry designation, or, in a
declaration naming no registry (`agent-teams init --coordinator-self`),
NEW's harness, so NEW may send for the team; any other pin is reported under
`team_declarations`), get `agent-teams check` green, drain the old
coordinator's queue, then retire it with `agentctl stop OLD --handover-to
NEW` (the whole stop is judged first, with every option it takes — a wrong
`--expected-token` or record digest, a blocked wrapper, a live orphan
harness, a runtime that isn't dead, an archive already standing — on the
dead-record paths too, so a stop that can't run leaves the designation
where it was, and the generation that was judged is pinned into the stop
that follows. What races the stop either way stays with it, a live pane's
identity and queued input among them; once the stop can run, the
designation moves and stays on NEW even if the stop then fails: a failed
stop may already have closed OLD's pane, and NEW is live either way).
Stopping the live designated coordinator without `--handover-to` is refused;
an explicit `--force-coordinator` overrides with a warning, and a coordinator
whose harness is gone, or the dead-record retirement and recovery paths
(`--retire-dead-*` and the adoption-recovery flag), go ahead with the same
warning. Sends to a
target left missing or archived this way answer `undeliverable` and stay in
the sender's outbox as `deferred`. `watch-agents` reports the same
declaration red flags (`team_declarations` in each pass report, with a
`severity`; only errors make the pass not OK), tells the coordinator
designated at that moment once per changed flag set and once per message the
receiving host refused as undeliverable (`team_notices`), and starts
`agent-teams pump --deferred` without waiting for it at most every 10
minutes while this host's agent-teams outbox holds deferred messages
(`team_pump`; the binary is `$AGENT_TEAMS_BIN` or `agent-teams` on `PATH`;
it is killed after 5 minutes, and agent-teams runs one pump at a time).

### Watch agents for finishes, prompts, stalls, and silence (Rust edition)

`agentctl adv ops watch` keeps the coordinator's environment alive. `agentctl
adv ops watch-agents` keeps an eye on the agents themselves, so a child that finished
is handed back in its manager's next digest, and one that sits at a harness
approval prompt for hours is found in minutes:

```sh
agentctl adv ops watch-agents --coordinator coordinator --once --check-only
agentctl adv ops watch-agents --coordinator coordinator
```

`--coordinator` defaults to the registry's designated coordinator, else the
agent named `coordinator`. Every `--interval` seconds (default 60) it lists the
registry and reads each running or starting agent except the coordinator —
lieutenants are watched like any agent. The coordinator's own screen is read
for one check only: a question or permission prompt it is parked on pages
the `--notice-fallback` (else the owner alarm) within a pass, never the
coordinator's own queue, repeating at most once per `--min-notice-interval`;
the pass report carries it under `coordinator_blocked`. Paused, mid-move, and
agentcloud agents are skipped, and a `launch_failed` record, which `start`
already reported, is left alone; a record that cannot be read is watched as
unreachable rather than skipped. One watcher runs per `--state-dir`; a second
is refused while the first holds its lock. It reports an agent to the
coordinator when a condition holds past its threshold:

| condition | threshold | meaning |
|---|---|---|
| `child-done` | `--child-done-seconds` (default 0: the pass that sees it) | idle or done, work was delivered and drained, and the agent's last reply has a verdict; timed from the last screen change |
| `approval-prompt` | `--approval-minutes` (default 0: the pass or quick check that sees it) | a harness approval, permission, or trust prompt at the bottom of the screen |
| `idle-no-verdict` | `--idle-minutes` (default 5) | idle or done, timed from the last screen change, work was delivered and drained, and the last reply has no verdict |
| `stalled` | `--stall-minutes` (default 30) | marked working, or idle or done while the screen shows work running (a running turn or background work), timed from the last screen change |
| `dead` | `--dead-minutes` (default 5) | the record says running but the harness cannot be reached |
| `turn-queued` | `--turn-minutes` (default 120) | inside one turn that long with input queued behind it (in the harness's queue or agentctl's) |
| `no-progress` | the hours declared with `agentctl progress` | working while the declared progress metric stands still |
| `tool-blocked` | `--stall-minutes` | a gate step, or every tool command with the screen still, has used no CPU and moved no bytes; the notice names what it waits on |
| `stream-silent` | `--stall-minutes` | working, no tool running, and neither the transcript nor the token counter has moved |
| `over-expected` | the step's recorded p95 | a gate step running past the p95 of its history in `--step-history` |
| `looping` | `--loop-minutes` (default 10) | the same command `--loop-repeats` times in a row, the same error in that many attempts, or a retry banner |
| `background-wait` | `--idle-minutes` if gone, `--stall-minutes` if idle | idle while the screen counts background shells that no longer run, or that use no CPU and move no bytes |

**Permission prompts are refused, never approved** (#2421
agentctl-asks-never-block; Rust edition). An agent waiting at a permission or
approval prompt is stuck until a person acts, so the watcher answers the prompts
it can recognise exactly: Claude Code's hook confirmations, built-in safety
checks and permission-rule confirmations (`Do you want to proceed?`, Yes/No), and
Muse's command approval form. Once the same prompt has shown for the agent's
`permission_deny_after_s` (default 60; set it on the profile or at the top of
`.agentctl/profiles.json`), the full pass or the quick check after it moves the
cursor onto the prompt's one refusing option (`No`, `Abort the entire command`),
re-reading the pane before every key, and only while the row under the cursor
reads as that refusal presses Esc, which is itself the refusal on these dialogs
(if the dialog closed in that instant, Esc interrupts a running turn instead);
then it checks that the prompt left. A pane scrolled back gets no key. The agent
is then queued a note saying what was refused, that nothing ran, and to carry on
another way or end with the registry's configured blocked word; its manager (else the coordinator) gets one
`FYI` line; nobody is asked anything, and the owner alarm for hook
confirmations and the coordinator's blocked page wait while a refusal is
pending. A prompt this refusal does not accept (a folder trust dialog, which
only a caller may answer through `agentctl adv delivery answer` since #3088, a question, a
Muse peer dialog, a Codex screen, an unknown harness) is never answered by the watcher: the `approval-prompt`
notice reports it as before. Two failed refusals of the same prompt hand it back
to that notice. `permission_prompts: "report"` on a profile or at the top level
keeps the old report-only behaviour, as does a policy that cannot be read, a
record naming a profile that profiles.json no longer has, and an adopted foreign
pane, which agentctl never types into: those prompts are paged at once. The pass report lists every prompt seen
under `permission_denials` with its action (`waiting`, `denied`, `failed`,
`gave-up`, `reported`, `due` under `--check-only`).

A verdict is a prose line of the agent's last reply that starts with a
configured marker once its indentation and any reply bullet are stripped.
The markers are `done_markers` in the registry's `settings.json`, else
`DONE:` and `BLOCKED:` — the same words the one-time orientation teaches,
re-read at the top of every pass, with the bounds and the whole-default
warning that section describes
(see "One orientation for a fresh conversation" above). A
`--done-marker` on the command line still replaces them for that watcher
only, with a stderr warning that orientations render the registry's
words, so a pinned unit can disagree with what its lanes were taught
until the words move into settings. The last reply runs from the first assistant block after the
last user turn on screen (Claude Code and Muse echo a turn as `❯ text`, Codex
as `› text`) to the bottom, so a reply that opens with its verdict is read
however long it is: Muse draws it as `◆ DONE: ...`, Claude Code as
`● DONE: ...`, Codex as `• DONE: ...`. A verdict from an earlier turn, above a
newer prompt, does not count, and neither does a prompt's own text. Nor does
tool output (the rows under Claude Code's `⎿` or Muse's `└`), so a brief or a
log the agent printed cannot finish its turn. The verdict is the first marker
line of the last block that has one, since a reply states its verdict first.
On a screen that draws none of those bullets, a marker must start one of the
bottom 30 lines. An idle agent whose bottom rows say a turn is running
(`esc to interrupt` as a `·`-separated or parenthesized segment, in Claude
Code's footer or Muse's `◇ ... (30s · esc to interrupt)` row) is held to the
`stalled` rule instead, since a verdict on screen is not that turn's last word
yet; background shells or sub-agents left running do not hold back a
`child-done`. With the default `--child-done-seconds 0` a finish is reported in
the pass that first sees it; a larger value waits for the screen to hold still
that long, which debounces a harness whose status says idle while it still
streams. That bottom-lines marker makes the episode and the notice, and it's
never proof enough to stamp a finish and rewrite a span, whoever drew the
screen: a stamp needs a verdict read through a reply row on a recognised
harness, a headless event log, or a due dead episode. An unknown TUI has no
transcript to vouch for it either, so only its death stamps it.

A finish is reported once per verdict and harness turn (#1226
watch-verdict-dedupe): a screen change that leaves the verdict and its turn
alone — a Herdr-wide redraw, or a resize that rewraps the verdict line onto
different rows — never reports it again, while a new verdict, or the same
verdict on a later turn, is reported in its own right.

A headless agent's viewer tab can be named on its record with
`agentctl set NAME --viewer-tab TAB_ID` (`--no-viewer-tab` clears it), and
`agentctl tail --follow` or `agentctl console` run inside Herdr records its
own tab that way (#1225 workspace-goal-reconciler, Phase 1). A console
defers silently when a viewer pass already holds the agent's viewer lock,
because that pass owns the decision. The `agentctl adv ops watch` tab hygiene
then ranks that tab with the agent — a designated coordinator's or bridge
target's viewer first, a lane's viewer as that lane — instead of last as an
unmanaged tab. The name is a tab only: no pane id is read or changed, and a
record with no viewer tab behaves as before.

Turn tab gardening on with one command:

With the Rust edition you usually don't need that command, since the Python edition reports gardening state but never installs a runner. A start, an adopt, or a coordinator
designation ensures gardening when it succeeds: with the duty on, no pin
and no runner of any kind, agentctl installs and starts the tab-only timer
through the same dry-run safety gate, and the report names the unit under
`tab_hygiene_default`. A pin or an off duty stays respected, a healthy
runner needs nothing, and anything else — a keeper or foreground watch
present, a host without systemd, a census that isn't safe — leaves the
existing state alone and warns instead of failing the start, because an
automatic path must never disable a keeper or rewrite boot listings. That
covers a fresh registry at its first agent and an older one at its next
start. The agent watcher also escalates a standing `hygiene-daemon-dead`
problem to the coordinator once, with the fix `tabs check` would print, so
a runner that stops later doesn't wait for somebody to notice the drift.
A failed or blocked attempt is remembered for an hour, so a runner that recovers on its own may still draw the cached warning until `tabs enable` clears it or the entry ages out. `AGENTCTL_TABS_DEFAULT_TIMER=0` turns the automatic timer off.

```sh
agentctl --registry ~/project/.agentctl adv ops tabs enable
```

Keeper by default, timer fallback, pin to opt out. Enable needs a
verified claim in the own workspace, so on a fresh registry register the
coordinator (or another agent) first and enable immediately after; with
no registered agent the own workspace cannot resolve and enable refuses
naming that. The keeper is the
`agentctl adv ops watch` daemon (unit `agent-watch.service`) with its `tab_hygiene`
duty on, installed by `install-units`; `tabs enable` prints the listing dry
run first, and that dry run names the order moves a pass takes in
`would_do`, ahead of the planner's actions, because a pass reconciles order
before the planner runs. It re-reads the shown order and the labels after its
census, the way the pass does, so `tab_order_unproven` names why no moves
could be proven when either read fails or no guarded socket stands, and
`would_do` then carries none rather than ranking tabs on labels nobody read.
Enable refuses changing nothing when the dry run is not safe to act on
(an unresolved own workspace, an incomplete records census, a proposed close
that fails the close-time re-check rules, an existing opt-out pin, or the
other runner already active), then installs and starts the keeper, records
it in `restore.json` units, and verifies a fresh watch health naming
`tab_hygiene` true before it reports success — a verification failure leaves
the units installed and exits nonzero. A registry that runs no watch uses
`tabs enable --timer`, which installs the per-registry timer pair and runs
one first pass; exactly one runner gardens a registry, so enabling one while
the other is active refuses. Re-running `tabs enable` on an enabled registry
prints the dry run and the current state and changes nothing. The opt-out is
`agentctl adv ops tabs disable --reason TEXT`: it writes `REGISTRY/tab-hygiene.pin`
(the trimmed contents are the reason; an empty reason is refused), sets the
duty off, and disables the timer when it is the runner, while the keeper
keeps its other duties and honours the pin. `agentctl adv ops tabs check` proves the
tab invariants read-only — runner alive, coordinator first, canonical order,
no stray bare shells or orphan tabs, no dead viewer — with one evidence row
per violation, held rows under a pin, unproven rows when cleanliness cannot
be proven, and exits 0, 1, or 2; `--json` prints schema
`agentctl-tabs-check/v1`. `agentctl status NAME` and `agentctl list` carry
the same state as a `tab_hygiene` object (state on, off, pinned-off, or
unknown; via watch, timer, foreground, or none) and print one stderr warning naming
`agentctl tabs enable` while the state is off. A host with no
`systemctl`, no foreground watch and no pin is the one exception, in
both editions (#3402): detection attempts no probe at all, and those
ordinary commands carry no object and print no warning, because
there's no runner anybody configured, only a tool that isn't there.
A pin, a foreground watch, or a `systemctl` that's there and failing
each keep their object, since each is a fact about the registry, and
`tabs check` still names the missing tool as its unproven reason
(`systemctl is not installed, so no systemd runner can be probed`),
without the absent program's path. A Rust start keeps the automatic
timer's warning on that host too, because a degraded timer is a
visible state; the Python edition installs no runner, so it has no
such warning to carry. `team verify` delegates its
`tab-hygiene` check to the same evaluator, a `watch.json` that stands
there unreadable or damaged included, which fails that row by name and
judges no live tab under defaults while the other checks still stand
(standalone verify names the file and loader reason, while the manifest
sharing the probe carries only the stable class `the watch configuration
cannot be read; no live tabs judged` with a static fix; an absent
`watch.json` defaults as it always has), and `services turnover --report`
names a registry with no runner and no pin behind with the enable fix,
without ever installing a keeper silently. Switching runners is safe at
boot too: enabling one runner while the other is stopped but still
systemd-enabled or listed in `restore.json` units disables the other and
removes its restore listing, so exactly one runner starts at boot.

Hosts without systemd (#3208 tab-gardening-foreground-runner): a
container image or minimal host with no user manager cannot run the
keeper or the timer, so run the watch itself under whatever supervisor
the host has (a container entrypoint, s6, runit, or a shell restart
loop), with the `tab_hygiene` duty on:

```sh
while :; do
  agentctl --registry ~/project/.agentctl adv ops watch --interval 60
  sleep 5
done
```

After each pass that long-running watch writes
`REGISTRY/tab-hygiene-foreground.json` (schema
`agentctl-tab-hygiene-foreground/v1`): its pid, that pid's `/proc` start
ticks, the boot id, the last pass time, and the interval. When neither
the keeper nor the timer gardens the registry, including when
`systemctl` cannot run at all, `tabs check`, `status`, and `list` read
that record: a process still alive with the recorded start ticks, in
this boot, whose last pass is within max(900 seconds, three intervals),
is gardening `on` via `foreground`, and `tabs check` ends
`(own workspace w1, runner foreground)`. A dead or recycled pid, another
boot, or a stale pass is `off` via `foreground`, the
`hygiene-daemon-dead` violation, with the fix to restart the supervised
watch. `--once` and `--check-only` passes write no record, and a watch
running inside `agent-watch.service` writes none either: it is the
keeper. Exactly one runner still applies: a live foreground watch beside
an active keeper or timer is the both-runners problem, fixed by stopping
one. With no record and no `systemctl`, the check stays unproven and its
fix names this option, while `status` and `list` stay silent about
gardening until a pin or a foreground record gives them a fact about
the registry to report (#3402).

Who keeps each Herdr invariant (#2791
agentctl-headless-viewer-heal):

- **Tab order, label sync, and closing proven bare shells and orphan
  tabs:** the registry's tab-hygiene runner, the watch keeper or the
  timer pair, inside the own workspace and only on positive evidence.
  A pin makes it report-only.
- **Headless console viewers:** the watch's hygiene pass, beside the
  wrapper ensuring its own tab while it runs. Each watch pass proves
  every running headless agent's recorded viewer from a complete
  own-workspace census — a listed tab is not a
  live viewer, a proven non-idle pane is, a stale tail viewer is dead (a protected
  coordinator's is reported `stale-tail-protected` and kept, #2733),
  and a just-created or unprobed viewer is unproven — and recreates a
  proven-dead one in the recorded tab's own idle pane when that pane is
  ours and alone, else as a fresh console tab in the own workspace.
  Each affected agent gets a `headless_viewer` finding carrying its
  viewer row: `recreated` with the dead reason it healed, `dead` on a
  report-only pass, or `failed` with the reason, so the coordinator
  alert names a dead or failed viewer at most hourly per agent. An
  unproven viewer is could-not-check (`ok` null): never a failing
  finding and never alerted, although a `--once` pass still exits 1
  because not every check passed. `--check-only`, a `tab_hygiene` duty
  off, and a pin all report a dead viewer report-only and type nothing;
  check-only never alerts, while a duty-off or pinned dead viewer
  alerts through the ordinary hourly dedupe. `agentctl adv recovery restore` heals
  viewers at boot too, and `agentctl adv recovery repair NAME` recreates one running
  headless agent's proven-dead viewer at once, printing `live`,
  `recreated`, `no-viewer`, or `unproven` with the reason. A standalone
  timer pass gains no viewer duty: in a timer-only registry it leaves a
  dead viewer unhealed, and `tabs check` names it. No harness
  process is started or restarted by any of this; the console is a
  client of the running session.
- **Cloud `agentterm` viewers:** nobody yet. A cloud record's
  disconnected viewer pane is neither detected nor reopened, and
  `repair` refuses a cloud record by name; only the manual viewer
  command is printed today (#2793
  agentctl-restore-cloud-agentterm-viewers).

Watch, repair, restore, starts, and the wrapper hold the agent's
viewer lock from the final recheck through any typing, so two of them
cannot type a console twice once every wrapper runs a build that
takes it; a wrapper still running an older build does not. A recheck
that proves nothing is unproven, never failed. A `dead-viewer` row in
`tabs check` names those remedies: one keeper pass with
`agentctl adv ops watch --once` (first deleting a pin or enabling the
`tab_hygiene` duty when either makes that pass report-only), and, for
a recorded viewer, `agentctl adv recovery repair NAME` at once.

Tab hygiene acts only inside the registry's own workspace (#2807): the
`workspace` label of the project's `.agentctl/profiles.json`, resolved to
exactly one Herdr workspace that also holds a verified claim of one of the
registry's agents (a record's pane or viewer tab, verified by workspace or
terminal, never by a matching directory). A registry with no such policy,
a label that matches no workspace or two, a workspace with no verified
claim, or one that disagrees with the designated coordinator's workspace
gets a listing only, with the reason in `own_workspace_reason` (a
`launch_failed` record proven live is still promoted: that is a record
write, not a Herdr action). Nothing outside the own workspace is renamed,
moved or closed, and no pane there gets an idle-shell proof or a screen
read (listing reads such as tab and pane lists are metadata only); a duplicate
of one of the registry's agents there (its name as the tab label and a
related directory) is reported under `outside_findings`, and `agentctl
adv ops watch` sends the coordinator one notice the first time it sees each one.

A pass closes nothing while its census is incomplete: an unreadable record
or registered-name list, the probe budget running out, the workspace and
global pane listings disagreeing, the CLI and socket tab listings
disagreeing, a pane read failing, or a record's pane that Herdr neither
places in a tab nor positively reports gone. The listing names each reason
in `census_incomplete`. An orphan tab closes only on positive proof: one
of the registry's records names it as its seat and Herdr reports that
record's pane gone, no pane listing shows a pane in it, no record names it
as a viewer, and Herdr's own `tab get` reports zero panes and no agent
status. Right before each close, rename or orphan close, the pass decides
again from fresh reads that are not the census pane listing (the records,
`pane get`, the idle-shell proof, the screen, and Herdr's tab report, read
last) and skips any target whose evidence changed. Herdr has no
conditional close, so a pane created between that last read and the close
dies with it. A viewer tab is replaced (closed) only when Herdr's report
shows exactly one pane, no agent status, in the expected workspace, and no
other record names the tab or its pane. `restore`'s tidy of auto-restored
duplicate shells follows the same rules and the `tab_hygiene` duty, and
`restore`'s viewer recreation closes a replaced viewer only when both
`tab_hygiene` and `close_bare_shells` are on.

Tab hygiene also runs without a watch daemon (#1971
agentctl-tabs-scheduled-hygiene). `agentctl adv ops tabs` lists every managed tab
with its owner, foreground process, idle time and verdict; `--dry-run`
names what a pass would do and takes no action. A dry run judges every
grace as elapsed, so a grace-driven close is a preview, never an apply
verdict: its row reads `preview: would close pane <id> after grace`
(a pane row) or `preview: would close after grace` (an orphan tab),
states `grace_assumed` (with `grace_remaining_seconds` when a recorded
clock makes it known), and the close appears in `preview_after_grace`,
not in `would_do`. `--apply` runs one
pass now: canonical order (the lead, then coordinators by transitive
report count, then thread-pinned workers, then other workers, unmanaged
last), label
sync, and bare-shell closes — a close only for an unclaimed pane the
kernel proves is an idle shell with an empty composer, past
`bare_shell_grace_seconds` in the clocks recorded in
`REGISTRY/tab-hygiene.json` (schema `agentctl-tab-hygiene/v1`; a watch
daemon keeps the same clocks in its own health file). A claimed pane is
never closed. `tabs` list, `--apply`, `check`, and `enable` all
follow the registry coordinator designation like `restore` does: when
`restore.json` names no coordinator the designated one is used, and
when they disagree — or `exclude` lists the designated name, or the
designation cannot be read — `restore.json`'s coordinator stands and
every form reports `designation_problem`; on `check` that field is no
violation by itself, so the exit still rests on the drift its rows
prove. The listing's `pane_missing` rows name each Herdr-backend
record whose recorded pane Herdr itself proves gone (a transient
lookup failure proves nothing), with the retire command shape that
fits the record: `--retire-dead-native` for an owned native record,
`--retire-dead-adoption` for an adopted one carrying a valid harness
anchor from the current pinning rule, and no command when neither
form fits — placeholders only, never the record's token or digest.
A coordinator candidate's row (the designated one, and
`restore.json`'s when they disagree) is marked
`designated_coordinator` and names no command: revive it with
`restore`, do not retire it. Rows plan no action; retiring stays with
the named stop form, which re-proves the record dead.
Those coordinators are protected uniformly (#2733): the planner
behind list, `--apply`, `check`, `enable` and the watch never closes
a protected coordinator's recorded seat, pane or viewer tab however
idle or orphaned (its row reads `keep (coordinator tab)`, and the
enable gate refuses such a close however proposed), and its live
stale `tail` viewer is exempt from automatic close-and-replace in
the watch, in `restore`, and in the wrapper's periodic ensure —
health reports a `stale-tail-protected` finding and `tabs check` a
held row of that name, so neither alerts nor moves an exit, and only
a deliberate turnover (`agentctl adv recovery repair NAME`) replaces it. A
missing or proven-dead protected viewer still heals, in place or
afresh, never by closing its tab. The one close carve-out is
restore's proven-dead replacement (#2882): a protected recorded tab
closes only as a dead pane or dead tab, re-checked from fresh reads,
in the pre-launch sweep and the tidy alike; live, composer-holding,
idle and indeterminate recorded tabs are kept, the chosen idle shell
is relaunched into rather than closed, and a same-named duplicate no
record names keeps the ordinary rules. `tabs check` therefore exits
nonzero only for drift automation may act on (plus unproven rows),
never for a protected orphan, stale tail or `designation_problem`.
`restore` runs one such pass at its end, on by default
(turn it off with `tab_hygiene: false` under `duties`), but hygiene does
not depend on restore finishing (#2912
tab-hygiene-after-refused-restore): the watch daemon runs the pass every
interval whether this boot's restore completed, refused every lane, or
never ran, so a recreated layout is reordered and its verified orphan
shells closed under the same proofs — registered panes, foreground jobs,
unsent input and anything unverifiable stay, and grace clocks from
another or an unnamed boot, or last actually observed long ago
(`hygiene_clocks_checked_at` — a pin, a duty off, check only or a failed
census refreshes the health file without vouching for a clock), restart
rather than closing a recreated shell at once. Anything a pass cannot
process is named in `unprocessed_workspaces`, in the watch health file,
in `tabs --apply` output and in restore's final `tab_hygiene` row alike
(a dry run, a duty off and an error included): each row names its part
(`tab_order`, `closes`, `label_sync`, `viewers`, `promotion`, or the
whole `tab_hygiene` pass), the workspace id (null only when no workspace
could be named) and the reason, such as no guarded Herdr socket, an
incomplete census (closes and viewers), a viewer a standalone pass
suppresses, a pin, or close-time evidence that could not be read — that
last is unchecked, never a healthy skip, while positively changed
evidence stays one. To schedule it
for a registry, opt in per team:

```
agentctl --registry ~/project/.agentctl adv ops install-units --dest ~/.config/systemd/user --tab-hygiene
systemctl --user daemon-reload
agentctl --registry ~/project/.agentctl adv ops tabs --dry-run   # preview first
```

The pair is named per registry, and the `install-units` output's
`next_steps` line names this registry's exact timer — enable that
name, in the form `agentctl-tab-hygiene-<12 hex digits>.timer`, for
example `systemctl --user enable --now agentctl-tab-hygiene-0123456789ab.timer`
with the digits `install-units` printed for your registry (a glob in
an enable command expands only against units systemd has already
loaded, so do not enable by glob).

The timer fires two minutes after boot and then every five minutes, and
`install-units` writes only the pair and enables nothing by itself. A
team that already runs the watch daemon gets the same pass from it and
does not need the timer.

A standing agent rests idle between requests by design, such as a standing
reviewer, so it is never reported `idle-no-verdict` (#901
watch-standing-agents). Mark one with `agentctl set NAME --standing`, which
keeps the setting in its record through rename, restore and revive, and undo it
with `agentctl set NAME --no-standing`. `watch-agents --standing NAME`
(repeatable) does the same for one watcher only. Every other condition still
applies to it: an approval or permission prompt, a guardrail refusal, a dead
harness, a stall while working, input queued behind a turn, a finish with a
verdict, and owner requests left undelivered. `list` and `status` show
`standing: true` for it, and each pass's report lists standing agents under
`standing`, so the exemption stays visible.

Idle warnings (#2995) are timed from the real turn end when known, else
first-seen. The nearest reachable manager is warned at the configured
threshold, 4 hours, and 12 hours; over 24 hours is a red alert. Standing
is the explicit idle-no-verdict exception. Pinned alone is not an
exception, and child-done or API-error episodes still escalate.

`agentctl start --managed-by MANAGER` (#2996, Rust) records a registered
manager with proof `assigned`, so a lieutenant is not lost when ancestry
cannot prove the caller. The result warns when ancestry disagrees or
proves no caller. An environment name is never proof.

Every agent may carry a one-line `purpose`: what it is for (#1342
agent-purpose-line). `agentctl start` records one from `--purpose TEXT`,
else the slot's recorded wrkslots purpose, else the brief's first meaningful
line; a start with none of the three records nothing. Read or change it with
`agentctl purpose NAME`, `agentctl purpose NAME "TEXT"` and
`agentctl purpose NAME --clear` (Rust edition), which print the agent, the
purpose now recorded, and the previous one as JSON. `list` and `status` show
`purpose` when one is recorded, `!who NAME` shows it in its detail view, and
the headless console banner names it. A purpose is display-only: setting or
clearing it never prompts, queues, or wakes the agent, and it is not the
agent's `goal` — a goal set with `agentctl goal` is an instruction delivered
to the harness, while a purpose only describes the agent to people.

The watcher's own periodic side notices expire and replace themselves
(#1157 automated-notice-ttl), so a coordinator that was busy or blocked is
typed each notice once, in its newest copy, instead of a backlog of stale
repeats: delivery-jam, held-queue, agent-teams and recovery notices and the
failed-prompt digest carry a TTL of about their period (default one hour;
the digest uses its own cadence) and one key per lane or check. A
per-recipient episode digest, finishes and status-file requests included,
expires after twice `--min-notice-interval` (floor one hour), or never when
it carries a red alert, and it never supersedes another recipient's or
another episode's notice: a per-recipient key would silently discard the
other lanes' notices in the batch it replaced. A status repage instead
waits while its last digest is proved still queued, so one live copy per
request waits anywhere.

An agent that was never sent work, or that still has prompts queued, is never
reported idle or finished. Idle is timed from the last screen change, since herdr can
report a Claude Code agent idle while its output still streams. Nor is an
agent reported idle while its screen shows work running: Claude Code draws
`esc to interrupt` in the footer under its input box while a turn runs, and
counts the background shells and sub-agents an agent started there
(`⏵⏵ auto mode on · 2 shells · ← 1 agent · ↓ to manage`) and in the row that
closes a turn (`✻ Baked for 5m 51s · done 12:44 AM · 2 shells still running`).
While the footer shows such a segment (`esc to interrupt`, `N shell(s)` or
`N agent(s)`, with or without `still running`), the agent is held to the
`stalled` rule instead. When the input box is in view only the footer under
it is read, because the turn's row still says `still running` after the work
ends. This reads the screen's text, so a harness that draws no such segment,
or one worded differently, is still reported idle once its screen holds still.
A Claude Code pane whose view is scrolled up is neither `stalled`,
`idle-no-verdict`, nor `child-done`, however long it holds still: Claude Code freezes the
transcript there and ends the last row above its input box with
`16 new messages (ctrl+End) ↓`, and its pane keeps no scrollback, so the
running turn's timer, the newest output, and any verdict are all out of
sight. A growing count is a screen change like any other. While the view stays
scrolled no stall, idle, or finish clock runs (an episode already reported is kept, so
it is not reported twice), the pass lists the agent under `scrolled` in its
JSON and is not `ok`, and scrolling back to the bottom starts the clocks again.
No notice is sent about the scroll itself, so a view left scrolled up hides a
real stall until someone scrolls it down. Approval
prompts are still reported, since they are drawn at the bottom. When every watched agent is unreachable at once the terminal
server is the problem, and the pass says so instead of calling every harness
dead; repairing that is `agentctl adv ops watch`'s job.

A notice about an agent goes to the nearest agent up its `managed_by` chain that
can take one (registered here, running, not paused, and reachable), so a
lieutenant hears about its own workers and the coordinator about the
lieutenants and every agent with no reachable manager; "the coordinator" below
means that recipient. A manager must also be able to read the notice: one the
watcher is itself reporting, past its threshold, at an approval prompt,
unreachable, stopped by a harness failure, or inside a turn its input waits
behind cannot, so the notice goes on up the chain (#669
watch-notice-delivery). An idle manager, with or without a verdict, still
hears: a queued message starts its next turn, and it may be waiting on those
very agents. Each
recipient gets its own batches and its own `--min-notice-interval`, and a
manager that cannot take a batch has its notices redirected to the
coordinator.

An episode counts as reported only once its notice is durably queued for its
recipient. Until then the pass report shows it with `"reported": false` and
`"owed": true`, and the log line names it as owed, not delivered. A failed
send is tried again after `--interval`, then after twice that, doubling up to
30 minutes, and the report's `notice` row gives `failures` and
`retry_in_seconds`. Each batch keeps its own schedule, so one that cannot be
delivered (a queue entry stuck crossing the injection barrier, say) holds up
no other notice, not even a later one for the same recipient; it goes out in
a batch of its own. A recipient has at most two batches unconfirmed at once,
so a recipient that is down collects later notices into one batch rather than
one per pass. After every fourth failure a batch moves to a fresh queue ID,
so an ID that can never deliver does not keep its notices from the
recipient; if the old entry does arrive after all, they are read twice.
Every line the watcher writes to standard error opens
with the UTC time (`2026-10-28T17:26:00Z agentctl watch-agents: ...`), and a
send that failed is logged with its reason and when it is next tried, so a
redirected log shows how long notices went undelivered.

The watcher stops within seconds of SIGTERM or SIGINT (#870
agentctl-service-slow-stop). Between passes it saves its state and exits 0,
logging `stopping: termination requested`. A pass that has not finished 3 s
after the signal, such as one stuck in a Herdr call, is abandoned: the watcher
logs `watch-agents did not stop within 3s of the termination request;
abandoning what is still in flight ...` and ends as SIGTERM's default action
would, which a service manager counts as a clean stop. What the pass left in
flight is left as a crash would leave it, and the next start recovers it. The
log marks each stop with `SIGTERM received; stopping`, written by the signal
handler itself, and `watch-agents stopped N.Ns after the termination request`.
Run by systemd as a service's main process, it also logs the unit's other
processes when it stops and ends any still in the unit's cgroup before it
exits, as `adv chat run` does: the cgroup is rescanned at every step, subcgroups
included, so a helper forked during a grace is ended too; SIGTERM, then a
clean unmount of any FUSE daemon's mount, then SIGKILL, each step bounded
(a 2 s budget a step on a clean stop, the unmount tool included), and any
attributed mount still listed at the end is given a lazy detach under that
budget, whoever died how, with one the budget never reaches or the tool
cannot take named in the log. The termination guard and the clean stop
never run that cleanup at the same time.

#### The owner's requests held, and prompts quarantined as misroutes

Two conditions are about delivery rather than about an agent's screen, and both
are sent at watcher lock rank to the coordinator:

- An owner (chat-bridge) request waiting undelivered in any registered agent's
  queue, the coordinator's included, past `--owner-stuck-minutes` (default 5;
  0 turns the check off). A request that waits only because its agent is
  working (its last attempt said `last status=working`, or none has been made)
  is no fault and is not counted. The notice names the agent, how many of the
  owner's requests wait and how long the oldest has, and the reason the last
  attempt recorded, such as a draft agentctl did not type in the agent's
  editor, with what to do about it, and it opens with the time it was written
  (ET) and says since when the oldest request has waited. It is sent again
  until the requests are delivered, since the agent can look busy all the while
  (a Muse agent with scheduled tasks keeps starting turns), with a backoff
  (`watch-agents`): after 1, 3, 6 and 12 times `--owner-stuck-minutes`, then
  every 36 times (with the default 5: at 5, 10, 25, 55 and 115 minutes, then
  every 3 hours), restarting when the kind of reason changes. Each repeat
  first withdraws the previous copy from the coordinator's queue if it is
  still unread, so copies never pile up there. About the coordinator's own
  queue, where the notice itself waits, it is sent once per episode. The pass is not `ok` while
  one is held, and its JSON lists every agent with an owner request waiting
  under `owner_waits`.
- A prompt a drain quarantined as a PROBABLE MISROUTE (it may have reached
  another pane, so it is never typed again by itself), found in a queue's
  `failed/` within the last 6 hours. Each is reported once, with the start of
  its message, the delivery error, and how to send it again: for an agent's
  message, `jq -r .text FAILED_RECORD > FILE && agentctl send AGENT --file
  FILE`; for an owner's chat request, the chat bridge tells the owner, who can
  send it again in chat. The pass JSON lists them under `quarantines`.

#### A chat bridge down

Every full `watch-agents` pass also checks the bridges discovered for
its own registry, right after the owner-queue check and even when the
agent probe failed (#3059 chat-bridge-down-alert). Notify only: it
restarts, repoints, and repairs nothing, and unit repair still needs
`watch`. One `watch-agents` per registry must run. A bridge in neither
`bridges/` nor the per-user index is invisible, index off leaves
`bridges/` only and the report says so, another registry's bridge is
never checked, and two watchers on one registry in two state
directories can each tell a bridge once. Scope damage no one watcher
owns — a two-registry conflict, crowding, an unattributable index
entry — fails the report and pages nobody.

Three things alert. A proved missing target alerts at once, stopped
and empty included, because new provider work may never be admitted;
"stopped and quiet" covers only a target that still stands. Owner
work held in bridge state alerts past `--bridge-undelivered-minutes`
(default 5; 0 is no age bound, never off): non-busy pending or
submitting work at the bound, busy or never-tried work at the later
of 10 minutes and twice it, all threads, uncertain and settled work
never. An attributable state that cannot be read alerts as
could-not-check. Target truth is record state, exactly as binding
health states it, live alias included; `adv chat health` may say DOWN
sooner because it probes panes, and the watcher does not copy it. No
pane, cloud, Herdr, or provider probe is added for pane, headless,
cloud, unknown-harness, or future targets. Not-running with no old
work, a stopped runner with a standing target, a dead pane, no
harness, a stalled owner loop, a full request store, provider gaps,
reply backlog, and binding anomalies are not covered as themselves:
each stays quiet by design or surfaces as old work, in `adv chat health`,
or in `watch`. On a partial or unavailable registry an unfound target
is could-not-check with no notice, and old work still alerts.

One deduped episode per bridge goes at watcher rank to a proved-live
coordinator, `--notice-fallback`, or `--health-monitor`, falling
through on proof and on send error, else one `--owner-alarm-bridge`
alarm, else a logged failing report tried again in 5 minutes. The
notice never goes to the target, a jammed or blocked agent, or a name
this pass did not prove live: a headless wrapper answering stopped or
a word this build does not know is no route, however running its
record is, and neither is a cloud session its listing cannot prove.
It carries counts, age, state, and
the exact health, repair, and acknowledge commands, with no message
text, request key, token, channel id, raw reason, or path beyond a
command. Repeats back off after 1, 3, 6, and 12 bases, then every 36
(the base is the later of the bound and 5 minutes), replacing an
unread queue copy under the exact id it was sent with; recovery
withdraws it and sends none. A cloud notice is journaled, so no
reminder withdraws it, and a recipient proved gone never silences
the reminder that follows it.
`adv chat alarm ack --bridge-down` silences speech, not truth: the row
still says down and the pass still fails. A queue notice for the same
target covers old-work notices that pass; the in-bridge owner warning
never suppresses the watcher.

`--bridge-check-budget-seconds` (default 20) bounds serial bridge
state reads alone, outside `--pass-budget-seconds`; deferred bridges
read first, a busy lock defers, and deferred or unchecked rows
advance and end nothing. Latency is a sum: the age bound, plus
`--interval`, plus the pass work before this check, whose serial
queue drain has no global bound, so there is no hard promise.
`--no-bridge-alerts` is the restart switch; `"bridge_alerts": false`
in `REGISTRY/settings.json`, reread every pass, is the fast one, and
`"bridge_alerts_opt_out"` lists bridge ids or `bridges/` entry names.
An unusable value leaves the check on with `config_error: true`.
Keep the escapes apart: an acknowledgement is for speech, an opt-out
word switches off this watcher check, and `adv chat deregister` is
lifecycle. A stale opt-out never greens an incomplete or unreadable
deregistration journal while a claim stands, and it may be reported
unknown once the archive is complete. Plain `adv chat alarm` reports
`episode_state` as `present`, `absent`, or `unreadable`; none of those
answers says that no requests or messages are held.
Episodes live in `bridge-alerts.json` beside the watcher state; with
no state directory they are memory only, and a restart may alert
again. An unreadable episode file is never overwritten and sends no
notice. `--check-only` reports due rows and writes nothing. Rust
only; Python-written bridge state reads, or is could-not-check.

#### Requests in agents' status files

A team can have its agents write their requests to the coordinator in their
status files (the Rust edition reads them). An agent raises a request by putting
a marker, `COORDINATOR_RESPOND_PLEASE` by default, in one of the newest headings
of its status file or in the text under that heading. The coordinator answers,
then edits the heading so it starts with `ANSWERED` or `LANDED`, or adds
`[answered: ...]`. Without a watcher, nothing makes sure a request is seen: a
request written while the coordinator is busy can wait for hours. Three things
read these requests:

- `agentctl adv ops watch-agents` owes a routine digest line for each new request
  (#3014), routed to the agent's manager. With an episode notice due or
  pending for that agent, the request is part of that agent's one digest
  line; with none, it is a routine line for that manager, not a page to the
  top. It reads the status files' directory through inotify, so a request
  after a quiet period goes within a second or so of the file being saved,
  and one inside `--min-notice-interval` waits with the other routine lines.
  It is due again every `repage_minutes` until the heading is marked
  answered, and when the agent goes from working to idle with its newest
  request still open, unless a page went out in the last 2 minutes. A page is
  recorded only once its digest is queued, and a repage waits while the last
  digest is proved still queued, so one live copy per request waits anywhere.
  The line names the agent, the status file and line, how long the request
  has waited, and the heading. A standalone line never goes into the queue of
  an agent whose deliveries are jammed or held this pass (#844), but to the
  designated coordinator or the next `--notice-fallback`, else the owner's
  alarm stays direct. Pages are recorded by agent and heading hash under
  `status_pages` in the watcher's state, so editing a heading makes it a new
  request, and answering it drops the record. The pass JSON summarises them
  under `status_requests`, naming the digest or that a page is waiting.
  A delete or a move away wakes the directory watch too, a directory
  replaced at the same path is watched afresh by its device and inode,
  and gathering one save stops at the caller's deadline, on a stop, or
  one second after the first change, so steady writes hold nobody; a
  `chmod` alone waits for the next pass. An agent a scan cannot read
  keeps its page records, pending pages and digest records and is named
  under `errors`, while known agents still page and close normally, and
  a configuration or listing error drops or withdraws none of it
  (#3042 status-request-state-failures).
- `agentctl send` run by the designated coordinator ends, on standard error,
  with the requests still waiting, one entry per agent: `agentctl send: 2 more
  waiting: lane-a 12m (land A0), lane-b 4m (decide B)`, or `agentctl send: 0
  waiting`. Its JSON carries the same list as `waiting_requests`. A partial
  scan says `incomplete:` and names each agent that could not be read,
  never a plain `0 waiting`, and its JSON is `{"requests": [...],
  "errors": [...]}`; the send itself still delivers.
- `agentctl adv delivery requests` prints the list's first line and then one line per
  request (agent, age, status file and line, heading); `--json` prints it as
  one document. A partial scan keeps the known requests and failed-queue
  rows, names each unknown agent in an `incomplete:` first line and an
  `error:` line (`errors` in JSON), and exits 1. Exit 1 too when the
  registry has no configuration, or it or the registry cannot be read,
  with `error` beside `failed_queue` in JSON.

Turn it on with `REGISTRY/status-requests.json`; every field but the first is
optional:

```json
{
  "status_files": "temp/{agent}-status.md",
  "marker": "COORDINATOR_RESPOND_PLEASE",
  "ack_words": ["answered", "landed", "acknowledged", "acked", "ack", "decided", "superseded", "resolved", "handled"],
  "bracketed_ack_words": ["answered", "acknowledged", "acked", "decided", "superseded", "resolved", "handled"],
  "repage_minutes": 30
}
```

- `status_files`: where each agent's status file is, relative to the directory
  holding the registry, with `{agent}` once in the file name.
- `marker`: the text that raises a request, matched case-sensitively.
- `ack_words`: a heading that starts with one of these words, in any case,
  after its timestamp, is answered (`07:40 AM EDT Sun 2026-10-25 — LANDED
  ...`).
- `bracketed_ack_words`: a heading with one of these words right after `[` or
  `(` anywhere is answered (`(ANSWERED, coordinator)`, `[answered: ...]`).
  `landed` is left out by default because agents write `(not landed)`
  themselves.
- `repage_minutes`: minutes between pages about one open request (default 30).

How a request is read:

- A section is a `#` or `##` heading and the text under it. A heading inside a
  fenced code block is not one.
- A marker does not count when it follows `was` (`Was:
  COORDINATOR_RESPOND_PLEASE`, kept as history), when a sentence names it (the
  marker followed by `heading`, `line`, `section`, `block`, `tag`, `marker`,
  `comes`, `follows`, `when`, `once`, `only`, `after` or `outside`), or when a
  bracketed answered word comes before it on its line.
- Only the newest sections are read: the three at the file's newest end, plus
  the newest by the time its heading gives. The newest end is the top unless
  neighbouring headings with dates mostly grow downward.
- A request's age comes from its heading's time, else from the file's last
  write. A heading time can be `H:MM[:SS]`, with an optional AM or PM and an
  optional zone (ET, EDT, EST, CT, CDT, CST, PT, PDT, PST, UTC, GMT, Z; no
  zone means Eastern). It can have a date, `YYYY-MM-DD` or `Oct 25[, 2026]`.
  A time with no date is placed on the latest day that does not put it more
  than 5 minutes after the file's last write. A heading time more than 5
  minutes in the future is treated as a misreading, and the request is aged
  from the file instead.
- Only agents whose record is not stopped, and that have a pane or a working
  directory, are read. The designated coordinator is skipped after
  enumeration, before its directory is resolved or its record read, and a
  stopped or unplaced agent's status file is not read. Agents come
  first by their oldest request, ties by name, and each agent's
  requests oldest first, ties by section, all on
  the exact stamps; the minutes shown are display only.
- A scan says what it could not read. A registry that cannot be listed
  errors whole, because the agent set is unknown. A layout conflict, a
  record that is not a private JSON object under the canonical record
  policy, or an unreadable status file makes only that agent unknown.
  The configuration and each status file are regular-file snapshots read
  through one descriptor, links followed and no cap, owner or mode rule:
  a pipe or a dangling link errors promptly, a missing file stays
  missing, exactly the opened length is read, and the write time comes
  from that descriptor. A huge regular document stays uncapped, and a
  same-length rewrite in place can tear.

#### Large registries

A pass checks only the records it judges: a record that is not running or
starting, or is paused, is read from its file and costs no Herdr call. Up to
eight agents are checked at once. While checking, each Herdr question is asked
once (one `pane list` and one `agent list`, which answer every pane and agent
they name, at most one `workspace get` per workspace, process information at
most once per pane), so an agent whose pane is gone costs only the few calls
that find it missing. Every Herdr call is limited to 30 seconds, and
`agentcloudctl list` runs at most once per orchestrator, only when a running
agentcloud record needs it, for at most 30 seconds. Screens are read without
the agent's lifecycle lock, so the watcher never waits behind a send, and
watching writes nothing into the registry (in particular it no longer
refreshes an agent's `output.json`). In a long-running watcher, an idle or
finished agent whose visible rows, status and pane are unchanged since the
last pass, and whose view is not scrolled back, keeps its last recent screen
instead of reading it again; only its visible rows, a cheap read, are read.

A pass starts no new check after `--pass-budget-seconds` (default 120), and a
check still running then is set aside. Agents it had no time for are listed
under `unchecked` in its JSON and on standard error, the pass is not `ok`, and
their clocks neither advance nor end, so a slow pass can neither report a
false death nor lose an episode. The budget bounds checking only: work a
check already started (a progress-metric command, the agentcloud listing)
may finish past it, and the queue drain after the checks runs on its own
client with no pass deadline, so a spent budget never cancels typing. That
drain is serial with per-agent deadlines and no global bound, so a pass with
many blocked lanes can run well past its budget; reads after a real drain ask
Herdr afresh instead of using the checking snapshot. `--verbose` prints each
agent's status and how long its check took, and the pass's totals, on standard
error.

#### What "working" means

A working agent is not necessarily making progress, and one that looks still is
not necessarily stuck. The watcher masks the harness's running-turn timer
before it compares screens, so a clock that ticks every second is not new
output (the token counter is kept: tokens moving is the model streaming). It
also looks under the agent's pinned harness process in `/proc`: the tool
commands the harness runs (the shells it starts them in, told by their own
arguments and the options before a script or command string, so a script
given `-c` later is no tool and a shell path holding a space still is one),
and the gate steps of any step runner among them. Live processes are the
authority (#3048 work-state-state-failures): a runner's non-zombie direct
children are its steps whether or not a journal is open, and the evidence
journal it keeps open (`journal.jsonl`) is only a naming hint, naming and
dating a child when one canonical start for that PID is unambiguous. A
journal tail holding only test boundaries, a name that ended after starting
twice, a dead, foreign or malformed PID, and another process holding a
journal can neither lose a live step nor lend this lane another lane's
counters or command line; one child is one step, with one key, named or not.
CPU time includes children a process has waited for, so work that starts and
finishes between passes still counts. Between two passes a tool that used CPU
or moved bytes is progressing, whatever the screen shows. One that did neither
is blocked, and the kernel's wait channel and the tool's open files say on
what: a file lock (the holder from `/proc/locks` is named by PID and comm,
plus its derived subcommand and target agent for an agentctl process, never
by its command line), terminal input, a network, unix or unnamed-family
socket, a pipe, a stopped process, or a child that is itself idle.
A gate step is judged on its own, so one step stuck behind a lock is
reported while its siblings run:

```text
- lane-a: gate step unit-tests blocked 40 min: `make unit-tests` (PID 300) waits on a file lock on /work/build/.lock held by PID 900 (make)
```

With no tool running, a screen and token counter that have not moved for
`--stall-minutes` is a silent stream. A step running past the p95 of its
recorded runs (`--step-history`, a per-step profile CSV with `step` and
`elapsed_s` columns, at least 5 runs) is `over-expected`. Only measurements
count in that history: a row whose verdict is explicitly failed, nonzero,
timed out or OOM-killed is no duration, while a store with no verdict columns
still counts; a byte order mark is accepted, and a journal or history must be
a regular file, streamed where it is a history, so a pipe hangs no pass.
Where no `/proc` sample can be taken (no pinned harness process recorded, or that process gone),
the screen rule alone applies and the condition is `stalled`. A harness owned by
another user is still sampled, but without its I/O counters or open files, so
only CPU time counts as progress and wait causes that need open files (a lock's
path and holder, a socket) are not named. Each notice is
one line that says what is wrong; only command lines, wait channels, open-file
targets and counters are read, never a process's environment.

Background work that left the tree is looked for before a counted shell is
called phantom. A child re-parented by a double fork or `setsid` keeps a
cgroup a process still in the tree names — the harness's own, a sandbox scope
its real child runs in, or a gate sub-cgroup under either — or usually the
harness's session, and every non-root cgroup the tree names, exact or a
descendant, is checked. The root cgroup is never membership, because every
lane shares it: a harness or tree process in it, or with no readable cgroup,
makes the count unverified and suggests no restart, once any live scoped
evidence has had its say. A notice counts the live scoped processes and lists
at most eight PIDs, with how many more; a shared service cgroup still cannot
prove which lane owns one, so the work is not called phantom rather than
proved this lane's.

Activity is not progress either. A lane can write a status line every hour and
still not move its goal for a day. A dispatcher that knows what progress looks
like declares it right after `agentctl start`:

```sh
agentctl progress lane-a --file status.md --matching 'crashes recorded' --hours 6
agentctl progress lane-a --command 'ls results/*.json | wc -l' --hours 4
agentctl progress lane-a           # show
agentctl progress lane-a --clear
```

A file metric is the file (a relative path is read from the agent's working
directory), narrowed with `--matching` to the lines that carry the count, so an
appended heartbeat does not count as a change; a command metric is the
standard output of `sh -c COMMAND`, run in the agent's working directory for at
most 30 seconds each pass. A metric that has not changed for `--hours` while
the agent works is `no-progress`, with its last value quoted. Declarations live
in `REGISTRY/.progress/NAME.json` (schema `agentctl-progress/v1`).

A long turn with input queued behind it (see "Input queued behind a running
turn") is `turn-queued` once its age passes `--turn-minutes`; the age is the
harness's turn timer, else how long the watcher has seen the agent working. It
is reported; being long is not by itself a reason to interrupt it.

The **auto-interrupt** policy (#574) acts only on a stuck turn. On by default,
it presses Escape and delivers the input queued for an agent (submitting what
its harness held, or draining agentctl's queue) only when every one of these
holds: proved input a drain would still type is queued (a damaged queue item
never is, below); nothing moved on at least
`--auto-deliver-checks` consecutive passes (default 2) spanning
`--auto-deliver-after` minutes (default 60; 0 turns the policy off), where
moving means the screen changed with its turn timer and queued-input block
masked, a tool under the agent used CPU or moved bytes, or its harness
transcript (or a sub-agent's) recorded something new; its tools could be
sampled from /proc; no approval prompt, dialog, draft or scrolled-up view
shows; it is not named with `--no-auto-deliver NAME`; and it was not
auto-interrupted within the window. Just before Escape the screen is read
again, and a turn that moved since the pass is left alone. Input marked urgent
in its first line (`URGENT:`, `(urgent)`) uses `--auto-deliver-urgent-after`
(default 15). Each interrupt is an `auto-interrupt` notice of its own to the
coordinator saying why. `--auto-deliver NAME`, the old per-agent opt-in, is
accepted and ignored.

The harness's own transcript is read too: Claude Code's session JSONL (by the
record's session id), Codex's rollout and Muse's journal (through the files the
harness process holds open). It names an open model request in a
`stream-silent` notice and the call in flight, with its command and timeout, in
a `tool-blocked` one, where a call no process runs for (an MCP tool, a
sub-agent) counts once nothing moves; `untimed-tool` reports a call that set no
timeout running past `--untimed-tool-minutes` (default 60). The pass report's
`activity` lists what each transcript says.

A **blocked** agent is news at once (#675 watch-blocked-fast-alerts): one at a
harness approval, permission or trust prompt, or refused by a guardrail
(`unsafe-command`, `safety-refusal`), or dead on a Muse context-length,
provider-failure-chain or incomplete-response row, cannot go on until someone acts, unlike
one that is merely idle. Its notice is sent in the pass that sees it (with the
default `--approval-minutes 0`) and is not held by `--min-notice-interval`,
though each agent passes that limit at most once per interval, so a prompt
that a person answers and the agent raises again does not become a stream;
other notices for the same recipient ride along in the same message. Between
full passes the watcher also takes a quick look every
`--blocked-check-seconds` (default 60; 0, or a value not below `--interval`,
turns it off, so with the default `--interval 60` every full pass is the
look): it reads only the visible rows of each agent whose screen the last
pass read, skipping a view scrolled back, through the same pattern table the
full pass uses (the harness approval phrases and the typed failures below).
It starts an episode for a blocked agent, or sends one already begun that has
come due, telling the recipient the last pass chose. It never replaces a
typed failure or blocked condition the full pass found, since that pass read
further up the screen. A quick look judges nothing else and moves no other
clock: idleness, stalls and finishes wait for the full pass, which finds the
episode already begun and reported. So with `--interval 900` a prompt is
reported within about a minute, not fifteen. A prompt answered and raised
again before the next full pass is still the same episode.

Typed harness failures are due immediately, and ride the next digest (a guardrail refusal bypasses the interval), as `model-capacity`, `api-rate-limit`,
`unsafe-command`, `safety-refusal`, `out-of-quota`, `goal-stalled`,
`context-length`, `provider-failure-chain`, or `incomplete-response`. Detection uses
anchored error rows in the current response; a newer turn clears the old error.
The last three are Muse model-failed rows at column zero (#3100), repeated rows
in the last window are counted in the notice, none is auto-recovered, and the
designated coordinator's own check notices them past its queue instead of
prompts alone. Nothing restarts anybody. `agentctl tree` shows an owner-principal
marker above the designated coordinator, display only, and status names
the principal for that coordinator; the notify edge remains in #2987. An
hourly dry-run health sweep in the watch report reads the coordinator
first, one row per agent: `working`, `healthy`, `idle-expected` (paused,
moving, turning over or taken over included), `failure-typed`,
`delivered-no-turn` (idle or done, a prompt after the last turn end, and
20 minutes with no progress or approval prompt), `unreachable`, or
`unproven` when nothing could be read. A finding names its proof items,
recheck always missing, and only a coordinator finding the screen check
could not see is noticed here. `--health-monitor NAME` (off by default)
wakes that agent, when it is itself a healthy row, on a coordinator
finding or two failure-typed lanes: one wake per agent fingerprint per
six hours, a failed channel retrying in five minutes without re-sending
the one that succeeded, and a brief that forbids stop, restart,
designation and approvals. There is no unattended mode. Unrecognised
error wording still falls back to ordinary idle/stall monitoring.

`--auto-recover NAME` (repeatable, default none) opts that agent into recovery
for model capacity and API rate limits only. It waits 60 seconds, then retries
at most three times, with 120 and 240 seconds between attempts. A fresh recipient
and screen check refuses paused agents, running turns, drafts, pending input,
and approval dialogs. For Codex, it first submits `/goal resume` when the screen
shows `Goal stalled`; if that starts work, it stops there, otherwise it submits
`Continue the current task.` after confirming the stalled footer disappeared.
Other transient failures receive the same continue prompt. It never switches
models, answers a permission prompt, retries exhausted quota, or counteracts a
safety refusal. Those conditions require coordinator attention.

For an opted-in Codex recipient, the watcher can also follow an observed native
session change within the same pinned Codex process lifetime. Run `agentctl
adv session anchor NAME` after verifying the pane. A changed or unpinned process, terminal,
workspace, directory, duplicate conversation, or explicitly asserted session
refuses automatic rebinding. Foreground helper children are accepted only when
the pinned group leader is the native Codex executable; launchers are refused.
The queue binding is updated before the record, preserving pending messages and
making an interrupted update safe to finish on the next pass. No input is sent
by the session update. `--check-only` never updates sessions. The pass report
lists these checks under `session_follow` and logs failures.

Recovery receipts (`recovery-NAME.json` in `--state-dir`) are saved before input.
A crash or uncertain result disarms further automatic recovery, including after
restart, until an operator inspects the recipient and archives that receipt.
The pass report's `recovery` rows and service journal show backoff, attempts,
exhaustion, and uncertainty. Each attempt also sends a notice along the pass's role walk, as an
episode notice goes, with the configured sink and the notice fallbacks after
the managers and an owner alarm where nobody can be told; failed notice
delivery is logged explicitly. Direct sends and held-queue sender notices
follow that same walk, so the configured sink hears about a managed lane only
when no manager the walk chose can take the notice. Use `--once --check-only` before enabling;
that mode sends and recovers nothing. Use a separate state directory per registry.

The watcher never answers a prompt and never types into any agent except
those recipients and, under the auto-interrupt policy, a stuck agent’s pane, or an agent named with `--auto-recover`. A condition past its threshold becomes **one notice per episode**,
and every message goes through the same durable queue as `agentctl send`,
delivered even while the coordinator works, so a coordinator that is busy
simply keeps it queued. Finishes and status-file requests ride the same
per-recipient digest as the other episodes (#3014 agentctl-notice-digest):

```text
[agentctl daemon] 2 agent(s) need attention:
- cl-x: finished its turn with a verdict (DONE: #123 some-slug landed as abc1234)
- cl-y: idle for over 15 minutes without a DONE: or BLOCKED: verdict ()
Inspect with `agentctl status NAME` and `agentctl read NAME`. The watcher never answers prompts itself.
```

The first routine notice after a quiet period goes in that pass. Later
routine digests are at least `--min-notice-interval` seconds apart per
recipient (default 600; 0 batches per pass, and an existing unit that pins
300 keeps 300). Routine is a finish that isn't an exact `BLOCKED:` verdict,
idle at its threshold, 4 hours,
or 12 hours, the stall family, `turn-queued`, `looping`, `over-expected`,
`no-progress`, `background-wait`, `untimed-tool`, an auto-interrupt, and a
status-file request. A blocked agent (an approval prompt or a guardrail
refusal, once per agent per window), a `BLOCKED:` verdict, a dead agent, and
a red alert over 24 hours bypass the interval and the routine
unconfirmed-batch cap, carry that recipient's pending routine lines in
the same message, and reset the interval. That includes routine lines
in a due or retry-waiting failed batch proved not to have reached the
queue; a batch already queued keeps its own ID and is not repeated
beside the urgent message. `BLOCKED:` is
urgent by its marker only when that exact marker is in the configured
set and opens the verdict, never by free text after another marker, so
a registry that renames its blocked word gets those verdicts at routine
digest speed (see "One orientation for a fresh conversation"). A digest
puts urgent lines first, then the order notices became due, one line each,
with the read command once in its trailer. Safety side notices stay direct rather than riding a digest — a delivery jam,
a held queue, owner requests stuck, a failed filing, recovery, team health,
and owner alarms — and the jam, held-queue, stuck-request, failed-filing,
and recovery notices follow the same role walk.

A finish is once per turn and escalation level between `child-done` and
idle without a verdict, whichever kind is read later for the same turn end.
The one exception is a `BLOCKED:` verdict first read after that turn was
told as idle: the idle line never carried it, so it bypasses at once
instead of waiting for the next level. A routine finish first read after
idle carries its landing holders at that next level.
Without a turn end, a notified finish suppresses the idle threshold until
the agent is seen working or a new turn is proved; a transcript that
names no end does not change that, and only the exact same end, or the same
turn stamp read from the current transcript or headless view for a finish,
later proves a working pass was a flicker. Remembered transcript progress
is never that stamp, so an empty or gone transcript suppresses no later
finish, and a proved flicker is retained when the verdict stops being
recognised.
A finish still waiting
for its digest and then read as idle keeps its verdict line. A
model-provider error stays distinct and still notices. If an agent recovers
before its notice is sent, the notice is withdrawn. The pass report keeps a
`child_done` row per pending finish, naming the digest it rode in or that it
is waiting; `--once` reads the episode rows as before.

Where `watch-agents` runs, a lane sends no completion message. Its verdict,
reply, and handoff are the report, with the idle episode as backstop. It
still sends for a question, or when no watcher runs. Run one watcher, not
`watch-agents` and `inbox watch` together. Episode memory — when each condition was first seen,
whether it was reported, and notices still owed — is kept in
`agent-watch-state.json` in `--state-dir` (default
`$XDG_STATE_HOME/agentctl/agent-watch`), next to the last pass's
`agent-watch.json`. A reported `child-done` of an agent that is no longer
listed (it was stopped, usually) is forgotten an hour after it was reported.
A batch, its notices, and its derived queue ID are persisted before the
send, so a watcher stopped between queueing it and the end-of-pass save
retries that batch under the same ID after a restart, even if another
notice became due meanwhile, and the queue recognises it instead of
delivering it twice. A state that cannot be written sends no digest.

Digest sends and unsent notices withdrawn are recorded best-effort in
`digest-ledger/<UTC day>.jsonl` in that state directory (#3019
agentctl-digest-ledger), so the digest's delay can be measured after the
keys and due times have left watcher state. A `digest` row, appended only
once a send has returned an outcome, names the recipient, the batch
`message_id`, the queue `outcome`, `queued_at`,
`min_notice_interval_seconds`, and each notice and status page still in
the batch by its dedupe `key`, `due_at`, and `urgent` flag; a `withdrawn`
row names the recipient, a `reason` (`episode-ended`,
`status-request-closed`, `status-requests-unconfigured`, or
`agent-unregistered`), `withdrawn_at`, the interval, and the same notice
entry. Keys are `agent:kind:since` with any idle level, and a status
request's agent, heading hash, and page count, so no verdict, heading,
or message body is kept, and a notice an older watcher owed has a null
`due_at` rather than an invented one. `outcome` does not name the queue
attempt: a copy requeued past a failed one says only
`requeued-after-failed:<outcome>`, and `already-queued`,
`already-delivered`, and `cancelled` name no attempt either, so join the
queue item — whose own stamps are the wall queueing and delivery — by
probing `message_id` and that ID with `-r1`, `-r2`, and `-r3`.
`queued_at` is the watcher clock of the pass that recorded the outcome:
the queueing pass for a fresh queueing, but the replay pass for
`already-queued`, `already-delivered`, or `cancelled` (an expired or
cancelled copy), not the original queueing, and a `cancelled` row is not
a queueing in that pass at all. Day files older than 90 days are removed
on the next append, and a reader skips a line that does not parse.

The ledger never blocks a digest, and its contract is best-effort, not
at-least-once, because the state and the ledger are two files.
At-least-once holds only for the append-to-save window: once an append
has synced, a crash before the end-of-pass state save leaves that row,
and the replay may add another rather than lose it. Keep the earliest
row per `message_id`, not just a distinct-ID count, because a replay
after some notices were withdrawn can add a later row under the same ID
listing fewer notices, with a later `queued_at` and an `already-queued`,
`already-delivered`, or `cancelled` outcome, beside withdrawn rows for
keys the queue item actually carries. The holes outside that window: a
crash after the queue accepts a batch but before or during its append
leaves no row if every notice is withdrawn before the replay flush
(episode end, unregistering, a closed request) — the empty batch is
dropped and withdrawn rows stand instead, lost and misclassified — and
only a remainder row if some are; a row that cannot be written is logged
and kept in state as `digest_ledger_error` until an append succeeds (a
digest's failure is named on its report row too), but the failed append
loses its row for good, because state still clears the notices; a
`--check-only` run while the watcher is stopped withdraws pending
notices and pages in memory, appends nothing, and saves that state
unconditionally, so it consumes those withdrawals unrecorded; and a
manager batch whose send errors after reaching the manager's queue is
redirected, with only the coordinator copy ledgered. Withdrawn rows have
no ID, so a crash replay may repeat one with a different `withdrawn_at`
or `reason`, or not at all (the agent re-registered, the request
reopened): a key can appear withdrawn twice, or withdrawn and in a
digest, and key-level dedupe is no clean fix, because a status key can
legitimately recur after the status pages are cleared on unconfigure.
Withdrawn counts are approximate across a crash.

`--once` runs a single pass, prints it as JSON, and
exits 0 only when the team could be probed, no episode other than `child-done`
is reported or due, and no view is scrolled up, 1 otherwise (a finished child
is news for the coordinator, not a fault); `--check-only` sends nothing and does not consume an episode's
one report.

#### Message pacing and its telemetry (Rust edition)

Watcher drains space agent messages so a burst can't interrupt a lane
faster than useful work advances (#3131 message-pacing). `send --tier
update` is the default standing and waits 45 seconds after the
recipient last took a prompt; `--tier blocker` waits 15 and needs
`--pacing-reason`. Owner directives proved by bridge or console
provenance never wait, and no flag claims that standing. Spacing
delays rather than coalesces, a synchronous send isn't paced, and an
exhausted owner budget only reminds through the watcher digest.

Each judgement appends a body-free row to
`pacing-telemetry/<UTC day>.jsonl` in the watcher state directory,
pruned after 90 days, and `agentctl adv delivery pacing [--days N] [--state-dir
DIR]` reads those rows back. One held message is judged again on
every drain, so the report groups rows by registered recipient and
message id before it counts anything, then joins each held message
to the processed receipt with that exact id in the live queue or an
archived generation of the same name. Rows without that identity
count as unjoinable, an id found in more than one place reads as
ambiguous, and malformed lines count in `coverage` instead of
vanishing. Acknowledged failures join from `failed-archive-*/` as
they do for `receipt`, every lane's copy faces the same identity
checks, and an outcome is `uncertain` when the archive census or a
queue search couldn't see everything. Only absence reads as empty:
an unlistable telemetry directory fails the report by name.

The delay fields are total queue delay, watcher cadence and a busy
pane included, so they don't separate the part pacing caused. The
window filters judgements before folding, so first held means first
held in the window, and percentiles take the nearest rank. Burst
size rolls over sixty seconds rather than following the clock
minute. Only watcher-judged messages appear, which means the report
isn't total recipient traffic, and it claims no coalescing,
refusals, or cooldown hits, because the rows don't carry them. Name
`--state-dir` when `watch-agents` runs with a custom one; the default
state directory is shared by every registry that didn't choose one.

#### The landing queue

A coordinator that lands one child at a time tells the next ready child to
hold. `agentctl hold` writes that down, so the go does not wait for the
coordinator to notice the landing:

```sh
agentctl hold cl-ingest --after cl-dedupe --note "gate green, ready to push"
agentctl hold --list
agentctl hold cl-ingest --release
```

The queue is `landing-queue.json` in the registry (schema
`agentctl-landing-queue/v1`), one hold per agent; a new hold replaces the old.
When `cl-dedupe` finishes its turn with any verdict except one starting
`BLOCKED` (whatever `--done-marker` says), its digest line also names every
agent still waiting on it, and once that digest is queued those holds are
marked released by it; a digest that could not be queued, or a finish
withdrawn because the child went back to work, releases nobody:

```text
Landing queue: cl-ingest (gate green, ready to push) waited on cl-dedupe and is next.
```

A chain (B after A, C after B) advances one step per finish. The watcher only
tells the coordinator; giving `cl-ingest` the go, after checking that
`cl-dedupe` really landed, stays the coordinator's job. A released hold stays
in `--list`, with `released_by` and `released_at`, for a day. A landing
reported only in a message to the coordinator, not as the child's closing
verdict, does not advance the queue. `hold` prints the queue as JSON;
`--release` exits 1 when the agent had no hold.

#### A stuck headless turn recovers itself

A headless turn can hang with owner work queueing behind it, and the watcher
used to be able to say so without being able to do anything about it. It acts
now, on progress rather than on turn length, because a gate that runs for
hours is legitimate work and a wall-clock cap would kill it for taking the
time it needs.

Progress is an event-log turn, message, tool or approval event, a tool counter
that moved, or a declared progress metric that moved. A turn that stands still
across rechecks, with owner work waiting past `--owner-stuck-minutes`,
escalates one step at a time with a cooldown between steps. The watcher tells
somebody past the stuck agent first, then interrupts that exact turn with a
note queued before it, then restarts the wrapper in a way that keeps the
session and the queue. A replacement coordinator comes last, and only when
four rechecks, both earlier steps and a `--self-heal-replace-profile` can all be
named; anything missing is refused by name and alarmed instead.

Workers keep `--self-heal-minutes` (300) and the designated coordinator gets
`--self-heal-coordinator-minutes` (60), since its queue holds the owner. A
denied approval whose call never completed doesn't wait for either bound, as
long as that call is the only one open and no tool runs under the harness: the
turn can't advance, so the ladder starts after `--self-heal-denied-minutes`
(5) and the note tells the next turn not to retry the refused call. Nothing
the watcher can't know qualifies, which covers an unreadable log, an
unsamplable harness, work in a scope it can't name, an approval waiting for a
person, a coordinator with any call open, or a worker call with no local process. A denied call
with a sibling open stays out of the fast path, though the silent bound can still reach a worker
whose counters stand still, and the bounds are floors against the watcher interval rather than
promises about when a step runs.

Every step lands in `self-heal.jsonl` beside the watcher state, with the proof
it rested on. An exhausted episode waits six hours before anybody tries again,
`--no-self-heal NAME` opts an agent out, `--self-heal-minutes 0` turns the
sweep off, and `--check-only` reports what's due without touching anyone.
Notices name the exact `systemctl --user restart …` command unit discovery
found, and so does the bridge-down alarm.

Run it beside `agent-watch.service` under its own user unit. This unit is a
sample: `install-units` does not write it, and nothing here installs it.

```ini
[Unit]
Description=Tell the coordinator when an agent finished, is at a prompt, idle, stalled, or dead
StartLimitIntervalSec=0

[Service]
Type=simple
ExecStart=/path/to/agentctl --registry /path/to/project/.agentctl --herdr-bin /path/to/herdr watch-agents --coordinator coordinator --notice-fallback monitor --health-monitor monitor --health-turnover coordinator
Restart=always
RestartSec=30

[Install]
WantedBy=default.target
```

Save it as `~/.config/systemd/user/agent-watch-agents.service`, adjust the
paths, the registry, and the coordinator's name, then
`systemctl --user daemon-reload` and
`systemctl --user enable --now agent-watch-agents.service`.

### Retire a stale registration without stopping its runtime (Rust edition)

When a server restore leaves an old row claiming a missing pane or a different
terminal/session, `stop`, `bind-session`, and `adopt` deliberately refuse to
operate through that row. Inspect its raw `agent.json`, compute `sha256sum`,
and preview metadata retirement:

```sh
agentctl adv ops retire-stale-registration worker --expected-token TOKEN --expected-record-sha256 SHA256 --dry-run
agentctl adv ops retire-stale-registration worker --expected-token TOKEN --expected-record-sha256 SHA256
agentctl adopt worker --pane LIVE_PANE --workspace project --cwd /work/project --harness codex --session OBSERVED_SESSION
```

Retirement refuses a row that still matches its live presentation, wrong byte
or generation pins, an unavailable terminal-server census, and pending renames.
It archives the original registration and queue without sending input, stopping
processes, closing panes, or replaying prompts. Normal `adopt` then asserts the
new live identity. If this was the coordinator, designate it again with
`agentctl coordinator set NAME`; its generation token has changed.

An incomplete revive requires `--expected-revive-sha256` with the SHA-256 of
`REGISTRY/.revives/TOKEN.json`. If its candidate pane is live, additionally pin
`--replacement-pane ID --replacement-session OBSERVED_SESSION`: the runtime is
preserved and the original revive journal and operation directory are archived.
A published revive must be finished through `revive` instead. If interrupted,
rerun retirement with the same pins to finish archiving; it never retires a
new generation that has since occupied the name. Inspect archived queued work
and decide deliberately what to send to the new registration.

### Adopt an existing Herdr agent

An agent that is already running in Herdr can join the same named registry
without being restarted or renamed:

```sh
herdr pane list
herdr pane get w1:p2
herdr workspace get w1
agentctl adopt reviewer --pane w1:p2 --workspace project \
  --cwd /work/project --harness codex
```

Muse can be adopted with `--harness muse` when Herdr reports that exact live
harness. Adoption requires the foreground process and terminal to be pinned,
along with the recorded shell generation and the identity assertions below.
Delivery uses the same verified composer and process checks as an owned Muse
session, but an adopted pane, which someone else launched, takes input only
while its status footer reads `Auto-review`; any other footer leaves the message
pending. Adoption does not report a new agent, change its label, or take
ownership of its runtime.

Use the pane ID, working directory, harness, workspace ID, and workspace label
reported by those read-only Herdr commands; do not infer them from a tab title.
`pane list` names every pane with its tab and workspace IDs, and a tab can hold
several panes, so `--pane` takes the exact `pane_id` running the agent, never a
`tab_id`, tab title, or label. `pane get` on that pane reports its
`workspace_id`, `cwd`, `agent` (the `--harness` kind), and native session if
any; give that workspace ID (`w1` above) to `herdr workspace get`, which
reports the label (`project` above) that `--workspace` takes — the label, not
the ID. `NAME` (`reviewer` above) is a new local registry name you choose, not
a Herdr name; adoption renames nothing in Herdr, so the pane, tab, workspace,
agent, and process keep their names. When you name a registry, pass the same
`--registry` to `adopt` and to every later `agentctl` command for that name;
the Herdr discovery commands take no registry.
`--pane`, `--workspace`, `--cwd`, and `--harness` are required identity
assertions. Adoption resolves the workspace label, canonicalizes the directory,
requires a live matching harness, pins the exact pane and tab, and refuses a
pane or native session already registered under another name. A pane title or
tab label is never enough. If Herdr already reports a native conversation ID,
the record and durable queue retain it automatically. `--session ID` may be
supplied only to assert an ID already reported by that exact live pane; it is not
a way to guess or overwrite native identity.

If `pane get` reports no native session, omit `--session`; the adopted queue
stays bound to the exact pane. A separately recovered ID can later enable native
goal inspection with `agentctl adv session bind-session NAME ID`. That explicit fallback
does not rewrite the queue target and is refused if another registered record or
live pane already reports the same harness-local ID.

The saved adapter is `herdr-foreign`. Named `send`, `read`, `wait`, `goal`,
`bind-session`, `status`, `list`, pause/resume, attach, and durable drain then use
the same interface as a started interactive session. The registry owns those
control artifacts, not the adopted process. Consequently, `agentctl stop NAME`
revalidates the target, saves a final terminal snapshot, unregisters it, and
archives its queue without closing the pane, tab, or process. Stop the foreign
runtime through the authority that created it. Adoption accepts Herdr's pane
shell only when kernel process inspection identifies a supported shell image,
then records its boot ID, PID, process start ticks, and executable device/inode.
Normal `stop` requires that exact shell generation both before and after the
snapshot, including while the foreign agent is still live. If Herdr no longer
reports the agent or its native session, `stop` additionally proves the same
recorded pane and tab contain that exact idle shell generation. An adopted
record without the shell identity refuses automatic retirement. A still-live
agent may move between tabs inside the recorded workspace because its pane,
harness, working directory, native session (when reported), and original shell
generation remain independently pinned. Any other missing or changed identity
refuses and leaves the registration in place.

The supported-shell role is selected from the kernel-reported executable
basename (`bash`, `zsh`, `sh`, `dash`, `fish`, or `ksh`) and then pinned by
boot/process/image identity. It is not a package-signature or trusted-binary
attestation; another executable installed under one of those basenames is
outside this same-user cleanup boundary.

### Adopt a TUI agentctl does not know: `--harness unknown` (Rust edition, #850 unknown-harness-mode)

Herdr reports a terminal program it has no manifest for (an ORC minimal TUI, a
readline loop, a new coding agent) as no agent kind with status `unknown`.
`adopt --harness orc` names a harness agentctl has no adapter for, so when Herdr
reports no agent in the pane it adopts the program in this best-effort mode
anyway, records `unknown` as its harness, and says so in the result's `note`
(#852 unknown-tui-bridge). A harness agentctl does know (`claude`, `codex`,
`muse` ...) is never swapped: a pane where Herdr does not see it is refused. To
ask for this mode outright:

```sh
agentctl adopt orc-lead --pane w1:p7 --workspace project \
  --cwd /work/project --harness unknown
```

The program leading the pane's foreground process group is pinned as the
harness identity (adoption refuses a pane that runs only its shell), and every
keystroke is still guarded by the pane, terminal, cwd and shell-generation
checks above. A pane in which Herdr does recognise a native session is refused
with the kind to use instead. `stop` treats the agent as present while that
pinned program is still in front. `agentctl start` does not launch
`--harness unknown`: run the program in a Herdr tab yourself, then adopt it.

Nothing in this mode reads harness-specific text. It works from the screen
alone, with these rules:

- **Ready**: no menu or dialog at the bottom of the screen, and the screen has
  not changed for 2 s (clock digits and spinner glyphs are ignored). `status`
  shows `idle`, `working` or `blocked` from those rules. Herdr's own status is
  ignored.
- **Delivery**: a bracketed paste, then a poll until the text shows at the
  bottom of the screen (matching only its letters and digits, so wrapping,
  box borders and prompt glyphs do not matter) or the screen changes and
  settles, then Enter.
- **Confirmation needs evidence** (#852 D): the prompt counts as submitted only
  when the screen shows it submitted: our text above the bottom rows, where a
  line-oriented TUI keeps the submitted line, or on agentterm a new `You:` turn
  in the conversation that shows the prompt's opening. Text that only left the
  bottom, a screen that only changed, or the text in the composer proves
  nothing. Without evidence within 30 s the outcome is unknown: the queue keeps
  the prompt as possibly submitted and never types it again, and the chat
  bridge reports the request as uncertain and alarms on it.
- **agentterm on an agentcloud session**: when the pane runs `agentterm -s
  SESSION` (found through the process whose environment names the pane), the
  session's history is the evidence: a prompt whose submission the screen could
  not prove counts as delivered once `agentcloudctl history` shows an input
  holding its opening, recorded in the agent's `cloud-inputs/`. The chat bridge
  reads that agent's replies from the session's history too, as it does for an
  agentcloud record.
- **Enter under uncertainty**: a leftover that is still identical gets another
  bare Enter, 1 s apart and then doubling up to 4 s, at most 5 presses. Text is
  never pasted twice. If the paste never showed and one Enter changed nothing,
  the prompt stays pending (safe to retry). If our text already sits in the
  last rows when a delivery starts, the delivery presses Enter instead of
  pasting again. A prompt still at the bottom after the fifth press is
  `stranded_prompt`: it stays **pending** (never quarantined as possibly
  submitted), its queue record gains `stranded_at`, `stranded_passes` and the
  text left there (`typed_as`), the drain logs it (a notice the first time),
  and every later drain presses Enter only, never typing it again, until it
  leaves the bottom. Prompts behind it wait rather than being typed on top of it.
- **Second Enter (#1691)**: about 1 s after every typing attempt, on every
  outcome and before the pane lock is released, one extra Enter is pressed
  when the re-read composer is empty (harmless) or holds our own staged text
  or post-type placeholder; it is skipped on approval/permission/picker
  dialogs and foreign drafts. A flush is receipted `submitted by
  second_enter`; the queue record gains `second_enter_at` or
  `second_enter_skipped`. Opt out with `AGENTCTL_SECOND_ENTER=0`.
- **agentterm**: a pane showing agentterm's view of a remote session is read by
  agentterm's input frame at the bottom of the screen, not by stillness:
  `╭ idle ─…` is `idle`, and a spinner with `working M:SS` is `working`. Any
  other label is `unknown`, and nothing is typed under it. A running turn is
  never typed into, because Enter there steers the turn. A composer row after
  `│>` that is neither `send a message to …` nor `write here to steer during
  this turn` is a draft. A delivery is refused with the same wording as any
  other harness (`composer already holds unsubmitted text`), unless the draft is
  this very prompt left by an earlier pass, which gets Enter. One draft is not
  a person's: agentterm takes a late answer to its own colour queries as
  typed keys, so its composer can fill with `]10;rgb:dcdc/dcdc/dcdc\]11;…\`.
  An idle composer that holds only such terminal replies (colour, cursor
  position, status and device attribute reports) is cleared with Ctrl+C,
  agentterm's "clear the input line", and must read back empty before the
  paste. If any other text sits beside them, nothing is cleared and the
  delivery is refused as above. The chat bridge's
  `--stale-composer-clear-after` does not clear an agentterm draft yet.
- **Never into a menu**: no key is sent while the bottom of the screen shows
  numbered options `1.`, `2.` … with a cursor glyph or highlight on one of them,
  a `(y/n)`-style prompt, or any known harness's approval phrase. Our own
  numbered list sitting in the input does not count.
- **watch-agents**: a menu or dialog is an `approval-prompt`. Once the agent
  has been sent a prompt and none is waiting, a screen that stood still since
  the last pass is idle, timed from its last change: with a configured
  verdict line it is a `child-done`, otherwise `idle-no-verdict`. A screen that
  keeps changing counts as working. There is no stall, turn or transcript
  analysis.

Limits: the TUI must accept a bracketed paste (or ignore the paste markers);
one that drops it shows nothing and the prompt stays pending. If an identical
earlier prompt is still in the last three rows, the new one is taken for it
and submitted with Enter instead of being pasted. A TUI whose screen never
stands still (a clock with letters, an animation) never counts as ready.

### Adopt an agent running in a container under a host Herdr server

When this manager runs inside a container and the Herdr server runs on the host,
Herdr reports process IDs from the host's PID namespace. The same numbers name
unrelated processes in the container, so the Python distribution detects this
case (the kernel reports the server's peer PID as 0 through `SO_PEERCRED`) and
never uses those numbers directly. Every process proof for such a pane either
uses a translated, local identity or refuses with `runs outside this PID
namespace`.

A pane is translated only when all of the following hold:

- Herdr reports exactly one foreground process, a `podman exec` or `docker exec`
  whose container argument is this container's full ID or an ID prefix of at
  least 12 characters (the ID is read from the bind mount on `/etc/hostname`);
- Herdr reports a native session for the pane, and exactly one local process
  whose executable or name is that harness holds a file named
  `SESSION.jsonl` or `*-SESSION.jsonl` open (Codex keeps its rollout open);
- that process descends from an exec root (an ancestor whose parent is outside
  the container, never the container's init), and every member of the root
  terminal's foreground group descends from the same root.

The pane's shell is then the exec root, its foreground group and processes are
the local ones, its working directory is the local foreground leader's, and a
pane Herdr shows without a detected agent is reported as the session's harness
while that harness is the local foreground. Adoption, anchoring, readiness,
delivery and stop then pin local kernel identities exactly as for a local pane.
A pane whose session file is not held open (Claude Code, for example), a
`podman run` pane, and host-native panes are refused rather than approximated.

If the harness never reported its session (an exec session that inherited
another pane's `HERDR_PANE_ID` reports to the wrong pane), report it for the
right pane before adopting:

```sh
herdr pane report-agent-session PANE --source herdr:codex --agent codex \
  --agent-session-id SESSION_ID
agentctl adopt NAME --pane PANE --workspace LABEL --cwd /work/project --harness codex
```

Use a Herdr client whose protocol matches the server (`herdr status server`
shows `compatible: yes`) and pass it with `--herdr-bin` on every command.

### Retire a dead adopted record after a restart

After a Herdr restart, an adopted record can refer to a shell generation that
has ended. A stop refusal prints a recovery command when agentctl can prove
that the record's saved harness generation is dead:

```sh
agentctl stop reviewer --retire-dead-adoption --expected-token TOKEN \
  --expected-record-sha256 SHA256
```

Use the token marker, raw record digest and registry from the printed command.
The selector requires a running adopted Herdr record with a stored harness
process identity, and both assertions are mandatory. A live or unverified
generation, a changed record, or an incomplete identity transaction blocks
retirement. The digest is the lowercase 64-hex SHA-256 of the exact
`agent.json` bytes, including formatting and unknown fields.

This recovery archives the original record, saved output and entire queue,
including quarantine, without querying Herdr or changing any pane, tab or
process. It works while Herdr is offline and leaves the original archived
record bytes intact. It is separate from the explicit recovery for records
without a saved shell identity; their selector and proof requirements are
listed by `agentctl stop --help`.

`send` accepts literal text or `--file`. In interactive mode, the instruction is
persisted before submission. The manager waits for native readiness, records an
in-flight barrier, and asks Herdr to submit the text with paste plus Enter. It
requires evidence of a subsequent working state to confirm acceptance.

The default readiness wait is 900 seconds. For a responsive coordinator loop:

```sh
agentctl send reviewer --file /tmp/follow-up.txt --ready-timeout 0
agentctl drain reviewer --ready-timeout 0
```

To steer a Claude Code agent that is busy, `--deliver-while-working` on `send`,
`drain`, `start` and `goal` also
types into a pane that is working, native or behind a root slot relay, and lets
Claude Code queue the prompt behind its current turn. The composer must be empty
first and the submission is verified; a prompt Claude Code never accepts is
taken back out of the composer and stays pending. Harnesses without a follow-up
adapter still wait for idle or done. Codex ordinary follow-ups are delivered
while it is working by default: its adapter verifies a working composer and uses
paste plus Enter, so the active turn can receive the instruction. The existing
empty-composer and at-most-once checks still apply. A blocking question is not a
working composer, even when Herdr's status has not caught up with the screen.
A bare slash command (a proved `--raw-slash`, above) is always idle-gated;
slash-shaped text under a sender header is an ordinary follow-up.

A message that must never block its sender on a busy agent — a coordinator's
notice, a restore's catch-up — goes with `send --queue-only`: the prompt is
durable in the target's queue and the command returns at once with outcome
`pending`, the prompt's ID, its recipient (`agent`, `pane`, and the generation's
`sha256:<12 hex>` token marker), and `receipt`, the `agentctl receipt NAME ID`
command that later says where the prompt ended: delivered (to which pane), still
pending (with its `deadline`), filed failed (with `reached_pane`, whether its
text reached the target pane: `yes` never resend, `no` resend under the same ID,
`unproven` resend under the same ID, which rechecks arrival (transcript and
composer) and requeues only on proven non-arrival, never under a new ID), or set aside (#2874
agentctl-send-pending-no-recipient). Both editions run that receipt, and
`agentctl status NAME --message ID` answers the same document. The
printed field keeps the old `agentctl receipt` spelling, as printed
exact commands do, while prose spells the current
`agentctl adv delivery receipt NAME ID`. A send naming an existing
`--message-id` queues no second copy: it answers the state every
copy of that ID decides together, and a draining send may still
type the one pending copy, or the copy a proven non-arrival
requeued. Every
send that does not end delivered prints the same `receipt`, and the running
`watch-agents` tells a registered sender once about each of its prompts filed
failed, with the same `reached_pane` answer; a filing later transcript proof
reclassifies delivered is told to its sender once as arrived. It is not parked: the running `agentctl adv ops watch`
types it on its next pass (every `--interval`, 60 seconds by default) — at
once for an idle agent, at the next tool boundary for a working Muse or
Claude Code agent — and any later send or `agentctl drain` types it too. A
prompt still pending past `--queue-stale-minutes` (10 by default) is a watch
finding that names the agent and the oldest prompt's age. A
`--queue-only` send naming an existing ID reads the same copies
in the same order as a draining send, but it doesn't drain or
recheck anything: pending answers pending, a decisive filing
errors with its recorded verdict, and a processed record settles
the stale copies beside it. The watcher that
types them is `watch-agents` (the unit teams actually run): every pass drains
each interactive agent's queue and reports `queue_drains`, with a prompt past
`--queue-stale-minutes` keeping the pass not ok; `watch` runs the same drain.
A queue holding only `inflight/` items gets that drain too (#1434
inflight-only-queue-recovery), because recovery runs inside it. An item whose
claimant died is quarantined as possibly submitted and never retyped, a live
claim stays with its owner, and an item whose stamps prove no
input began returns to pending and is typed by the same pass where
no other copy answers it first. Beside a processed record that
claim settles against it, and beside a decisive filing or a
cancelled copy recovery files the set as one record instead of
queueing a prompt that may already have landed, so the same pass
won't always type it. Each `queue_drains` row
names the inflight items the pass found and left in flight, along with what its
drains quarantined and what they reclassified as delivered on transcript
proof. Those figures, typed included, come from the drain results themselves,
so an earlier filing under the same id never counts for a pass that sent no
input. The row also carries each remaining claim's age, the ten-minute bound
those ages are judged against, and why the drain left the claims there
(`check-only`, `drained`, `blocked`, `lock-held`, or `unjudged`). A young live
claim is ordinary concurrent delivery and stays healthy, on a `--check-only`
pass too, since readiness waits come before a drain claims anything and the
submission under a claim runs well under the bound. A claim past the bound
fails its row whatever the reason was, which covers a blocked recovery and a
lock another delivery kept, and a claim the pass couldn't judge at all — a
paused agent, one with no confirmed pane, any other drain error — fails at
once rather than waiting the bound out. `watch` makes that a failing queue
finding naming the ages, `watch-agents` keeps the pass not ok, and neither
calls it stale, so the held-queue notices keyed to a pending age don't fire
for a claim that's simply in flight.
A stale queue held by a refusal that types nothing (an unreadable composer, a
refused recipient check, a draft in the editor; not a busy agent) is also
escalated by `watch-agents`, once per hold, at watcher lock rank.

A chat-bridge prompt that stays pending wedges every sender behind it, so it
never waits without bound (#1372 chat-stale-prompt-wedges-inbox). The bridge
(`adv chat run --stale-prompt-cap`, 10 minutes by default) retries a prompt aged
past the cap with the same read-before-typing checks as
`--deliver-while-working` — empty composer, verified submission, Claude Code
queuing it behind the current turn — and if it still cannot be typed the
owner alarm fires saying the coordinator inbox is wedged by a chat prompt
aged N min, even though the agent is only busy. Before the cap a prompt that
waits only because its agent works is left alone. Any sender can apply its
own cap instead of deferring forever: `agentctl status` reports
`oldest_pending_chat_age_seconds` and `oldest_pending_chat_queued_at_millis`
for the oldest pending chat-bridge (owner) prompt in the agent's queue; both
are absent when no chat prompt waits. Defer behind a pending chat prompt at
most your own cap, then deliver through the bridge's queue or raise your
alarm — do not wait for the prompt to clear on its own. Restore prompts
(`restore-notice`, `restore-imback`, `restore-catchup`, `restore-brief`)
carry supersede keys and per-epoch IDs, so a new epoch's prompt replaces
an earlier epoch's still-undelivered one untyped instead of stacking
after every restore.


A chat-bridge prompt that stays pending wedges every sender behind it, so it
never waits without bound (#1372 chat-stale-prompt-wedges-inbox). The bridge
(`adv chat run --stale-prompt-cap`, 10 minutes by default) retries a prompt aged
past the cap with the same read-before-typing checks as
`--deliver-while-working` — empty composer, verified submission, Claude Code
queuing it behind the current turn — and if it still cannot be typed the
owner alarm fires saying the coordinator inbox is wedged by a chat prompt
aged N min, even though the agent is only busy. Before the cap a prompt that
waits only because its agent works is left alone. Any sender can apply its
own cap instead of deferring forever: `agentctl status` reports
`oldest_pending_chat_age_seconds` and `oldest_pending_chat_queued_at_millis`
for the oldest pending chat-bridge (owner) prompt in the agent's queue; both
are absent when no chat prompt waits. Defer behind a pending chat prompt at
most your own cap, then deliver through the bridge's queue or raise your
alarm — do not wait for the prompt to clear on its own. Restore prompts
(`restore-notice`, `restore-imback`, `restore-catchup`, `restore-brief`)
carry supersede keys and per-epoch IDs, so a new epoch's prompt replaces
an earlier epoch's still-undelivered one untyped instead of stacking
after every restore.
 The
manager the role walk chose is told about an agent's held queue, with the
configured sink and the notice fallbacks after the managers. When the held
queue is the designated coordinator's own, where that notice would wait too,
each local agent with a message held there is told as well, and agent-teams senders are named in the
report's `held` rows (their receipts carry the hold as `held`).

The Rust edition also delivers ordinary follow-ups to a working Muse pane by
default. Muse keeps its editor typeable while a turn runs: Enter there steers the
running turn, and Muse prints the prompt at once as a new user turn above the
editor, while Tab would only queue it until the whole turn ends (and does
nothing on an idle editor), and Esc interrupts the turn. So agentctl pastes into
the empty editor and presses Enter, under the same pinned-process checks as an
idle delivery, and counts the prompt delivered only when that new user turn
shows and the editor no longer holds it. A prompt Muse never takes within the
submission deadline is taken back out of the editor with `ctrl+e`, `ctrl+u` and
`backspace` and stays pending. A draft in the editor, an approval form or panel
in its place, or an adopted pane without its `Auto-review` footer keeps the
prompt pending with nothing typed, and a bare slash command (a proved
`--raw-slash`), which Muse runs at once even mid-turn, waits for idle;
slash-shaped text under a sender header steers like any other prompt. A steer reaches the model at its next step; Muse
may move a long-running foreground command to the background to take it. Only
agents agentctl manages (started or adopted) take Muse follow-ups; a raw pane
target, as `herdr-agent` uses, has no verified Muse editor path and still waits
for idle. The Python edition still waits for an idle Muse editor.

### Input queued behind a running turn (Rust edition)

A follow-up typed into a busy harness leaves the composer, which is what
delivery checks, but it can still wait a long time before the model reads it.
Codex puts it in its `Queued follow-up inputs` block and submits that block
only when the running turn ends; Claude Code holds a queued message until its
next tool boundary; Muse holds a Tab-queued input for the next turn. A turn can
run for days: one Codex lane stayed inside a single turn for 46 h 54 m while
every message sent to it waited in that block.

`status` and `list` therefore add a `turn` object for an interactive agent
whose screen shows a running turn or queued input:

```json
"turn": {
  "running": true, "age_seconds": 168854, "timer_scope": "turn", "tokens": null,
  "harness_queued": 4, "harness_queued_exact": true, "harness_queue": "codex-end-of-turn",
  "harness_queued_oldest_seconds": 140400, "sent_during_turn": 6,
  "agentctl_waiting": 0, "agentctl_oldest_waiting_seconds": null, "undelivered": 6,
  "summary": "inside one turn for 46 h 54 m; 4 inputs queued in Codex's queued follow-up inputs, submitted only when the turn ends; 6 messages typed during this turn, the oldest 39 h 0 m ago"
}
```

`age_seconds` is the turn timer the harness draws (`• Working (46h 54m 14s •
esc to interrupt)` in Codex, `✻ Baking… (12m 4s · ↓ 8.4k tokens · esc to
interrupt)` in Claude Code); Muse's row times the current step, so its
`timer_scope` is `step` and `age_seconds` is null. `harness_queue` is
`codex-end-of-turn`, `codex-next-tool-call`, `claude-queued` or `muse-queued`;
Claude Code shows only a hint while messages wait, so its count is "one or
more" (`harness_queued_exact` false), as does a Muse `◆ Queued input`
heading drawing no item. `sent_during_turn` counts the prompts
agentctl typed after the turn began, and `undelivered` is what is known not to
have reached the model, counting both queues.

A queue block is read whole when it ends near the bottom of the read, however
tall it grew, and the running row above it with it: Codex's two queues standing
together, and Muse's `├` and `└` items with their wrapped rows. A block with
ordinary output under it is an old block and is not revived. What is counted is
exactly what the watcher's stillness mask removes, so a queue that grows by a
wrapped item is not progress. A token counter is a plain decimal; `inf` or an
exponent on screen is no counter, and a negated marker (`non-urgent:`,
`isn't urgent:`, `not really urgent:`) is not urgent input.

The agentctl counts are of proved items only (#3046
turn-state-state-failures), judged by the drain's own item reader. A missing
queue or lane is empty. A lane that is a file, a link or unreadable, a corrupt,
linked or blank item or one with bad delivery attempts, a pipe where an item should be, an
identifier in several phases after bounded second looks while a drain rename
can explain it, unreadable tombstone evidence, and a read cap are named in
`queue_errors` (at most 16, with `queue_errors_omitted` past them) and in the
summary as `queue scan incomplete: ...`, even when every proved count is zero;
the items that can be proved beside them still count. Names are sorted before
at most 2,000 items a lane are read, and processed items pass their file-time
filter before that cap, so old names cannot crowd out this turn's; an
absent or text `queued_at` is placed by file time. Only proved deliverable
input can make the auto-interrupt press Escape, and it is that drain's typed
limit, so an unread rest stays for the next delivery. Turn, takeover,
idle-queue and auto-interrupt findings name an incomplete scan when they fire;
queue errors alone make no watcher episode, and damage beside an idle screen
makes no `turn`.

When a delivered `send` finds its prompt in such a queue, it says so on
standard error and in its JSON (`queued_behind_turn`, `warning`, `turn`)
instead of reporting a quiet success:

```text
agentctl send: queued: lane-a has been inside one turn for 46 h 54 m; the prompt waits in Codex's queued follow-up inputs, submitted only when the turn ends; 5 earlier messages are also undelivered. `agentctl send lane-a --urgent TEXT` interrupts the turn and submits them
```

`send --urgent` delivers now, so nobody drives keys by hand. It types the
prompt even while the agent works, waits up to `--boundary-wait` seconds
(default 60) for the harness to take it at a tool boundary (its queued-input
block empties: Muse steers at once, Claude Code takes queued messages between
tool calls), and if it is still queued, presses Escape to interrupt the turn
and, once the turn has stopped, Enter on whatever the harness put back in its
input box. Codex moves its queued follow-up inputs into the input box when a
turn is interrupted, so Enter submits all of them together with the new
prompt. Both keys go through the same recipient checks as a prompt, under the
agent's lifecycle lock. The JSON gains an `urgent` object: `interrupted`,
`submitted`, `waited_seconds`, `queued_before`, and a `detail` line. Escape
stops a running tool command as well, so `--urgent` is for a turn that is not
going to end soon. Nothing is pressed when the harness holds no queued input, and the
interrupt is refused, with nothing pressed, while an approval prompt shows
(Escape would answer it), while the input box holds a draft (Enter would submit
it with the queue), and for an agent behind a slot relay.

To inspect a question without selecting or submitting an answer:

```sh
agentctl adv delivery prompts reviewer
agentctl adv delivery answer reviewer --option 2
agentctl adv delivery answer reviewer --text 'Use the existing approach'
```

`prompts` prints JSON with `state` and, when recognizable, the question's text,
numbered options, current selection, and any existing draft. The state is
`idle_composer`, `working`, `blocking_question`, `menu_or_picker`, or `unknown`.
It reads the visible screen and uses Shift+Left to reveal a collapsed Codex
question, then verifies and prints the expanded form. Inspection never selects,
pastes, or submits an answer. `answer` also opens a collapsed form if needed,
then answers only if its layout is recognized.

Both editions support default-keymap Codex single-question option and free-text
forms, including asynchronous questions under Queued follow-up inputs. They also
recognize the complete three-option "Approaching rate limits" reminder. Inspect
the visible reminder with `prompts`, then explicitly choose its "Keep current
model" option with `answer --option 2` to retain the model. No option is selected
automatically; the same unchanged-screen and at-most-once submission guards apply.
With `--text`, an option form must offer a visible "None of the above"
entry; the adapter selects it and opens its empty notes editor. Claude Code's
recognized single-question selection form supports `--option`; unknown free-text
and multi-question forms require interactive attention. Its permission prompt
(#2011, a dangerous-operation warning only with `--confirm-dangerous`) and,
since #3088, the exact folder-trust dialog a first launch in a new directory
shows are likewise questions these commands name and can answer when you ask:
agentctl never trusts a folder on its own, no watcher or launch chooses
`Yes, I trust this folder` for you, and a dialog it does not recognise exactly
is refused with nothing typed. A native launch that timed out on that dialog
says so in its error, with these commands filled in; no brief was delivered,
so recover the record (`agentctl adv session promote NAME` when its proofs hold) before
sending one, and answer in the pane itself when the record's recipient proofs
do not hold, as after a timeout that left the pane unnamed. Other pickers are
not answered by these commands, and a hook confirmation is owner-only. Hidden options, multiple questions,
remapped submission hints, and unfamiliar layouts are refused. Existing drafts
are preserved by default. For a Codex free-text form only, an explicit `--text`
identical to the complete visible draft confirms that answer without retyping it.
Wrapped text is joined at visible word boundaries and must still match exactly.
Inspect the pane before explicitly confirming a staged answer; never automatically
repeat an answer whose submission was uncertain. A different draft is refused
unless you explicitly use `--text TEXT --replace-draft` after inspecting the draft.
This opt-in replacement supports only a single Codex free-text form: it clears
once, verifies the same question is empty, then pastes and verifies the exact
replacement before submitting once. A folded paste marker never proves the
answer's contents; use a short answer or a pointer to a file. Failed clears or
changed questions stop without pasting or submitting.

`--option N` uses the one-based number printed on screen; `--text TEXT` is literal,
nonempty, single-line text without terminal controls. Exactly one is required.
Session, workspace, terminal, and pinned process checks remain in force, and
answering shares the exact-pane input lock with `send`/`drain`. Paused sessions
can be inspected, including revealing a collapsed form, but must be resumed before automated answers.

The answer's submit key is sent once. Success requires the form to disappear
into a recognized idle or working composer. A refusal before input exits 75;
an uncertain outcome after input was attempted exits 76 and is never retried
automatically. Inspect the pane before another answer. Answering does not drain
pending messages automatically: run `agentctl drain NAME` when ready. Blocked
`send`/`drain` errors include the visible question and point to these commands.

`agentctl wait NAME` returns when the agent is ready for input again, which for
an interactive agent means its current turn has ended. Read the result with
`agentctl read`; readiness says nothing about whether a longer goal is done.
Some harnesses confirm a prompt by the screen alone: the prompt has left the
composer before the agent visibly starts working. So for 10 seconds after the
newest confirmed delivery, `wait` does not accept an idle state until it has
seen the agent busy. A `wait` started right after `send` therefore waits for
that turn instead of returning at once, and a short timeout in that window
reports that the agent has not been seen working yet.

Interactive timeout arguments accept finite seconds no greater than 31,536,000
(one year). Readiness waits may be zero; working confirmation must be positive.
The startup deadline must be positive and at most 300 seconds. The count options
`--max-attempts` and `--lines` must be between 1 and 1,000,000.

Known-unsubmitted work remains queued. Uncertain submission is quarantined and
is not automatically injected again. `--message-id` gives an interactive
request a caller-selected identity; duplicate IDs are rejected, not interpreted
as permission to execute again. Inspect the saved artifact before deciding
whether a new instruction is needed.

The interactive queue has four durable directories:

| Directory | Meaning | Recovery |
| --- | --- | --- |
| `inbox/` | The request is safely pending and has not crossed the submission barrier | Run `agentctl drain NAME` against the same registry and queue |
| `inflight/` | Submission may have begun; a crash here leaves acceptance uncertain | Inspect the harness; restart quarantines it without replay |
| `failed/` | Quarantined input, with an error record distinguishing invalid input from `possibly_submitted` | Inspect the error and conversation; never automatically replay uncertain work |
| `processed/` | The target's working transition confirmed submission | Await the agent's result; this is not proof of task completion |

`drain` types the prompts in `inbox/` one at a time, oldest first: by the
`queued_at` time recorded when each was queued, then by file name for equal
times. An entry whose `queued_at` is missing or is not a finite number goes
before every timed entry, by file name. `drain` stops at the first prompt that
has to wait, for example because the pane is busy, and leaves that prompt and
every later one in `inbox/`, so a waiting prompt keeps its place.

`send` reports `outcome: pending` with exit 75 for safely queued work and
`outcome: possibly_submitted` with exit 76 for uncertain delivery, including the
request ID and artifact path. Preserve that ID and use `drain` for pending
work. Sending the same task under a new ID creates a second request and can
duplicate work; it is not a recovery operation.

### Expiring, cancelled and superseded prompts

A prompt can lose its meaning before an agent that takes input only when idle
gets to it, such as a "hold" that a later message already lifted, or the
older copies of a periodic notice. The Rust edition adds three more
directories, each created only when first used (the Python edition writes
superseded prompts to the same `cancelled/`, created on first use):

| Directory | Meaning |
| --- | --- |
| `inbox.v2/` | Pending prompts that may expire, and proved `--raw-slash` commands; drained together with `inbox/`, oldest first |
| `cancel/` | Tombstones: `cancel/ID.json` asks every drain not to type prompt `ID` |
| `cancelled/` | Prompts set aside untyped, with `cancel_reason` `cancelled`, `expired` or `superseded` |

```sh
agentctl send worker 'Hold the release' --message-id hold-1 --ttl 3600
agentctl adv delivery cancel worker hold-1 --reason lifted
agentctl drain worker --deadline 40 --lock-timeout 10 --max-items 1
```

`send --ttl SECONDS` records `not_after` (a Unix time in milliseconds) and puts
the prompt in `inbox.v2/`. `send --supersede-key KEY` names what the prompt is
the latest word on, within the target's queue: queueing it sets aside every
still-pending prompt with the same key untyped (`cancel_reason` `superseded`,
with `superseded_by` naming the new prompt, also listed in the send output's
`superseded`), so a periodic notice that piled up behind a busy agent is
typed once, in its newest copy. The replacement takes its own fresh place at
the back of the queue; prompts already inflight, processed or failed are
never touched, and neither are prompts a drain already pasted into a
composer. A key is 1–255 bytes with no control characters, compared byte for
byte; one key per request, lane or check (for example
`status-request:lane:abc123`). It composes with `--ttl` and conflicts with
`--urgent`. The Python edition honours the key within the classic `inbox/`
it writes, and it won't drain, send or queue a caller's work at all
once a queue holds `inbox.v2/` work, agentctl's own internal items apart,
as below; the Rust edition routes keyed prompts to `inbox.v2/` like
`--ttl`, and its enqueue supersedes keyed prompts pending in either inbox.
Agentcloud sends refuse both flags, as they journal at once. Writers can't
put `not_after` on an ordering item (see "Delivery order" below): enqueue
refuses the combination in both editions, and the shared queue's lane rule
refuses it too.

`agentctl adv delivery cancel NAME ID` is the Rust edition's verb alone.
Python has neither cancel nor the failed acknowledgement below, though it
honours a release stamp or a cancelled copy another drainer left, and it
refuses a queue with a tombstone still waiting — one that's spent
blocks nothing, as below. The verb writes the
tombstone without waiting for any lock, so it works while a drain waits for
a busy agent, and an incomplete revive or rename journal doesn't fence
it either, which takes the cases below. It reports `outcome` `set_aside`, `pending`, `unknown`
(no such prompt yet; one that arrives later is set aside too), `inflight`
(a drain has taken it and may be typing it), `too_late`, or
`already_cancelled`. An ordinary pending prompt with the lock free moves to
`cancelled/` at once, which is `set_aside`; `pending` means a drain holds
the queue, or a raw slash command typing may already have reached stays
even with the lock free, and the next drain sets an ordinary prompt aside
while filing that command `possibly_submitted`. `too_late` covers a
processed prompt and an ordinary failed one, since neither can be taken
back. A failed or archived barrier is the exception, because it's still
holding its queue: cancel returns `set_aside`, and the copy stays where it
was filed, in `failed/` or its `failed-archive-*/` directory, gaining
`delivery_order_released_at` and `delivery_order_release_reason` rather
than losing its stamps to a move. Its receipt still says failed. A holding
filing is released beside any other copy, too, since older queues may
already hold that shape — an archived barrier beside the `processed/` copy
an older resend reclassified used to answer `too_late` and hold for good,
while a released filing beside a processed copy holds nothing and stays
`too_late`. A pending or in-flight copy beside the filing keeps its
tombstone, because the tombstone is what stops that copy, and the filing
still takes the release, so setting the live copy aside can't let the
barrier hold again afterwards. Cancel tries the lock without waiting for
it, and with the lock free it records the held stamp below while the
barrier still stands. When the lock is contended that cancel answers
`pending` and leaves the tombstone, which the gate honours at once; the
next Rust pane drain or wrapper scan moves the release onto every failed
copy, stamps the work queued by the tombstone's own time, and removes the
tombstone unless a live copy still needs it. `queue retire --dry-run`
judges a named failed barrier the same way, as `would_retire` in
`failed/`, in a dated archive and beside a processed copy, with an
in-flight copy beside it still reading `inflight`. Just before it
types each prompt, after moving it to `inflight/`, a drain checks for a
tombstone and for a passed `not_after`, and moves such an ordinary prompt to
`cancelled/` instead; a `send` whose prompt was set aside fails with that
reason. Drained results list set-aside prompts under `cancelled`. A
cancel reason keeps at most 2,400 bytes wherever it lands — the
tombstone, a barrier's release stamp, or the set-aside detail — cut on
a character boundary with a `… [truncated]` marker rather than failing
the cancel, because stopping the prompt is the point and the reason is
a note beside it. `queue retire --reason` takes the same bound through
the same primitive. The bound sits above every reason a caller can
validly build, so it only ever cuts an operator's unbounded note: chat
retire is the longest, with an author validated at 200 bytes and a
reason at 2,000, and its tombstone prefix makes at most 2,238 bytes
altogether, which survives whole.

A tombstone waits only while it still has work. Both editions judge
one live, while a pending or in-flight copy stands; failed-barrier,
while a readable barrier filing stands in `failed/` or a dated
archive, its released stamp notwithstanding, since only a Rust drain
or wrapper scan settles that release; spent, when only processed,
cancelled or ordinary failed copies stand; and unknown, when no
directory holds the identifier yet. A spent tombstone refuses
nothing: Python's lane check counts only the ones that aren't spent
and stays read-only, so a queue-only send leaves it standing, and the
next drain that reaches the sweep removes it under the delivery lock,
the wrapper scan included. Setting an item aside likewise consumes
the tombstone only once it's spent — expiry, a supersede and
retirement in both editions, the archived sweep in Rust — so one
copy's ending can't take a tombstone another copy still needs.
Python still doesn't settle a failed-barrier tombstone, because
nothing there writes a release stamp; that queue needs a Rust drain,
which records the held work's exemption from the tombstone's own
time, stamps every failed copy, and removes the tombstone once no
live copy needs it.

Older queues may hold several copies of one identifier, and they're
not only hand-made: recovery that returned a clean claim beside a
filing, or an older requeue, could leave a pending copy of work
that's already typed. Every decisive step therefore reads every
copy rather than moving the first one it finds. Both editions merge
them into the record that can only get more careful: typing stamps
and possibly-submitted flags join, attempt counts take their
maximum, the latest operator release stands with its own reason (a
tie keeps the first copy), the earliest queueing and held stamp and
a writer's earliest bound survive, and the reach verdict keeps the
answer that bars the most, so a claim's paste stamp outranks a
filing's proven non-arrival. Copies that disagree on the prompt
itself aren't one prompt. That covers the identifier, the text, the
original text, the delivery order, raw-slash provenance, and a
`send_kind` both copies carry, since two producers aren't provably
one prompt; a kind only one copy carries wins over an absent or
`null` one, because an older writer may not have stamped it,
and `typed_as` isn't identity, since a batch legitimately changes
what one typing carried. A copy whose own `id` names a different
prompt than its file name refuses too, while a missing `id` stays
allowed and the file name wins. That refusal needs a set to judge,
though, and it's worth saying plainly because the lone case doesn't
meet it. A lone misnamed pending item, with no other copy or tombstone
beside it, keeps its established drain path in both editions and types
under the document's own id, since the claim asks about duplicates by
presence first and a lone item's bytes are the record. The readers
that answer a named id ask differently: a resend and a receipt read
the copies for that id and error on the mismatch by name. Those
refusals name the field or
the copy and every path that matters, with nothing written or
moved, so inspect the copies and remove the one that isn't this
prompt. An unreadable duplicate beside a readable one refuses the
same way, while a lone torn filing stays forensic material and a
lone pending item keeps its established path.

The claim is where that judgement has to happen, because proof and
recovery alone came too late to stop a pending duplicate typing. A
pane drain in either edition judges the whole set at the item's own
turn, before set-asides, the gate, pacing or the attempt bound, and
again on the reloaded item after a readiness wait, attempt count
included, since a copy that arrived while the lock was dropped can
have spent that count; the wrapper
judges duplicates in its scan and again under the lock at claim
time, batches included. The order is one order everywhere. A
processed record with no claim in flight settles the set against
itself, held work taking its stamp first, and types nothing. A
tombstone or a cancelled copy retires it next, which is what keeps
the Rust cancel the escape beside a filing, although in Rust a raw
slash command typing may already have reached still files possibly
submitted rather than reading as untyped. A claim in
flight, or a decisive filing, holds just that item, and the drain
result names the first duplicate hold still pending among the prompts
it selected as blocked
instead of claiming the queue delivered around it. Both editions
rescan those selected paths when a limit, a deadline or a refusing
pane stops the drain before the held prompt's turn, so an ordinary
blocked pane can't hide the filing behind the first prompt from a
watcher reading the blocked reason. The reason that stopped the drain
keeps its place, the hold stands behind it and ahead of the delivery
gate, and the rescan only reads, so a torn set behind the refusal
neither errors that drain nor hides the holds behind it. Work the
drain wasn't asked to take stays out of its answer, a Python start's
`stop_after` included. Other work may
pass an ordinary hold, while the barrier gate below still holds
behind a holding barrier. The hold says what to do: wait for the
claim and drain again, or resend under the same id to recheck
arrival, or cancel with the Rust verb.

Decisive has an exact meaning here, and the safe case matters as
much as the unsafe one. Any copy in `failed/` itself decides it, and
so does a barrier in any filing, released or not, because a drain
mustn't invent the requeue only a same-id resend's proven
non-arrival may make. An ordinary dated archive decides it only
where the merged filings are unsafe: an attempt-bound error, a
proven or unproven reach verdict, or typing that may have reached
the prompt without a proven non-arrival beside it. A safe ordinary
archive alone — proven not to have arrived, or blocked with nothing
typed — doesn't bar a fresh pending copy. That copy types, its
pending copies merged without importing any filing stamp, and the
delivery consolidates the archive away. Two pending lanes merge the
same way in Rust, into `inbox/` where the item carries a delivery
order and into `inbox.v2/` otherwise, so a two-inbox prompt types
once rather than erroring after delivery; a merged ordering item
carrying `not_after`, a supersede key or raw-slash provenance
refuses by name instead, since writers can't put those on an order.
Python still won't drain `inbox.v2/` at all, and a copy that lands
there between its lane check and the claim refuses the same way. A
batch candidate with any other copy or a tombstone ends the batch,
batch, because its own turn is where the set gets judged. Expiry judges
duplicates too, once per identifier: an aged copy of typed or filed
work isn't relabelled expired, a processed record settles it for
the drain to count delivered, and only a clear canonical copy faces
the bound. Clear doesn't mean untyped by itself, either. Both editions
read the one typing-evidence list — the `possibly_submitted` flag
alone, `typing_began`, and every paste, key, prompt-written, stranded,
second-Enter, `typed_as` and paste-label stamp — so a clear copy beside
a safe archive that carries any of it stays pending for the claim,
rather than ending "never typed" on the archive's word alone.

Recovery, delivery and proof all use that settlement, and recovery
judges the copies before it rewrites anything. That order is the
point: stripping a claim's tracking stamps first meant a refusal
left an operator who removed the wrong filing, exactly as the error
instructs, with a quarantine where the claim could have gone back
as stranded. A torn or disagreeing set now refuses with the
in-flight bytes identical, and an unreadable claim beside other
copies refuses by name for the same reason, while a lone torn claim
keeps its raw quarantine. A processed copy settles the claim
against itself rather than filing beside it, so recovery no
longer leaves that claim's processed barrier holding and that prompt
counts as neither recovered nor quarantined. Recovery by itself still
leaves a processed barrier with no claim standing, though; the drain
and wrapper scans below are what settle that shape. Otherwise an ambiguous,
untracked, ordinary or stranded claim consolidates with `failed/`
and every dated archive instead of refusing its destination on
every drain, a cancelled barrier included, whose tombstone and
release stay. A Rust claim whose stamps prove no input began, a
stranded claim, and a wrapper input the transcript proves unread
all stay for recovery beside a decisive filing, a processed record
or a cancelled copy, since this claim's own stamps don't answer
what the other copy may already have typed; a safe archive doesn't
bar the return, and a claim that does return merges with the copy
already in its lane, stranded stamps included. The wrapper judges
the set before it rewrites a received input too. At the start of a
pane drain and in the wrapper scan, a failed barrier a processed
record already answers settles as well, released or not and target
or none, because a headless queue runs no proof scan and an
unresolved pane proves nothing. A confirmed
delivery removes the filing, pending duplicate and cancelled copy
beside it, in pane drains and the headless wrapper alike, and an
in-flight copy other than the one settling refuses it, because a drain
may be typing that copy now. The drain's proof scan instead skips a
live claim and waits for its drain. Before a delivery consolidation
removes anything, it stamps the pending work a settled barrier held,
since the tombstone or cancelled copy proving that hold is exactly what
the move deletes; a tombstone recording no usable time counts as now.
Only when the processed record alone stands does the state check consume
a spent tombstone, so a copy that arrived meanwhile keeps its tombstone
and live, failed-barrier and unknown tombstones stay. A lone delivery
still moves without a reread, because a drain may have written a stamp
JSON can't read back and a rename never cared. Withdrawal, which is
agentctl's own Rust primitive rather than a verb, judges and removes
every pending copy after stamping the held work, since withdrawing a
barrier leaves no artifact behind.

An incomplete revive or rename journal is no reason to refuse the
cancel, because the cancel is the escape those journals name for a
teaching filed failed in the queue a revive just published: cancel
it, then rerun, and the rerun finishes without it. A published
revive — the readable record already carries the journal's new
token, whatever the phase says — and a rename whose directory
already stands under the new name take no lifecycle lock at all, so
a running rerun can't defer them; the delivery lock is still only
tried, as above. Every other state, both journals together included,
only tries the lifecycle and identity locks and re-reads the
journals and the record under them, so a crashed revive before
publication or a rename before its move cancels normally. A busy
lock defers the cancel by name instead, an operation that's running,
a higher-ranked waiter or a layout move alike, and nothing was
cancelled: rerun this cancel once that command ends. Between archive
and publication there's no readable live record to cancel in, so the
verb refuses that state by name and recreates no agent directory,
queue or tombstone; rerun the revive first. The journal sets parse
whole, so an invalid journal anywhere in the registry refuses
outright. A switch or replace journal alone never fenced the cancel
and still doesn't, since the verb consults only the revive and
rename sets; they matter here where a revive or a rename stands
beside them.

Acknowledging a failure is a different thing from releasing one.
`agentctl adv delivery failed ack` (Rust edition) is tidying only: it moves
the filing to a dated `failed-archive-*/` directory so no digest names it
again, and an archived barrier holds exactly as it did before. The ack
doesn't release anything; `agentctl adv delivery cancel` does.

There's no requeue verb, so don't go looking for one. Sending the same id
again rechecks arrival and requeues only on proven non-arrival. The
recheck reads every filing copy merged, dated archives included, so an
archive's typing stamps decide beside a blocked `failed/` copy, and its
verdict lands on the canonical copy with the duplicates it absorbed
gone. Deriving `failed/` from the identifier alone used to duplicate an
acknowledged barrier, and carrying one filing path then fixed a lone
archive without fixing copies that already existed: a resend could still
leave an archive holding beside a processed record and a receipt saying
delivered. There's no multiple-phase limit left in either edition's
resend or receipt, either, and that scope matters. The shared queue's
single-phase lookup (`message_artifact`, and `message_state` and
`settled_message` over it) keeps its own contract and still errors
with no paths when an identifier stands in several ordinary phases, or
when its document's id isn't its file name. Callers that have to answer
duplicates read the copies themselves instead of asking there, which
is why agent-teams, whose queue work asks that lookup, still meets the
limit. Rust's resend used to refuse any two ordinary phases with no
paths and
no remedy, while Python took whichever phase sorted first, so a
pending copy could outrank the filing beside it. A resend now reads
every copy and answers in one order: a claim in flight, a processed
record, a decisive filing, a cancelled copy, and only then pending.
Ordinary dated archives alone stay acknowledged whatever their
stamps say, since `failed ack` is tidying and a fresh send under that
id is the established flow, while a pending copy beside an unsafe
archive answers failed and one beside a safe archive answers
pending. Proof moves the whole set, and a requeue on proven
non-arrival heals a held pending copy into the one pending prompt
rather than refusing it, because that proof is exactly what makes
typing it safe. A claim in flight, a processed record or a cancelled
copy still refuses the requeue by name, with every such path in the
error, since each contradicts the proof in its own way. Agentctl's
own internal work counts any filing here, a safe archive included,
because an acknowledged teaching isn't absent and queueing it again
would leave two of them. A processed record beside a holding archive needs no
transcript look at all, since it already proves the delivery, so the
drain's scan, a delivered resend and agentctl's own internal work settle
the stale archive. That scan judges every copy before it rewrites
anything and lets a failed settlement reach the drain; it used to rewrite
an archive as queued, drop its possibly-submitted flag and swallow the
transition's failure, after which no later scan would even try it.
Transcript proof reclassifies the filing as delivered instead, which
belongs in any list of the ways a prompt can end, while a prompt that
reached the pane or whose arrival can't be proved stays failed.

An attempt-bound filing never qualifies for that requeue, and that's in
the code now rather than only in these words: the recheck won't return
proven-not for one, and the requeue itself refuses one as defence in
depth. Transcript proof can still reclassify it delivered and a composer
holding the prompt still proves arrival, so those filings are proven or
unproven, but no later look proves non-arrival, because the look judges
the latest attempt and an earlier one may have typed what it can't see.
The bound means an `out_of_attempts:` filing, or a possibly-submitted one
whose recorded attempts reached the default bound; a never-typed filing
at the same count — blocked passes, a malformed order — isn't one, since
nothing of it was typed and a resend stays safe. Its receipt says that
plainly where arrival isn't already proved: a same-id resend can only
reclassify it delivered on transcript proof, never requeue it, and never
send it under a new id. Beside a journal the sentence waits for the
rerun, as the ordinary sentences do, because a resend still loads first
and refuses. The Rust cancel above is the guaranteed escape from a
barrier that won't clear.

The same `agentctl adv delivery cancel NAME ID` withdraws a queued headless
turn by its queue
message ID, with no live wrapper needed and a paused agent included. A
running turn does not hold the delivery lock, so the usual outcome behind a
busy turn is `set_aside`; the other turns keep their order, and no position
is stored, so status counts the remaining files and the console names a new
line's position from them. A `pending` outcome usually means a short claim,
scan or recovery held the lock; a raw slash command typing may already have
reached, in a mode-changed or copied queue, is the exception above. Either
way a count can include the tombstoned file until the wrapper's next
scheduling scan files it. Headless `inflight` has crossed the delivery
barrier and may already be written to the wrapper's harness. There is no
harness-side recall, so cancel never claims that turn was withdrawn. If the
harness drops it before the model starts it, or provably unread recovery
returns it to its lane, the tombstone sets it aside at the next scan.
Wrapper-start recovery also sets aside an item whose stamps prove no write
began. A written item whose delivery is ambiguous, because the harness
queued it or the transcript gives no verdict, and an untracked item,
quarantine as `possibly_submitted`, never as cancelled untyped. If it starts
instead, a later cancel is `too_late`. Cancel reaches a filed headless
barrier just as it reaches a pane's, which matters more here, because a
headless lane has no same-id path that rechecks a failed item or requeues
it. Quarantine isn't an ending for the queue, either: recovery changes an
in-flight barrier to failed, and the queue stays held until a cancel or a
valid release ends the hold, with a different pending sequence 0
still going before a failed sequence 1; a pending copy of the
failed barrier itself ranks as the filing, so it can't type past it.

`drain --deadline SECONDS` bounds the waits before typing, and Rust
starts no prompt past it. Python has no loop-head stop: its lock waits
attempt before they check the deadline and readiness keeps a
zero-length probe, so free locks and an idle pane can still type past
it, a send included, as the deadline paragraphs below spell out. A
prompt being typed is never interrupted either way. Rust's `--max-items
N` types at most N prompts, and its `--lock-timeout SECONDS` gives up with
exit 75 and nothing typed when the queue's delivery lock or the host-wide
target lock stays held that long. Work a limit leaves unexamined stays
pending.

A prompt for an interactive agent is typed through one Herdr call, and the
system refuses a single argument over 128 KiB, so `send` refuses a prompt over
120 KiB (the sender header included) with exit 2 and queues nothing. Over 16
KiB it warns on standard error: every harness shows a paste that long
collapsed (`[Pasted text]` in Claude Code, `[Pasted Content]` in Muse and Codex)
and Muse caps it in its transcript, so for long material write it to a file and
send a short prompt that names the file. Headless and agentcloud agents take
their prompts another way and have neither limit.

Rust gives every `send` and `drain` to an interactive agent a hard
deadline, counted from its start, that also bounds the wait for the agent's
own lock: a send that has not typed its prompt by then exits 75, leaves the
prompt pending (or, if the agent stayed locked the whole time, queues
nothing) and releases every lock, so it is safe to send again, and a drain
starts no further prompt past it. The deadline is `--deadline SECONDS` on
the call, else `send_deadline_seconds` in the registry's `settings.json`,
else 600 seconds. `settings.json` is read tolerantly: keys a build does not
know are ignored, and an unusable file or value falls back to 600 seconds
with a warning. The same file holds `direct_report_cap`, with its own
tolerant reading and fallback; see "The direct-report cap" above.

Python's `--deadline` is narrower, and it doesn't read
`send_deadline_seconds` at all. The call's value, 600 seconds by default,
starts its clock before the first lifecycle lock, but it doesn't bound
that wait or a later attempt's, which poll with no total bound while another
operation holds the agent. A managed send or drain holds no lock between
its locked attempts, and each attempt gets what's left of the deadline
for a held delivery or pane lock beside a zero-length readiness probe,
but each lock wait attempts before it checks and the drain doesn't stop
at its loop head.
Free locks and an idle pane's zero-length probe can therefore type a send
or a drain prompt past a deadline that has already passed. A probe refusal
isn't pending by promise, either: the drain asks the set-aside reading
first, so a tombstone, a cancelled copy or a deadline it had already read
settles the prompt, and then a permanent block on ordinary work — a dialog
on a blocked pane, say — can file it failed once the settled passes reach
their bound. Busyness stays pending, as a refusal below that bound does.
Don't treat a Python deadline as a promise that nothing types or files
after it, and use Rust where that promise is the point.

In both editions, while the pane is not ready, a managed send or drain
holds no lock between attempts: it queues the prompt and checks readiness
under the locks, then releases them and looks again every half second,
retaking the locks for a new ready-looking state, housekeeping, or one
final attempt, until the pane is ready or the smaller of `--ready-timeout`
and the deadline has passed. Work the queue itself holds — a barrier or a
duplicate copy — isn't a readiness wait, so a drain only that hold stopped
returns at once rather than polling the pane; the hold adds no wait of its
own, though busy work beside it that can still type keeps the loop polling,
as does a composer-unreadable refusal in Rust.
Likewise a typed prompt whose paste a verified harness (Claude Code, Codex,
Muse) has not drawn within 10 seconds is not waited for under the locks: it is
reported `stranded_prompt` (`late_paste`, with what the composer showed),
stays pending, and the locks are released. Later passes press Enter on it once
it shows, never typing it again; one that has not shown 5 minutes after it was
typed counts as lost and is typed again. A sender cancelled before it typed
anything (its deadline ran out behind another sender, say) leaves its prompt
pending to be tried again, never set aside as possibly submitted.

```json
{"send_deadline_seconds": 300}
```

The deadline never cuts a prompt already being typed: the paste and its
verification finish first, bounded by the delivery's own timeouts, so a
deadline cannot leave a prompt half-typed and filed possibly submitted.

Every send ends in a definite state its sender can read (#2874
agentctl-send-pending-no-recipient). `agentctl adv delivery receipt NAME ID` runs in both
editions, through the same reader as `agentctl status NAME --message ID`,
and it says delivered (with the pane, the `proof` that decided it — `harness_transcript`, `native_goal`, `screen` or `lifecycle`, #3160 delivered-transcript-proof and #3180 codex-goal-pending-retype — its evidence words, and `transcript: proved` only for the first kind), pending
(with its deadline and transmission details such as the recorded recipient
generation), held (with the reason and, for an ordering item, a null
deadline rather than an invented one, since writers can't set one),
inflight,
failed (with `reached_pane`: `yes`, `no`, or `unproven`) or cancelled.
Copies answer in the resend's order — a claim in flight, a
processed record, a decisive filing, a cancelled copy, then pending
— with one difference worth knowing: dated archives alone still
answer failed and acknowledged here, where a resend treats ordinary
ones as tidied away. A safe archive beside pending work is pending,
because the drain will type that copy, while an unsafe one is
failed, and a pending answer merges only the pending copies. A
failed answer merges its filings first and then the other copies, as
the recheck does, so an archive's stamps can't hide behind a blocked
`failed/` copy; copies that disagree on the prompt itself, or a copy
naming a different id than its file, error by name instead of
answering from whichever one sorted first. The receipt changes
nothing, so it won't settle the set it just judged.
A stopped agent's prompts answer from its newest archived generation,
held copies included, unless a rename or revive journal still stands
for the name. Between a revive's archive and its publication the
rerun is about to carry that very queue forward, so an archived copy
can't answer for it: both editions error instead, naming the journal
and its rerun (exit 75, an error document rather than a receipt under
`--json`), and `status NAME --message ID` takes the same path. A
switch, replace or restart journal alone isn't consulted there. Where
the archive does answer, the reason still names the order the copy
waited on, and the resend advice says no live drain will settle it.
Nothing live survives into that receipt, the held reason included,
because nothing could act on it — an archived copy carries no
deadline, an in-flight one doesn't claim a drain is typing it now, a
malformed head isn't promised a drain to file it invalid, and a filed
barrier offers neither a cancel nor a same-id recheck against an
agent that no longer exists, only the reach verdict the filing
recorded. The
editions don't read the same lanes, and a refusal says which one can.
Rust reads interactive queues, headless wrapper queues — a teaching
waiting on its slash, and everything behind an in-flight barrier, read
`held` there just as they do in a pane — and cloud journals. Python
reads interactive and tmux queue directories and refuses a wrapper or
cloud record by name, pointing at the Rust edition, while a turn-runner
lane gets a different refusal, because its turns are numbered and carry
no message id for a receipt to name. Python judges the newest archive
the same way, so an agent that has since become a wrapper lane won't
answer from an older interactive generation. A prompt whose head of
queue is blocked for good (a foreign draft, a dialog, a missing pane, a
refused recipient, a binding mismatch) is filed failed, reached `no`,
after `BLOCKED_PASS_BOUND` (3) consecutive drain passes recording the
same permanent block with the screen settled between them, so the
prompts behind it proceed; a merely busy lane never files for busyness,
and an ordering item never files this way at all, for the reason
"Delivery order" below gives.

The attempt bound is a pane rule, not a wrapper one. A pane drain whose
call bound is at least the default of 3 files any prompt whose recorded
attempts reached it, ordering items and, now in Python too, ordinary
prompts included. Filing ordinary work lets the work behind it continue,
while a filed barrier goes on holding its queue. A smaller per-call budget
doesn't file anything: the prompt stays pending and that drain stops,
leaving the next ordinary drain to judge it, with the result saying
pending and naming the count rather than reading delivered. Both
editions ask twice through one shared bound judgement, at the item's
turn and again on the document the reload merged after readiness, so
a copy arriving during the unlocked wait with a spent count can't
bypass the bound or start a batch. That still isn't the answer the
same document standing at its turn would have got, because the sites
order the delivery-order gate differently in both editions. Expiry,
where that drain runs it, and the turn ask the set-aside reading
before the gate. The reload remembers a retirement from the claim
judgement and asks that reading for it after the count parse and
before the gate, but a deadline alone meets the gate first there. A
spent, expired document with a malformed order therefore expires
standing and files malformed when the edit lands during the wait,
while a spent, expired document the gate holds expires standing and
stays pending on the reload. The claim judgement comes before all of
that for a readable set that reaches it, so a processed record still
settles its copy and a decisive filing still holds one pending. Which
copies reach it splits the editions, as the damaged sentences below
say; Rust's untypable raw-slash filing also keeps its precedence at
the turn and the reload.

A retirement falls through that judgement to the count and then the
one set-aside reading at the turn and the reload alike, so a tombstone
keeps the operator's own reason, a cancelled copy outranks it, and a
count that isn't a count quarantines the raw bytes before either
words can settle the prompt. A passed or invalid `not_after` in
`inbox/` doesn't refuse selection in Python any more. Where the claim
judgement leaves it clear, a clean standing copy the expiry pass
reaches ends expired there, its count unparsed. A copy that reaches
its turn instead — one carrying typing evidence, or any copy in a
drain that doesn't run expiry, the slash start's brief drain included —
meets the count parse before the reading, so a count that isn't a
count quarantines the raw bytes and a readable count lets the deadline
end expired before the gate. Python's
other selection refusals stand, though: work in `inbox.v2/`, a waiting
tombstone, an `inbox/` `raw_slash`, and a valid future hand edit in
`inbox/` still refuse the queue whole, since writers put a real
deadline in the second lane. Future means a whole number of unsigned
milliseconds within 64 bits; a future float or a larger integer is
invalid, not future. Once a readable count lets a deadline reach the
attempt bound, it wins spent or clear — the prompt goes aside
`expired` in the reading's words and work behind it goes on, a barrier
set aside this way holding nothing, rather than filing possibly
submitted, stopping pending under a smaller budget, or typing a clear
prompt too late. A null or future deadline is no deadline, and equality
has passed. A readable value that isn't whole unsigned milliseconds
expires as invalid where the reading reaches it. A document the reader
won't read at all — a lone surrogate, or nesting past its bound — gets
the torn file's answer at its own site, which isn't one ending
everywhere: a lone standing prompt quarantines its raw bytes intact at
its turn with later work going on, and a scan that skips what it can't
read skips this too. A duplicate splits the editions. In Python a
damaged copy in a judged duplicate set errors with nothing moved,
because its drain judges the copies before it loads the pending one
alone. Rust's pane drain isn't that answer in general: its turn loads
the pending copy first, so a damaged pending copy beside a processed
record alone quarantines raw before the judgement sees the set, while
a damaged other copy beside a readable pending one still errors in
both when the judgement reads it. A tombstone that won't read says
nothing in the reading,
so a prompt with a readable count and no cancelled copy settles
cancelled with no detail rather than stranding in flight; an invalid
count quarantines first, and a cancelled copy answers "already retired"
instead. Outside the drain the same care holds without parsing what
isn't a prompt: a revive carry copies tombstones and failure sidecars
as their exact bytes and reads the prompts through the queue reader,
while the archived-queue sweep skips what that reader won't read, in
flight included, guards the notice row for a field the reader
accepted, and keeps a row only where its filing succeeded. A torn
or deeply nested item in those lanes therefore raises out of
neither, and a directory planted at a sweep destination costs
its own item, a sidecar that can't be written
not unfiling the item beside it. In Python the publication is the
line: a directory fsync that fails after the replace, or a source
that can't be unlinked from a read-only lane, doesn't drop the
row, since the item is filed and nothing sweeps the archive again
on its own. Rust rewrites the source in place first, so a
read-only lane fails there before anything moves. Both editions
let the notice that follows fail, too: a file, a directory or a
read-only directory in the way of `.stranded-notices` or the
coordinator's inbox, or a coordinator name that resolves to no
one directory, loses the notice rather than raising out of an
archive the rename has already published.

A wait isn't a promise that every deadline ends expired, either. A
readiness refusal judges the document the drain read before the wait,
so a deadline it already read and that passed meanwhile ends expired,
while a hand edit that landed during the wait isn't seen there and
the stale document's write-back can land over it. An occupied claim
lock likewise returns a prompt with a deadline alone to its pending
lane in both editions, for a later drain to judge; Python does settle
a retirement there in the tombstone's words. The not-staged return
does ask again, before it counts a permanent blocked pass and, where
that count didn't file, again after reading the settled screen -- Rust
asks both times before the count -- so a deadline that passed during
typing ends expired rather than filing at that bound, while one that
lands during the screen read itself still loses to a filing there; a misroute that
still has a retry left asks before it returns the prompt to pending. Two more `settings.json` keys
bound the states that still wait for an ending, and transcript proof
belongs beside them, since a filing the transcript proves arrived ends
delivered rather than failed:

- `pending_expiry_seconds` (default 21600, six hours; at most seven days): a
  prompt that waited this long after `queued_at` without ever being typed is
  set aside in `cancelled/` as `expired` by the next drain or watch pass, even
  behind a blocked head, and its registered sender is told it was never
  typed, so sending it again is safe. A prompt's own `--ttl` wins when set.
  A prompt an earlier pass typed (stranded in the composer) is never set
  aside this way, and neither is an ordering item or ordinary work a barrier
  is holding or has held: a lane that stayed paused or blocked past the bound
  would otherwise lose its teaching, or the work waiting on it, and then
  drain what's left untaught. That exemption is durable rather than a fact
  about the current gate. A drainer stamps `delivery_order_held_at` on the
  pending ordinary work a standing barrier holds before recovery, a
  tombstone, expiry or typing can settle the barrier, so cancelling it, a
  priority or limited drain, and a blocked pane after the teaching lands
  can't let the next drain expire work whose receipt promised no deadline.
  Work queued after the release was never held and keeps its ordinary
  bound. A queue whose barrier settled under a build that wrote no stamp
  still keeps the work it held. Expiry and the receipt share one helper
  for that question in each edition: the stamp, or work queued no later
  than when the latest barrier settled — delivered, cancelled, or a
  released filing and its tombstone. Expiry asks it only for work it would
  otherwise set aside and stamps that work then, while a receipt asks it
  before promising any deadline, pending, in flight and journal-held
  alike. Python's scan reads a tombstone as a tombstone there, since the
  item loader used to refuse every one for carrying no text, and an
  overflowing stamp can't crash its drain. A barrier an older build
  withdrew or deleted leaves no artifact for either of them, though, so
  unstamped work behind that gap still expires. Only a number is a
  stamp, as with the release stamp. A valid `not_after` on ordinary held
  work still ends
  it, because that deadline belongs to the prompt itself. Writers can't set
  one on an ordering item; a hand-edited valid value is a damaged shape, and
  expiry and the receipt still honour it rather than pretending it isn't
  there. It's a pane bound, though: the headless wrapper honours an item's
  own `not_after` and nothing else, so ordinary pending wrapper work
  carries no deadline in its receipt rather than this one. Duplicates
  don't change that bound: expiry judges each identifier once, an aged
  copy of typed or filed work isn't relabelled expired, and only a
  clear canonical copy can end this way, lone prompts included in the
  typing test. Any typing evidence at all bars that pane expiry, the item's own
  `not_after` included, because the cancelled detail is exactly what
  tells a sender a fresh send is safe.
- `queue_stale_seconds` (default 600): a prompt still pending this long is a
  watch finding, and its registered sender is told once that it is still
  pending, not typed, and why its last attempt stopped.
  `watch-agents --queue-stale-minutes` overrides it.

A queued prompt is HELD, never typed, while its recipient's generation is
unsure: an incomplete rename or revive journal reserves the agent's name, and
an ordinary load refuses until it completes. The receipt and the Rust
cancel read past it, for the reasons given here and above. The receipt
says `held` and why, and the watcher tells each registered sender at
once, by name. A rename whose token matches carries the queue under
the new name, and the old name reaches the same agent while its alias
lives. A delivery order holds a prompt the same way, and where both
apply the receipt names both: the journal comes first, because an
unsure generation is the larger fact, with the gate beside it, escape
included, so work an operator still has to answer doesn't read as
work a drain will deliver once the journal completes. The resend
ending follows what the order still needs — a drain delivers it under
its order, types it when the order allows, needs an operator first, or
files its own malformed order invalid rather than typing it — and a
valid `not_after` may still end it, where the pending bound never
will.

That escape belongs to the queue the receipt is reading. A live pane
keeps the cancel and the same-id recheck in their old words. Beside a
journal the cancel works, though a busy lifecycle lock may defer it,
while a same-id recheck waits for the rerun, since a resend still
loads first and refuses; a pane filing under a journal defers its
recheck the same way, proven non-arrival included, and an attempt-bound
filing's sentence defers too, without ever promising the requeue that
filing can't have. A headless queue
keeps the cancel, which needs no live wrapper, but there's no headless
same-id recheck to offer, and the wrapper's next scan is what files a
malformed head invalid. A settled headless copy bypasses the queue
reader, so it gains the journal as its reason while its resend keeps
the plain transcript and cancel wording, with no deferral caveat.
In-flight work stays in flight under a journal either way, since it's
claimed and may have typed: a pane copy names the journal alone,
because the reader sets no in-flight order reason, while a wrapper
copy may keep its barrier reason and claims less, because the wrapper
never checks these journals.

The watcher's sender notices make the same distinction where the
document lets them. A stale or journal-held line for an ordering
item, malformed order included, or for work carrying the held stamp
says the pending bound won't set it aside, though its own `not_after`
may where it carries one, and it names the receipt for anything
holding it or needing an operator, since the notice doesn't run the
gate. Ordinary work keeps its old endings, and a notice holding both
kinds judges them line by line. One limit stays: the watcher reads
the documents alone, so held work no pass has stamped yet — a pass
that couldn't drain, a contended delivery lock, an old item carried
in mid-pass, or a barrier that settled under a build that wrote no
stamp — still reads as ordinary work in the notice and can be
promised the bound. That residual is the watcher's alone now, because
the receipt runs the gate and asks expiry's settled-barrier question, so
the pre-stamp settled case doesn't read ordinary there either. The
watcher does neither, since a settled scan per agent on every pass is
the cost expiry deliberately avoids. Expiry never applies the bound to
any of these, so a notice can overpromise an ending without the prompt
ever being lost, and the receipt each line names tells the truth.

### Delivery order

Timestamps can't say "teach this conversation before the work carried
over beside it", because the teaching is queued after that work was. So
an ordinary `inbox/` item may carry `delivery_order`, exactly one of
two shapes:

- `{"kind": "barrier", "sequence": N}`. An in-flight barrier holds
  everything, since a drain is typing it right now. Otherwise pending and
  failed barriers rank together by sequence, ties in queue order, so a
  different pending sequence 0 goes before a failed sequence 1 and
  nothing types at all when the failed barrier is the head. A pending
  copy beside its own holding filing ranks as the filing rather than
  beside it, because older recovery left exactly that shape and
  letting the pending head through typed a teaching its filing said
  may already have landed; the claim holds that item by name too.
  Owner and urgent work wait
  like anything else. A fresh revive's orientation is sequence 0 and its
  auto-fresh notice is 1, and a replace's first prompt is sequence 0 of
  its own. A failed barrier keeps holding — in `failed/` or a dated
  archive — until transcript proof reclassifies it, a same-id resend
  proves it never arrived and requeues it, or an operator cancels it
  with the Rust verb above. Filing it doesn't release the backlog into a
  conversation the drain knows wasn't taught, and cancelling one is the
  operator's word, which does.
- `{"kind": "after", "id": ID}`. The item waits only while the named
  item is pending or in flight, which is how a slash brief's teaching
  follows the brief while ordinary work still passes a held slash. A
  processed, failed, cancelled, expired, superseded or missing
  dependency all release it, and a barrier holds it like anything else.
  Only barriers join the gate from `failed/`, which is why a failed
  ordinary slash releases the teaching behind it while a failed barrier
  holds regardless.

The drain judges the prompt's own copies first and then rechecks
the gate at claim time, under the retaken queue lock on the reloaded
queue, because a barrier, a filing or a processed record for this
very prompt can arrive or settle while it waits for a ready pane. A priority drain brings the order with it
rather than jumping it: its closure holds the pending barriers and the
whole pending dependency chain of the prompt it came for, while the
carried backlog still stays skipped. A failed head can't be in that
closure, since nothing there can type it, so the claim gate simply holds
everything the closure brought. The headless wrapper applies the same
gate in its own scan. A barrier the wrapper couldn't prove holds the
queue in flight, wrapper-start recovery quarantining it changes it to
failed without ending the hold, and the queue stays held until a cancel
or a valid release — the receipts name the barrier rather than leaving
the wedge looking like backlog.

Ordering items get exemptions, and each one exists so a lane can't lose
its teaching to a bound meant for ordinary work. The pending bound never
sets one aside, and it doesn't set aside ordinary work a barrier holds or
has held either: `delivery_order_held_at`, recorded before anything can
settle the barrier, is what survives the release, and the receipt keeps
agreeing with it afterwards, in flight any more than pending, instead
of inventing a deadline the drain won't enforce. Work a build that wrote
no stamp released takes the same answer from the settled barrier's
artifact, because the receipt and expiry ask one shared question. A
valid `not_after` shows as the one deadline either kind has, in either
state. Blocked passes never file one, because a pane's permanent block
isn't evidence the teaching should end. Burst pacing passes one without
spending budget, and one never joins a batch, because a teaching
combined into a backlog isn't first any more. Their receipts carry no
deadline in flight any more than pending, since writers can't set
`not_after` on one, and writers put `delivery_order` on an ordinary
`inbox/` item, never `inbox.v2/`. That doesn't make
the queue Python's to drain, though: once a carried queue holds
`inbox.v2/` work, Python won't drain it at all, teaching included, and
everything stays pending for a Rust drainer.

A present-but-malformed order isn't taken for an absent one. It counts
as a barrier head for everything else and files invalid at its own turn,
and the filing doesn't end the hold: a malformed order keeps holding
from pending, in flight, failed and the archives alike, in a pane queue
and a wrapper queue both. `null`, extra keys, a fractional sequence, an
id that isn't a valid message identifier, and an item waiting on itself
are all malformed. The practical escape is `agentctl adv delivery
cancel` in the Rust edition, because a requeue would only file the same
invalid order again. Two more hand-edit shapes deserve a plain statement.
An item whose JSON can't be read at all can't hold anything, because the
gate judges readable documents and the drain quarantines the torn file at
its turn. A dependency cycle a hand edit wrote holds every member,
visibly, in each receipt.

`safe_to_retry` in a send's failure JSON is true only when nothing was queued
or typed (a send that gave up before queueing). A pending prompt still in its
queue reports `safe_to_retry: false` and `still_queued: true`: a later drain
types it, so resending it under a new id would deliver it twice. `resend` says
the decision in words, and the `receipt` command follows the prompt.

That document isn't a send's alone, but it isn't every command's either,
and the narrower rule is worth knowing before a script depends on it. The
shared printer names the recipient only when a typed undelivered error
carries a message id and the command has one statically known target: a
start whose brief stayed pending, say, prints `agent`, `pane`,
`recipient` and `receipt` beside the brief's id in both editions.

Relationship sends don't go through that printer, because only the send
itself knows whom it resolved, and it names them. `send --to-manager`
(Rust edition only) prints the resolved `agent`, and `pane` where one
is known, with a
`receipt` command whenever the prompt didn't end delivered; a typed
undelivered error carries the `recipient` object, while a document the
send returned — delivered, or pending under `--queue-only` — replaces it
with the recipient's name alone, beside `to_manager` and
`via_coordinator`. `send --to-children` names each child it queued or
typed for in that child's `deliveries` entry, receipt included where one
is owed, but a child whose delivery errored gets only `agent` and
`error` there, with no message id or receipt to follow. Where every
child errored there's no summary at all: the first error stands, and a
typed undelivered one prints the sparse document, since the shared
printer never learned which child it was for.

The batch commands don't print the document in either edition.
`revive --all` and `restart --team` capture each agent's failure into
that agent's report row as a reason, so a typed outcome inside one
revival never bubbles up to be named or left sparse. What stays sparse
is a typed undelivered error that does bubble up with no one target to
name — a handover, which revives one agent and stops another, restore,
the services, the compatibility commands, and an id-less lock wait,
which has no prompt to follow in the first place. Python has no
relationship sends, handover, restore or services to describe here, so
its half of this is the shared printer and the two batch reports.
A single revive or replace usually folds its drains into its own
report rather than printing this document at all; only a typed outcome
that bubbles up gets one. Where the pane isn't known the top-level
`pane` is omitted rather
than guessed, while `recipient.pane` and the recipient token read null. A
Rust headless start queues its brief and reports the record instead, with
`brief_message_id` to follow, a Python turn-runner start queues numbered
turns, and a cloud start journals through agentcloud, so none of them pends
this way.

**Rollback is where this costs you, so plan it rather than discovering
it.** A drainer older than `delivery_order` ignores what the field means —
the Rust one carries it through its extra map without corrupting it, which
is a fact about that edition rather than a promise about every old reader.
A barrier then loses to the carried work beside it, and a slash teaching,
which queues first on purpose, can type before its `/compact`. The
exemptions live in the new code too, so an older drainer can also expire a
teaching at the pending bound, expire the work `delivery_order_held_at`
was stamped to keep, or file a teaching after blocked passes, which is
worse than typing it late. Cancelling the ordering items first isn't
equally safe, either: it lets the older drainer type the backlog untaught,
an older cancel can't release a failed barrier at all, and an older revive
may carry the old ordering over or teach the lane again. An older revive
may also copy a tombstone beside work it has just settled, which a
current build judges spent and sweeps, though one whose identifier no
directory holds still refuses Python, since nothing can tell it from a
tombstone for work that hasn't arrived; an older cancel beside an
incomplete journal refuses the load outright, too. An older drainer
is worse than a wedge beside duplicates: it doesn't judge the claim
at all, so it can type a pending copy of work a processed record or
a possibly-submitted filing already answers, error after typing a
two-inbox prompt, rewrite a claim before refusing its copies, move
one copy and leave the rest, refuse a recovery whose destination
already stands, and read a receipt deadline from the stamp alone.
Its resend can't be trusted either, since one edition refused
several phases outright and the other took whichever sorted first.
An older watcher with the recovery ladder enabled can relaunch
through a switch journal as well, and an older revive can abandon a
candidate beside one. An older binary
likewise can't finish a turnover once the oriented prompt stands, although
it leaves the bytes intact for a current one. So drain a registry's queues
to completion before you point an older bridge, watcher or wrapper at it,
or stop the drainers and accept explicitly that the backlog will run
untaught. Keep every drainer of a queue current together.

agentctl binaries older than these directories never read `inbox.v2/` and
never honour tombstones: until every drainer of a queue (a pinned chat bridge or
watcher included) is current, a `pending` cancel of an `inbox/` prompt may still
be typed by an older drainer, and `inbox.v2/` prompts wait for a current one.
A Rust drainer that knows `inbox.v2/` but does not know `--raw-slash` preserves
and ignores the additive `raw_slash` key and types the command under its old
semantics, without the answer-row proof, so keep drainers current. The
Python edition refuses to drain, send, or queue a caller's work into a
queue with prompts in `inbox.v2/`, a tombstone in `cancel/` that isn't
spent, or an `inbox/` prompt that carries a valid future `not_after`
— a whole number of unsigned milliseconds within 64 bits — or
`raw_slash`, and says to use the Rust edition. A passed or readable
invalid `not_after` there blocks nothing at selection, because the
drain judges it in Rust's order once the claim judgement leaves it
clear — expiry where that pass reaches a clean copy, else the count
parse and then the reading at its turn — and a null one is no deadline
at all. A lone document the reader won't read quarantines raw at its
turn instead, while in this edition a damaged copy in a judged
duplicate set errors with nothing moved, since Python judges the
copies before it loads the pending one alone. agentctl's own internal items are
the one queueing exception: a journal's teaching and brief, or a
paused restart's notice, queue without that check, waiting tombstone
included, because refusing them left a revive journal standing on the
escape its own error had named. The drain still refuses afterwards,
so that work waits, held and named, rather than never existing. A
spent tombstone blocks none of this, and prompts already in
`cancelled/` do not block it either; their identifiers are never
queued again. `agentctl capabilities`
lists the directories a binary understands under `queue.lanes`.

## Boxing an agent to a wrkslots slot

```sh
agentctl start implementer --harness codex --cwd /work/project --slot slot07 \
  --brief 'Implement the parser change in this slot'
```

`--slot SLOT` runs the agent inside a wrkslots slot's box (see the wrkslots user guide). agentctl asks
the slot manager for an exec-only command line with
`wrkslots shell-command SLOT --format json`, run in `--slot-project DIR`
or `--cwd`, runs it in the new pane, and waits until the pane's own shell PID
is once more the sole foreground process, is a shell, and sits in a wrkslots
slice. Only then does it start the harness. A headless lane takes a slot too,
boxing only its harness child; that form has its own subsection below. The agent's recorded working
directory is the slot directory, or an Eden slot's mount (its alias, when one
was named). The box is the same whether the slot is plain worktrees or a disk
image: per-slot limits, and a file-system view in which only the slot, its
checkouts — the Git directories they commit into, or an Eden checkout at its
mount and any alias — the project's blessed outputs, and the shared harness
state are writable.

The slot manager comes from `AGENTCTL_WRKSLOTS_BIN`, then the `wrkslots` key
of the project's `.agentctl/profiles.json`, which has to be absolute. After
that the editions part company: the Rust edition takes the team folder's
`bin/wrkslots` and never consults `PATH`, while the Python edition looks
`wrkslots` up there. Whichever one answers, agentctl settles the path in its
own process before it starts anything, because the manager runs with its
working directory set to the project. A relative `AGENTCTL_WRKSLOTS_BIN` such
as `./bin/wrkslots` therefore means what it meant to the shell that set it,
after any `-C`, rather than naming the project's copy; a `..` in it stays,
and a symlink isn't resolved, since the engine resolvers these tools ship
dispatch on the name they were invoked under. A bare name with no slash in it
is the one spelling an exec looks up on `PATH`, so the Rust edition ignores
one with a warning rather than falling through to a manager nobody
asked for, so a launch that needs one refuses by name, while the Python edition looks it up itself and carries the
absolute answer. A headless unit takes the same treatment: `PATH`, the Claude
config directory and the resolved slot manager all go in absolute, since the
user manager doesn't run where the installing shell stood.

A launch profile can also opt in with `"write_sandbox": true` in the Rust
edition, and then agentctl boxes the lane to the slot its working directory
sits in. The directory is canonicalised before it's read, so the default
`--cwd .` after `-C` into a slot, `-C .../slots --cwd lane1`, a directory
below the slot and a link into it all name the same slot, while a link out of
one doesn't keep its name. The name still comes from the `slots` convention,
so a project whose `worktrees_dir` doesn't end in `slots` derives nothing and
needs an explicit `--slot`. Because a checkout can imitate that convention
inside itself, agentctl also makes the slot manager agree: a derived launch
refuses unless the manager keeps that slot at the very directory the name was
read from. An explicit `--slot` names a slot rather than a directory, so it
isn't judged that way.

The flag also has to mean a view (#3490 writable-set-confinement). A project
configured for `cgroup` gives limits only, and the opt-in used to pass that
straight through, so a lane could carry a sandbox profile and still write the
whole home directory without a warning. Now a configured cgroup coerces to
userns where that view stands — Muse in either mode, and an interactive
Antigravity lane, which already coerced from root — and refuses by name where
it doesn't. Claude Code and Codex panes meet that refusal with the root relay
named, since agentctl won't invent a sudo launch nobody asked for; headless
Claude, Codex, Pi and Antigravity, and Pi in a pane, have no view a
default should move them into. Spelling cgroup, with `--slot-isolation cgroup` or `slot_isolation` in
the profile, stays the named exception in every case, and it's how an Eden
monorepo lane says so. Only the slot manager knows whether a slot holds an
Eden checkout, so a cgroup default refuses there rather than moving the lane
out of the form where Sapling can take its store lock; the older coercions
stand, and a root project still coerces an Eden lane to userns, where the
view exists and only store-reading Sapling commands don't work. A coordinator
project box isn't a lane, so none of this reaches it: its isolation comes
from `--box-isolation` alone. A write-sandbox lane whose harness can't enter the view it was
given refuses at launch too, instead of dying on every spawn. Launches
without the opt-in keep their old behaviour, a recorded isolation is a spelled
one so revive and restore don't move a lane that already stands, and the
Python edition still refuses `write_sandbox` outright.

An **Eden slot** works in its checkout, not its slot directory (#3195
agentctl-eden-slot-launch). Wrkslots names the mount and the landing
directory in its `shell-command` reply, in both editions and with the Rust
loader judging an Eden backing by the Eden rule rather than the Git sibling
one, and agentctl records that directory as the cwd with the slot path and
any alias beside it. Revive and restart replay exactly that launch, and
restore derives the slot directory from the recorded slot path before it
revives through the same path; a moved mount refuses instead of launching
somewhere else, and a record from before this change, whose cwd is the slot
directory itself, refuses with the way out — stop it with
`agentctl stop NAME --keep-slot`, since a plain stop would remove the slot
the remedy is meant to reuse, and start it again with `--slot`, naming its
recorded session with `--resume` if the conversation should carry over —
rather than being quietly moved.

Cgroup is the monorepo candidate: it gives limits and no file-system
confinement at all, which is why Sapling can take its store lock and why a
lane can also read the rest of the host. Userns keeps the confined view,
where the backing store stays masked, so Sapling commands that read the
store — status, diffs, commits — still aren't work a userns lane can do
(#1567). `--slot-checkout-alias DIR` binds the checkout at an existing empty
host directory inside a userns box and works there; cgroup has no view to
bind into, and a `/tmp` alias isn't supported for a lane, since the pane and
every relaunch need the recorded directory on the host. Wrkslots validates
the alias before it prints anything, under the same rules in both editions:
a directory a mask would cover, one reached through a symlinked parent into
`/tmp`, the slot or the checkout, and the ordinary overlaps all refuse while
nothing exists yet, because the alias is now the working directory and a
bind that quietly vanished would fail inside the pane instead.

Root isolation refuses an Eden slot in agentctl before a record or tab
stands. The one coercion that can save such a launch is Rust-only, because
`write_sandbox` is: in the Rust edition, a harness with no root relay runs
its opt-in write-sandbox launch under userns when the project config says
root, while Muse has a relay, so it keeps root and meets the refusal. The
Python edition doesn't implement `write_sandbox` at all, so it refuses a
profile declaring that key at start and on revive rather than launching the
lane unboxed; an explicit `--slot` Eden launch and its replay still work
there. A missing or dead mount refuses just as early in both editions, and
an old slot manager that names no landing directory refuses rather than
starting a lane in its slot. Hermetic tests are the evidence so far, and
Muse is the harness in them — cgroup at the mount, a userns alias replayed
across two revives, and the root refusal — beside a real coerced
write-sandbox launch of a non-relay harness in Rust, and Python's refusal
of that key. No live Eden lane has
run through this route, a build tool or watcher through the alias isn't
proven (#1685), the Eden daemon still runs outside the slot's caps (#1423),
and mount-sandboxed monorepo work isn't supported in any mode yet.

Only an **agent slot** can hold a lane, whatever its checkout holds (#3132
slot-type-launch). Agentctl names no type when it asks wrkslots, because the
record is the one place that knows it, and the reply carries the record's own
type. Those checks keep their order: the #3195 landing check runs first, so a
manager with no landing directory still meets that refusal, while a
#3195-era manager that names a landing directory but no type keeps launching
agent slots, since its own mismatch check already proved the type.

A validate slot then refuses by name in both editions, in the same words and
before a record, tab or pane stands. Boxing its checkout is the easy half;
the lifecycle is what won't stand. It can't carry the handoff a plain stop
requires, wrkslots doesn't salvage its work, and recycle refuses it, so a
lane bound to one couldn't finish. The refusal names both routes that do
stand — a fresh agent slot for the lane, with cgroup isolation for Eden
Sapling work, or `wrkslots run SLOT --slot-type validate --cwd <checkout> --
COMMAND` for a command in that checkout. The same judgement covers the root
relay line, revive, restart and the owner bind, because every one of them
asks wrkslots again or reads the status row that carries the type. Type has
no record field of its own: a slot's type can't change while it stands, and a
record naming a slot already names an agent slot.

`--slot-isolation userns|cgroup|root` overrides the project's
`configuration.sandbox.isolation` for this agent: `userns` builds the view in an
unprivileged user namespace, `root` builds the same view through a short-lived
`sudo -n` launcher (for harness launchers that perform a setuid step, which a
user namespace refuses), and `cgroup` applies limits only.

Under `root` isolation sudo stays the pane's foreground process and runs the
boxed program on a private terminal, so Herdr can neither start nor detect a
harness there. agentctl therefore runs the boxed harness line in the new pane
itself (adapter `herdr-relay`, for Claude Code, Codex and Muse). It pins the
program behind the relay by kernel identity (the first process below the
pane's shell that is yours and shares the slot's cgroup scope) and reports the
pane to Herdr as that harness. It reads the harness state from Herdr's live
screen rules (`herdr agent explain`) plus the harness's interrupt hint.
Herdr's Codex rules have no idle verdict (an idle Codex reads as `unknown`),
so a Codex whose screen shows an empty composer with no running turn, dialog
or queued message counts as idle, both when the launch waits for readiness
and before input. Muse has no composer view there either, so its readiness
is the verified-process editor proof on the plain screen. Prompts to a
relayed Claude Code or Codex go through the same screen-verified submission
agentctl uses for their native panes, and, as for a native Codex, an ordinary
follow-up to a working Codex travels with Enter, which steers the running
turn. A relayed Muse starts, reports state and stops, but it can't receive
`send` yet, because there's no composer model for one.
Herdr's `agent start` and `agent prompt` do not apply to such a pane. Bare
slash commands, and therefore goals, are refused (`send --raw-slash` before
anything is queued); `goal` refuses a relayed Codex before it queues
anything. Slash-shaped text under a sender header is ordinary text. A workspace trust dialog
stops the launch for human attention. The pane closes when the harness exits.
Slot problems are refused before any registry record or tab is created.

Once the harness runs, agentctl makes its pinned process (the relayed program
under `root`, the harness anchor otherwise) the slot's wrkslots owner: it reads
the slot's row with `wrkslots --wait-lock 30 status --slot SLOT --format json`,
then runs `wrkslots --wait-lock 30 transfer-owner SLOT --agent AGENT
--owner-pid PID --expected-generation N` with the row's agent and generation.
wrkslots then sees the agent's exit through that exact process generation
instead of judging the slot only by its agent name. wrkslots accepts the
transfer only while the slot has no owner or a provably dead one, and only for
a process inside the slot's box. Either command's non-zero refusal is retried
twice (#1604): a busy lock 2 seconds apart, any other refusal after 2 then 4
seconds, since a transient refusal cannot be told from a permanent one by its
message; a command that times out or cannot run is not retried. The start
status reports the outcome as `slot_owner`: `transferred`, or `refused` with
wrkslots' last reason. A refusal leaves the running agent in place, brief
delivered, and records the bind owed on its record: `status` and `list` carry
`slot_owner_owed` (slot, reason, and the exact `agentctl rebind-slot NAME`
remedy) and `doctor` reports `slot-owner-bind-owed` until a bind lands, which
clears it. Start does not fail for this: the agent is already up and recorded,
so a non-zero exit would only invite a duplicate start.

### A headless lane takes a slot too

```sh
agentctl start coordinator --mode headless --harness muse --cwd /work/project \
  --slot coord07 --effort high --brief 'Coordinate the release from this slot'
```

A headless lane couldn't be given a slot at all before #3328, so the lanes
that auto-started at boot ran in project roots with the whole home
writable while every interactive lane sat in a slot image. It takes one
now, on the same terms a pane does, and the shape is worth knowing because
it explains everything else: **only the harness child sits inside the
box**. The wrapper stays outside it, since it owns the registry directory
— the queue it's the sole drainer of, the control socket, the event log,
approvals — and a slot box binds all of that read-only.

The slot lives in the record, in the same five fields a pane lane records,
and `run-headless` reads it on every launch. That's why nothing else needs
a boxed command line of its own: the systemd unit, the console, restore,
revive, turnover and handback all relaunch the wrapper against the same
record, so a boot restart can't quietly drop the box, and the unit file
itself carries no slot that a refresh could leave stale. Agentctl spawns
the argv `shell-command` renders, with `--require-in-place`, so `wrkslots
run` either places the calling process in its scope and execs or refuses
by name; the harness therefore keeps the pid and process group the
wrapper spawned and speaks its protocol over the same pipes. Queue
delivery, exactly-once stamps, approvals and the event log don't change
at all, because none of them ever left the wrapper.

Each `run-headless` re-proves the slot through the slot manager before the
wrapper exists. A slot that's gone, moved, unmounted or differently
isolated refuses the launch by name rather than starting a harness in a
bare mount point, which matters most at boot, where the headless unit has
no ordering against restore and can start before any remount. Every
harness the wrapper spawns then binds as the slot's owner, restarts
included, since `transfer-owner` accepts a process inside the slot's own
box and the wrapper runs outside it on purpose. The bind runs on its own
thread, because a busy registry lock shouldn't stall the queue, and a
refusal records the same owed bind a start's refusal does, with
`agentctl rebind-slot NAME` as the remedy. The build cache comes with the
box: `wrkslots run` creates the slot's cache directory under
`<base>/<project-slug>/<slot>/` and exports `CARGO_TARGET_DIR`, `WRKSLOTS_BUILD_CACHE_ROOT` and
`WRKSLOTS_BUCK_OUT_ROOT`, so a headless lane's builds land in its own
cache rather than in the slot image or a shared target directory. One
extra path stays writable, the lane's own turnover handoffs directory,
because turnover asks the agent itself to write the handoff there and a
box would otherwise make an asked turnover time out on a file it couldn't
write.

Isolation differs by harness, honestly:

- **Muse** gets the full confined view under userns, running the runtime
  beside its launcher with its own shell sandbox off, on both transports.
  The exec relay runs inside the box too, and each `muse exec` it starts
  carries the same posture.
- **Claude Code** gets cgroup: a real slot, an owner, per-slot limits and
  its build cache, with no file-system view. Its native binary performs
  the seteuid step a user namespace refuses, so userns refuses by name at
  start rather than dying on every spawn, and a project that configures
  cgroup — the common case on a busy host — loses nothing.
- **Codex** gets cgroup only, and nobody has run it live in a slot at all.
  The lane still gets a real slot, an owner, per-slot limits and its build
  cache. Its relay is the boxed child, so each `codex exec` the relay starts
  inherits the box along with the exec's own children, and no turn spawns
  outside it. Userns refuses by name because the Codex launcher sets its
  effective uid to root, root refuses for the monitor reason below, and
  masked paths refuse outright for headless Codex. Since cgroup gives limits
  rather than a file-system view, and the lane's bypass flag turns Codex's
  own sandbox off, a slotted Codex lane isn't confined; it'll stay in its
  slot because its brief says so.
- **Pi** gets cgroup only. Userns refuses by name however it was reached,
  because the box doesn't share `~/.pi`: Pi's sessions would be read-only
  or land in a private home layer the wrapper outside the box can't read,
  and resume and delivery recovery both read those sessions. Nobody has
  run Pi live in a slot yet, so even cgroup is unproven live.
- **Root** refuses for every headless lane. Sudo would stay the wrapper's
  child with the harness below a monitor, and the wrapper's identity pin,
  process-group stop, previous-harness guard and session-writer scan all
  need its child to be the harness itself. A pane solves that with the
  relay, which finds the program below sudo; the wrapper hasn't learned
  that trick, and running a lane its guards can't see would be worse than
  refusing one. A profile's opt-in `write_sandbox` whose project config
  says root still coerces to userns for Muse, the one headless harness
  that can use one, so the profile that only asked for a sandbox gets
  one.

A profile's `write_sandbox` works headless exactly as it does for panes:
it derives the slot from the canonicalised `--cwd`, subdirectory and `-C`
spellings included, and refuses a working directory that isn't in a slot the
manager keeps there, instead of launching unboxed in a project root.
`--project-box` doesn't apply, and now it refuses by name rather than
being dropped silently, since a coordinator box leaves every slot and the
registry writable — the opposite of what boxing a headless harness is
for. Masked paths compose inside the slot box where the harness has a masked
form, as they do in a pane; Codex hasn't one, so its launch refuses them.
Takeover boxes its interactive child the same way, so a human driving the
session gets the lane's boundary rather than the host's, and
`agentctl stop` judges the slot's blockers before it asks the wrapper to
stop, removing the slot after archival unless `--keep-slot` says to leave
it for a coordinator decision.

The lane doesn't get a say in any of this. Start settles which profile
file governs it before the slot moves it anywhere, records that
directory as `configuration_root`, and refuses a file that stands
inside the slot or its landing directory, where the lane itself writes.
Every later read goes back to the recorded root — masks, required
variables, approval timeouts, hooks trust, `agentctl set`, revive,
turnover and the console alike — so a `.agentctl/profiles.json` planted
in the checkout changes nothing, and a file deleted at the recorded
root doesn't send the search into the slot either. A slotted lane
started before the field existed reads the registry's project instead.
Start and restart therefore read one file, which they didn't always do,
because start looked where the caller stood and the wrapper looked in
the slot.

Profile environment doesn't reach a headless harness at all.
`run-headless` refuses a profile carrying `env` entries by name, on an
unslotted lane just as on a slotted one, since `--mode headless`
legitimately starts an interactive profile and a profile can gain
entries after the lane started. The wrapper would otherwise set them on
the whole child it spawns, and for a slotted lane that child is the slot
manager standing outside the box, so `LD_PRELOAD` there isn't the
lane's environment. The Muse ultra gate agentctl synthesizes isn't
profile environment and stays, and the wrapper sets `AGENTCTL_AGENT`
last, so a profile can't rename the lane or unset its name.

A relaunch doesn't depend on the shell that happened to ask for it.
Start records a slot manager only when the shell supplied it, through
`AGENTCTL_WRKSLOTS_BIN` or an explicit executable, because a timer,
restore or Herdr pane may have none of that environment later; a
configured or team manager stays unpinned, so the project can still
move it. Later launches prefer a manager the caller named, then that
recorded one, then the configuration, and so do a stop's slot
judgement, a live plan's ownership read, a slot recycle,
`agentctl rebind-slot NAME` itself, and restore's whole slot phase.
The remedy a failed bind prints has to reach the same manager, or a
shell-only lane could never be rebound, and the reboot hold has to
reach it for a stronger reason still: the hold exists for the window
before the revive, when cleanup can retire a dead lane's slot. Takeover puts the manager that proved the slot into its
pane's environment. The unit gets the
same treatment in reverse: a fresh start rewrites it whole, while a
revive, turnover or handback keeps a proved unit's environment,
harness pin and recognised `run-headless` words, renders the current
agentctl binary and template around them, and never touches a
drop-in. A unit you wrote by hand counts too, including one that
spells the verb `adv ops run-headless`, because the proof reads the
same tier table the command itself does. An old slot-manager line is the exception — unless the caller
named one, the record and the configuration decide again. Launches
also hold the lane's lifecycle lock from their judgement until the
wrapper holds `headless.lock`, so two revives can't both judge a lane
dead and have the slower one restart a wrapper the faster one
started, and a stop can't replace the generation underneath either.

Where the wrapper stands matters as much as what it reads. A wrapper or
a takeover holder run by hand inside a mount view — a coordinator box
or another lane's slot box — refuses before it writes anything or asks
the slot manager, as a detached launch already did. Nothing can leave a
user namespace from inside it, and wrkslots only refuses userns spawns
from there, so a cgroup lane would quietly keep the caller's view with
every slot writable. Run it under its systemd user unit instead, which
starts outside the box; the refusal names the unit. Proving a slot from
a coordinator box stays allowed, because revive, turnover and takeover
all do exactly that before handing the launch to the unit. A cgroup
caller built no view to refuse, so its launch proceeds, but the box
identity it carries doesn't reach the spawn: a stale `WRKSLOTS_BOX`
would make wrkslots refuse every userns spawn, and a wrapper run by
hand drops it at each harness spawn just as a detached launch and a
takeover holder drop it from the child they start.

Older binaries need one plain warning. A slotted lane now carries
`agentctl-headless/v2-slot` where an unslotted one keeps v1, so a build
from before headless slots refuses it as having no valid session —
that's the wording you'll see, and it means the binary is too old, not
that the session is gone. A lane started before the stamp still carries
v1, though, and an old binary can run that one unboxed until a current
build writes its record once. `run-headless` makes that write itself
before spawning anything, but you shouldn't rely on it during a
rollback: refresh the units to a current agentctl first, and only then
start or restart slotted lanes.

Two limits are worth stating plainly. The scope the user manager creates
for the box sits outside the wrapper unit's cgroup, so systemd's
`KillMode=mixed` second half no longer reaps a harness whose wrapper was
killed outright; the ordinary stop still ends the harness group itself,
and the next wrapper refuses a second writer, but nothing reaps that
orphan for you. And this is the Rust edition's feature, because the Python
edition's headless mode is the turn-runner and it has no wrapper to box a
child for — it refuses a headless `--slot` naming the Rust edition, and it
refuses a slotted wrapper record at load, before any slot judgement.

## Boxing a (sub)coordinator

```sh
agentctl start lead --harness claude --cwd /work/project/worktrees --project-box \
  --box-isolation root --brief 'Plan the release and launch one worker per slot'
```

`--project-box` (Rust edition, interactive Herdr sessions only) runs the agent in a wrkslots
coordinator box instead of a slot's box (see "Boxing a (sub)coordinator" in the wrkslots user
guide). It shares the `--slot` launch path. agentctl asks `wrkslots shell-command --box --name NAME
--cwd DIR --format json` for the command line (`--box-name`, default: the agent name; DIR is
`--cwd`, which is also the agent's working directory), and `--box-project DIR` names the project
root when `--cwd` is not inside it. Inside the box every slot, the wrkslots registry, the slots'
Git directories, and the agentctl registry in `--cwd` are writable (`--box-writable project`: the
whole project root), so the agent can run `wrkslots create` and launch its own workers with
`agentctl start --slot`. Those workers start in panes the Herdr server spawns, outside the
coordinator's box, and box themselves into their own slot. `--box-isolation root` uses the
`herdr-relay` adapter exactly as root slot isolation does, pinning the harness by the box scope's
cgroup. It conflicts with `--slot`.

## Agentcloud sessions

The Rust distribution can also launch a worker whose session runs in
agentcloud rather than on this machine. This gives a worker a machine of its
own, such as a freshly provisioned node with the checkout it needs, so that
checkout never has to exist locally. The Python distribution lists and validates
agentcloud profiles, marking them `"requires_edition": "rust"`, but refuses to
start them. `agentctl capabilities` lists the adapter under
`agentcloud`; it needs Herdr plus the separately installed and authenticated
`agentcloudctl` and `agentterm` commands.

Starting one is two steps, and `agentctl` performs both:

1. `agentcloudctl create` makes a root session. The agent name becomes its
   `--title` unless a title is configured, the brief becomes its durable `--prompt`, and the model,
   reasoning effort, driver, and node settings come from the profile or flags.
   `agentctl` requires stdout to be exactly one complete session UUID and
   records it before anything else happens; a shorter ID is refused, because the
   viewer would resolve it as a prefix. A failed create reports its stderr and
   opens no tab.
2. The agent's new Herdr tab runs `agentterm -s SESSION_ID`. `agentctl` pins the
   `agentterm` process as the tab's foreground process, so `status` can later
   say whether the viewer is still attached. An agentterm that re-executes
   itself after an upgrade is still that viewer when the kernel process (boot,
   PID and start time), the tab's foreground and its `-s SESSION_ID` argument
   are unchanged: `status` reports it attached with a `viewer_reexecuted` entry
   naming both executables, and `stop` closes its tab. A process that exec'd
   into anything else is refused as before. A project `workspace` setting
   places this tab exactly as it places a local worker's tab. The same policy
   then governs the agent: `send` and terminal reads (`read --output tail` or
   `all`) refuse while the tab is missing or in another workspace, before any
   `agentcloudctl` call. `status`, `attach`, `wait`, `read --output last`, and
   `stop` remain available; `read --output last` is included because it reads
   the durable reply from agentcloud, not the terminal.

Both commands, and every later `agentcloudctl` call for that agent, receive the
same explicit `--ws-url`: the global `--agentcloud-url URL`, else
`$AGENTCLOUD_ORCHESTRATOR_URL`, else `agentcloudctl`'s documented production
endpoint. Passing it explicitly matters because `agentcloudctl` and `agentterm`
otherwise fall back to different settings, so the viewer could watch a
different orchestrator. The endpoint is recorded with the agent; later commands
always use it and refuse a different explicit `--agentcloud-url`. A record
written before endpoints were recorded still loads; its first `send` or `stop`
resolves the endpoint the same way and saves it, and `stop --skip-cloud-halt`
never needs one.

For an owner-configured profile, add an `agentcloud` block. This example
starts a Claude Code session on a freshly provisioned node; replace each
`<placeholder>` with a value from your deployment. `agentcloudctl models` lists
each driver's model keys and reasoning efforts:

```json
{
  "schema": "agentctl-profiles/v1",
  "profiles": {
    "cloud-worker": {
      "harness": "agentcloud",
      "mode": "interactive",
      "model": "<model-key>",
      "reasoning_effort": "high",
      "agentcloud": {
        "harness": "claude-code",
        "provision": true,
        "envspec": "<envspec>",
        "purpose": "<purpose>"
      }
    }
  }
}
```

```sh
agentctl start sub-cloud-worker --cwd . --profile cloud-worker \
  --brief 'Run hostname, then reply DONE.'
agentctl wait sub-cloud-worker --timeout 1800
agentctl read sub-cloud-worker --output last
agentctl stop sub-cloud-worker
```

The same launch without a profile uses explicit flags:
`--harness agentcloud --cloud-harness claude-code --provision --envspec
<envspec> --purpose <purpose>`, plus `--cloud-workspace /absolute/path` or
`--node-id ID` where needed. The `agentcloud` block accepts `harness`
(`native`, `claude-code`, `codex`, `muse-code`, or `pi`; omitted means the server
default), `provision`, `envspec` and `purpose` (both require `provision`),
`workspace` (an absolute path on the node), `node_id` (which conflicts with
`provision`), and `title` (default: the agent name; `--cloud-title` on the
command line). `title`, `workspace`, and `node_id` may contain placeholders that
`start` expands: `{name}` is the agent name, `{host}` the local host name's
first label, `{fqdn}` the full local host name, and `{cwd}` the agent's
absolute directory. Any other `{...}` is refused, and the record and `status`
show the expanded values. A profile that binds the session to this host, uses
the agent's directory as the session directory, and titles it after both:

```json
"agentcloud": {
  "harness": "claude-code",
  "node_id": "{fqdn}",
  "workspace": "{cwd}",
  "title": "{name}-{host}"
}
```
 Profile `argv` and `--harness-arg` add literal `agentcloudctl
create` options, written as `--option=value`. Options that `agentctl` sets
itself, and endpoint or identity options that must match every later command
(`--ws-url`, `--client-cert`, `--client-key`, `--as-crewmate`), are refused.
`env` and `--env` apply only to the terminal tab.

Every later command uses agentcloud's durable interface rather than keystrokes:

| Command | Agentcloud behavior |
| --- | --- |
| `status`, `list` | One `agentcloudctl list` call per invocation, which does not attach to or wake a session. `agent_status` is `working` while a run is open, the listing's non-idle `activity` otherwise (for example `waiting` while the first prompt waits for a provisioned node), and `idle` when neither applies; `cloud` carries the listing's run, node, and status fields; `terminal` reports whether the tab and pinned `agentterm` process remain. A session missing from the lagged listing reports `unknown` with a `probe_error`. |
| `send` | `agentcloudctl send --end-of-turn`, with a 120-second bound, so input waits for the current turn instead of steering it. The sender header leads, so slash-shaped text such as `/goal` is ordinary text and is not interpreted, and `--raw-slash` refuses an agentcloud target before anything is queued. When the caller itself runs inside a different agentcloud session (`--from-session`, default `$AGENTCLOUD_SESSION_ID`), `agentcloudctl` refuses that send because it would speak as the human, so `agentctl` uses the attributed `agentcloudctl send-message` from the caller's session instead. The message arrives as an ordinary input and a `/goal` is not interpreted. An explicit human send (`--from-session ''`) from inside a different agentcloud session is refused before any call, because `agentcloudctl` deliberately rejects human input there and `agentctl` passes each child the session context it was given rather than removing it; the error prints the human command to run from a terminal outside any agentcloud session. The worker may try to reply to the sending session; its final text is still available through `read --output last`. `--message-id` becomes the idempotency key; without it `agentctl` generates one. Every failure, including a timeout after the service may already have accepted the input, prints that key and a shell-quoted retry command that repeats the same registry, endpoint, sender, verb, and key. The service deduplicates a key only for the same sender and verb, so follow that command exactly; its `--from-session ''` selects human attribution, which is refused when the command runs inside a different agentcloud session than the recipient's, so run a human retry from a terminal outside any agentcloud session. An input counts as delivered (for the chat bridge's receipt, for example) only with evidence that agentcloud journaled it: a send that exited 0, whose printed seq is recorded in the agent's `cloud-inputs/<key>.json`, or, after a send whose outcome is unknown, the session's history (`agentcloudctl history --type user_input --last 200`) showing an input under that key. Without either it counts as never sent, so it is sent again under the same key. Delivery timeouts and `drain` do not apply. |
| `wait` | `agentcloudctl wait --until settle`. Success means the current or last run completed. A failed run, an interrupted run, and a timeout each exit 75 with a message naming which one happened. |
| `read` | `--output last` prints the last settled run's final reply from `agentcloudctl output`. `tail` and `all` read the `agentterm` tab. |
| `attach`, `pause`, `resume` | Focus the recorded tab; pause refuses automation input until resume. |
| `stop` | `agentcloudctl halt`, then close the recorded pane, then `agentcloudctl archive`, then archive the registry record. Immediately before closing, it checks again that the pane is in the same tab and workspace and runs the recorded `agentterm` or its idle shell; otherwise it refuses and keeps the record. It does not release the node reservation. |

A halt failure stops `stop` before anything local changes; retry it, since halt
is idempotent. Use `--skip-cloud-halt` only when the session no longer exists
or was retired elsewhere; it closes the tab and archives the record without
touching the session. `stop` does not release the node reservation, and neither
does `agentcloudctl node detach`; the orchestrator releases a provisioned
node's reservation on its own schedule after the halted session goes idle,
which can be long after `stop` returns. `agentcloudctl inspect -s SESSION_ID`
shows any remaining reservation. The stop result says which steps happened.

`agentcloudctl create` has a 300-second bound. `--startup-timeout` bounds only
the wait for `agentterm` to become the tab's foreground process. If create exits
9, the session exists but its node clause is unverified and the brief was not
queued. `agentctl` still attaches the tab and records the session, then exits
nonzero; inspect it, then send the brief or stop it, and do not start it again.
If the tab cannot be created or attached after a successful create, the record
keeps the session ID so that `stop` can halt it. The error prints the exact
manual viewer command, `AGENTTERM --ws-url ENDPOINT -s SESSION_ID` with the
recorded executable and endpoint, as does `attach` when the tab is gone. Every
printed `agentctl` recovery command names the registry it applies to. `goal`, `drain`, `bind-session`, and `adopt`
are refused for agentcloud agents, and so is `send --raw-slash`;
`agentctl send NAME '/goal OBJECTIVE'` delivers that text attributed,
under the sender header, so no native goal is set.

### Attach your own session

In the Rust distribution, an agent that itself runs in an agentcloud session
(`$AGENTCLOUD_SESSION_ID` is set) can show its own session in Herdr beside the
agents it starts:

```sh
agentctl attach-self coordinator --cwd .
```

Nothing is created or changed in agentcloud. `attach-self` registers the
session under the given name, opens a tab that runs `agentterm -s SESSION_ID`
with the same endpoint resolution as `start`, and returns the agent's status.
The tab goes to `--workspace-id`, else the configured project workspace, else
`HERDR_WORKSPACE_ID`, else the workspace labelled with the `--cwd` directory's
base name, which is created when absent. Later `start` calls from the same
session without an explicit or configured workspace open their tabs in that
workspace. A session that is already registered in this registry is refused
with its name. `stop NAME` closes the tab and archives the record but never
halts or archives the session, because it is the caller itself. Without
`$AGENTCLOUD_SESSION_ID`, `attach-self` is refused: a session in a local
terminal cannot be moved into Herdr.

## Observe and take over

```sh
agentctl read reviewer --lines 100
agentctl wait reviewer --timeout 60
agentctl pause reviewer
agentctl attach reviewer
agentctl resume reviewer
```

`read` returns a terminal snapshot for an interactive agent. It does not claim
that the snapshot is the final answer. `wait` observes readiness, which can occur
between steps of an active goal. Neither readiness nor successful delivery
proves completion of the task.

`pause` blocks automated input through the session manager; it lets an active
turn finish. `attach` focuses the terminal and does not itself transfer input
ownership. Pause before typing directly, coordinate with any separate input
producer, and clear unfinished composer text before `resume`. The native
harness remains usable directly in Herdr.

## Recipient identity, rename, and doctor

```sh
agentctl doctor
agentctl doctor --repair-labels
agentctl adv session anchor reviewer
agentctl rename reviewer release-reviewer
```

The pinned harness process (its PID, start time and executable, recorded by
`start`, `adopt` and `anchor`) is also what keeps an agent reachable when
Herdr's detection goes wrong. Herdr guesses a pane's agent kind from what runs
in it; after a Claude Code agent ran Muse commands inside its pane, Herdr
reported the pane as a finished Muse agent and `agent get` no longer found its
name. While Herdr reports another agent kind for the recorded pane and the
pinned process is still that pane's foreground process, agentctl takes the
record's harness and native session over Herdr's report and
reads the status from the screen (a running turn's row or `esc to interrupt`),
so `status`, `send` and `watch-agents` keep working. Without that proof, or
when Herdr still reports the right kind but the agent's name has gone to
another pane or agent, the identity is uncertain and the pane is refused.

Herdr routes input by pane ID, and a pane can come to hold another program: a
server restart can reuse the ID, or a different harness can start in the same
terminal. agentctl therefore checks the recipient immediately before **and**
immediately after every text or key it sends, including each repeated
submission key. The check covers the pane, its terminal and tab, the tab label
(which must equal the agent name), the Herdr agent name of an agent agentctl
started, and an anchor: the harness process pinned at start or adoption, or a
native session Herdr reported. A failure before anything was typed leaves the
message pending (exit 75).

After each prompt, agentctl reads the pane back. It counts the prompt's text in
the target pane (and, for prompts of 12 or more characters, in the other
registered agents' panes) before sending, and only text that appears after the
send counts. A peer pane Herdr reports as not found (its pane, tab or workspace
was closed) cannot receive the prompt: it is skipped and logged as
`peer-skipped` in `.agentctl/NAME/readback.jsonl`; any other failure to read a
pane before sending leaves the message pending. Delivery is reported only with evidence: the submission saw the
prompt printed in the target, or the prompt newly shows in the target's
scrollback within 5 seconds (for the `start --file` brief, within the
`--working-timeout`, since a harness that has just started can take longer to
print its first prompt), and the recipient check still passes. Text is compared
without whitespace and without the inline Markdown markup a harness may drop
when it prints a prompt (`` ` ``, `*`, `_`, `~`, `\`). Anything
else is quarantined under `queue/failed` (exit 76) for the operator, and is
never retried automatically:

- a check after the write fails, or the prompt newly shows in another
  registered agent's pane and not in the target (`"probable_misroute": true`,
  with the panes involved in the error and in `.agentctl/NAME/misroutes.jsonl`);
- the target does not show the prompt where typed input lands, and the prompt
  newly shows in several other panes, or another registered agent's pane
  already showed it and its count did not rise (an old copy may have scrolled
  out as a new one came in, so a new occurrence there cannot be ruled out);
- the target never shows the prompt (delivery is unproven; recorded in
  `.agentctl/NAME/readback.jsonl`).

One paste lands in one pane, so a target that printed the prompt, or newly
shows it where typed input lands (its composer or a user turn, not a tool's
output), received it whatever other panes show: the same words sent there too,
as a broadcast does, or still on their screens from earlier, are no evidence
against it. Such a send is delivered and logged as `attributed` in
`readback.jsonl`; quarantining it would invite a duplicate when someone resent
it.

Nothing is typed into any other pane. Setting `AGENTCTL_MISROUTE_COUNTERMAND=1`
enables an experimental countermand instead: Esc and "Ignore the previous
message: it was sent to the wrong agent by agentctl." to the program that got
the prompt, under that pane's input lock and occupant checks, followed by one
retry. It is off by default.

When `herdr status server` prints `capabilities: input-expect`, each write also
carries the pinned terminal, and Herdr itself refuses a write to a pane that
holds another terminal, so replacement of the pane cannot receive the input.
Without that capability the window between the last check and Herdr's write
remains, and only the check afterwards detects a replacement. A program exiting
inside the same terminal is outside Herdr's knowledge in either case.

Records written before anchors existed refuse input until `agentctl adv session anchor NAME`
pins the terminal and harness process now in the pane. Run it only after
looking at the pane and confirming it is that agent. A record whose anchor no
longer matches needs `--replace`, for the same reason.

`anchor` also records the pinned process's command line as the record's launch
spec, which is what `revive` replays. `--session-id ID` names the native
conversation when Herdr reports none; a Claude agent anchoring itself can pass
`--session-id "$CLAUDE_CODE_SESSION_ID"`. An ID that contradicts Herdr's report
or a session the record already holds is refused; changing conversations is
the explicit `--new-conversation` rebind, with its queue safeguards. Without
it, the conversation is Herdr's report, then the one agentctl recorded at
start, then the one the command line selects. When the
command line cannot be read, a replaced harness loses its old spec and
`--session-id` is refused; the result's `launch_spec_source` says which spec,
if any, the record now holds.

For a Muse pane or a root slot relay, whose harness process is pinned when it
starts, `anchor` re-pins nothing: it only reads that same process generation's
command line into the launch spec, which backfills a spec for a record written
before launch specs existed. It refuses when the pinned process is not provably
alive or its command line cannot be read.

`agentctl rename OLD NEW` changes the registry entry, the Herdr agent name, and
the tab label of a running native agent together; an adopted agent's alias is
renamed without touching its foreign presentation. Use it when an agent's warm
context is still useful but its purpose changed; otherwise start a new agent.
Rename refuses when NEW is registered, named in Herdr, or a tab label in the
workspace, and when OLD has no anchor. It writes a journal under
`.agentctl/.renames/` first; if it is interrupted, both names refuse every
command until the same `agentctl rename OLD NEW` is rerun, which verifies the
pane again and finishes. The record keeps its earlier names in `name_history`.

Chat bindings (#2818 agentctl-rename-binding-guard) are guarded in both
editions, although the bindings and their bridge are the Rust edition's.
Before writing its journal, rename scans the bridges registered for discovery
in the registry, plus any repeatable `--bridge-state DIR`, for active thread
bindings for the agent's generation token (current or former), or an
empty-token binding naming OLD. With
any found it refuses by default, listing each thread and the two flags, and
renames nothing; `--keep-alias` does not waive the refusal, because the binding
file would strand again at expiry. `--move-bindings` carries each binding to
NEW inside the rename journal, token unchanged, and queues one
`[agentctl chat bridge]` notice in each thread for the bridge to post;
`--end-bindings` ends each binding with reason `renamed` and queues an
`[agentctl chat bridge]` notice saying later messages there go to the
coordinator. An interrupted rename is rerun with the same flag, and
the binding step finishes exactly once. A bridge whose bindings cannot be read
refuses the rename, naming the path. The result reports `chat_bindings` and
lists any evidence the scan could not check in `chat_bindings_unchecked`, also
as a warning on standard error, never as empty (#3049
chat-lookup-state-failures): a sealed, linked, file or crowded `bridges/` or
bridge index, a corrupt, public, linked, pipe or oversize index entry, a
gone or unreadable state, or one physical state claimed for two registries,
in both editions and without a sealed directory raising. Names sort before
either 256-entry cap, every `bridges/` entry is evidence, index temporary
names are noise, and bind-mount and link spellings of one bridge are one
bridge. Bridges not registered for discovery and not named with
`--bridge-state` were not checked. wrkslots slots
and scheduled prompts that name OLD are not changed. Chat authorship
(#3060 chat-authorship-events) is the Rust bridge's work. The Python
edition has no event producer or sink. So a notice a Python rename
queued carries unknown authorship in a sink record. An earlier pending
notice it queued with no author is unknown too. A lost file the Rust
bridge makes again from the pending source reads as a binding notice,
because the source proves that much. A name stamped at writing time
stands after a rename, so rename rewrites no authorship. The chat
userguide gives the closed kinds, the wake, and the upgrade order.

`agentctl doctor` compares every record with what actually runs it and prints one JSON report. A headless record has no harness pane, so doctor probes its wrapper over the control socket and reads its queue and event log instead (#3091): `wrapper-not-running`, `wrapper-unreachable`, `wrapper-session-mismatch`, `headless-harness-not-running`, `headless-session-missing`, `headless-turn-failed`, `viewer-missing` for a recorded console viewer that is gone, `viewer-stale-tail` in Rust for a live tail that is not the paved console, `stop-requested`, and `takeover-needs-handback`, with the evidence under the row's `headless` object. No viewer is not a finding, unreadable queue or event-log evidence is `headless-evidence-unreadable` rather than a zero, a quarantined input on a running lane is `headless-input-quarantined`, and a registry with nothing for Herdr to prove does not call it; a recorded viewer does need the census, and Python proves the tab present where Rust also knows an idle shell from a live console. Both editions answer this way; the Python edition runs no wrapper, but a registry it doctors may hold one. Interactive records are compared with Herdr:
per record `workspace-missing`, `tab-missing` and `pane-missing` (Herdr has
closed it; doctor reports it and goes on to the other records), `harness-exited`, `harness-kind-mismatch`,
`harness-replaced`, `terminal-mismatch`, `tab-moved`, `label-mismatch`,
`herdr-name-mismatch`, `workspace-mismatch`, `rename-incomplete`,
`unanchored`, `duplicate-claim`, `harness-orphaned` (the pinned harness
process is positively dead in this boot and its own process group still
holds a live same-kind process in the pane shell's session, outside the
foreground, #1603 agentctl-orphaned-harness; the row's `orphaned_harness`, which a single agent's
`status` carries too, names those pids and the remedy — stop them first,
then `agentctl revive NAME`, never revive while the group lives. A live
leader or foreground group, another group or session, an unanchored record
and a pin that never led its group prove no orphan), `slot-owner-bind-owed` (a running slotted
agent whose wrkslots owner bind refused past its retries, #1604; the row's
`slot_owner_owed` names the slot, the last reason and the exact
`agentctl rebind-slot NAME` remedy), and the informational `viewer-reexecuted`
(Rust distribution: an agentcloud tab's agentterm re-executed itself, as an
in-place upgrade does, so it runs another executable than the one recorded; the
row's `detail` names the recorded and current device and inode and the new
path); per workspace `label-collision` and the informational `unmanaged-tab`. The Rust distribution's report also lists under `native_session_duplicates` every native session id recorded under more than one distinct name, live or archived, with each binding's name, `recorded_at` (the record's `created_at`), source (`observed` or `asserted`), archived flag, lifecycle and cwd; a non-empty list is a finding, because two names on one native session are not independent seats. Under `registry` it also reports `chat-skill-link` for a team a discovered chat bridge serves, once for each of `.agents/skills/agentctl-chat` and `.claude/skills/agentctl-chat` that isn't a link resolving to a directory whose `SKILL.md` names `agentctl-chat` (#3136): the row's `problem` is `missing`, `not-a-link` for a copy that would go stale at the next update, `broken-link`, `not-the-chat-skill`, or `unreadable`, and its `remedy` names the links to make. A valid user-level link covers a team path that doesn't exist — the shared user agents directory or Codex's or Muse's own for the agents path, Claude's for its own, in the directories the skill installer resolves — while a bad user link is named rather than called missing and a wrong team path isn't excused, since it can shadow the user one. The team root is the parent of a registry named `.agentctl`, so an unbridged team and a registry that isn't a team's owe nothing, and a bridge discovery can't see — its state isn't under `bridges/` and the index is off, or its first run hasn't registered it yet — isn't covered. It exits 0 when clean and 1 with findings, and
changes nothing unless `--repair-labels`, which restores the label and Herdr
name of an owned agent only when every other check still passes. agentctl does
not schedule doctor; run it by hand, from cron, or from a coordinator's health
tick.

The Rust edition's doctor also reports `orphan-restart-journal` under
`registry` (#3492 orphan-restart-journal): an ordinary restart journal at
`exited` whose exact generation is archived and proved stopped, with no live
record and no revive, rename, departure or queue custody beside it. An
archived record that says `stopped` is that proof. One that still says
`running` counts only when the `stop.json` beside it is dated at or after the
restart began and every process the record names is proved dead; an older
receipt, a live process or a probe that can't tell leaves the journal
standing. That journal wedges the name, because restart needs a live record,
`revive --archived` fences on the journal before it can restore the newest
archive, and the org snapshot refuses every grant in the registry while it
pins the name; those refusals name the remedy conditionally, in this edition
too. `agentctl doctor --repair-orphan-restart-journals` retires each proved
journal whole into `.restarts/custody/retired/`, re-judging it under the
operation, binding and lifecycle locks and moving it with a numbered copy when
the custody name is taken. The report masks generation tokens, names what
stayed standing and why, and exits 1 when a proved journal couldn't move,
beside whatever did; it carries `agentctl-doctor-orphan-restart-journals/v1`
under `--json` and won't combine with another doctor report or repair. A torn
record, an unreadable or empty archive, another pinning phase, a switch or
replace, and a pending revive or rename all stay standing with their reasons.
A restart that hasn't begun exiting and a journal the stale sweep would clear
pin nothing, so the report doesn't list them. This edition doesn't have the
flag and retires nothing, as with `--repair-native-sessions`.

## Goals and native conversation identity

```sh
agentctl goal reviewer 'Complete the cancellation review'
agentctl goal reviewer
agentctl adv session bind-session reviewer NATIVE_SESSION_ID
```

Submission, confirmed delivery, native goal state, and completion are four
different things:

- **Submission.** `agentctl goal NAME TEXT` records the requested objective and
  submits a native `/goal` command for Codex or an ordinary goal instruction
  for other harnesses, through the same durable queue as `send`. A goal that
  cannot be typed yet stays `pending` in that queue; nothing was submitted to
  the harness. Before a drain types a pending Codex goal, it reads the
  thread's native goal (#3180 codex-goal-pending-retype): an objective
  Codex already holds exactly, whatever its status, is filed delivered
  with `native_goal` proof and nothing typed, so no Replace-goal picker
  opens over the prompts behind it. Any doubt — no session, a transport
  that can't answer, a different goal — types the goal as before. A picker
  that's already open is never typed over. A slash or goal a working
  pane holds doesn't strand the queue behind it either: the drain probes
  it rather than waiting out its budget, ordinary prompts behind it
  deliver in their own order, and `agentctl status` names the
  `head_of_line_block` while the watcher reports a stale held slash once.
  A dialog or any other refusal still stops the drain, and `agentctl adv delivery prompts` names it
  at the widths panes draw it, wrapped option descriptions included, so
  `agentctl adv delivery answer --option 1|2` can choose either option.
- **Confirmed delivery.** `delivery: delivered` in the `goal` result (and
  `goal_delivery` in `status`) proves only that the goal prompt was confirmed
  in the exact pane, apart from the `native_goal` case above, where Codex
  already held the exact objective. Otherwise it does not prove the harness registered a native goal,
  and `possibly_submitted` does not even prove the prompt arrived.
- **Native goal state.** Only the `goal` command reports whether native state
  is available: `agentctl goal NAME` with no text queries it, and a goal
  submission that is delivered returns the same check. `status` never calls
  the goal RPC — it shows the requested objective (`goal_source: requested`
  when one was set) and `goal_delivery`, so it cannot say a native goal
  exists or is complete.
  Native inspection is Codex-only and requires a known conversation ID and a
  working goal RPC interface: success reports `source: native` with a
  `native_status` (`absent` when Codex holds no goal), and anything else —
  another harness, an unknown session, or a failed RPC — reports
  `source: requested` and `native_status: unverified`, with `native_error`
  naming the Codex failure.
- **Completion.** Only `native_status: complete` from `goal` is native
  completion. A requested or delivered goal, an idle or done pane, and a
  finished `wait` are not completion; for a harness without native inspection,
  completion is what the agent reports in its conversation.

If the ID was not reported automatically, use `bind-session` with the ID
reported by that exact agent. A shared working directory is not sufficient
evidence of identity.

Herdr reports no conversation ID for Muse or Codex, so `start` and `adopt`
read it from the session files the agent's own processes hold open: the
`.session.lock` of its Muse session directory (sub-agents' sessions excepted),
or the main-thread rollout of its Codex thread (sub-agent threads excepted).
Codex writes that rollout only once it has a first prompt, so `start` looks
again after delivering a startup brief. The record keeps it as `observed`, so `revive` (and `revive --archived`)
resume that conversation with no `bind-session`. A Claude Code lane already
carries the ID agentctl launched it with. When the processes hold several
such sessions, agentctl does not choose: the record keeps no ID, says why
under `native_session_unknown`, `start` and `adopt` print a warning and add a
`native_session_warning` to their output, and `revive` refuses with that
reason until `bind-session` names the right one.

In the Rust distribution, no path that binds a name to a native session (`start`, `adopt`, `revive`,
`restore`, `bind-session`, or pane recovery) binds a session already
recorded for a different name, live or archived: it refuses naming both
names, or, for a session captured from a live pane, records the lane's
session as unknown instead. A session revive only finds on disk (the
record names none) is likewise never inferred from the newest session in
its working directory when another seat, live or archived, shares that
directory, and several sessions naming one directory are never guessed
between; `bind-session` names the right one.

`goal`, `bind-session`, and `drain` apply to the native interactive adapter.
Headless turn runners expose their supported operations in `agentctl status`;
they do not acquire native goal RPC support by using Herdr for presentation.

An installation can select its native goal RPC with
`--goal-command-json '["/absolute/path/to/goal-rpc"]'`. Only `goal`
exposes whether the native state is available, as above; unverified intent is
not reported as a completed native goal.

## Stop and recover

Record tokens are compare-and-swap guards, not credentials, and printed
output redacts them by default: every `token`, `previous_token` and edge
token prints as `sha256:<12 hex>`, the first 12 hex digits of the value's
SHA-256. Field names do not change, so JSON consumers parse the same
shape, and two records still show different markers. Copy the marker
straight into `--expected-token`: it is accepted wherever a raw token is,
and it refuses after the record is replaced, exactly as a mismatched raw
token refuses. `--show-tokens` prints the exact values instead, for
debugging only; whole replies are often saved or shared, so do not share
`--show-tokens` output. The flag covers printed results on stdout only:
error messages, hints and recovery commands on stderr always carry the
marker, never the value. A printed archive path carries the marker in
place of the token, so it does not name a directory on disk; rerun with
`--show-tokens` when you need the exact archive path.

```sh
agentctl stop reviewer
```

Every refused stop prints a reason and a `Recovery command:` line. The command
keeps the selected registry and Herdr executable, with shell quoting ready to
copy. Retirement advice includes the saved token. For an adopted record with no
saved shell identity, it also includes the raw record digest. Unverified
ownership, pending renames, and pending moves produce a `doctor` command for
inspection. An interrupted revive
provides the command that finishes its recorded transaction with the saved
token.

Stopping closes only a runtime created and owned by the session manager, then
archives its state. For an adopted `herdr-foreign` record, stopping means safe
unregistration: the manager verifies the supported shell's exact recorded
generation, verifies the live agent or proves the same pane and tab contain
that shell at an idle prompt, saves a terminal snapshot, repeats those proofs,
archives its record and queue, and leaves the pane, tab, and process untouched.
A live pane may have moved to another tab in the same workspace; its process,
session, and original shell identity must still match the record. An adopted
record without the shell's boot ID, PID, start ticks, and executable
device/inode cannot be retired automatically, whether the agent looks live or
absent. When the recorded pane is gone from Herdr's pane list and Herdr
positively reports its workspace, tab or pane as not found (`agentctl doctor`
shows `workspace-missing`, `tab-missing` or `pane-missing`), there is nothing
left to verify or close: `stop` archives the record as stopped, writes the
finding and Herdr's refusal to `stop.json` in the archived directory, reports
it as `source`, and exits 0. A Herdr outage is not such a report, so `stop`
still refuses.

A narrowly scoped recovery command exists only for an identity-less
`herdr-foreign` record whose raw JSON omits `foreign_shell_identity`. When the
record generation is verified, the refusal prints a command with the recovery
selector, its expected token, and its raw record digest.
`agentctl stop --help` describes these recovery options.

All three options are required together. Under the name and pane locks, the
manager re-reads the exact record bytes, requires the token and digest twice,
and requires one exact recorded pane/tab/workspace/cwd with no agent or native
session. The pane must contain a supported idle shell with no descendants, and
its boot ID, PID, start ticks, executable device/inode, and executable path must
remain identical around bounded output capture. It then atomically moves the
record, queue, and snapshot into the archive. It never signals, closes, moves,
renames, or reports the foreign pane. An explicit `null` identity field is not
the missing-key shape and is refused.

If a managed `herdr` agent has exited and its exact owned pane has returned to
an idle shell, normal stop requires an explicit generation assertion. The
refusal prints the command with the verified token filled in:

```sh
agentctl stop NAME --expected-token TOKEN
```

This path requires the exact one-pane tab, workspace, canonical cwd, absent
agent/session, descendant-free supported shell, and unchanged shell generation
around capture. It closes only the recorded pane. A moved pane, sibling pane,
replacement process, capture failure, or changed registry generation refuses
before close or archive.

### Keep the slot: the coordinator teardown sequence (#3000)

A lane that holds a wrkslots slot stops by default only when
`wrkslots slot-blockers` judges the slot removable, and the slot is then
removed after the lane retires. That coupling has no answer for a slot
that must stay — handed to a successor, still holding work to land, or
released (a RELEASED slot still reads `no-handoff` to the blocker
collector, which tests only the structured `finish` handoff, not the
`write-handoff` sidecar `release` binds to) — and a still-open pane is
itself `live-processes` in its own slot. `agentctl stop NAME --keep-slot`
is the coordinator's explicit assertion that the slot stays: wrkslots is
not consulted at all, the recorded pane closes (an adopted record only
unregisters, as always), and the slot is recorded
awaiting a coordinator decision in the stop result and the archived
`stop.json` (`slot_kept`), beside the archived `agent.json` that already
carries the slot and its project. Wrkslots' own active record is not
rewritten; its owner identity stays, dead or released. If the resolved
wrkslots cannot answer `slot-blockers`, a default stop refuses unchanged
naming that executable and the remedies — update it, re-pin `"wrkslots"`
in the project's `.agentctl/profiles.json` to a current one, set
`AGENTCTL_WRKSLOTS_BIN` to a current one for that command, or rerun the
same command with `--keep-slot` (#3004).

The exact sequence, per case:

```sh
# 1. Live, handed-off, released, dirty, or successor-held slot.
#    Read the handoff first when there is one; then retire the lane only.
wrkslots read-handoff SLOT --coordinator-pid PID   # when a handoff exists
agentctl stop NAME --keep-slot
#    Only when the slot itself should go, and no successor uses it:
wrkslots remove SLOT --coordinator-pid PID --expected-generation N

# 2. The harness exited and its pane sits at the idle shell. The command
#    above refuses asking for a token and prints the exact retry:
agentctl stop NAME --expected-token=sha256:<12 hex> --keep-slot

# 3. Status is unknown. One agent's status prints dead_native_recovery:
#    the token marker, the raw agent.json SHA-256, and this whole command.
agentctl status NAME
agentctl --registry=REGISTRY --herdr-bin=HERDR stop NAME --retire-dead-native \
  --expected-token=sha256:<12 hex> --expected-record-sha256=<64 hex> --keep-slot
```

Case 3 succeeds only when Herdr reports the agent gone or the
previous-boot proof holds; it archives the pinned record bytes and
closes no pane. Any record rewrite after the status invalidates the
digest, so rerun `status` rather than editing the command. An unknown or
mismatched agent still present in the pane refuses identity as before:
no flag closes a pane agentctl cannot prove it owns.

A `stopping` record is a stop that died before archival (#3050
stopping-recovery). A stop writes that lifecycle before it ends the
harness and closes the pane, so a self-stop from inside the pane, or any
crash there, can leave it behind once its lifecycle lock is released; a
coordinator handover made first stays on the new coordinator. It needs
no hand edit and no weaker proof: case 2 recovers the exact pane at its
proved idle shell with the token, and case 3 archives the pinned bytes
only when Herdr reports the agent gone, the previous-boot proof holds,
or a custom pane is proved a plain shell. The same forms apply without
`--keep-slot` when no slot is held. A live or unproved agent, a missing
pane in the current boot with a stale Herdr object included, refuses
both dead paths and changes nothing.

`--keep-slot` bypasses only the slot judgement. Every agentctl guard
still applies: record generation, pending move, coordinator handover,
moved, sibling, or human panes, workspace and identity rechecks, and
queued UI input (unless `--discard-queued-input`). Only the recorded
pane closes — identity is the record's pane, never the shared slot
directory — so a successor working in the same slot is untouched. There
is no idle check, as in any stop: a working lane can be closed, and its
undelivered prompts are stranded-cancelled with a coordinator notice,
never silently lost or replayed. The flag refuses by name for an agent
holding no slot and for non-interactive runtimes, whose stop never
consulted wrkslots. Later removal is wrkslots' judgement by its own
rules: a released slot can go once its handoff is read and it is unused;
an unreleased slot still waits for a dead owner, its TTL, and liveness.

An unavailable terminal server is not proof that an agent died. A lost terminal
view is not proof that a headless runner stopped. Preserve the registry and
inspect `status` when ownership checks refuse an operation.

Interactive prompt delivery distinguishes pending input from uncertain input.
Do not delete a queue or resubmit an uncertain request simply because no final
answer is visible. Check the native terminal, conversation, and durable artifact.
A generation change prevents old work from being silently redirected to a new
worker with the same name.

Most commands print JSON; `read` prints text and documentation commands print
prose. Successful operations exit 0. Pending interactive work exits 75 and
uncertain submission exits 76; failures include a diagnostic. Read the reported
outcome and saved artifact instead of treating every nonzero exit as a request
to submit again.

## Headless Claude agents (Rust edition)

An interactive coordinator is a TUI that every other program types into and
reads back from the screen. Typing is exclusive and slow, and screen reads break
when the harness redraws. A **headless** agent instead runs one persistent
`claude -p --input-format stream-json --output-format stream-json` process.
Inputs go in as structured lines that Claude Code acknowledges by their own ID,
so "the model started this input" is a fact the harness reports, not a guess
from the screen. Owner chat can be delivered between tool calls of a running
turn. What the agent does is written to a typed event log that any number of
`agentctl tail` views can follow. The same wrapper runs Muse, Pi, Antigravity and Codex,
each through its own adapter, so the queue, the event log, `tail`, `console`,
`status`, cancel, revive and restore below aren't Claude features
that the others approximate. Interrupt isn't in that list, because
Antigravity's stream carries no interrupt command and its lane refuses one
by name, and approvals and compaction diverge the same way; where this
section describes those commands, it says which lanes take them. Codex
differs enough to need its own subsection near the end of this section, because its transport can't steer, can't ask for
approval, and mints its own thread.

```sh
agentctl start coordinator --mode headless --harness claude --cwd ~/work/project \
  --model claude-opus-5-5 --harness-arg=--settings=$HOME/.local/etc/coordinator-settings.json \
  --no-launch
agentctl adv ops install-units --headless coordinator --dest ~/.config/systemd/user
systemctl --user daemon-reload && systemctl --user enable --now agentctl-headless-coordinator.service
agentctl tail coordinator --follow          # in a Herdr tab: the view of the agent
agentctl console coordinator                # the same view, plus an owner input line
agentctl send coordinator 'Status of the open lanes?'
agentctl send coordinator --urgent 'Stop what you are doing and answer this'
agentctl interrupt coordinator              # end the running turn
agentctl approvals coordinator              # permission prompts waiting for the owner
agentctl approve coordinator a4182          # at a terminal: let the held call run
agentctl deny coordinator a4182 --reason 'use the fork'
agentctl compact coordinator                # queue /compact for the turn boundary
agentctl status coordinator                 # agent_status from the wrapper, queue counts, last harness exit
agentctl stop coordinator                   # clean stop, archive record, queue and log
```

`agentctl console NAME` is the owner's seat at a headless agent: the
`tail --follow` rendering above a raw-mode input line. It runs only for
the owner at a terminal (both standard streams are terminals in the
foreground, `AGENTCTL_AGENT` and `AGENTCLOUD_SESSION_ID` are unset, and
no coding-agent harness is an ancestor), and only for local headless agents. Enter queues the line
through the wrapper as a plain user turn — byte for byte as typed, with
no sender framing — logged with its origin (`from console:USER`); a
bracketed paste is one message, and on a lane that can ask an approval
`approve aN` / `deny aN [reason]` answer the waiting one instead of
being sent; a Codex, Antigravity, Pi or Muse-exec console doesn't offer them in its
banner or `/help`, because nothing there can wait for an answer.
On a lane that takes an interrupt, `/interrupt` (or Ctrl-C
twice on an empty line within two seconds) asks the wrapper to
interrupt the running turn. An Antigravity console offers neither: the
banner and `/help` omit the command, a typed `/interrupt` line is refused
in place with any message kept in the editor, and Ctrl-C interrupts
nothing there, so stopping the lane is the route. Ctrl-C clears a
non-empty line, a single empty-line Ctrl-C only shows a hint where an
interrupt exists, and Ctrl-C never leaves. Ctrl-D
or `/quit` leaves, and every exit prints
`Disconnected from NAME; the agent is still running`. If the
wrapper's socket goes away the console says so once and keeps the
line. Leaving never touches the agent. `tail` stays the read-only
follower for pipes, scripts, and extra views.

Every headless agent also gets that console in a Herdr tab, automatically
(#1973): `start --mode headless` opens one, and the wrapper itself keeps
ensuring its own tab while it runs — a viewer tab that is missing, killed,
blank (Herdr restored the tab as an empty shell), or still running the old
read-only `tail --follow` is replaced by `agentctl console NAME`; a live
console is left alone. Because the wrapper does this, a headless unit that
starts at boot before Herdr is up still gets its tab when Herdr appears,
with no separate step to remember. To bring a pre-#1973 headless unit up
to date, no unit conversion is needed: its `ExecStart` already runs
`run-headless`. Point the unit at a current agentctl (refresh the
services snapshot it runs, or rewrite it with `install-units --headless`),
then `systemctl --user daemon-reload` and restart the unit; the wrapper
recreates the console tab itself on its next pass (within seconds), and
`agentctl status NAME` shows the recorded `viewer_tab_id`.

`start --mode headless --harness claude` registers an `adapter: harness-wrapper`,
`mode: headless` record with a new session UUID (`--resume UUID` keeps an existing
session begun in the same working directory). Without `--no-launch` it also starts
the wrapper as a detached process logging to `REGISTRY/agents/NAME/headless.log`. With
`--no-launch` a supervisor runs `agentctl run-headless NAME`; `install-units
--headless NAME` writes that user unit (`Restart=on-failure`, `KillMode=mixed`,
`TimeoutStopSec=120`, the installing shell's PATH and CLAUDE_CONFIG_DIR, and the
`claude` found on that PATH) and nothing else. `--model` becomes `--model`, and every
`--harness-arg` is passed to Claude Code after the protocol arguments; the
wrapper owns `-p`, the formats, `--session-id`, `--resume`, `--continue` and
`--bare` and refuses them. It also owns `--permission-prompt-tool`: unless the
record's arguments give `--permission-prompts none`, it runs Claude Code with
`--permission-prompts host --permission-prompt-tool stdio`, so a tool call that
would ask a human waits for the owner's answer (**Approvals** below) instead of
being denied. `run-headless --no-approvals`, or `--permission-prompts none` among
the harness arguments, denies such calls at once, logged as `permission.denied`.

**The wrapper** (`agentctl adv ops run-headless NAME`) holds `REGISTRY/agents/NAME/headless.lock`,
so one agent never has two harness processes. It starts Claude Code with
`--resume SESSION` when Claude Code has a transcript for the session and with
`--session-id SESSION` otherwise, and is the **only drainer** of the agent's
queue: `send`, `drain`, agent-teams delivery, watcher and restore notices, and
every other sender only enqueue into `inbox.v2/` — an ordering item
excepted, since a slash teaching deliberately lands in `inbox/`, which
preserves the common queue format without changing who drains it (the
wrapper is still the only drainer, and Python refuses wrapper receipts
outright rather than reading that teaching) — and wake it through
`REGISTRY/agents/NAME/control.sock` (mode 0600, no network listener). Each item moves to
`inflight/` with the usual at-most-once stamps and `harness_input_id` (a fresh
UUID per attempt), then `paste_started_at`, then is handed to a writer thread
that feeds the harness. It moves to `processed/` with `started_at` only when
Claude Code reports the input `started`. `queued` is required within 30 s (counted
after a 120 s startup grace for a harness that just started), and an input queued
but left unstarted for 30 s by an idle harness is not waited on forever: both go
to `failed/` as `possibly_submitted`. An input cancelled before it started goes
back to its lane.
The next item is written only after the previous one started. Effective
`deliver: now` items are written mid-turn and start between tool calls; the
default, `turn-boundary`, waits for the running turn to end unless an urgent
head carries it in its bounded backlog. Urgent rank, that backlog, and the
child-done demotion are under **Delivery, interrupts and cancelled
inputs** below. On start, an `inflight/` item that was written before a crash is
looked up in the harness transcript: one the model received moves to
`processed/` with `recovered: transcript`; one the harness exited before
queueing, with the transcript proving no turn began, goes back to its lane
(`input.repended`); only the rest, whose proof is ambiguous, are quarantined,
never replayed. The same settle runs before a harness restart without
quarantining, so a crash-looping harness never consumes one queued input per
attempt; an ambiguous item is held (`input.held`) until the next wrapper start.
A combined (batched) input is returned only when the transcript proof names
the input id itself and no member of its group was queued or already settled. An unexpected harness exit is restarted with `--resume` (backoff, at
most 5 in 10 minutes, then exit 1 for the supervisor). When the harness died
inside a turn, or the previous wrapper stopped uncleanly, the agent gets one
notice telling it to re-read its records. The running harness's kernel identity
is kept in `REGISTRY/agents/NAME/harness.json` and in the record's `harness_identity`
(so caller-ancestry checks and agent-teams sender proof find the agent); a new
wrapper refuses to start while a harness an earlier wrapper started still lives.
SIGTERM or `agentctl stop` closes the harness's input, waits up to 60 s for it to
finish, and exits 0; a wrapper that exits on an error ends its harness too.

Converting an interactive Claude Code lane to headless is still stop, then
start on the same session, and the two commands now meet in the middle
(#3194 headless-session-writers). Closing a pane isn't a death certificate:
the launcher can sit in the pane's group while the native process runs in its
own systemd scope, catches the hangup, and holds `--session-id` through
graceful cleanup well past twenty seconds. `stop` therefore waits up to a
minute after the close for the pinned harness and every writer of its
session, and reports `harness_exited` with what the kernel proved, the way it
already did for Muse. A start that resumes a session (`--resume UUID`, every
headless harness but Antigravity, whose new start refuses a supplied
conversation) preflights the same writers before it writes a record or a
unit: it waits briefly for them to exit, then refuses by name with each
writer's pid and program. It doesn't signal them, because a session somebody
is legitimately using looks exactly like a lingering one; `stop` is the
command that owns ending one. If a wrapper's own start guard still refuses —
another wrapper holds the lock, a previous harness lives, or a second writer
appeared after the preflight — the reason also lands in
`REGISTRY/agents/NAME/headless-refusal.json`, writers included, and the failed
start falls back to that file when the journal gives it no lines, keeping
journalctl's own stderr beside it. On a host whose journal isn't readable by
the user whose units write to it, that's the difference between a reason and
"(no journal lines)".

A control timeout is a verdict (#3045 headless-control-stale-requests). A
request the wrapper's loop has not taken up when its wait ends is cancelled
and answered `not_run`, retryable, so a stale hold, console line, approval
or relaunch never applies behind exit handling; the frame carries the
caller's wait, so a short status or wake probe gets that verdict inside its
own deadline. A request taken up without an answer in time — an interrupt
on a silent harness is the standing case — is `outcome_unknown`, not
retryable, because it may have applied: the console keeps the line and
names the duplicate risk instead of saying not queued or not interrupted,
and a takeover whose hold did not land refuses, releasing a hold that may
stand first. Thirty-two non-stop requests may wait at once; a stop is
answered by its own connection, never behind them. One deadline bounds
each line at both ends, worst legal console and relaunch frames travel
whole within 2 MiB, and too-large, non-UTF-8, duplicate-key or trailing
bytes are refused by name. Approval display fields are bounded at
ingestion and a backlog lists the oldest rows that fit one answer, with
`pending` and `omitted` naming the rest. An approval or console peer is
the live process generation proved at connect, proved again when the
request runs, so a tool that connects, writes and exits cannot answer. A
recorded stop is proved the same way: only absence reads absent, a
directory, link or pipe at its path is damage named by name, and a clear
that did not clear errors instead of saying the stop was consumed.

`send` on a headless agent returns once the model started the input or the
delivery timeout (`--ready-timeout`) passed; `outcome` is `delivered`, `pending`
(still queued; the wrapper delivers it later) or `possibly_submitted`. `drain`
wakes the wrapper and waits for the inputs pending at the call, with the usual
exit status 0, 75 or 76. When no wrapper runs, inputs stay queued and both report
`blocked`.

**The event log** is `REGISTRY/agents/NAME/events/<generation>.jsonl` (mode 0600, one
JSON object per line, appended with one write each) plus `index.json`. A
generation's file is closed at 64 MiB and continued in `<generation>.1.jsonl`,
`<generation>.2.jsonl` and so on, so a wrapper that runs for months never grows
one file without bound. Every
event has `v` (1), `seq` (one more than the previous event of this agent, across
wrapper generations: `events#SEQ` is a stable address), `id`, `ts` (Unix ms),
`agent`, `generation`, `session`, `turn`, `causation` (the queue item that caused
it) and `type`, with type-specific `data`. Events describe; they never act:
replies still go through `agentctl chat reply` and messages through `agentctl
send`, so re-reading a log repeats nothing.

| Type | Data |
| --- | --- |
| `lifecycle.started`, `lifecycle.stopped` | wrapper build, cwd, settings digest; stop cause |
| `lifecycle.harness_spawned`, `lifecycle.harness`, `lifecycle.harness_exited` | pid and resume; harness version, model, permission mode; exit code, what happens next, and `stderr_tail` when the harness wrote to stderr: `lines`, its last lines (oldest first, masked, at most 20 lines of 512 bytes and 4 KiB in all) and `omitted_lines`, the earlier lines that did not fit. `agentctl status` shows the newest exit of the recent log as `last_harness_exit`, and `tail` prints the lines under the exit |
| `status` | `idle`, `busy`, `unreachable` (harness restarting), `stopped` |
| `input.queued` | `queue_id`, `harness_input_id`, `from`, `priority`, `deliver`, `excerpt` (600 bytes) |
| `input.started`, `input.completed`, `input.cancelled` | `queue_id`, `mid_turn`, `before_start`, `recovered` |
| `turn.started`, `turn.completed` | `cause` (`input`, or `self` for a turn the harness began); `outcome` (`completed`, `interrupted`, `error`), usage, `cost_usd`, `duration_ms` |
| `assistant.text` | the agent's prose, verbatim |
| `tool.started`, `tool.completed` | tool, a 200-byte summary with credential-looking values masked, `ok`, output size and line count, and `preview`: the result's first 8 lines (200 bytes each, credential-shaped words masked; none for `Read`, and nothing after a private-key header; `run-headless --tool-preview-lines N` keeps fewer, 0 none). A call that never ran because it was refused also has `summary` and `denied`: `source` (`hook`, `approval` for the owner's or the timeout's no, `no-approval-surface`, or the harness's own) and `reason`, the whole refusal text the model read (lines kept, masked, up to 4000 bytes) |
| `reply.sent` | after a successful `agentctl chat reply`, `agentctl send`, or `agent-teams reply`/`send` run by the shell tool: `channel` (`chat`, `agent`, `team`), `to`, and the `text` sent (inline, from a here-document, or read back from the named file, up to 32 KiB), or `file` when it could not be read |
| `permission.denied` | at the turn's end, each refused call: tool, summary, `tool_use_id`, and the `source` and `reason` of its `tool.completed` |
| `approval.requested` | a permission prompt held for the owner: `id` (`a` and the event's `seq`), tool, summary, `detail` and `complete` (the whole call, see **Approvals**), `reason` (the hook's or classifier's text, or the harness's description of the call), `reason_type` (`rule` when the harness gave none), `blocked_path`, `tool_use_id`, `timeout_s` |
| `approval.decided` | `id`, `decision` (`approved`, `denied`, `cancelled`), `by` (`chat:SENDER`, `console:USER`, `policy`, `timeout`, `harness`, `turn-end`, `harness-exit`, `harness-resolved`), the approver's `reason`, tool, summary, `tool_use_id`, `reason_type` (who asked, `classifier` or `hook` or `rule`), `message_carried` (whether the denial reason rode the answer itself, or queued as a tool-failure note instead), `waited_ms`, `timeout_s` |
| `approval.refused` | an answer the wrapper did not take: `id`, `decision`, `by`, `peer_pid`, `class` (`invalid`, `refused` for the agent's own process, `not_pending`, `ambiguous`, `incomplete`, `policy`), `message` |
| `input.consumed` | a queued chat message taken as the answer to `approval_id` instead of being typed |
| `compact.started`, `compact.completed` | trigger, tokens before and after |
| `interrupt.requested`, `error` | request ID; error class and message |

A starting wrapper continues `seq` from the larger of `index.json` and the last
complete line of the newest segment, truncating a partial final line. Segments
older than 90 days, then the oldest beyond 2 GiB, are pruned when the wrapper
starts and at every rotation; the segment being written is never pruned.

**`agentctl tail NAME`** reads the log without a lock. Each event is a line
with a dimmed time; inputs show their sender and delivery above the text, each
turn opens with a rule naming its number and sender and closes with one carrying
outcome, duration, tokens and cost, and tool calls show the command, then the
result with its first `--tool-lines` lines of output (default 4) and "… N more
lines". The agent's prose, inputs and replies are drawn as Markdown: line breaks
kept, each line soft-wrapped with a hanging indent, lists, headings, quotes,
aligned tables, and fenced code in a box that is never reflowed. On a terminal
the view is colored (inputs cyan, delivery blue, the agent's text green, tools
yellow, replies magenta, interrupts yellow, errors red) and follows the
terminal's width, read again before every event; `--width COLS` fixes it.
`--plain`, a non-terminal output, `NO_COLOR` or `TERM=dumb` give the same layout
without colors and with the Markdown markers kept; `--pretty` forces colors, as
for `less -R`. Control characters in sender or model text are shown as U+FFFD,
never sent to the terminal. `--follow` keeps printing across wrapper restarts,
`--last N` and `--since SEQ` select (a `--follow` with neither starts with the
last 200 events; `--since 0` prints the whole log), `--types tool.,turn.completed`
filters, `--json` prints events verbatim, and `--at SEQ` prints one event's whole
turn (exit 1 when it is gone). Only the segments a selection needs are read.
A hole in `seq` prints a gap line. It is unrelated to `read --output tail`.
A refused call prints as `⛔ denied TOOL  COMMAND`, then who refused it and its
reason, wrapped to the width and cut at 600 bytes (the event keeps all of it); a
held permission prompt prints its ID, command, why it was asked and how to
answer it, and its decision prints when it comes.

**Approvals.** A tool call that needs a person's approval (a PreToolUse hook's
`ask`, the auto-mode classifier's, a path outside the allowed directories) is
not denied outright: the wrapper answers Claude Code's permission prompt itself.
Claude Code first lets the host's own permission hooks settle the prompt, as in an
interactive session, and withdraws it from the wrapper when one does (the event
log then shows it `cancelled` by the harness). Otherwise the wrapper logs
`approval.requested` with an ID such as `a4182`, the whole call as the owner should
judge it (`detail`: the shell command, or the input as JSON, credential-shaped words
masked, up to 3000 bytes; `complete` is false when it had to be cut or masked).
**By default nobody is asked** (#2421 agentctl-asks-never-block): the agent's
approval timeout is 0, so after a 3 s grace for the host's own hooks the wrapper
denies the call by policy (`approval.requested` is marked `policy: deny-at-once`
and posted by no bridge, and an `approve` sent in the grace is refused;
`approval.decided` says `by: policy`), and the model
reads that nothing ran, why the harness asked, and to do it a way that needs no
approval or say what it needs; a bridge posts nothing for it. To ask the owner
instead, set `approval_timeout_s` (10 to 86400) on the agent's profile or at the top
of `.agentctl/profiles.json`, or pass `run-headless --approval-timeout SECONDS`,
which wins; the wrapper then holds the call until the owner answers or the timeout
passes, which denies it. An `adv chat run` bridge serving the agent follows
the event log and, once a prompt has waited 5 s, posts `[agentctl chat bridge] NOTICE: _AGENT wants to run: TOOL
(reason: ...) - reply approve ID or deny ID_` with the call in a code block to its
channel, then the outcome. A reason the harness made up from the model's own
description of the call is labelled `the agent says`; Slack markup and mentions in
it are neutralised. The owner answers in the channel with `approve ID` (`allow
ID`), or `deny ID` (`reject ID`) optionally followed by a reason the model reads;
the ID is required in chat, and a bare `approve` is delivered to the agent as an
ordinary message. Only a message the bridge admitted from its verified owners can
answer, and the bridge passes it to the wrapper (`by: chat:SENDER`) before queuing
it; the wrapper then takes that queued message as consumed instead of typing it,
and the request still earns its receipt. An answer the wrapper does not take (the
prompt is no longer waiting, the call was not shown whole, the sender is the agent)
is logged as `approval.refused` and posted back to the channel. A call whose detail
is not complete can be denied in chat but approved only at a terminal:
`agentctl approvals NAME` lists the waiting prompts with their detail and
`agentctl approve|deny NAME [ID]` answers (`by: console:$USER`; without ID, the only
prompt waiting; refused unless standard input and output are a terminal and
`AGENTCTL_AGENT` is unset). The wrapper never approves anything by itself. A hook's
outright refusal (exit 2 or `permissionDecision: deny`) never prompts and stays a
refusal; its full text is in `tool.completed`. The wrapper refuses an answer from the
agent's own processes: one whose control-socket peer descends from the harness,
shares the harness's control group (so run the bridge and the wrapper as separate
units, as `install-units` does, or pass `run-headless --approval-shared-cgroup`), or runs, itself or through an ancestor, with
`AGENTCTL_AGENT` naming the agent. This stops the agent approving its own call by
accident or by following posted instructions; it is not a boundary against a
hostile process of the same user, which can write any file the wrapper reads or
post to the chat with the owner's own credentials. A prompt still waiting when its
turn ends or the harness exits ends `cancelled`. `watch-agents` reports a held
prompt as an `approval-prompt` episode after `--approval-minutes`.

**Permissions.** A headless agent's settings file decides nearly everything (the
owner sees only what still asks; see **Approvals**): allow rules for the coordinator's tools and, because host settings or
a launcher sandbox may approve more than the file names, explicit deny rules for
what must never run. This example is a starting point; review it against your
Claude Code version (file rules use `Edit(...)`, which covers every editing
tool), keep host-specific rules in a private copy, have the owner sign it off,
and pass it with `--harness-arg=--settings=FILE`. The settings file's digest is
recorded in `lifecycle.started`.

```json
{
  "permissions": {
    "allow": [
      "Read",
      "Grep",
      "Glob",
      "Bash(agentctl *)",
      "Bash(git status*)",
      "Bash(git log*)",
      "Bash(git diff*)",
      "Bash(git show*)",
      "Bash(git fetch*)",
      "Bash(git rev-parse*)",
      "Bash(ls *)",
      "Bash(cat *)",
      "Bash(date*)"
    ],
    "deny": [
      "Bash(git push --force*)",
      "Bash(git push -f*)",
      "Bash(git push * --force*)",
      "Bash(git push * -f*)",
      "Bash(git reset --hard*)",
      "Bash(rm -rf /*)",
      "Bash(rm -rf ~*)",
      "Bash(sudo *)",
      "Bash(systemctl --user stop *)",
      "Bash(systemctl --user disable *)",
      "Bash(pkill *)",
      "Bash(killall *)",
      "Edit(~/.config/systemd/**)"
    ]
  }
}
```

**Taking over.** `agentctl adv recovery takeover NAME` moves the conversation to an
interactive Claude Code in a new Herdr tab (`--workspace ID`, default the
caller's): it marks the record taken over, holds the wrapper's deliveries and
waits for the running turn to end (`--wait`, default 600 s; `--interrupt` ends it
instead), stops the wrapper, and runs `claude --resume SESSION` in the agent's
working directory with the wrapper's `CLAUDE_CONFIG_DIR` and the record's
harness arguments minus `--permission-prompts`. The interactive session sees the
headless turns. `agentctl adv recovery handback NAME` ends it (SIGTERM, then SIGKILL after
half of `--wait`), closes the tab, and starts the wrapper again (with
`systemctl --user start` when the wrapper ran under its unit, else detached),
which resumes the session and so sees the interactive turns. This is Claude's
alone, because the holder in that tab runs Claude Code; a Codex, Antigravity, Muse or Pi
lane refuses takeover and handback by name. Moving a Codex, Muse or Pi lane
means stopping it and starting again on its session where that harness
allows it; Antigravity has no such route, since a new headless start can't
be given a conversation and the session its record names is the wrapper id,
not the bound native conversation. Only reviving or restoring the same
Antigravity record carries that conversation on.

One session never has two writers. A writer is any process whose command line
runs Claude Code on the session (`--resume SESSION` or `--session-id SESSION`),
checked directly in `/proc` because a launcher can exit while the real harness
it started keeps the session open. While the record is marked taken over a
wrapper exits 0 at once and `stop` refuses; a wrapper never starts beside a
writer, and when its own harness exits it ends the rest of that harness's
process group and any writer left in its own Linux session. A writer elsewhere
(a Claude Code resumed on the session in another terminal) or a process another
live record pins as its harness is never signalled. `stop` of a headless agent
signals nothing itself: it asks the wrapper to stop and waits, and refuses when
that would end the process running the command, such as the agent's own
harness, or a caller that runs the session while an older wrapper still sweeps
the whole host. Once it holds the wrapper's lock it also refuses, naming the
process, while a harness a previous wrapper started is still running:
archiving beside one would leave a live writer that no record names, and
`--keep-slot` consults no wrkslots that might have counted it. Stop that
process first, then rerun the stop. A pane lane has no equivalent file to
ask, so a harness that outlived its pane isn't refused this way. The tab's holder process keeps
`headless.lock`, runs the interactive harness in its own process group with the
terminal, and when it exits ends whatever is left of that session before it
records `lifecycle.released` and releases the lock. Handback refuses while a
takeover is still stopping the wrapper. Inputs sent while taken over stay
queued and run after handback; `status` reports `taken-over`, and
`watch-agents` reports a takeover whose interactive session is over while no
handback has followed.

**Watching.** `watch-agents` judges a headless agent from its wrapper's status
and the newest 512 KiB of its event log instead of a screen: a turn whose log
has not moved for the stall threshold is `stalled` (the notice names the tool
running and for how long), input queued behind a turn past `--turn-minutes` is
`turn-queued`, input left queued while the wrapper is idle is `stalled` after the
dead threshold, a dead or unreachable wrapper is `dead`, and an idle agent whose
last turn's prose has a configured verdict line is `child-done`, otherwise
`idle-no-verdict`, timed from the turn's end. Nothing can wait at a prompt, so
there is no approval episode, and the auto-interrupt policy, which reads a
screen, does not apply. `send --urgent` delivers mid-turn only where the
adapter takes mid-turn input; a Codex, Antigravity or Muse-exec lane keeps
the input in the durable queue for the next turn.

**Delivery, interrupts and cancelled inputs.** `agentctl send` queues a
`turn-boundary` input, which runs when the agent is idle. `send --urgent`
and a chat bridge with `--deliver-while-working` queue a `deliver: now`
input instead. Where the adapter takes mid-turn input, that input is
written into the running turn and starts at the next tool boundary, so a
long tool call still holds it; it does not interrupt the turn. Codex,
Antigravity and the Muse exec relay take no mid-turn input, so the wrapper
writes nothing there while a turn runs and the input stays in the durable
queue, however urgent the sender marked it. Antigravity is stricter still:
its positional stream takes exactly one queued item per turn, so the ranking
below picks that item and no combined backlog rides with it.

Urgent inputs rank by whose work they are (#2834 agentctl-delivery-lag).
The wrapper derives the rank in memory from existing queue fields, so no
stored file changes and an older build reads the same queue. Owner shape
wins first. An exact watch-agents child-done notice — its hashed id,
supersede key, and verdict line all agreeing, the 4-hour, 12-hour, and
red notices included — counts as normal and turn-boundary whatever it
stored, so a finish never blocks a peer STOP, is never a mid-turn head, and
never goes mid-turn alone except by the fairness release below; it does ride
an urgent batch as normal work. Its file and, when it is the primary item,
its `input.queued` event keep the stored
urgent `now` fields. Other watcher notices are the enumerated producer
shapes, each needing its id shape and its text: `agent-watch-` notices,
status-request pages, recovery attempts, the recovery-ladder, stale-draft,
and stuck-paste colon families, and restore watch alerts, with `-r1` to
`-r3` requeue suffixes only where that watcher can make them. The `from`
field proves nothing, and restore notices, chat reminders, revive and
restart work, turnover, and unknown internal items stay peer items, so a
future watcher family ranks as peer until it is added.

Dead inputs are filed before scheduling. In each scheduling scan a pending
expired, tombstoned, already-retired, or invalid-deadline input moves to
`cancelled/` under the delivery lock, so it is no head, backlog, or barrier
and takes no size capacity; consumed approval messages settle first. A
tombstone a contended cancel left on a failed barrier settles differently,
since the scan moves that release onto every failed copy, stamps the work
queued by the tombstone's time, and removes the tombstone unless a live
copy still needs it, instead of moving the barrier. This
is filing before scheduling, not a reaper: a held or paused wrapper, or an
input in flight, defers the filing to the next scheduling scan.

While a turn runs, the head is an effective urgent `now` input: owner
urgent first, then peer urgent, then watcher urgent, in queue order inside
a rank. A turn-boundary urgent input is never the head, and a special head
(a console slash line, an urgent turnover handoff) goes alone. A batchable
head carries bounded backlog in one combined input, itself first for
reading and for size: every other live batchable urgent input, `now` or
turn-boundary, by rank then queue order, passing a fresh special item;
then live batchable non-urgent inputs before the first live special item
in queue order — owner inputs by priority, then normal in queue order, a
child-done notice and a normal `now` input included, then low. Nothing
non-urgent at or after that special item rides past it, and a special
urgent input never rides. There is no older-urgent barrier: an older
batchable turn-boundary urgent input rides behind the head or, when the
size group cannot fit it, stays in the tail while the head goes. The group
stops at the first input that does not fit the harness input limit, with
no skipping to fit smaller later inputs; an oversized head goes alone, and
the tail stays pending, so a size tail can wait past the running turn. If
the head dies between the scan and the delivery lock, nothing from its
group is written and the wrapper scans again; a backlog input that dies in
that race is skipped, with no backfill. Members share one `batch_id`, each
stored text appears verbatim under its heading, and the events are:
one `input.queued` for the primary input, one `input.started` per member.
With no urgent head, the normal and low loop applies: only `now` normal and low inputs
go, a non-owner one waiting for an older live input of its own effective
priority, owner inputs exempt, and a normal `now` input carries nothing.

The fairness backstop uses its own counters: a combined mid-turn urgent
input counts once, and a normal member marks the turn's normal work without
discharging the debt. After an urgent-only boundary or three mid-turn
urgent starts, the oldest aged batchable normal input, a child-done notice
included, goes alone unless an owner urgent `now` input is pending; that
backstop single can pass a special item that is not the oldest normal
input. When the oldest normal input is special, non-owner inputs wait for
its boundary and an owner urgent input goes strictly alone, carrying
neither the held urgents nor other owner work. A size tail is bounded by
this backstop, not by the turn it queued in, and a normal member riding
one batch can make a tail behind it need one more cycle. Continuous owner
urgent inputs can still delay normal work; low inputs and urgent special
inputs have no fairness bound, and a normal special input is bounded only
to its next boundary, where an owner input goes first. At an idle boundary
the combined input keeps owner items first by priority, then peer urgent,
watcher urgent, normal in queue order, and low; an aged normal special
input goes alone before non-owner work, an owner input still beats it and
may carry urgents in the batchable prefix, and a fresh special input can
be overtaken by that one batch.

`agentctl interrupt` ends the running turn (`turn N interrupted`) on the
lanes that take one and, once the harness accepts it, holds delivery for
30 s. Antigravity refuses it by name before the wrapper holds or queues
anything, because its stream has no interrupt command; stopping that lane
is the route. Muse serve is
given the exact turn it reported started; with no turn running the
wrapper refuses and holds nothing, and a host refusal reaches you
whole rather than reading as success (#3091). A headless `send` exits
by its outcome too — 75 pending, 76 possibly submitted, 65 cancelled,
1 unknown, while `--queue-only` pending stays 0 — and a failed Muse
turn records why, typed, in its `turn.completed` event, where `tail`,
`doctor` and the watcher read it. Inputs still queued stay queued. An input that
had already started in that turn is shown as `cancelled [ID] after the
model saw it` and is not delivered again. One the harness dropped before
the model started it is `cancelled [ID] before the model saw it; returned
to the queue`. The harness support matrix row "Headless delivery,
interrupt and cancelled inputs" has the details.

**Coordinator-lean launches and the hands lane (#2322).** A coordinator
should answer the owner within seconds, and a 400 s build in its own
Bash call holds every owner message queued behind it. Give its launch
profile `"coordinator_lean": true`, or `{"bash_timeout_seconds": 30,
"lanes": ["lead-hands"], "extra_commands": ["/path/to/report prompts"]}`.
Claude only; it implies `no_mcp_servers`; the Python edition refuses to
launch it. At every launch agentctl renders
`REGISTRY/lean-settings/NAME.json` and passes it as the harness's only
`--settings`, merging the profile's own `--settings`. The file:

- caps every Bash call: Claude Code kills it at the ceiling (exit 143);
  background Bash is off;
- removes the file-writing, web, scheduling and subagent tools;
- runs `agentctl lean-hook` before every tool call.

The hook passes short read-only commands:

- `cat`, `sed -n 'N,Mp'`, `head`, `tail` without `-f`, `rg`, `grep`,
  `find` without actions, `wc`, `ls` and `jq`;
- the read-only git subcommands;
- `agentctl status`, `list`, `read`, `tail`, and `chat sent`, `chat
  thread`, `chat help`;
- `agentctl send --queue-only` and `agentctl interrupt` to the agent's own
  lanes (agents whose managed_by chain leads to it, or the profile's
  `lanes`), and `send --to-manager`;
- `agent-teams send` and `reply`.

Two allowed reads moved under `adv`, and they pass in their exact
full-name form beside the old one (`agentctl adv delivery requests`,
`agentctl adv chat health`), and in no
other: a prefix doesn't belong in a hook, and `adv` as a whole isn't
allowed just because two of its verbs are. Pipes, `&&`, `;` and redirection to `/dev/null` are fine. Everything
else is refused with a reason that names the hands lane, including
command substitution, writes, network commands, installers and `chat
reply --file`. A lean coordinator replies to chat between the
`CHAT_REPLY` marker lines.

The plain forms are read as the tools read them (#3052
lean-hook-shell-escapes). The rendered settings carry the registry as
one absolute `AGENTCTL_REGISTRY`, so a bare `agentctl` means that
registry whatever the working directory or an ambient value says;
`--registry` or `--state` may stand only before the subcommand and name
only that registry, so a lane proved here cannot be interrupted in
another team by a global after the verb, and `--show-tokens` is
debugging only. The other value globals (a custom Herdr, a tmux socket,
a cloud endpoint) parse before the subcommand, because the policy does
not know that team. A GNU abbreviation is the option it names (`sort
--out=FILE`, `tail --fol`, `date --s`), `file -C` and `printf -v`
refuse, `uniq` counts its option values and takes one plain file name
rather than a glob or an unquoted expansion that could supply its
output file, a `/dev/tcp/` or `/dev/udp/` input redirection is a
network command, `git grep -O` refuses attached, separate or
clustered, and `--textconv`, `--filters`, `--show-signature` and the
other program-naming git options refuse exact, so `--pretty`,
`--output-indicator-new`, `git grep -eTODO` and a diff order file stay
reads. `GIT_OPTIONAL_LOCKS=0` in the rendered
settings keeps a git read from refreshing an index. An extra command is
spelt as configured, not by a program of that name elsewhere, and a
bare slash command (`send --queue-only --raw-slash /compact`) takes the
send terms already proved: an own lane or `--to-children`, never the
manager, with agentctl's proved-sender check still to pass. Ordinary
reads a prefix table used to refuse stay: `uniq -w 5 FILE`, `sed -ne 1p
FILE`, `agent-teams --json status`, `cat *.md` and `rg x *.rs`.

This is an opt-in guard for a cooperative coordinator, not a security
boundary. It does not model what an expansion or a glob becomes (the
`uniq` operand count excepted), prove which binary a path or a
caller-chosen backend option names, or pin configuration the policy
does not know: the team environment and `PATH`, a bridge state or a
teams file, and the textconv, filter, external-diff and fsmonitor
drivers a repository configures, or a ripgrep configuration naming a
preprocessor, when no typed word names them. Reads are not confined, so
refusing `--show-tokens` stops only the convenient spelling, and short
is bounded rather than cheap: a wide `rg` or `cat /dev/zero` burns the
whole ceiling and then dies. Those are named residuals, not spellings
to model with another parser layer.

The hands lane does the long work: a persistent, pinned lane on an
ordinary profile, named for example `lead-hands`. If it is a Claude
lane, give it the strict-MCP flags, and use the harness root as its
`--cwd`. Start it beside the coordinator, give it a managed_by edge
(`agentctl manage lead-hands --by lead`), or list it in `lanes`. The
coordinator sends it work with `agentctl send lead-hands --queue-only
'H17: run the gate in DIR; reply with agentctl send --to-manager: verdict
in at most 15 lines and the log path'`, and the answer comes back as an
ordinary queued input. `agentctl status NAME` shows `coordinator_lean` for
a lean agent.

**Command guard (#2994).** A Claude launch profile may set
`"command_guard": true`. It is off unless a profile asks for it, another
harness refuses it at load, and the Python edition reports the key and
refuses to launch it. At every launch (interactive, relaunch, and the
headless wrapper) agentctl renders a PreToolUse hook into the agent's one
`--settings` file, merging the profile's own settings; a profile that is
also `coordinator_lean` keeps the lean file with both hooks in it. The
hook refuses process substitution (`<(...)`, `>(...)`), `/dev/` device
paths (including discarding stderr to a device, an attached option
such as `curl -so/dev/null`, and a `file:///dev/null` URL, empty,
`localhost` or `127.0.0.1` authority and one percent decoding
included), a filler
pipe whose last `head` count keeps
zero lines (`| head -0`, and the `-n 0` and `--lines=0` forms; `-n0 -c5`
keeps output and passes), and Read, Write or Edit under `/dev/`. Merging
stderr with `2>&1` is never refused. The Bash scan is shell-aware, on
narrower terms than "quoted text passes": a device path in a fully
quoted word as an ordinary argument (any unquoted part makes the word
scannable, so `of='/dev/null'` refuses) or a quoted grep pattern
(`grep '/dev/null' file`),
comments, heredoc bodies and arithmetic
(`for ((i=0;i<(n-1);i++))`, `a[i<(j)]=1`) pass, but a quoted redirection
target (`>'/dev/null'`), an escaped device (`\/dev/null`), a quoted or
escaped tool separator (`dd of\=/dev/null`) and an unquoted grep device
argument (`grep x /dev/null`) refuse, as does a heredoc delimiter the
guard cannot take exactly (invalid or split UTF-8; a `\u`/`\U` past
ASCII short of the range Bash drops whole, `\U` at or past `0x80000000`
being that dropped range and ASCII exact; a control character other
than tab or carriage return; ANSI-C/locale quoting inside a
double-quoted expansion), while command
substitution, a double-quoted `$(...)` and a nested `bash` or `sh -c` are
scanned, behind shell grammar and the common wrappers (`env` including
`-S`, `time`, `timeout`, `xargs`, `find -exec`, `sudo`, `nohup`,
`setsid`, `stdbuf`, `nice`); a command nested too deeply to inspect
is refused rather than passed. A refusal names the
rule, the remedy (stderr to an absolute file in the lane's own folder) and
the lane coordinator to report a false positive to; it never echoes the
command. The operator's settings are read from the current profile at
every real launch, so a same-pane restart, revive or headless relaunch
keeps them beside the hook, and losing the key restores them without the
rendered hooks; a named profile that cannot be read or is no longer defined refuses every real launch
rather than replaying the recorded vector stale.
This is an accident guard, not a security boundary: variables and
expansions, `eval`, scripts and other interpreters, a device path in a
fully quoted word or a relative one (`dev/null` after a `cd`,
`./dev/null`), another wrapper (`ssh`, `su`, `flock -c`, `watch`, a
container tool), symlinks, encoded or dot-segment `file:` URLs past
the `file://` empty/`localhost`/`127.0.0.1` + one-decoding subset
(single-slash `file:/%64ev/null` and `file:/dev%2fnull`, a separator
before a dot segment as in `file:///a:b/../dev/null`, other loopback or port
spellings, an encoded form past one decoding, another host or scheme,
a scheme attached to other text; plain `file:/dev/null` is caught by
the path scan), a line continuation splitting a multi-character opener
the scan reads as a unit (`<<$\<newline>'D'`, and like split
quote/expansion openers; continuations in operators and `{fd}`
prefixes are handled), dynamic values deciding a coprocess or other
command's shape beyond one parser word, and extglob/glob expansion
results (no shell option state reaches the hook) can pass -- accepted
residuals of the final bound, not spellings to model with another
parser layer; in the other direction a device path in a `case`
extglob pattern refuses, multiline included (`case x in a) :;;` then
`!(b|/dev/null)) cat;; esac` only matches text with extglob on, but
the word scan refuses its unquoted alternative). `agentctl status
NAME` shows `command_guard` for a guarded agent. The harness support
matrix records what a Muse plugin route would cost and what Codex lacks.

The object form adds recursive-walk roots (#2999):
`"command_guard": {"protected_roots": ["/", "/data"], "allowed_roots":
["/data/shared-read"]}`. Roots are explicit absolute paths only -- no
filesystem-root or home default is derived, so spell `/` or a home
directory yourself, knowing that `/` allows recursive walks only in the
lane's own folder and the allowed roots. The own folder is the
registered working directory embedded when the settings are rendered,
never the ambient cwd. Judged per protected root, a walk properly
above one refuses however allowed or own it is, and a walk at or under
one passes only when an allowed root or the own folder is itself at or
under that protected root and the walk is at or under it; overlapping
protected roots each need a pass, so a protected tree inside the own
folder stays protected. The walkers are the ordinary forms of `grep -r`
(including `-R`, `--recursive` and `-d recurse`), `rg` (`--files`
included), `ugrep -r`, `find`/`bfs` and `du` (`-s` included), nested
`sh -c` and the common wrappers included; a pattern, a known option's
value and a `find` expression are not roots, no depth limit, prune,
exclude or ignore form is a pass, a missing root is the hook cwd except
that a piped `rg` or `ugrep -r` search reads stdin, and only an
existing directory
is a walk, so a named file passes. The same final bound applies, not a
tool grammar: roots are lexical (another symlink spelling of one tree
is not unified), and a `cd` earlier in the command, dynamic, glob or
`~` roots, variables, `du --files0-from`, GNU long-option
abbreviations, a value an unknown option takes, aliases and scripts
are residuals, while a relative or default root with no usable cwd
refuses and a redirected-stdin `rg` with no path in an unallowed cwd
can refuse (an explicit `-` says stdin plainly). `status` shows the
configured roots; the Python edition parses and reports them and still
refuses the launch.

### Codex under the same wrapper

A Codex lane runs one `codex exec --json` per turn, with the prompt on stdin,
and resumes the thread Codex named on every turn after that. Everything around
the turn is the wrapper you've just read about: the durable queue and its
receipts, the typed event log, `tail`, `console`, `status`, interrupt, cancel,
revive and restore. What changes is what `codex exec` can do inside a turn,
which is less than a persistent Claude process can.

```sh
agentctl start reviewer --cwd ~/work/project --profile codex-lane --mode headless
agentctl start reviewer --mode headless --harness codex --cwd ~/work/project \
  --effort high --harness-arg=--dangerously-bypass-approvals-and-sandbox
agentctl start reviewer --mode headless --harness codex --cwd ~/work/project \
  --effort high --resume THREAD-UUID --harness-arg=--yolo
agentctl tail reviewer --follow
agentctl send reviewer 'Check the cancellation tests too'
agentctl interrupt reviewer     # ends the running codex exec
```

**Codex mints the thread.** A fresh record holds an internal pending session
until the first turn reports `thread.started`, and the wrapper writes the real
thread to the record before that turn settles, so a crash in the middle doesn't
lose the conversation. If that record write fails, the wrapper still holds
the thread in memory, keeps a sidecar beside the record for a wrapper
restart inside the window, and retries the write on each init and launch;
no relaunch resumes the placeholder or mints a second conversation, and a
turn that names another lane's thread fails and ends instead. Until the
thread stands, `status` and `doctor` report the session as null with
`session_pending: true` rather than printing an id no rollout answers to.
`--resume` takes a real thread UUID and starts resumed, with no pending state.
The rollout lives under `$CODEX_HOME/sessions`, and `CODEX_HOME` rides into the
unit with the launch. Recovery after a crash looks there for the unique user
prompt itself, because `codex exec` records no caller input id. Only a found
prompt proves anything, since a started turn can leave a rollout without its
`user_message`, so recovery never replays on absence; the members of a
combined batch aren't returned on that proof either, and a batch fails closed.
The writer census knows `codex exec resume <thread>` and
`codex resume <thread>` too, so a pane still holding the thread refuses the
start by pid and program.

**A turn can't be steered.** `codex exec` reads its one prompt and runs to the
end, so the wrapper writes nothing while a turn runs and an input that arrives
mid-turn stays in the durable queue for the next one, however urgent the sender
marked it. Keeping it in the queue is what preserves the rest of the contract:
a cancel, a TTL, a supersede and a bare interrupt's 30-second hold all still
apply, where an input handed to the relay couldn't have been recalled. An
urgent message to a busy Codex lane therefore waits for the turn, where a
Claude lane would start it between tool calls. `/compact` is only a prompt here
as well: exec has no compaction command and reports no compaction events, and
the status row doesn't offer `compact` for a Codex lane. `agentctl interrupt`
sends SIGTERM to the running exec's process group, tool children included,
SIGKILL after two seconds to whatever's left of the group, and a refusal
when none is running. Only the group being gone cancels that kill, so a
leader that obeys SIGTERM can't call it off over a tool child that didn't,
and the turn doesn't settle until the group is gone. The relay ends that
group itself when its stdin closes or a signal asks it to stop, well inside
the grace the wrapper gives the relay, so a fresh exec can't outlive a stop
or relaunch as an orphan. An
exec that's still starting when the acknowledgement deadline files its input
failed doesn't reopen delivery either: the queue keeps the next input until
that turn's result, while a relay that never acknowledged anything is ended
and restarted clean. That's blunter than a control request, so don't use it
casually on a lane that's mid-write.

**Approvals stay off, by refusal.** The bypass flag is required at start and at
every wrapper launch or relaunch, a nonzero approval timeout refuses at start
and at `run-headless` naming whether the profile, the registry or
`--approval-timeout` set it, and `-a`/`--ask-for-approval`, `-s`/`--sandbox`,
`--approve-for-me` and an `approval_policy` config override are all refused by
name. `agentctl capabilities` says `approvals: false`, and the status row offers
no `approvals`, `approve` or `deny`. Trust works the same way: `--trust` and
`--dangerously-bypass-hook-trust` refuse, agentctl never adds trust of its own,
and Codex may therefore ignore an untrusted project's config and hooks. If a
lane seems to have missed its project hooks, that's the first thing to check.

**What the event log holds.** The adapter translates exec's JSON lines into the
same typed events the other lanes write. An `agent_message` becomes the agent's
text, and `command_execution`, `file_change`, `mcp_tool_call` and `web_search`
items become tool events, so `tail`, the watcher and the chat bridge read a
Codex lane without knowing it's Codex. Usage is normalised so cached input
isn't counted twice, and `turn.failed` ends the turn as failed with the
harness's own message instead of a bare error. An `error` event alone settles
nothing, because Codex repeats reconnect errors first; it only names the
reason when the process then ends saying nothing else. The relay probes
`codex --version` once, so init names the running version and a drift from
the tested build warns once a launch.

**Arguments, model and effort.** Start from an interactive Codex profile with
`--mode headless`, or name everything yourself; a headless profile carries
neither argv nor an effort, and a profile with `env` entries can't run headless
at all, which rules out a profile that selects its gateway that way. The relay
passes the model as `-m` and the effort as `-c model_reasoning_effort="…"`, and
a recorded change to either applies at the next wrapper launch or relaunch.
Rendered no-MCP `-c` pairs and `allow_login_shell` pass through. Arguments that
belong to the TUI or to a bare exec — `--no-alt-screen`, `--no-daemon`,
`--search`, `--add-dir`, `-p` and their kin — are left off the command and
named in a launch warning, so a profile written for a pane won't break the lane
and won't quietly do something else either. `-C`/`--cd` refuses outright
instead, because the directory is the wrapper's to set, and attached short
forms such as `-aon-request` or `-C/path` are the same options by name. The
bypass check judges the rendered command rather than the raw arguments, so a
hand-edited `--color --yolo`, where `--color` eats the flag as its value,
refuses instead of launching without a bypass.

**Slots and lifecycle.** A Codex lane takes a slot under cgroup isolation, with
the relay boxed and each exec inheriting the box; userns, root and masked paths
refuse by name, for the reasons the slot section gives. Takeover and handback
refuse, since that holder runs Claude Code, and turnover refuses because its
journal names a session the caller chose. Revive and restore work as they do
for the other lanes, because the record holds the thread once Codex has named
one.

One limit deserves plain words, since the rest of this subsection reads like a
finished feature. Nobody has watched a live Codex turn complete under the
wrapper, and nobody has run one in a slot. A smoke on 2026-12-21 with
codex-cli 0.178.0 got a thread and a turn from a fresh exec, and a resume
repeated the same thread, but the gateway never answered inside 120 s or 180 s
and both runs ended on a timeout. Thread identity and the resume spelling have
live evidence, then; tool events, usage, a failed turn, rollout recovery and
the slot box rest on a scripted fake. Treat a first real lane as a trial you'd
watch, and report what it does.

## Headless Antigravity (Rust edition)

Antigravity 1.6.1 supports a supervised JSON stream. Use an approved profile
with Antigravity's noninteractive permission settings and start a fresh lane:

```sh
agentctl start reviewer --profile agy-reviewer --mode headless
agentctl send reviewer 'Report the remaining review findings'
agentctl tail reviewer
```

Systemd runs the persistent wrapper. It delivers one queued prompt at a time,
binds the conversation ID Antigravity reports, and resumes that conversation
after a restart. A turn that might have reached the model stays quarantined
when the stream cannot prove its delivery. Inspect the receipt and event log
before resending. `turnover` passes a handoff to a fresh conversation. An
existing Antigravity conversation cannot be supplied to a new headless start
(`--resume` refuses by name, and the session the record names is a wrapper
id rather than the bound native conversation), so only a restart, revive or
restore of the same record resumes it — stopping the lane and starting a new
one begins a fresh conversation. A detached wrapper refuses too, because
the lane needs systemd supervision. The stream is serial and positional, so the wrapper never
batches prompts or writes one mid-turn, and an unacknowledged input or a
partial timeout ends the stream before another input can be matched to the
wrong result; the restarted wrapper resumes the bound conversation. There
is no interrupt, approval or compaction surface: `agentctl interrupt` and
`agentctl compact` refuse by name, the console offers neither interrupt nor approvals,
and the status row advertises none of the three.

## Headless worker extension

This is the Python edition's turn-runner, and it isn't the wrapper above. Both
editions accept `--mode headless --harness codex`, which is exactly why the
distinction needs saying: a worker here records `adapter: turn-runner`, shows a
presentation terminal, appends its own Codex bypass flag, and takes no effort,
no harness arguments, no `--resume` and no slot. A Rust lane records
`adapter: harness-wrapper` and carries all four. The Python edition can't run a
wrapper record of any harness, so a command naming one refuses at load and
`repair` names the record class; registry-wide scans, `doctor` and the session
census still read those records, because skipping one could hand its thread to
another lane.

When listed by `agentctl capabilities`, headless workers use the same names and
registry as interactive sessions:

```sh
agentctl start worker --mode headless --backend tmux --harness codex \
  --cwd /work/project --brief 'Investigate the failing tests'
agentctl send worker 'Summarize the remaining failures'
agentctl read worker --output last
agentctl read worker --output since_turn --since-turn 2
```

The long-lived runner invokes structured harness turns and retains the native
conversation ID between turns. The presentation terminal displays status and
transcripts. Pause automated input before direct intervention. `reset` clears
an idle worker's conversation context; `repair` recreates a missing presentation
for a live runner. `migrate --backend herdr|tmux` moves an idle worker while
preserving its conversation and queue, subject to supported mode transitions.
The source and destination must retain compatible harness permissions.

The worker inbox marks claimed turns before execution. After an interruption,
inspect uncertain turn state and the native conversation rather than assuming
that rerunning a command is harmless. Stop and migration operations verify
ownership and preserve recoverable state on failure.

Muse headless turns put the subcommand first—`muse exec ... --json`—and pass an
agentctl-generated UUID as `--session-id` on every turn. A `--` option terminator
immediately before the literal prompt prevents prompt text such as `--help` or
`--disable-sandbox` from becoming a Muse option. They never use Muse's
separate interactive `resume` subcommand. The runner accepts only schema-version-1 JSONL
events for that exact session, requires monotonically increasing per-turn
sequence numbers, one accepted command, and one terminal outcome. Event count,
event size, final-answer size, wall time, and stderr retention are bounded.
Missing, duplicate, malformed, or cross-session terminal events produce an
explicit protocol error rather than an apparent successful answer.

## Chat and MCP extensions

`agentctl chat quickstart` and `agentctl chat userguide` describe the Chat
service shipped by the installed edition. Both accept authorized messages into
durable state before waiting for the coordinator to become ready. A configured
reaction means the bridge ingested the message; the final answer arrives
separately. Reaction failures remain visible and retryable without aborting
prompt delivery or replies.

The Chat bridge is a separate, long-running process. It can target one coordinator
without any worker team. It requires an interactive coordinator in Herdr and
uses terminal input; a command or socket transport changes Google Chat access, not the
harness connection. By default, the coordinator brackets its final answer with
unique tags from the prompt. The bridge waits on a Herdr subscription, captures
that block, and posts it durably; no reply file or CLI call is needed from the
agent. The polling edition also supports explicit file replies with `reply_mode:
"file"`; the subscription-plugin edition uses only tagged terminal capture.
Retained terminal history is bounded, so capture failures remain visible for
inspection. The bridge does not supervise the coordinator's process.

In the Python edition, for an operator-created Herdr tab, `agentctl adv chat launch --config chat.json`
provides the supervised exception to that separate-process model: it discovers
the current pane and workspace, runs the native coordinator there, and owns a
bridge child for exactly that coordinator's lifetime. The inherited
`HERDR_WORKSPACE_ID` also keeps the coordinator's default `agentctl start`
subagents in the same Herdr workspace. The reusable launch config contains Chat
authority and transport settings; the command supplies the target identity.

The Python edition's built-in Chat transport polls the public REST API. An optional
`event_command` connects an operator-supplied event stream; messages then wake
the bridge immediately, while ACKs, Herdr prompt delivery, final replies, and
recovery scans run independently. A durable cursor and message IDs allow safe
replay after reconnecting. `run --reconcile-interval` controls REST
reconciliation in streaming mode (default: 300 seconds); the local durable-state
recovery pass remains fixed at five minutes. Without an event adapter,
`run --interval` controls the delay after each completed polling cycle
(0.1–86400 seconds; default: 3600 seconds). Failure backoff never polls more often
than the configured interval and grows toward a one-day ceiling after long-interval
failures. The Chat user guide documents the adapter protocol.

The Rust edition instead consumes an installed subscription plugin through its
event-driven protocol. It uses an independently configured, bounded one-shot
NDJSON helper for optional reactions and replies. `adv chat init` validates the
plugin, named Herdr target, helper, and authority before creating state; `adv chat
run` owns the provider and Herdr subscriptions; `adv chat tick` performs one bounded
recovery pass; `chat status` is read-only; and `chat close` retires one exact
reply route. Its dedicated `chat userguide` documents the schemas and service
manager limits. A protocol-v1 provider Gap is journaled without advancing or
acknowledging its cursor and makes `run` stop fail-closed; automatic reconnect
is refused until a future explicit repair mechanism can prove completeness.
Status distinguishes a prepared local commit attempt from an exact confirmed
plugin callback receipt. Explicitly closed, fully delivered requests outside
the current inclusive cursor are retired through a bounded fsynced audit and
replay-guard ring rather than exhausting the 2,048 active-request cap.

The Rust edition also has a Slack provider: a subscription plugin
(`agentctl-slack-plugin`) and an outbound helper (`agentctl-slack-outbound`)
that posts and reacts only as a registered Slack app. `chat userguide` documents its configuration and how
to run a separate bridge instance for one test agent.

One `run` or `tick` process owns each Chat state directory. Stop `run` before
using `tick` for manual recovery. In the polling edition, explicit `chat reply`
submissions remain available while `run` owns the state; a private local
notification wakes that runner after the submission is durable, and its
unconditional five-minute recovery pass covers a missed notification or
restart.

The polling edition's thread replies include a command hint for the nearest ten prior messages:
`agentctl chat context --state DIR --request KEY_OR_UNIQUE_HEX_PREFIX --limit 10`.
It reads one page from the request's exact thread and time cutoff, prints it
chronologically, and supplies a cursor for older context. This command needs
Chat access and saved bridge state, but no live Herdr pane.

`agentctl mcp --registry /absolute/path` serves session operations over stdio
when the MCP extension is available. The coordinator can use either CLI or MCP;
workers do not need individual Chat connections. Its `agent_adopt` tool requires
the same `name`, `pane`, `workspace`, `cwd`, and `harness` assertions and accepts
the same optional already-reported `session` assertion as the CLI.

## Compatibility entry points

The agent-control package supplies `herdr-agent` as a compatibility entry point.
Installations with worker and Chat extensions also supply `herdr-subagents` and
`herdr-chat`. Prefer the single `agentctl` command for new integrations:

| Existing entry point | Unified operation |
| --- | --- |
| `herdr-agent start NAME` | `agentctl start NAME` |
| `herdr-agent send --name NAME TEXT` | `agentctl send NAME TEXT` |
| `herdr-agent status --name NAME` | `agentctl status NAME` |
| `herdr-subagents up NAME ...` | `agentctl start NAME --mode headless ...` |
| `herdr-subagents send NAME ...` | `agentctl send NAME ...` |
| `herdr-chat COMMAND ...` | `agentctl chat COMMAND ...` |

Compatibility commands retain their state-directory defaults: `herdr-agent`
uses `.herdr-agents` for managed sessions and `.herdr-agent` for an explicit
delivery queue; `herdr-chat` uses `.herdr-chat`. The worker compatibility command
uses `HERDR_SUBAGENTS_HOME`, or `$XDG_STATE_HOME/herdr-agent/foreign` (default:
`~/.local/state/herdr-agent/foreign`).

`herdr-agent start` continues to accept raw harness policy when the matching
structured selector is absent, including a raw Claude `--effort=high`, and it
accepts non-overriding Codex `-c` assignments. With structured `--model`, a raw
model option, a Codex `model=...` assignment, or a Codex profile selector
(`-p`/`--profile` or `-c`/`--config profile=...`) is refused before registry
state is created. The shared API applies the same rule to an explicit structured
reasoning effort; `herdr-agent` has no structured effort flag, so its raw effort
arguments remain unchanged. A structured `--resume` also cannot be repeated
through raw Codex `resume` or Claude `--resume`/`--continue` selectors.

Use `agentctl --registry .herdr-agents` to continue a managed interactive
registry. An independent worker-compatibility registry retains its own command
and environment until those workers are stopped and started through the unified
interface. Creating a new registry does not adopt an agent by matching its name;
use `agentctl adopt` with the explicit live identity assertions above.
Low-level compatibility arguments remain discoverable with each entry point's
`--help`.

Use `agentctl COMMAND --help` for argument descriptions, defaults, units, and
examples. These installed documentation commands are the operator reference;
they do not require access to a source checkout or a web manual.
