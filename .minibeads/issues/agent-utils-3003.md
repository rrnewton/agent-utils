---
title: 'wrkslots-agy-home-shared: share agy''s own store in the default slot box'
status: closed
priority: 2
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-12T00:00:00+00:00
updated_at: 2026-12-12T00:00:00+00:00
---

# Description

GitHub: https://github.com/rrnewton/agent-utils/issues/380

The default `sandbox.home_shared` list keeps the Claude, Codex, Muse,
opencode, and Herdr state writable inside a wrkslots box, but names
nothing for the Antigravity CLI (`agy`). A boxed agy therefore sees its
store read-only and cannot refresh its login, write settings, or record
a conversation, even though agentctl launches agy interactively and
headlessly.

# Design

Add `.gemini/antigravity-cli`, not `.gemini`, to the default list in
every copy: Python `DEFAULT_HOME_SHARED`, the Rust box default, and the
Rust validated-configuration default. That store is the whole of agy's
home state this repository knows: the OAuth token
(`antigravity-oauth-token`), `settings.json` (the headless preflight's
`toolPermission` and `trustedWorkspaces`; interactive trust is
session-only `--settings` and is never written), the conversation
databases under `conversations/`, and the `presence/` locks agentctl
reads the conversation id from. It is also the default
`$AGY_CONFIG_DIR`. Nothing here reads or writes a sibling under
`~/.gemini`, which other tools share, so sharing the parent would hand
a boxed agent their settings and credentials too — the same reasoning
that shares `.cargo/registry` and `.config/muse` rather than their
parents.

A missing shared path is already skipped in both editions, and
`prepare_state` creates nothing in the real `$HOME`. So the nested
entry is harmless where agy was never used, with one stated cost:
where `~/.gemini` exists without the store, the parent stays read-only
in `home: ro` and agy cannot create the store inside the box. Signing
in outside the box first is the remedy, and any usable agy already has
the store — the login token and, headlessly, the preflight settings
live in it. Where the parent is absent, or in `home: hidden`, the
writable private layer takes a per-slot copy instead, as for any new
top-level entry; it is not shared. No box run creates directories in
the real home to paper over this.

In `home: ro` the parent is bound read-only first and the store bound
read-write over it; in `home: hidden` the placeholder creates the
nested mount point. Both are the existing nested-entry paths
`.config/muse` already takes, so no view-building code changes.

# Acceptance Criteria

- The default list in Python, the Rust box, and Rust configuration
  validation all carry `.gemini/antigravity-cli` and none carries
  `.gemini`; a Rust test ties the validated copy to the box default so
  the two cannot drift again.
- With a signed-in store present, the box spec binds it writable in
  `home: ro` and `home: hidden` and never binds the parent writable;
  the Rust/Python `build_spec` differential fixture carries the store
  so both editions are compared on it, and the show-config
  differential covers the printed default.
- With `~/.gemini` present and the store absent, the spec binds
  neither writable, refuses nothing, and creates nothing in the real home.
- The literate configuration comment (identical in both editions) and
  the user guide name the store, the read-only parent, and the
  sign-in-outside-first remedy.

# Notes

A project that already spells out `sandbox.home_shared` keeps its own
list — `write-defaults` adds only missing keys and never changes a
present one — so such a project adds `.gemini/antigravity-cli` by
hand. A relocated `$AGY_CONFIG_DIR` is likewise not covered, exactly
as a relocated Claude or Codex home is not; list that path in the
project's own `home_shared`. The store holds settings agy later runs
outside any box, the standing `home_shared` warning. Unverified: no
live agy was run inside a box; the evidence is the box spec, the
differentials, and the store paths agentctl and agent-usage already
depend on.

Credential sharing is precedented (.claude/.codex/.muse whole), stated
plainly: in `home: ro` the agy token becomes tamperable by the boxed
agent, and in `home: hidden` it is newly exposed at all.
