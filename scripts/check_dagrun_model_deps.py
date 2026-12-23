#!/usr/bin/env python3
"""Keep dagrun-model's resolved dependency tree to its small, fixed set.

dagrun-model is vendored byte-for-byte by consumers whose build systems
reject YAML parsers, extra build scripts and procedural macros. This
check resolves the crate's normal and build dependency closure for the
host, exactly as ``cargo build -p dagrun-model`` would (``cargo
tree``), reads each package's targets (``cargo metadata``), and fails
if:

- the direct dependencies the manifest declares aren't exactly
  ``libc``, ``serde_json`` and ``testrun-core``, wherever they're
  declared -- a rename, a target-specific table, a build dependency
  and a workspace inheritance all count, because ``serde`` under
  ``cfg(unix)`` is still a direct dependency, while dev-dependencies
  don't ship and stay out;
- any package in the closure is outside ``ALLOWED`` (a new crate needs
  a decision here, and a closure that needs less than the whole set
  hasn't broken anything);
- any package name mentions YAML;
- any package is a procedural macro other than ``serde_derive``;
- dagrun-model itself has a build script, a procedural macro target,
  or any feature;
- any package other than the base crates in ``BUILD_SCRIPT_ALLOWED``
  has a build script.

"No build script" means none in dagrun-model itself and none beyond
the base crates the crate is allowed to use: serde, serde_core,
serde_json, libc and zmij each ship one, so a closure with no build
script at all is impossible with those dependencies. Transitive
dependencies only another platform needs stay out of sight either
way, because the manifest catches this crate's own declarations for
every target rather than its dependencies', and the judgement
is by name: a path crate, or a patched or git substitution that keeps an
allowed name and version, isn't distinguished by its source.

Cargo comes only from an absolute PATH entry and runs from the
filesystem root without the settings that choose a closure. Cargo
discovers ``.cargo/config.toml`` from its working directory upward,
so a target or source replacement written into the tree being
judged, or into an ancestor of it, used to resolve another
platform's tree, while an ambient ``CARGO_BUILD_TARGET`` or
``RUSTC_WRAPPER`` did the same job through the environment; the
manifest path is absolute, and a relative cache is made absolute
before the move. The cache and the toolchain stay trusted, config
file in ``CARGO_HOME`` included, with ``RUSTUP_TOOLCHAIN`` and
``RUSTUP_HOME`` beside it, since an offline run needs the cache and
a caller may pin its toolchain that way. This check also reads its
own manifest, the workspace manifest and the lock as regular files
before Cargo starts, so a FIFO in one of those places refuses rather
than hanging Cargo; another workspace member can still block it, as
it would any Cargo step. A second package under one name and version
used to win by standing last in the metadata, and an empty or
unknown target kind used to shrink the judgement, so both fail by
name now. ``--self-test`` checks the rules against
synthetic trees without running Cargo, and it judges them with
ordinary conditions, because an optimised interpreter carried none of
the old asserts and the self-test answered ok regardless.

The text keeps its shape, because the gate starts this check and its
step log is the contract. ``--json`` prints one
``dependency-check/v1`` document instead, with every package beside
the violations, while a failure that isn't a verdict answers one
``dependency-check-error/v1`` document carrying the same words stderr
got, usage errors included. Only the exact ``--json`` before ``--``
earns that document for a line the parser refuses itself; a line it
finished keeps an abbreviation. There's no ``adv`` and no ``-C``,
because one check and its self-test don't need a tier and the script
finds its own tree from its path.

    python3 scripts/check_dagrun_model_deps.py
    python3 scripts/check_dagrun_model_deps.py --json
    python3 scripts/check_dagrun_model_deps.py --self-test

Exit 0 means the tree held, or the self-test passed; exit 1 means the
check failed, whether the closure broke a rule or Cargo and its
answers couldn't be judged; exit 2 is a bad command line, which does
no work, or output that can't be written, the help included. An
interrupt exits 130.

"""

from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from dependency_check import DependencyCheck, run  # noqa: E402

SUBJECT = "dagrun-model"
# dagrun-model's own dependencies: serde_json, testrun-core and libc
# only. It does not use serde directly; serde arrives only transitively
# via testrun-core, and serde_core via serde_json. serde_derive is the
# one procedural macro a consumer accepts, but it is not used today;
# enabling it would also pull its own compile-time dependencies.
DIRECT_ALLOWED = frozenset({"serde_json", "testrun-core", "libc"})
ALLOWED = frozenset({SUBJECT, "testrun-core", "serde", "serde_core", "serde_json", "libc", "itoa", "memchr", "zmij"})
# These base crates ship build scripts of their own; consumers already
# build them.
BUILD_SCRIPT_ALLOWED = frozenset({"serde", "serde_core", "serde_json", "libc", "zmij"})
CHECK = DependencyCheck(
    prog="check-dagrun-model-deps", script="check_dagrun_model_deps.py",
    subject=SUBJECT, allowed=ALLOWED,
    build_script_allowed=BUILD_SCRIPT_ALLOWED,
    direct_allowed=DIRECT_ALLOWED,
    direct_manifest="rs/dagrun-model/Cargo.toml",
    direct_reason="serde is used only transitively via testrun-core")


def main(argv: list[str] | None = None) -> int:
    return run(CHECK, __doc__ or "", argv)


if __name__ == "__main__":
    sys.exit(main())
