---
title: 'agentctl-set-launch-args: a supported way to change a registered agent launch arguments'
status: open
priority: 2
issue_type: feature
created_at: 2026-11-29T08:10:00+00:00
updated_at: 2026-11-29T08:10:00+00:00
---

# Description

agentctl has no supported way to change a registered agent's launch arguments. An operator edited the agent record file directly, and the next read refused it as an unsafe JSON artifact: the registry reader checks the record is a regular file, not a symlink, owned by the caller's uid, with mode 0600. The record had to be repaired by an atomic rewrite with mode 0600.

# Design

- Add a supported command to change a registered agent's launch arguments (for example set with --args, --add-arg, --remove-arg, or extend an existing set subcommand if one exists).
- The write goes through the same atomic writer and policy the registry itself uses (temporary file, fsync, rename, mode 0600, caller's uid), under the record's lock, never while a launch of that agent is in progress.
- Add a profile-level option for the strict MCP configuration (a path to an MCP config file) that agentctl expands to the strict-config flags for Claude profiles, so new records get it without hand edits.
- Show the effective arguments in the status output.
- The change takes effect at the next launch or restart; it never forces a restart.

# Acceptance Criteria

- Changing a registered agent's launch arguments through the new command succeeds, and the record on disk still passes the registry's own safety policy (regular file, caller's uid, mode 0600).
- The command refuses while a launch of that agent is in progress.
- A Claude profile with the strict MCP configuration option produces records whose effective arguments include the strict-config flags, shown in the status output.
- The agentctl test suite passes.

# Notes

Paired with #2556 agentctl-forbidden-cwd-check.

Policy (liaison, 2026-11-30): `set` may change ONLY an allow-list — the strict-MCP pin (`--strict-mcp-config`, `--mcp-config <path>`; the 2026-11-29 incident fix, restricting which servers load) and the harness's effort form (`--effort` for Claude, `--reasoning-effort` for Muse, `-c model_reasoning_effort=…` for Codex; effort is structured and recorded as the record's reasoning effort). Everything else is refused, naming the launch profile as the place to change it; there is no escalation flag, and agentctl's own safety arguments are re-applied after record arguments at launch. Each change records who (the caller's agent name or "cli"), the UTC time, and old -> new on the record, shown in status. Known limit: who may run `set` on whom is unenforced (same user). Rollout: a record changed by `set` carries the `agentctl-launch-spec/v2-set` stamp; an older agentctl build fails operations on THAT stamped interactive agent ("invalid launch spec (schema or source)") while the rest of the registry keeps working; headless records carry no spec stamp, and an older build can silently drop the new fields when it saves such a record, so do not run `set` on a registry until every agentctl reading it runs a build with this change.
