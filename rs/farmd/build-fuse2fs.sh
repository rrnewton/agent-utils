#!/bin/sh
# Build a pinned fuse2fs for farmd's governed ext4 image, no root.
#   rs/farmd/build-fuse2fs.sh [PREFIX]
#       (default ~/.local/lib/farmd/fuse2fs-1.47.4)
#
# Why a pin exists: a measured system stack (fuse2fs 1.47.1,
# libfuse 3.10.2) silently ignored O_TRUNC, so farmd probes every
# mount and runs no governed job on such a box (#3077
# farmd-fuse-trunc-probe). Upstream fixed O_TRUNC in b022aca269a5
# (1.47.3) and O_APPEND|O_TRUNC in 6c6ce2d0c3cb (1.47.4, the latest
# tag when this was pinned). This builds exactly that release beside
# the system one and prints the governor "fuse2fs_path" to name it;
# farmd still probes every mount, so a wrong or regressed binary is
# refused by evidence, not trusted by version. mkfs.ext4 and
# fusermount stay the system's. fuse2fs is GPL-2.0-only; the source
# is the tarball below; NOTICE (upstream ships no GPL text) and
# lib/uuid/COPYING ride in the prefix.
#
# Supply chain: the tarball sha256 is mandatory, pinned here. It was
# re-verified against the release directory's sha256sums.asc, whose
# signature checks out against the kernel.org checksum autosigner
# (B8868C80BA62A1FFFAF5FDA9632D3A06589DA6B1) -- a mirror-integrity
# signature, not the developer's. The developer signature is
# optional here because a script must not fetch its own trust root:
# download both files yourself, check the key is the one named, and
# pass them in, or accept the pinned hash alone and be told so.
#   FARMD_E2FSPROGS_SIGN=e2fsprogs-1.47.4.tar.sign
#       https://mirrors.edge.kernel.org/pub/linux/kernel/people/tytso/e2fsprogs/v1.47.4/e2fsprogs-1.47.4.tar.sign
#       (a signature over the uncompressed tar, as kernel.org keeps
#       them; this script decompresses to check it)
#   FARMD_E2FSPROGS_KEY=developer.asc
#       https://git.kernel.org/pub/scm/docs/kernel/pgpkeys.git/plain/keys/D36F769BC11804F0.asc
#       (Theodore Ts'o, primary
#       3AB057B7E78D945C8C5591FBD36F769BC11804F0; the release is
#       signed by subkey 2B69B954DBFE0879288137C9F2F95956950D81A3,
#       and a valid signature by any other key refuses)
# FARMD_E2FSPROGS_TARBALL names an already-fetched tarball (a box
# whose egress is a proxy allowlist, an offline mirror); it is
# hashed exactly as a download is. Nothing is fetched but the one
# tarball, and only when that is unset.
#
# Headers: configure wants libfuse 3 (FUSE_USE_VERSION 35), found
# through pkg-config. A box with the runtime but no fuse3-devel /
# libfuse3-dev can point at headers it already has -- this script
# downloads no packages and installs none:
#   FUSE3_PREFIX=DIR   DIR/include/fuse3/fuse.h, or DIR/usr/... for
#                      a devel package extracted without root (for
#                      example the operator's own dnf download plus
#                      rpm2cpio). A usable libfuse3 in the prefix is
#                      linked with an rpath; a devel-only prefix
#                      whose libfuse3.so symlink dangles links the
#                      system libfuse3.so.3 instead. Prefer headers
#                      matching the runtime they will run against.
#   FUSE3_CFLAGS=... FUSE3_LIBS=...   both, verbatim, for a layout
#                      neither of the above names.
# FARMD_BUILD_JOBS bounds make (default nproc). The ext2fs libraries
# are e2fsprogs' static defaults (no --enable-elf-shlibs), so the
# prefix carries one binary whose dynamic needs are libfuse3 and
# libc; only the libraries and misc/fuse2fs are built, never the
# whole tree, and no system path is written. A prefix this script
# already built, marker and binary hash agreeing, is left alone; a
# different or incomplete one refuses rather than being overwritten.
set -eu
VERSION=1.47.4
TARBALL_NAME=e2fsprogs-$VERSION.tar.xz
URL=https://mirrors.edge.kernel.org/pub/linux/kernel/people/tytso/e2fsprogs/v$VERSION/$TARBALL_NAME
SHA256=fd5bf388cbdbe006a3d3b318d983b2948382440acc85a87f1e7d108653e8db0b
SIGNING_FPR=2B69B954DBFE0879288137C9F2F95956950D81A3
die() {
  echo "farmd build-fuse2fs: $*" >&2
  exit 1
}
if [ "$#" -gt 1 ]; then
  echo "usage: build-fuse2fs.sh [PREFIX]" >&2
  exit 2
