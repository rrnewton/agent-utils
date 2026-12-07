# Boxed lanes by default: the coordinator recipe (#2889)

How a team turns on boxed agentctl lanes: every interactive lane runs
inside its wrkslots slot box, with the paths it needs writable and
credentials hidden, and `agentctl status` says `boxed` or gives the
reason a lane is not.

## 1. Configuration

In the project's `.agentctl/profiles.json`, add the team policy (host
paths belong here, in team configuration, never in code):

```json
"slot_box": {
  "by_default": true,
  "scratch_root": "~/agent_scratch",
  "home_shared": [".local/state/agent-utils"],
  "read_write": [
    "/path/to/project/.herdr-run",
    "/path/to/disk-line/bookings-in",
    "/home/you/agent_scratch/booking-claims"
  ]
}
```

- `by_default` is the switch. Without it, boxing stays opt-in
  (`--slot`, or a profile's `write_sandbox`).
- `scratch_root` and `handoffs_dir` (default `<scratch_root>/handoffs`)
  name the lane scratch convention. Each launch creates
  `<scratch_root>/<lane>` and binds it and the handoffs directory
  writable.
- `home_shared` / `home_private` / `read_write` join every boxed
  launch's writable map. Gate state goes in `home_shared` so admission
  and local-pass records are shared with the host; the `herdr-run`
  spool and any host disk-line booking directories go in `read_write`.
- In the project's `.wrkslots.yml` `configuration.sandbox`, set
  `env: {GIT_TERMINAL_PROMPT: "0"}` so a direct `git push` inside the
  box fails fast on masked credentials instead of hanging on a prompt.

## 2. Launch

```sh
agentctl start lane-123 --cwd /path/to/project/worktrees/slots/at-123
```

That is the whole launch. The slot is inferred from `--cwd`; a start
whose `--cwd` names no slot refuses by name. Overrides:

- `--slot SLOT` boxes a named slot (source `flag` in status).
- `--slot-isolation userns|cgroup|root` overrides the per-harness
  default: Muse `userns`, Claude Code and Codex the `root` relay.
  An explicit `userns` for Claude Code or Codex refuses by name.
- `--no-slot` launches unboxed; the record and status show
  `unboxed_reason: explicit-opt-out`.

## 3. Verify

```sh
agentctl status lane-123
```

`boxed` reads `{"kind": "slot", "slot": "at-123", "isolation": …,
"source": "team-default", "verified": true}`. `verified: true` means
the pane shell's cgroup sits in the slot's slice right now;
`verified: null` is a record-only row; `verified: false` keeps the
claim visible and says the pane is not in the slice. One write probe
per new host settles the map: inside the lane, the slot, its scratch
directory, and the handoffs directory accept writes; the primary
checkout and the rest of home refuse; `~/.ssh` reads empty.

## 4. Work inside the box

- Gates: book disk space with the host booking tools (their intake
  and claims directories are writable binds), then run the gate in
  its normal contained form. The box names its slice in
  `WRKSLOTS_SLOT_SLICE`, and the gate wrapper and dagrun nest their
  scopes under it, so the slot's limits bound the gate and a stop can
  target the slice.
- Network Git: push only through `herdr-run`, whose pane runs outside
  the box and holds the credentials there. A direct push inside the
  box fails on masked credentials, by design.
- Handoffs: the lane writes its handoff file into the handoffs
  directory; the coordinator registers it with `wrkslots
  write-handoff` from outside the box. Registry-writing wrkslots
  commands (`heartbeat`, `finish`, `create`, `remove`) stay outside.
- `agentctl send` and `status` work from inside: the registry is a
  writable bind.

## 5. Known limits

The box stops accidents, not a process that sets out to leave it:
the user bus stays reachable (a `systemd-run` service escapes, a
`--scope` stays in), `root` isolation shares the host process view,
and `home_shared` settings and Git hooks written inside the box run
later outside it. Shell children get the user's network. Treat
"boxed" as "writes stay where the map says", not as containment
against a hostile process. The trial report for this recipe lists
every breakage found against the map and its disposition; check it
before turning the default on for a new host or harness.

## 6. Codex

Codex boxes through the `root` relay like Claude Code. The #2889
trial's Codex evidence is one short boxed-launch test (start, read,
write, stop) through an approved Codex profile; it is not product-work
evidence. Treat Codex boxed lanes as launch-proven and work-unproven
until a team runs a real Codex lane boxed.
