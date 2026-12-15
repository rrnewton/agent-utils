---
title: 'shared-profile-model-probe: tracked profiles, host-local overrides, dead models refuse at start'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-15T08:00:00+00:00
updated_at: 2026-12-15T08:00:00+00:00
---

# Description

[pluto] Launch profiles live only in the ignored private
`.agentctl/profiles.json`, which agentctl refuses unless Git ignores it and
the file is private. That is right for host paths, environment values,
masked paths and registry policy, but it makes a fleet-wide model change a
hand edit on every host, with no review and no record. A model that has
left the harness catalogue also fails only after a pane and record exist.

# Design

- `agentctl-profiles.json` at the project root is the tracked shared file.
  It must be tracked by Git and may contain only `schema` and `profiles`.
  Shared profiles may not carry environment values, agentcloud settings,
  masked paths, strict MCP paths, coordinator-lean or command-guard
  policy, or unset-environment lists; those stay host-local.
- The ignored private `.agentctl/profiles.json` keeps every top-level
  registry key and overrides shared profiles field by field. A local file
  can therefore add one host field to a shared profile without copying its
  model, so changing that model is one reviewed commit in one tracked file.
  Either file may stand alone.
- A Muse start with a declared model probes `muse exec --list-models`
  before any pane, record or slot claim. A model absent from that
  catalogue refuses loudly and names the catalogue. A probe that cannot
  run or times out also refuses, naming the command; it never silently
  launches. `AGENTCTL_MUSE_BIN`, when set, names the binary and must be
  absolute.
- Catalogue presence is not servability. Direct probes on two dates showed
  every listed model answering a tiny prompt, but this check spends no
  model turn and claims only that the name is still discoverable.
- `muse-next` is a moving alias, not a model. Evidence over three days
  showed its resolved target changing twice while the alias stayed listed,
  and usage reporting the resolved name. Profiles should pin an explicit
  model when reproducibility matters and change it by commit; the alias is
  reasonable only where silently following the newest target is intended.
  This public repository records no internal model names beyond the alias
  its CLI prints.

# Acceptance Criteria

- Both editions load shared-only, local-only and merged configurations,
  refuse untracked shared files and host fields in them, and keep the
  private-file checks unchanged.
- Muse profile and explicit starts refuse an unlisted model before any
  launch side effect; listed models and other harnesses proceed.