fi
if [ "$(uname -s)" != Linux ]; then
  die "Linux only (this is $(uname -s))"
fi
if [ "$#" -eq 1 ]; then
  PREFIX=$1
elif [ -n "${HOME:-}" ]; then
  PREFIX=$HOME/.local/lib/farmd/fuse2fs-$VERSION
else
  die "HOME is unset; pass a PREFIX"
fi
case $PREFIX in
  /*) ;;
  *) PREFIX=$PWD/$PREFIX ;;
esac
# Autoconf and a printed JSON snippet both mishandle these.
case $PREFIX in
  *[[:space:]\"]* | *\\*) die "PREFIX $PREFIX holds whitespace, a quote, or a backslash" ;;
esac
for tool in tar xz sha256sum make; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is not on PATH"
done
snippet() {
  echo "fuse2fs $VERSION at $PREFIX/bin/fuse2fs"
  echo "add to the worker config's governor block, then run farmd doctor:"
  echo "  \"fuse2fs_path\": \"$PREFIX/bin/fuse2fs\""
}
if [ -e "$PREFIX" ] || [ -L "$PREFIX" ]; then
  marker=$PREFIX/.farmd-fuse2fs
  built=
  if [ -f "$marker" ] && [ -x "$PREFIX/bin/fuse2fs" ] &&
    grep -qx "version=$VERSION" "$marker" &&
    grep -qx "tarball_sha256=$SHA256" "$marker"; then
    built=$(sed -n 's/^binary_sha256=//p' "$marker")
  fi
  if [ -n "$built" ] &&
    [ "$built" = "$(sha256sum "$PREFIX/bin/fuse2fs" | awk '{print $1}')" ]; then
    echo "farmd build-fuse2fs: $PREFIX already holds this build; leaving it alone" >&2
    snippet
    exit 0
  fi
  die "$PREFIX exists and is not this build (marker or binary hash disagree); move it aside yourself, nothing here overwrites it"
fi
JOBS=${FARMD_BUILD_JOBS:-}
if [ -z "$JOBS" ]; then
  JOBS=$(nproc 2>/dev/null || echo 2)
fi
case $JOBS in
  '' | *[!0-9]* | 0) die "FARMD_BUILD_JOBS $JOBS is not a positive count" ;;
esac
# Headers first, before any download: the common refusal is cheap.
if [ -n "${FUSE3_CFLAGS:-}" ] || [ -n "${FUSE3_LIBS:-}" ]; then
  if [ -z "${FUSE3_CFLAGS:-}" ] || [ -z "${FUSE3_LIBS:-}" ]; then
    die "FUSE3_CFLAGS and FUSE3_LIBS come together or not at all"
  fi
  fuse3_CFLAGS=$FUSE3_CFLAGS
  fuse3_LIBS=$FUSE3_LIBS
  export fuse3_CFLAGS fuse3_LIBS
  echo "farmd build-fuse2fs: libfuse3 from FUSE3_CFLAGS/FUSE3_LIBS" >&2
elif [ -n "${FUSE3_PREFIX:-}" ]; then
  case $FUSE3_PREFIX in
    *[[:space:]]*) die "FUSE3_PREFIX $FUSE3_PREFIX holds whitespace" ;;
  esac
  root=
  for r in "$FUSE3_PREFIX" "$FUSE3_PREFIX/usr"; do
    if [ -f "$r/include/fuse3/fuse.h" ]; then
      root=$r
      break
    fi
  done
  [ -n "$root" ] ||
    die "no include/fuse3/fuse.h under $FUSE3_PREFIX (or its usr/); point FUSE3_PREFIX at fuse3-devel headers"
  libs=
  for c in "$root/lib64/libfuse3.so" "$root/lib/libfuse3.so" \
    "$root/lib/x86_64-linux-gnu/libfuse3.so" \
    "$root/lib/aarch64-linux-gnu/libfuse3.so"; do
    # -e follows the link: a devel-only extraction's libfuse3.so
    # dangles, and must not be linked as if it were there.
    if [ -e "$c" ]; then
      libs="-L$(dirname -- "$c") -lfuse3 -Wl,-rpath,$(dirname -- "$c")"
      break
    fi
  done
  if [ -z "$libs" ]; then
    for c in /usr/lib64/libfuse3.so.3 /usr/lib/libfuse3.so.3 \
      /lib64/libfuse3.so.3 /usr/lib/x86_64-linux-gnu/libfuse3.so.3 \
      /usr/lib/aarch64-linux-gnu/libfuse3.so.3 \
      /lib/x86_64-linux-gnu/libfuse3.so.3 \
      /lib/aarch64-linux-gnu/libfuse3.so.3; do
      if [ -e "$c" ]; then
        libs=$c
        break
      fi
    done
  fi
  [ -n "$libs" ] ||
    die "headers under $root, but no libfuse3 in the prefix or the system; set FUSE3_CFLAGS and FUSE3_LIBS"
  fuse3_CFLAGS=-I$root/include/fuse3
  fuse3_LIBS="$libs -pthread"
  export fuse3_CFLAGS fuse3_LIBS
  echo "farmd build-fuse2fs: libfuse3 headers $root/include/fuse3, library $libs" >&2
elif command -v pkg-config >/dev/null 2>&1 && pkg-config --exists fuse3; then
  echo "farmd build-fuse2fs: libfuse3 $(pkg-config --modversion fuse3) from pkg-config" >&2
else
  die "no libfuse3 headers: pkg-config has no fuse3. Install fuse3-devel (or libfuse3-dev), or extract that package without root and set FUSE3_PREFIX to it, or set FUSE3_CFLAGS and FUSE3_LIBS; see this script's header"
fi
if [ -n "${FARMD_E2FSPROGS_SIGN:-}" ] || [ -n "${FARMD_E2FSPROGS_KEY:-}" ]; then
  if [ -z "${FARMD_E2FSPROGS_SIGN:-}" ] || [ -z "${FARMD_E2FSPROGS_KEY:-}" ]; then
    die "FARMD_E2FSPROGS_SIGN and FARMD_E2FSPROGS_KEY come together or not at all"
  fi
  command -v gpg >/dev/null 2>&1 || die "gpg is not on PATH, so the signature cannot be checked"
fi
WORK=$(mktemp -d "${TMPDIR:-/tmp}/farmd-fuse2fs.XXXXXX")
STAGE=
trap 'rm -rf "$WORK"; [ -z "$STAGE" ] || rm -rf "$STAGE"' EXIT
if [ -n "${FARMD_E2FSPROGS_TARBALL:-}" ]; then
  TARBALL=$FARMD_E2FSPROGS_TARBALL
  [ -f "$TARBALL" ] || die "FARMD_E2FSPROGS_TARBALL $TARBALL is not a file"
else
  command -v curl >/dev/null 2>&1 ||
    die "curl is not on PATH; fetch $URL yourself and set FARMD_E2FSPROGS_TARBALL"
  TARBALL=$WORK/$TARBALL_NAME
  echo "farmd build-fuse2fs: fetching $URL" >&2
  curl -fL --proto '=https' --max-time 600 -o "$TARBALL" "$URL" ||
    die "fetching $URL failed; fetch it by a route this box has and set FARMD_E2FSPROGS_TARBALL"
fi
actual=$(sha256sum "$TARBALL" | awk '{print $1}')
[ "$actual" = "$SHA256" ] ||
  die "$TARBALL sha256 $actual, pinned $SHA256; refusing it"
ARCHIVE=$TARBALL
if [ -n "${FARMD_E2FSPROGS_SIGN:-}" ]; then
  ARCHIVE=$WORK/e2fsprogs-$VERSION.tar
  xz -dc "$TARBALL" >"$ARCHIVE"
  GNUPGHOME=$WORK/gnupg
  export GNUPGHOME
  mkdir -m 700 "$GNUPGHOME"
  gpg --batch --quiet --import "$FARMD_E2FSPROGS_KEY" ||
    die "gpg would not import FARMD_E2FSPROGS_KEY $FARMD_E2FSPROGS_KEY"
  if ! gpg --batch --status-fd 1 --verify "$FARMD_E2FSPROGS_SIGN" "$ARCHIVE" \
    >"$WORK/gpg.status" 2>"$WORK/gpg.log"; then
    cat "$WORK/gpg.log" >&2
    die "the developer signature does not verify; refusing the tarball"
  fi
  grep -q "^\[GNUPG:\] VALIDSIG $SIGNING_FPR " "$WORK/gpg.status" ||
    die "a valid signature, but not by the pinned signing subkey $SIGNING_FPR; refusing it"
  echo "farmd build-fuse2fs: developer signature verified ($SIGNING_FPR)" >&2
else
  echo "farmd build-fuse2fs: pinned sha256 only; no developer signature checked (FARMD_E2FSPROGS_SIGN and FARMD_E2FSPROGS_KEY, see this script's header)" >&2
fi
tar -xf "$ARCHIVE" -C "$WORK"
SRC=$WORK/e2fsprogs-$VERSION
[ -x "$SRC/configure" ] || die "$SRC/configure is missing; the tarball is not the pinned release"
cd "$SRC"
# --enable-fuse2fs, not the default: without it configure quietly
# builds no fuse2fs at all when the headers are missing.
./configure --prefix="$PREFIX" --enable-fuse2fs --without-libarchive
grep -q '^#define FUSE_USE_VERSION 35' lib/config.h ||
  die "configure did not select libfuse 3 (no FUSE_USE_VERSION 35 in lib/config.h); a libfuse 2 fallback is not this recipe"
make -j"$JOBS" libs
make -j"$JOBS" -C misc fuse2fs
[ -x misc/fuse2fs ] || die "make succeeded but misc/fuse2fs is missing"
PARENT=$(dirname -- "$PREFIX")
mkdir -p "$PARENT"
STAGE=$(mktemp -d "$PARENT/.fuse2fs-$VERSION.XXXXXX")
mkdir -p "$STAGE/bin" "$STAGE/share/doc/e2fsprogs"
install -m 0755 misc/fuse2fs "$STAGE/bin/fuse2fs"
install -m 0644 NOTICE "$STAGE/share/doc/e2fsprogs/NOTICE"
install -m 0644 lib/uuid/COPYING "$STAGE/share/doc/e2fsprogs/COPYING.uuid"
printf 'version=%s\ntarball_sha256=%s\nbinary_sha256=%s\n' "$VERSION" "$SHA256" \
  "$(sha256sum "$STAGE/bin/fuse2fs" | awk '{print $1}')" >"$STAGE/.farmd-fuse2fs"
if [ -e "$PREFIX" ] || [ -L "$PREFIX" ]; then
  die "$PREFIX appeared while this built; refusing to overwrite it"
fi
mv "$STAGE" "$PREFIX"
STAGE=
"$PREFIX/bin/fuse2fs" -V >&2 || true
snippet
