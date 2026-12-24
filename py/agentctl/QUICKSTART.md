# agentctl quickstart

Use one named-session interface to delegate work to persistent coding agents
while keeping their terminals available for direct inspection.

1. Install Herdr and an authenticated Codex, Claude, or Muse harness. Start a Herdr
   workspace for the project. Check this installation's adapters:

   ```sh
   agentctl capabilities
   agentctl skill install
   ```

   Muse skills are installed through Muse's native user-scope skill manager;
   Codex and Claude receive the same bundled file in their skill roots.

   No Herdr? Where `agentctl capabilities` lists the tmux terminal
   backend for interactive sessions, the same lifecycle runs under tmux
   instead: select it once per registry by setting the `term_backend`
   key to `tmux` in `.agentctl/profiles.json`, or per command, and
   everything below works the same way (sessions are workspaces, windows
   are tabs):

   ```sh
   agentctl --term-backend tmux start reviewer --harness claude --cwd . \
     --brief 'Review the current changes and report concrete problems'
   tmux attach  # watch or take over; Ctrl-b d detaches
   ```

   `agentctl userguide` covers the tmux differences (screen-inferred
   status, harness executable lookup, and what stays Herdr-only).

   You don't configure agentctl per command, because it finds the project's
   `.agentctl` by walking up from where you stand, the way git finds a
   repository, and `-C DIR` starts that walk somewhere else. `agentctl
   --help` groups the daily commands by job if you'd rather browse than
   read, and the commands you reach for less often sit under `agentctl
   adv`, in five groups: delivery evidence, naming internals, operations,
   recovery, and chat administration. Bare `agentctl adv` lists the
   groups and a bare group lists its verbs, only the ones this
   installation registers. Every moved command keeps its old spelling as
   a hidden alias, with nothing extra on stdout, so a script or a unit
   that spells it the old way still works; new commands spell the full
   `adv` form, since prefixes inside `adv` are for a person at a terminal
   and never for a script.

