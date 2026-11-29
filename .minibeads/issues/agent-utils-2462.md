---
title: 'wrkslots-parent-repo-local-remote: slots of a consumer parent repository should default to its local remote (the local .git) rather than the origin URL that filtered sessions cannot fetch'
status: open
priority: 3
issue_type: feature
assignee: unassigned
labels:
- wrkslots
created_at: 2026-11-28T07:44:00-05:00
updated_at: 2026-11-29T00:20:00-05:00
---

# Description

The consumer's coordinator reported on 2026-11-28, through the consumer's lead: slots of the consumer's PARENT repository (the superproject, as opposed to its submodules) use the parent's `origin` remote, a hosted Git URL. Sessions whose network access is filtered get a 403 from that URL, so fetches from those slots fail.

Their workaround is to create the slot with `--remote <parent repo>=wrkslots-local`, where `wrkslots-local` is a remote in the parent checkout that points at its own local `.git`. That works, but has to be remembered on every create.

A host-wide `insteadOf` rewrite of the parent URL to a local mirror is not a safe alternative, as the reporter noted:
- no mirror of the parent exists (the mirror refresher covers only the submodule mirrors);
- a stale local copy would mislead the consumer's verified-push helper, which pulls first and would judge a push against a stale main.

In wrkslots today, `default_remote` is one project-wide configuration value ("Remote whose landed ref decides whether published work is safe; `create --remote` overrides it per checkout", `py/wrkslots/cli.py`), and `default_landed_ref` must be under `refs/remotes/<default_remote>/`. There is no per-repository default visible in the configuration parser, so a project cannot say "the parent uses its local remote, the submodules use origin" once. That is a reading of the parser, not a full survey of every remote the create path consults.

# Design

- Allow a per-repository default remote (and its landed ref) in the wrkslots configuration, used by `create` when no `--remote REPO=...` is given; the project-wide `default_remote` stays the fallback.
- Keep the published-work safety checks honest: the landed ref for a local remote is a ref the parent checkout really updates (its own branch), and `unpushed`/remove checks name which remote and ref decided.
- Both editions (Python and Rust) read the new key the same way; it is a new persisted configuration field, so tell the consumer before landing (older readers must not break on it).
- Alternative, if per-repository config is not wanted: a documented create-time default chosen by the harness's own config, e.g. a remote name to prefer when it exists in a repository.

# Acceptance Criteria

- Test: a project whose configuration gives the parent repository a local default remote creates a parent slot whose checkout tracks that remote with no `--remote` flag; submodule or other repositories keep the project-wide default.
- Test: `create --remote REPO=REMOTE` still overrides the configured default.
- Test: the unpushed / landed checks for such a slot use the configured remote and landed ref and say so in their output.
- The editions agree (a differential test), and the consumer is told about the new field before landing.

# Notes

Requested 2026-11-28 by the consumer's coordinator, relayed by the consumer's lead (7:44 AM ET), low priority. The lead coordinator agreed that a host-wide parent `insteadOf` is unsafe; the per-create `--remote <parent repo>=wrkslots-local` stays the workaround until this lands.

- `wrkslots-local` is the consumer's own remote name, not something wrkslots creates.
