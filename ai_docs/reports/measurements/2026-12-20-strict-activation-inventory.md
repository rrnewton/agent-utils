# Per-team strict activation on devbig030

Measured 2026-12-20 about 7:30 AM ET with the landed strict-disk checker,
registry records, and config reads. The checker attributes processes by cwd
under a team root, so repro lanes under `/data/users/newton/rblead030` appear
unattributed there; registry records below are the honest live count. Four
Eden checkouts remain. Podman uses the mounted image, while its old default
store and farmd's home images still exist.

## Agent-utils: partial

- Worktrees image: `worktrees.img`, mounted at `worktrees/.slots-image`.
- Build-out: `/mnt/build-out/agent-utils` is configured. Gate.py still doesn't
  route targets there by default, and one shared `CARGO_TARGET_DIR` broke the
  pinned minibeads path, so routing needs per-step handling in #3333.
- Profiles: four boxed lane profiles, five without `write_sandbox`. Claude
  and Codex root profiles stay off until helper/launcher work lands.
- Config and headless: no `strict_disk` yet. Headless slots wait for the
  replay stack; root headless refuses by design.
- Live: coordinator and orc030 are unslotted; storage, headless, ephemeral,
  ephemeral2, and farmgate lanes have slots. Seven recorded slots aren't
  image mounts, including missing vt-summ.
- Blocker: strict/headless code after the replay, then coordinator word to
  migrate or retire the seven and activate profiles without a bypass.

## Dev-hermit: partial in config, not ready

- No worktrees image section for devbig030 and no build cache root, although
  `/mnt/build-out/dev-hermit` exists. The checker found 304 slot directories
  that aren't image mounts; that count includes records and stale directories,
  so it isn't a deletion list.
- Nine lane profiles lack `write_sandbox`; no `strict_disk`.
- Registry shows 18 running agents, only landrb1 slotted. One is headless.
- Blocker: lead-449 per-path words for retirement, migration, Eden
  analyze-fbs/redirections, and evidence, plus the worktrees image and
  profile migration. Nothing hermit moves on this inventory.

## Repro-builds: not started

- No `.wrkslots.yml`, worktrees image, build cache config, boxed profiles, or
  `strict_disk`, although `/mnt/build-out/repro-builds` exists.
- Registry shows rblead030 headless and 21 interactive lanes, none slotted.
- Blocker: the team must adopt wrkslots on a dated grace period and decide
  how its handoff lanes map into slots. Checker status is not started, not
  compliant.

## Hatch-dev: partial

- Wrkslots config exists, but no image, cache root, boxed profiles, or
  `strict_disk`. No active slots; hatch-coord is the one running unslotted
  agent.
- Blocker: someone must own the old directories and approve a clean image
  setup. No live lane downtime is expected.

## Cloud and remote: could not check as compliant

AgentCloud tools exist, but no host profile declares a cloud harness and this
inventory didn't inspect another machine's images or agents. The honest route
is to declare fbsource work cloud/remote-only in profiles, then run the same
checker on that host. Local Eden still has the owner's three plus analyze-fbs,
held by their words.

## Next code slice

Gate cache routing is the unblocked slice, but it touches gate/validation and
should wait until the replay stack stops moving those files or lead gives it a
separate lane. A narrower safe start is a design and tests for per-step target
paths, including pinned minibeads, without another overlapping launch branch.