2. Start a worker in your project. Choose an accessible model with `--model` if
   the harness default is unsuitable:

   ```sh
   agentctl start reviewer --harness codex --cwd . \
     --brief 'Review the current changes and report concrete problems'
   agentctl list
   agentctl status reviewer
   ```

   Your brief keeps only the task, because agentctl puts a one-time
   orientation above a fresh conversation's brief: who's who, the
   registry's verdict words (`DONE:` and `BLOCKED:` unless
   `done_markers` in its settings says otherwise, with waiting counted
   as blocked), and how to message other agents. A slash brief travels
   bare with its teaching ordered after it. A resumed conversation,
   a raw harness resume selector included, and a start with no brief
   get nothing, and later sends don't repeat it; `agentctl orientation`
   renders the same template from the registry's current settings.

   Those defaults are the JSON scripts have always parsed. When you want a
   versioned document instead, `agentctl list --json`, `status --json`,
   `doctor --json`, `profiles --json`, `capabilities --json` and
   `read --json` each carry a schema, and a failure under `--json` answers
   with one error document beside the message on stderr.

   If a running record's harness was killed, preview recovery and resume its
   recorded conversation in a fresh tab. Waiting prompts carry into the
   new generation with their ids and order, while an uncertain or failed
   one stays filed rather than being retyped, archived barriers included,
   so a failed teaching still holds its queue until an operator cancels
   it with `agentctl adv delivery cancel NAME ID` — only one edition has
   that verb, and `agentctl userguide` says which. An incomplete revive
   or rename journal doesn't fence that cancel, so cancelling the failed
   teaching and rerunning is a real escape, though a busy lifecycle lock
   defers the cancel and the window between archive and publication
   refuses it by name. Duplicate copies an older queue left behind are
   judged as one prompt at the claim as well as in recovery, a resend,
   proof and delivery, so a pending copy of typed or filed work won't
   type again: the drain holds that item and names the hold among the
   prompts it selected, even where a refusing pane stopped it before
   that prompt's turn, while a
   safe ordinary archive alone doesn't bar a fresh copy. A copy arriving
   during the readiness wait can't bypass the attempt bound either, and
   expiry won't call a clear copy carrying typing evidence untyped.
   Copies that
   disagree on the prompt itself refuse by name with nothing written
   or moved, and recovery judges them before it rewrites a claim. A lone
   misnamed pending item isn't a judged set, though, so it types under
   its document's own id where a receipt for that id errors.
   A lane with a standing
   switch or replace journal won't start a new plan this way, live or dead:
   the plan is blocked and names the rerun that finishes its handoff, with
   the inspected escape for a teaching or brief an operator already
   answered, and that rerun is what brings a dead lane back, the revive
   its own handoff started and a crash interrupted included. It doesn't
   rescue a registry an older build already wedged, with the revive
   standing beside the `exited` original; that shape still refuses in
   the old circle. One
   fence is plainer than that, though: where a pending revive stands
   beside a restart journal, the edition without those verbs gives no
   exact rerun, inspected escape or handoff note, so `agentctl
   userguide` says which plan to run for the command. A pending
   revive beside the journal isn't an exception, since only its owner may
   finish it, and automatic abandonment and the recovery ladder's restart
   refuse before anything changes; an explicit `--abandon-candidate` still
   ends an unproven attempt, and the relaunch after it then refuses:

   ```sh
   agentctl revive reviewer --dry-run
   agentctl revive reviewer
   agentctl revive --all --dry-run
   ```

   A project can keep owner-specific launch choices in the private, ignored
   `.agentctl/profiles.json` file. Inspect safe profile metadata, then select
   one without restating its model, environment, or permission arguments:

   ```sh
   agentctl profiles --cwd .
   agentctl start reviewer --cwd . --profile preferred-reviewer
   ```

   Resume a saved local interactive Claude, Codex, Muse, or agy conversation with
   that profile's launch settings:

   ```sh
   agentctl start reviewer-again --cwd . --profile preferred-reviewer --resume SESSION
   ```

   An optional top-level `"required_env": {"codex": ["EXAMPLE_GATEWAY"]}`
   setting makes those variables mandatory for that harness on every launch
   (a profile's own `required_env` list adds more); a launch missing one is
   refused and names the variable and a profile that sets it.

   An optional top-level `"required_env": {"codex": ["EXAMPLE_GATEWAY"]}`
   setting makes those variables mandatory for that harness on every launch
   (a profile's own `required_env` list adds more); a launch missing one is
   refused and names the variable and a profile that sets it.

   An optional top-level `"workspace": "project-agents"` setting makes that
   Herdr workspace label authoritative for starts and automated input. Status
   and stop remain available for diagnosis and retirement.
   Move an existing owned native agent into it without restarting the process:

   ```sh
   agentctl move reviewer
   ```

   When `agentctl capabilities` lists `agentcloud`, a worker can instead run
   on its own agentcloud node, for example one provisioned with the checkout it
   needs, while its terminal viewer opens in a Herdr tab. `agentctl` runs
   `agentcloudctl create`, records the session ID, and starts
   `agentterm -s SESSION_ID` in the tab. `stop` halts and archives the session
   but does not release the node reservation:

   ```sh
   agentctl start sub-cloud-worker --harness agentcloud --cloud-harness claude-code \
     --provision --envspec ENVSPEC --brief 'Run hostname, then reply DONE.'
   agentctl wait sub-cloud-worker --timeout 1800
   agentctl read sub-cloud-worker --output last
   agentctl stop sub-cloud-worker
   ```

   The session's orchestrator is `--agentcloud-url URL`, else
   `$AGENTCLOUD_ORCHESTRATOR_URL`, else `agentcloudctl`'s documented production
   endpoint. It is recorded and passed to both `agentcloudctl` and `agentterm`,
   so set it once at start when you use a non-default orchestrator:

   ```sh
   agentctl --agentcloud-url wss://orchestrator.example/ws/chat \
     start sub-cloud-worker --harness agentcloud --cloud-harness claude-code
   ```

   `agentctl userguide` describes the matching profile block and how each
   command behaves for an agentcloud session.

   To keep an agent that is already running in Herdr, adopt its exact live
   identity instead. Discover the assertions first, with read-only Herdr
   commands:

   ```sh
   herdr pane list
   herdr pane get w1:p2
   herdr workspace get w1
   ```

   `pane list` names every pane with its tab and workspace IDs. A tab can hold
   several panes, so pick the exact pane running the agent: `--pane` takes that
   `pane_id`, never a `tab_id`, tab title, or label. `pane get` on it reports
   the `workspace_id`, `cwd`, `agent` (the `--harness` kind), and native
   session if any. Give that workspace ID (`w1` here) to `herdr workspace
   get`, which reports the workspace label (`project` here): `--workspace`
   takes the label, not the ID. The name (`reviewer` here) is a new local
   registry name you choose, not a Herdr name; adoption renames nothing in
   Herdr, so the pane, tab, workspace, agent, and process keep their names.
   All four assertions are required, and adoption changes neither the pane
   nor its process. When you name a registry, pass the same `--registry` to
   `adopt` and to every later `agentctl` command for that name (`status`,
   `send`, `drain`, `goal`, `stop`); the Herdr discovery commands take no
   registry:

   ```sh
   agentctl --registry /work/project/.agentctl adopt reviewer \
     --pane w1:p2 --workspace project --cwd /work/project --harness codex
   ```

   Muse can also be adopted with `--harness muse`. Adoption requires a stable
   foreground process and terminal identity; automated delivery uses the same
   verified composer as an owned Muse session, and only while the adopted pane's
   footer reads `Auto-review`.

3. Send follow-up work and inspect progress:

   ```sh
   agentctl send reviewer 'Check cancellation and restart behavior too'
   agentctl read reviewer --lines 100
   agentctl goal reviewer
   ```

   Send is for the same task, or warmth that clearly helps. New work gets
   fresh context instead, either from a fresh harness-prefixed lane or by
   replacing a finished one, which ends its session and starts a fresh one
   in the same pane and slot with your brief first:

   ```sh
   agentctl replace reviewer --file brief.md
   ```

   Busy input can wait. Use `--ready-timeout 0` to leave it durably queued, then
   `agentctl drain reviewer` to attempt delivery. Only `agentctl goal reviewer`
   reports whether native goal state is available; `status` shows the requested
   objective and its delivery, and a delivered goal is not a completed one. A
   native goal is authoritative only when the session is bound and its harness
   supports goal inspection.

4. To type directly, pause automated input first. Let any current turn finish,
   open the terminal, and clear any unfinished draft before resuming:

   ```sh
   agentctl pause reviewer
   agentctl attach reviewer
   agentctl resume reviewer
   ```

5. Finish with `agentctl stop reviewer`. This stops a runtime created by
   `agentctl` and archives its session state. A refusal prints its reason and
   a `Recovery command:` line with the selected registry and verified identity
   assertions. Run that command to recover or inspect the record.
   For an adopted agent it only
   unregisters and archives the control state; the foreign pane and process keep
   running. Adoption accepts only a supported shell process and records its
   exact generation. Normal unregistration requires that same shell generation before
   and after the final snapshot whether the foreign agent is live or has
   exited; the exited path additionally requires the recorded idle shell.
   Records without that process identity refuse normal retirement. A dead,
   identity-less adoption has one explicit recovery path, requiring the exact
   current registry generation and raw record digest. Run
   `agentctl stop --help` for its required recovery selector, token, and digest
   options.

   That path requires the exact recorded one-pane tab, an absent agent/session,
   and the same supported descendant-free idle shell before and after capture;
   it archives control state without touching the foreign runtime. An owned
   managed agent that has returned to its shell likewise requires
   `--expected-token TOKEN` before `stop` can close its exact pane.
   Printed output redacts record tokens to `sha256:<12 hex>` markers by
   default; a marker works as `--expected-token` wherever a raw token does,
   and `--show-tokens` prints the exact values for debugging.
   After a Herdr restart, a running adopted record with a saved harness identity
   can be archived once that exact harness generation is proved dead. Its
   printed recovery command uses `--retire-dead-adoption` with the token
   marker and raw record SHA-256. That recovery preserves all original record, output
   and queue files, including quarantine, and works without contacting Herdr.
   Exiting the CLI or closing its caller does not stop the worker.

State defaults to `.agentctl` in the current directory. Use the same
`--registry /absolute/path` across callers. Workers share the working directory
you choose; use separate worktrees when their edits need isolation.

Where this installation registers the team commands, `agentctl tree`
shows who really manages whom, `agentctl manager grant NAME` names a manager beyond the
helpers it created itself, and `agentctl park NAME... --reason TEXT
--review-in DAYS` is where finished lanes go, since a finished worker
never holds reports and parking is the coordinator's own list rather than
an edge to a worker. `agentctl org audit` lists whatever a registry can't
classify, with a remedy each, and it's worth running before you restart a
watcher on a build with manager roles.

`agentctl userguide` explains lifecycle and recovery. `agentctl start --help`
and the other subcommand help pages describe every option. Worker, Chat, and
MCP extensions are installation-dependent; inspect `agentctl capabilities`
before using their commands.

Chat transports vary by installation. When `agentctl capabilities` lists the
event-driven subscription service, it targets an already registered interactive
agent:

```sh
agentctl chat quickstart
agentctl --registry /work/project/.agentctl adv chat init \
  --config chat.json --bridge-state /home/me/.local/state/agentctl/project-chat
agentctl --registry /work/project/.agentctl adv chat run \
  --bridge-state /home/me/.local/state/agentctl/project-chat
```

When `agentctl adv chat` lists `launch`, the installed polling transport can
instead launch a coordinator directly in the current Herdr shell pane for the
lifetime of that session:

```sh
agentctl adv chat launch --config chat.json --model gpt-6-astra
```

Run `agentctl chat quickstart` for the installed edition's compact
configuration and `agentctl chat userguide` for its authentication, recovery,
and service model. A subscription-plugin bridge is a separate foreground
process controlled by `adv chat run`; it does not use `adv chat launch`.

The Chat bridge accepts messages from configured senders, acknowledges intake
with 🤖, and sends the agent's tagged replies back to their originating chat
thread. One request can receive multiple replies, including progress updates.
The agent normally needs no reply-file write or reply command. Thread
replies also include a command hint for reading the nearest ten prior messages.
A polling transport can consume the public Google Chat API or its configured
`event_command`. A subscription transport blocks on the selected plugin. In
both cases ACKs, prompt delivery, and recovery scans run independently.
