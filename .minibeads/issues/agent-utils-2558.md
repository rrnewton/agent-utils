---
title: 'agentctl-set-launch-args: a supported way to change a registered agent launch arguments'
status: closed
priority: 2
issue_type: feature
created_at: 2026-11-29T08:10:00+00:00
updated_at: 2026-12-04T07:00:40.000000000+00:00
closed_at: 2026-12-04T07:00:40.000000000+00:00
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

Policy (liaison, 2026-11-30): `set` may change ONLY an allow-list — the strict-MCP pin (`--strict-mcp-config`, `--mcp-config <path>`; the 2026-11-29 incident fix, restricting which servers load) and the harness's effort form (`--effort` for Claude, `--reasoning-effort` for Muse, `-c model_reasoning_effort=…` for Codex; effort is structured and recorded as the record's reasoning effort). Everything else is refused, naming the launch profile as the place to change it; there is no escalation flag, and agentctl's own safety arguments are re-applied after record arguments at launch. Each change records who (the caller's agent name or "cli"), the UTC time, and old -> new on the record, shown in status. Known limit: who may run `set` on whom is unenforced (same user). Rollout (reader skew): a record changed by `set` carries the `agentctl-launch-spec/v2-set` stamp, and an agentctl build without this change cannot read a stamped record. Commands addressed to that agent refuse ("invalid launch spec (schema or source)"), `list` shows it only as an error row, and every registry scan of the older build skips it: coordinator designation lookup, caller lookup (which agent a process acts for), the control tree and child counts no longer find it. So `set` on the designated coordinator would hide the coordinator from an older pinned chat bridge or watcher: `set` refuses the designated coordinator before writing anything unless `--allow-coordinator` is given, and then warns (`--clear-args` is never refused, since it removes the stamp, and never reads the designation; a headless coordinator is never refused, since its record carries no stamp). The rest of the registry keeps working. Older builds keep unknown record keys when they save a record, so they never drop the override itself; a headless record carries no stamp, so an older build reads it and relaunches it from its recorded vector (which `set` stores rendered) without re-checking the override. `--clear-args` restores the v1 stamp. Run `set` on a registry only when every agentctl reading it has this change.

## Resolution

[claude-opus-5-5 cl-launchargs] Landed on main as 5bc6fd8f0 (2 commits, 25f37075c..5bc6fd8f0), gated as 143b8dddf (pass, 2026-12-04; no failed, incomplete or known-red steps). The cross differential's agentctl shard, which this change extends, is off in gates by default (owner reply 346) and passed in local runs only. The paired #2556 agentctl-forbidden-cwd-check is still open.

`agentctl set NAME --args/--add-arg/--remove-arg/--clear-args` (Rust edition) changes the launch arguments of a profiled interactive record with a launch spec, or of a headless record; other kinds refuse by name. The write goes through the registry's atomic writer under the record lock and refuses while a launch is starting or a revive journal is open. Only the allow-list above may change; effort moves into the record's reasoning effort, and a clear restores the effort from before the override's sets only while the lane still runs the level the last set recorded and no set-effort ran since (a level the operator chose is kept; a clear with no override changes nothing). Every `set` and `--clear-args` result reports `previous_effort` and `declared_effort`, and a change of the declared effort drops an observed fallback, as `set-effort` does. `set` never renders coordinator-lean settings (the next launch does), so a running lane's settings file is untouched. Profile key `strict_mcp_config` (Claude) expands to the strict-config flags at every launch. Status shows `effective_args` (the next launch's composed vector, or `effective_args_error` when that launch would refuse) and `args_override`, redacted in human-facing rows together with the last-change log; the Python edition reads, renders and redacts the same fields and refuses the Rust-only renderings by name.
