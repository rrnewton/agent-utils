#!/bin/sh
# Build and install farmd from this checkout. Linux, no root. A first
# build needs Cargo's locked crates in a cache or on the network, plus
# a linker; Cargo itself enforces the workspace Rust version.
#   rs/farmd/install.sh [PREFIX]   (default ~/.local)
# Installs bin/farmd and share/farmd/ (demo.sh, container-demo.sh,
# bundle-demo.sh, build-fuse2fs.sh, htcondor-demo.py, HTCONDOR.md, OPERATIONS.md,
# OSS_HANDOFF.md, CHANGELOG.md, LICENSE); the quickstart and user
# guide are embedded in the binary. The build is pinned to one target
# directory (CARGO_TARGET_DIR when set, else rs/target) and to the
# rustc host triple, so Cargo configuration that moves the target
# directory or sets a default target triple cannot move the binary
# this script copies. A checkout build names its commit (and a dirty
# tracked tree) in `farmd --version`; an archive with no Git metadata
# says the commit is unknown. Replacing a binary keeps the old one as
# bin/farmd.prev, but this script drains, stops, and distributes
# nothing: drain first, and install the same commit on every machine.
set -eu
if [ "$#" -gt 1 ]; then
  echo "usage: install.sh [PREFIX]" >&2
  exit 2
fi
if [ "$(uname -s)" != Linux ]; then
  echo "farmd install: Linux only (this is $(uname -s))" >&2
  exit 1
fi
if [ "$#" -eq 1 ]; then
  PREFIX=$1
elif [ -n "${HOME:-}" ]; then
  PREFIX=$HOME/.local
else
  echo "farmd install: HOME is unset; pass a PREFIX" >&2
  exit 1
fi
if [ -z "$PREFIX" ]; then
  echo "farmd install: PREFIX is empty" >&2
  exit 2
fi
case $PREFIX in
  /*) ;;
  *) PREFIX=$PWD/$PREFIX ;;
esac
RUSTC_BIN=${RUSTC:-rustc}
for tool in cargo "$RUSTC_BIN"; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "farmd install: $tool is not on PATH" >&2
    exit 1
  }
done
command -v bash >/dev/null 2>&1 ||
  echo "farmd install: note: bash is not on PATH; the demo needs it" >&2
ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd -P)
for file in LICENSE common/docs/farmd/OPERATIONS.md \
  common/docs/farmd/OSS_HANDOFF.md common/docs/farmd/CHANGELOG.md \
  common/docs/farmd/HTCONDOR.md rs/farmd/demo.sh \
  rs/farmd/container-demo.sh rs/farmd/bundle-demo.sh \
  rs/farmd/build-fuse2fs.sh \
  rs/farmd/htcondor-demo.py rs/Cargo.toml; do
  if [ ! -f "$ROOT/$file" ]; then
    echo "farmd install: $ROOT/$file is missing; run from a full checkout" >&2
    exit 1
  fi
done
HOST=$("$RUSTC_BIN" -vV | sed -n 's/^host: //p')
case $HOST in
  '' | *[!A-Za-z0-9_.-]*)
    echo "farmd install: cannot read a host triple from $RUSTC_BIN -vV" >&2
    exit 1
    ;;
esac
TARGET_DIR=${CARGO_TARGET_DIR:-$ROOT/rs/target}
case $TARGET_DIR in
  /*) ;;
  *) TARGET_DIR=$PWD/$TARGET_DIR ;;
esac
# Name the source only when this tree is the checkout root, so an
# archive extracted inside some other repository cannot borrow its
# commit. Both variables are set below either way, which also keeps
# an inherited value from naming a commit this build is not.
COMMIT=
DIRTY=0
if command -v git >/dev/null 2>&1 &&
  [ "$(git -C "$ROOT" rev-parse --show-toplevel 2>/dev/null)" = "$ROOT" ]; then
  COMMIT=$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || true)
  if [ -n "$COMMIT" ] &&
    [ -n "$(git -C "$ROOT" status --porcelain --untracked-files=no 2>/dev/null)" ]; then
    DIRTY=1
  fi
fi
if [ -e "$PREFIX/bin/farmd" ] || [ -L "$PREFIX/bin/farmd" ]; then
  echo "farmd install: replacing $PREFIX/bin/farmd (a regular file is kept as farmd.prev);" >&2
  echo "farmd install: this script does not drain or stop a running farmd" >&2
fi
FARMD_SOURCE_COMMIT=$COMMIT FARMD_SOURCE_DIRTY=$DIRTY \
  cargo build --release --locked -p farmd \
  --manifest-path "$ROOT/rs/Cargo.toml" \
  --target-dir "$TARGET_DIR" --target "$HOST"
BUILT=$TARGET_DIR/$HOST/release/farmd
if [ ! -f "$BUILT" ]; then
  echo "farmd install: cargo succeeded but $BUILT is missing" >&2
  exit 1
fi
mkdir -p "$PREFIX/bin" "$PREFIX/share/farmd"
if [ -f "$PREFIX/bin/farmd" ]; then
  install -m 0755 "$PREFIX/bin/farmd" "$PREFIX/bin/farmd.prev"
fi
install -m 0755 "$BUILT" "$PREFIX/bin/farmd"
for d in demo.sh container-demo.sh bundle-demo.sh build-fuse2fs.sh htcondor-demo.py; do
  install -m 0755 "$ROOT/rs/farmd/$d" "$PREFIX/share/farmd/$d"
done
install -m 0644 "$ROOT/common/docs/farmd/HTCONDOR.md" \
  "$PREFIX/share/farmd/HTCONDOR.md"
install -m 0644 "$ROOT/LICENSE" "$PREFIX/share/farmd/LICENSE"
install -m 0644 "$ROOT/common/docs/farmd/OPERATIONS.md" \
  "$PREFIX/share/farmd/OPERATIONS.md"
install -m 0644 "$ROOT/common/docs/farmd/OSS_HANDOFF.md" \
  "$PREFIX/share/farmd/OSS_HANDOFF.md"
install -m 0644 "$ROOT/common/docs/farmd/CHANGELOG.md" \
  "$PREFIX/share/farmd/CHANGELOG.md"
"$PREFIX/bin/farmd" --version
"$PREFIX/bin/farmd" --help >/dev/null
"$PREFIX/bin/farmd" quickstart >/dev/null
"$PREFIX/bin/farmd" userguide >/dev/null
case :${PATH:-}: in
  *":$PREFIX/bin:"*) ;;
  *) echo "farmd install: note: $PREFIX/bin is not on PATH" >&2 ;;
esac
echo "installed $PREFIX/bin/farmd; operations: $PREFIX/share/farmd/OPERATIONS.md"
echo "before minting: this script installed no credential; tokens go in ~/.local/state/farmd/credentials/ (700/600), never ~/.config, and .local/state is a convention, not a guarantee -- verify credentials and server state are local and excluded from home directory sync, shared filesystems, and unchosen archives"
echo "demo, in a fresh directory: $PREFIX/share/farmd/demo.sh $PREFIX/bin/farmd \"\$(mktemp -d)\""
