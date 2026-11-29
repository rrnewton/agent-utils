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
