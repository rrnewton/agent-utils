---
title: 'agentctl-profile-env-placeholders: profile env values accept {cwd}, {name} and {slot} placeholders, so a profile can give each lane its own TMPDIR'
status: open
priority: 2
issue_type: feature
assignee: unassigned
labels:
- agentctl
- profiles
created_at: 2026-11-27T10:44:00-05:00
updated_at: 2026-11-29T00:17:00-05:00
---

# Description

The consumer traced 233 stray `/tmp/tmp.*` entries, made since 2026-11-23, to the agent harness process itself: one per session. The cause is that lanes' `TMPDIR` is not set for the harness process. A profile could set it, but profile environment values are literal today. There's no way to say "inside this lane's slot" or "named after this agent", so one value would be shared by every lane launched from the profile.

Requested by the consumer's lead on 2026-11-27, and accepted by the lead coordinator the same day.

Today's stopgaps:
- the consumer passes `--env TMPDIR=...` on each launch;
- agent-utils' Claude profiles on the host set the harness's own temp-directory variable to one shared scratch directory, which takes effect at each lane's next launch. Per-lane paths wait for this issue.

# Design

- A profile's `env` values (and the per-launch `--env` values, if the design includes them) may contain `{cwd}`, `{name}` and `{slot}`. At launch they expand to the agent's working directory, its agent name and its wrkslots slot path.
- Points the design must settle, and send to the consumer's lead before landing, because this touches every launch:
  - which fields expand (profile `env` only, or also the registry-wide `launch_env` file and path list);
  - escaping: how to write a literal `{` or `}`;
  - what happens with `{slot}` when the agent has no slot: refuse the launch with a clear error, never expand to an empty string;
  - whether `agentctl status` shows the expanded values. It should show both the template and the expansion.
- Expansion happens once, at launch, and the expanded environment is recorded, so every relaunch path (revive, restore, restart, turnover) reuses the same values. See #1412.
- An unknown placeholder name is an error when the profiles file is loaded, not at launch.

# Acceptance Criteria

- Test: a profile with `TMPDIR={slot}/.tmp` launches two agents in two slots, and each harness process sees its own path.
- Test: `{slot}` for an agent without a slot refuses the launch with a named error. An unknown placeholder is refused when the profiles file is loaded.
- Test: a revive or restore of the agent uses the recorded expansion.
- `status` shows the template and the expanded value. The profile documentation lists the placeholders and the escaping rule.

# Notes

Related: #1412 (a profile's launch environment lost on relaunch paths). The consumer asked that no agent work be put in host `/tmp`, and agent-utils follows the same practice.
