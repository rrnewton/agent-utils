---
title: 'cargo-build-dir-layout: read cargo''s per-unit build directory as well as the old layout'
status: open
priority: 1
issue_type: bug
labels:
- gate
- wrkslots
- agentctl
created_at: 2026-12-12T05:47:05+00:00
updated_at: 2026-12-12T05:47:05+00:00
---

# Description

Cargo 1.100 made its new build-directory layout always enabled. A profile
no longer holds `.fingerprint/`, `deps/` and `build/<pkg>-<16hex>/`; each
unit is self-contained at `build/<package>/<16hex>/`, with `fingerprint/`
holding the same fingerprint files and JSON schema as before and `out/`
holding its artifacts. A build script's captured output moves from
`build/<pkg>-<16hex>/output` to `build/<package>/<16hex>/run/stdout`.
Uplifted binaries, their `.d` files, `examples/`, the profile locks,
`incremental/`, `CACHEDIR.TAG` and `.rustc_info.json` are unchanged.
Building with an older and then a newer cargo in one target leaves both
layouts side by side, so every reader must handle both in one pass, not
pick one by version.

**The dangerous failure is a stale binary executed as current.** When
`rs/bin/cargo-runner` cannot tag a target root it forces a rebuild by
removing `{.fingerprint,build,deps,incremental}/<name>-*` itself. The new
`build/<package>` directory has no `-<hash>` suffix, so the glob misses it,
the fingerprint survives, and cargo deems an mtime-preserved source edit
fresh and re-uplifts the old unit. Reproduced with cargo 1.100.1: the
untaggable-target test asserted `v2` and got `v1`.

The rest fail silently or by omission:

- `scripts/gate.py` recognises a profile only by `.fingerprint`, so target
  pruning finds nothing in a new-layout target and targets grow. The
  real-cargo prune test fails outright on 1.100.1.
- The wrkslots `clean-caches` cargo-target predicate (Python plus two Rust
  mirrors) requires `.fingerprint`, so new-layout targets stop being
  recognised as caches.
- agentctl's pane-admission guard detects a test binary by `/deps/` in its
  own path, to keep tests out of the real per-user state directory. Test
  binaries now live at `build/<package>/<16hex>/out/`, so the guard stops
  firing.
- The validation adapter cache learns `rerun-if-env-changed` names from
  `*/build/*/output`, so under the new layout its cache key can miss a
  declared environment variable.

Surfaced by the hosted full-contract runs tracked in #1594
nightly-timeout-notifier, which is the nightly matrix and notifier vehicle;
this layout change touches gate, cargo-runner, wrkslots, agentctl and the
adapter cache, and the stale-binary risk deserves its own title.

# Design

Read both layouts everywhere, keyed on the directory shape itself rather
than on a cargo version, and keep each predicate as strong as the deletion
it authorises:

- Gate pruning: a profile holds a real `.fingerprint` or a
  `build/<package>/<16hex>/` unit holding `fingerprint/` or `out/` (a
  depth-bounded two-level scan; a stray or empty `build/` makes no
  profile, and the hash is exactly sixteen lowercase hex digits). Units
  from both layouts join one fingerprint graph under the synthetic name
  `<package>-<16hex>`; the records, stems and dependency links are
  identical, so the keep judgement is unchanged. A new unit deletes
  exactly its own `build/<package>/<16hex>` directory; an old unit keeps
  the hash scan over the old unit directories. A unit with no
  `fingerprint/` at all — cargo pre-creates doctest units as an empty
  `out/` — is a record-less unit, like today's empty fingerprint.
  Symlinked layout directories are never followed into a deletion, and
  cargo's locks and the unreadable-fingerprint refusal are as before.
- cargo-runner: inside the same cargo lock, also remove the exact
  `build/<package>` directory, keeping the old globs for older and mixed
  targets. The package name comes from the launcher's fixed tool table
  and is refused unless it is a plain package name, so it can carry no
  slash or `..` into the removal.
- wrkslots, all three mirrors and the user guide: the cache signature also
  accepts `build/<package>/<16hex>/fingerprint`. A fingerprint is still
  required — an `out/` alone does not authorise deleting a directory —
  and symlinked layout directories do not count.
- Pane admission: a test binary is also one under a strict
  `build/<package>/<16hex>/out/` shape.
- Adapter cache: build-script output is read from both the old `output`
  file and the new `run/stdout`.

No temporary cargo opt-out environment variable is used.

# Acceptance Criteria

- An mtime-preserved edit under an untaggable target root rebuilds under
  both layouts; no stale binary runs.
- Gate pruning discovers old, new and mixed targets (triple directories
  included), prunes dead units from both layouts in one pass, keeps live
  and uplifted files, and still skips a locked or unreadable target.
- `clean-caches` and the audit census recognise a new-layout target in
  both editions, and refuse the weaker shapes (no fingerprint, a
  malformed hash, a symlinked layout directory).
- A test binary in either layout never writes the real pane-admission
  state.
- The two real-cargo tests pass with cargo 1.100.1 as well as with an
  older cargo; synthetic fixtures cover the layout the local cargo
  cannot produce.
