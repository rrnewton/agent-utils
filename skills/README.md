# agent-utils skills

These skills are designed as one set. Two of them describe the suite as a whole: how to adopt it
for a project, and how the coordinator agent works once it is adopted. The rest each cover one
tool, and point to that tool's installed `quickstart`, `--help`, and embedded user guide instead of
copying its manual.

## Suite skills

- `agent-utils-setup` — adopt the suite for a project through a guided, wizard-style flow:
  dependencies, the harness layout, agentctl profiles, wrkslots, the chat bridge, optional tools,
  and the harness `AGENTS.md` (from [`agent-utils-setup/templates/`](agent-utils-setup/templates/)).
  Also the place to start when adding a tool later.
- `agent-utils-coordinator` — the core operating rules for the coordinator: delegate through
  wrkslots and agentctl, supervise and verify, land under the project's own rules, keep durable
  records, and report substance to the owner.
- `agent-harness-environment` — what an agent's tool commands inherit from its harness and
  terminal host, and tested recipes for putting a team's own tool directory first on `PATH`, at
  launch or for running agents.

## Core tool skills

- `agentctl` — start, inspect, message, and retire named agents, including owner-configured
  profiles.
- `agentctl-chat` — answer the chat requests the agentctl chat bridge types into an agent's
  pane, between the prompt's marker lines, and check what reached the chat.
- `wrkslots` — provision and audit isolated Git worktree slots, protect or reclaim their caches,
  record handoff, and remove source only after verified owner absence.
- `team-restore` — bring an agent team back after an outage with `agentctl restore`: one restorer
  per team, a dry run that checks the desired-state source, health checks that include chat-bridge
  targets, the `team` driver, manifest and `team act`, known failures and their fixes, and who to
  tell. Harnesses extend it with their own facts. The person-facing version is
  [`common/docs/agentctl/recovery.md`](../common/docs/agentctl/recovery.md).
- `agent-teams` — message another team's designated coordinator across hosts, exactly once:
  who may send (coordinators and registered services, never workers), the team tag grammar,
  reply/receipt verbs, and when the (currently off) chat route would be used sparingly.

## Optional tool skills

- `herdr-run` — run an allowlisted command in a Herdr pane, outside whatever constrains the
  caller; a sandboxed agent's blocked `git` is one case, not the definition.
- `vibe-talk-recap` — write a catch-up recap of vibe-talk chat from `vibe-talk recap`,
  reporting what changed unread, what is in flight, and what awaits the owner's decision,
  without repeating what the owner already marked Done.
- `vibe-talk-history` — read past messages from the owner in the local vibe-talk cache
  with the cache-only `prompts`, `search`, `threads`, and `thread` reads; no server,
  no posting, and no copy of the cache.
- `tick-hub` — evaluate recurring reminders and health checks from one scheduled tick.
- `local-ci-hub` — run validation under host-wide admission and read its ledger and receipt.
- `farmd` — submit, inspect, and collect controlled jobs on trusted pull workers, starting from
  the installed binary rather than the checkout, with tokens, profiles, images, and vetoes left
  to the operator.
- `dagrun` — schedule a dependency graph under CPU, memory, and named-resource limits.
- `cpuset-alloc` — reserve disjoint host CPU sets with stale-owner reclamation.
- `parallel-experiment-runner` — run boxed, resource-bounded concurrent seed sweeps.
- `wrkviz` — archive and visualize coordinator and subagent activity.
- `pr-landing-planner` — produce an advisory, machine-readable PR landing plan.
- `pr-landing-operations` — validate and execute an authorized landing plan safely; a process
  guide for authorized repository operators.
- `herdr-agent` — durably deliver and inspect prompts for an interactive agent in a Herdr pane
  (the older interface; start new integrations with `agentctl`).

## Shared practice skills

- `big-picture` — answer what a topic means from evidence that already exists: fetch first, then
  wiki and plans, issues, code, validation ledgers, live state and chat last for facts, keeping
  landed code, a gated tree, live enabling and unverified claims apart. It composes with
  `vibe-talk-history` and `vibe-talk-recap`, which answer what was said and what's unread, and it
  writes nothing.

- `shared-chats` — audit every post to a chat shared with people outside the team: topical,
  concise, self-contained, checked and safe, with the collaborator's questions answered first.

- `testing-principles` — tool-agnostic testing rules that follow from running at high load:
  CPU-primary budgets, memory headroom, counted FLAKY results, named skips, no weakened
  assertions. `testing-with-dagrun` and `testing-with-buck` apply them per test runner. A product
  repository imports generated copies of these three, never edits them by hand, checks them for
  drift, and keeps its own addendum outside the copy.
- `landing-modes` — the coordinator-level landing-mode protocol (gated, optimistic, composed,
  emergency repair, review-gated). Inactive unless a project's owner enables it; a project that
  has not says only that its main is gated.

## Install in a harness

`agent-utils-setup` links the skills a project uses into its harness, once for every agent
harness:

```sh
mkdir -p .agents/skills .claude
ln -s ../../agent-utils/skills/agent-utils-coordinator .agents/skills/agent-utils-coordinator
ln -s ../../agent-utils/skills/wrkslots .agents/skills/wrkslots
# ...one link per skill...
ln -s ../.agents/skills .claude/skills
```

Codex reads `.agents/skills`, and Claude Code reads `.claude/skills`. Because they are links, a
`git pull` in `agent-utils/` updates every skill at once.

For `agentctl` alone, `agentctl skill install` installs byte-identical copies into the user-level
Codex and Claude skill directories and uses Muse's native managed skill installer. It refuses
divergent content unless explicitly forced.

Tool commands must be reachable: in a source checkout, the tracked dispatchers in `common/bin/` run
each paired tool's Rust engine by default, building it through Cargo on first use (so `cargo` must
be on `PATH` wherever the tools run, including timer services), and the Python-only tools on
Python. `DAGRUN_ENGINE=python` selects a paired tool's Python edition explicitly. `./setup` builds
and checks both editions for development and links the dispatchers as `./bin`; a consumer that
skips the build can create that link itself (`ln -s common/bin bin`). Landing operations
additionally require authorization from the consuming repository's own rules.

- `strict-disk-usage` — put a dev server into strict nested-image disk encapsulation and prove it stays there.
