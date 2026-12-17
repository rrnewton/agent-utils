---
title: 'headless-muse-bypass: headless Muse runs on an effective permission bypass everywhere'
status: open
priority: 0
issue_type: bug
labels:
- agentctl
created_at: 2026-12-17T22:39:46+00:00
updated_at: 2026-12-17T22:39:46+00:00
---

# Description

[galaxy-preview] Headless Muse was the one agent form the bypass rule from #1822 agentctl-profile-requires-bypass never judged. A profile or record could carry no flag, or `--yolo` undone by a later `on-request`, and nobody found out until a turn parked on an approval nobody would answer. The wrapper's exec transport dropped the flag entirely, and the turn-runner started lanes into Muse's own default by omission in both editions. This is the approval half of the problem whose workspace half is #3154 headless-muse-workspace-roots.

Claude and Muse are now judged on their last approval selector, since that's the mode the launch runs on, and `--disable-approval` counts. The checks cover profile load, start, Rust's wrapper funnel and its own relaunch operation, and the turn-runner at creation, at queueing, and in the runner itself. Surfaces with no argv of their own — MCP, and Python's `up` and auto-creating `turn` — record the plain `--approval-mode=never` explicitly in the row rather than refusing Muse or letting the runner invent it. Rust's `up` takes harness arguments, so its caller chooses.

Stale records get a repair instead of a trap. `agentctl set NAME --repair-permission-bypass` loads no profiles, keeps a bypass the operator chose, rewrites a launch vector that diverged from its base, and reaches a managed turn-runner in its own runtime home; `herdr-subagents repair-permission-bypass NAME` covers a standalone runtime in both editions. Ordinary `set` may only introduce the plain bypass, so it can't escalate a stale record to `--yolo`, while the stored-override recheck accepts a profile that was fixed first. The Codex turn-runner stays opt-in, because flipping that default would drop the sandbox too, and the support matrix no longer claims otherwise.

# What's still unproved

This issue stays open until the Rust gate and a live drill have run. The Rust tests haven't compiled here, because the implementing lane ran no cargo at all, and no live turn ran either. What did run: `rustfmt --check`, the Python foreign and sessions tests, strict mypy on the changed Python, and the hygiene checkers.

- The Rust compile, the focused and module tests, clippy, and the cross differential, since the new foreign command changes the help surface.
- A serve drill proving a fresh session and a resume both run `allowAll` with the sandbox posture the selector chose.
- An exec drill proving each `muse exec` carries the record's own selector, for `--yolo` and `--approval-mode=never` alike.
- A stale-record drill for the wrapper and the turn-runner: refusal by name, repair, then a turn that completes.
