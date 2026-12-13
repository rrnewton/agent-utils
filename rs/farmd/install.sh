#!/bin/sh
# Build and install farmd from this checkout. No root, no network beyond
# Cargo's locked dependencies.
#   rs/farmd/install.sh [PREFIX]   (default ~/.local)
set -eu
PREFIX=${1:-"$HOME/.local"}
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
# Pin the target dir we install from: a cargo-config target-dir
# would otherwise build one place and install a stale binary.
TARGET=${CARGO_TARGET_DIR:-"$ROOT/rs/target"}
CARGO_TARGET_DIR=$TARGET cargo build --release --locked -p farmd --manifest-path "$ROOT/rs/Cargo.toml"
mkdir -p "$PREFIX/bin" "$PREFIX/share/farmd"
install -m 0755 "$TARGET/release/farmd" "$PREFIX/bin/farmd"
for d in demo.sh container-demo.sh bundle-demo.sh; do install -m 0755 "$ROOT/rs/farmd/$d" "$PREFIX/share/farmd/$d"; done
install -m 0755 "$ROOT/rs/farmd/htcondor-demo.py" "$PREFIX/share/farmd/htcondor-demo.py"
install -m 0644 "$ROOT/common/docs/farmd/HTCONDOR.md" "$PREFIX/share/farmd/HTCONDOR.md"
"$PREFIX/bin/farmd" --version
echo "installed $PREFIX/bin/farmd; demo: $PREFIX/share/farmd/demo.sh $PREFIX/bin/farmd <work-dir>"
