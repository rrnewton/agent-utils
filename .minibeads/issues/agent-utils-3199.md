---
title: 'head-provenance-stamping: an unrelated commit stops rebuilding thirteen crates for their commit line'
status: open
priority: 1
issue_type: feature
assignee: mu-headstamp
labels:
- rust
- build
created_at: 2026-12-16T21:21:40Z
updated_at: 2026-12-16T21:21:40Z
---

# Description

[galaxy mu-headstamp] A commit that touches no Rust still costs about 83
seconds of a warm workspace test build, and provenance is the whole reason.
A farm measurement of realistic commit mixes found that thirteen
crates read the checkout's HEAD in their build scripts and pass it to rustc, so
moving HEAD is a genuine input change to 171 artifacts even when the commit is
a planning note. A rerun at the same commit took 0.19 seconds, which shows how
much of that floor is the commit line rather than Cargo itself.

The commit line isn't decoration. `--version` has to keep printing the exact
semver and commit (#3064 semver-enforcement), and a merge-queue donor is
matched to its queue host by the revision its binary records, dirty flag
included. Dropping to `unknown` for ordinary builds would buy the time back by
giving up the identity, so this issue is about moving the stamp out of
compilation without weakening what it says.

# Design

Cargo leaves less room than it looks like. I tested three shapes in a small
workspace — a build script that writes a linked stamp archive, one that writes
a file nothing reads, and one that emits a constant — and the owning package
and its dependents recompiled every time the script reran, byte-identical
output included. That rules out the tiny provenance crate on its own, because
a rebuilt dependency dirties everything above it, and it rules out link-time
stamping through Cargo for the same reason. Exact HEAD inside a plain Cargo
binary always costs some Cargo work per commit. Provenance therefore has to
live beside the binary, where a builder can refresh it after Cargo has judged
freshness.

The generic shape has three parts, and each tool keeps the version text it
prints today:

- Build scripts take provenance from the environment only, as agentctl's
  already does. An archive build that sets `<TOOL>_SOURCE_COMMIT` (and
  optionally the dirty flag) embeds that exact commit, and a malformed value
  still fails the build. Nothing reads Git, so nothing about HEAD can
  invalidate a crate or anything that depends on it.
- A shared `build-stamp` crate reads a stamp beside the executable at runtime
  when no commit was embedded. The stamp is the launcher's existing
  `<binary>.provenance` file, extended with the dirty flag: it names the
  binary's SHA-256, the checkout HEAD, and whether the binary's inputs were
  dirty. The reader hashes the executable before believing any of it, so a
  swapped binary can't inherit another build's commit, and a missing or
  malformed stamp reads as no revision rather than a guess. Semver stays
  compiled in from the manifest, so the pair can't drift apart.
- Builders stamp. The tracked launcher already runs Cargo, verifies the
  source fingerprint and HEAD around it, and writes this stamp; it now records
  dirtiness from a shared input table and carries the stamp to the snapshot it
  executes. A docs-only commit still takes its slow path, because Cargo has to
  judge embedded files outside `rs/` for itself, but Cargo finds everything
  fresh and only the stamp moves. For the tools people build by hand,
  `scripts/build_stamped.py` runs Cargo first and stamps what it produced,
  refusing if HEAD or the inputs moved during the build, so nobody can stamp a
  stale binary with a newer commit by forgetting to rebuild.

Dirtiness comes from one input table (`rs/build-stamp/inputs.tsv`) that names
each package, its transitive path dependencies, the files it embeds from
outside its crate, and the workspace manifest and lock file. The old build
scripts mostly missed their path dependencies — merge-queue, for one, didn't
count a dirty change-classifier — so the table is stricter than what it
replaces, and a test holds it against the manifests.

Two consequences are worth stating plainly. A binary copied away without its
stamp says `unknown`, and a merge-queue donor in that state refuses to start
with the stamped build command in the message; that's the fail-closed side of
the same coin, and the stamp travels by copying one small file beside the
binary. The validation adapter cache also drops HEAD from its key, since a set
source-commit variable is already keyed by value and an unset one no longer
means HEAD reaches the executable.

# Acceptance Criteria

- No build script under `rs/` reads Git or watches a ref. A warm workspace
  build after an unrelated commit recompiles nothing, measured beside the
  same build on the base.
- Every stamped or archive-built binary prints its exact semver and commit,
  and merge-queue keeps its dirty flag and donor refusals. A stamp whose hash
  doesn't match the executable is ignored.
- The launcher's docs-only-commit test shows the new commit from the stamp
  with the same binary bytes, and its environment-provenance cases still
  rebuild, because an embedded commit really is a build input.
- Focused tests cover the stamp reader, the stamper, the input table, and the
  touched tools' version output. No broad gate while the current landing
  stack is in flight; the gate follows on the coordinator's word.

# Notes

vibe-talk keeps its own build script for now. It isn't in the measured
workspace floor, and its page build gives the script other reasons to rerun, so
it deserves its own look rather than a ride-along here. farmd already takes its
commit from the environment in its installer and doesn't pay the floor either.
