---
title: 'codex-scope-description-argv: Codex lane scopes carry the full launch argv in their systemd Description, so a same-user list-units prints other sessions provider config into a transcript'
status: open
priority: 2
issue_type: task
assignee: unassigned
labels:
- agentctl
- security
- codex
created_at: 2026-11-28T19:14:00-05:00
updated_at: 2026-11-29T00:21:00-05:00
---

# Description

Incident (the consumer, 2026-11-28, about 6:58 PM ET): a lane proving "no unit of mine is active" ran `systemctl --user list-units` with a substring pattern. The pattern matched other agents' transient scopes, and `list-units` printed each one's Description, which was that agent's full launch command line. Other sessions' config flags, model-gateway header values, session ids and credential-file paths (not file contents) went into the lane's transcript.

What the lead coordinator found on 2026-11-28 (by name only; no values were read into any transcript):
- agentctl's own transient units (services refresh, restore) already pass an explicit `--description` label, not the argv.
- The units with the argv in their Description are `run-p<pid>-i<n>.scope` units whose Description is `[systemd-run] codex ...`. The Codex CLI creates them itself: it re-executes itself under `systemd-run`, so the scope gets systemd's default Description, the full argv. 16 such Codex scopes were on the host at the time. Many Muse tool scopes also carry their tool command in the Description; by name those are tool flags, not credentials.
- The Codex argvs carry `-c` model-provider overrides for three providers. By class: HTTP header names and values sent to the model gateway (one of them could be a credential, one is a personal user identifier, the rest are routing and tracing labels); auth and `env_key` entries (names of environment variables, not their contents); base URLs; and TLS and telemetry-exporter entries that name certificate and key file paths (not key contents).
- agentctl's Codex launch profile passes no `-c` overrides and no header names; its environment holds only two routing variables. The installed Codex launcher adds the provider overrides itself, on every host and for every caller, agentctl or not.

So the root cause is outside agent-utils. Whether the possible credential header's value is secret, and any rotation, is the owner's and the gateway owner's call; reporting the default-Description behaviour to the Codex launcher's owners is the owner's call.

# Design

Three parts, from the allocation:
- (a) Launch Codex lanes so that no header values ride on argv (a config file or the environment, if the launcher supports it), or have the launcher give its scope a `--description` label. Finding: agentctl adds none of these values, so (a) is a launcher-owner fix; agent-utils keeps Codex lanes rare (Muse and Claude are the defaults) until then.
- (b) A lane rule: never list other units' Descriptions; check your own unit by its exact name (`systemctl --user show -p ActiveState,SubState <exact-unit-name>`). DONE on 2026-11-28: the rule is in every lane brief.
- (b, open) An own-unit helper, for example an agentctl or wrkslots subcommand that reports the state of the caller's own units by exact name (from the names agentctl or the box launcher recorded at launch) and never prints a Description or lists other units.
- Audit agent-utils code that runs `list-units` (for example `scripts/gate.py`'s defer probe and `py/dagrun/teardown.py`'s scope listing parse only the unit-name field) so that none prints or logs the raw lines, and pass an explicit `--description` label on every `systemd-run` the suite constructs.
- (c) Report the default-Description behaviour to the Codex launcher's owners (the owner decides).

# Acceptance Criteria

- The own-unit helper exists, is documented in the lane brief rules, and has a test showing it reports only the caller's named units and prints no Description (a fixture unit with a sentinel Description never appears in its output).
- A repository test fails if a `systemd-run` built by agent-utils lacks an explicit `--description`, and if a `list-units` call's output is printed or logged unparsed.
- The issue records the owner's decisions on (a) and (c) and on the credential question, without any values.

# Notes

Filed by the lead coordinator on 2026-11-28 at the consumer's lead's request (security-relevant; answers by name only). No header names, values, identifiers or paths belong in this file or its follow-ups. Status at filing: (b) lane rule done, own-unit helper unassigned, (a) and (c) with the owner.
