"""Route a checkout's Cargo build output to the central build cache (#3472 target-output-enforcement).

All build output belongs in one central bounded image, with zero target folders under worktrees:
symlinks, plus the environment for defense in depth, plus a guard that refuses a misplaced target. The
build cache roots of #2946 supply the environment half for slot launches. This module is the other half,
for the consumers the environment cannot reach: a launcher that strips ``CARGO_TARGET_DIR``, validation
steps that pass ``--target-dir app/target/...``, a nested worktree that is not a slot, a lane started
without a box.

Nothing is stored beyond a small owner marker. A checkout's tree root is derived, like a slot's cache
root:

    <slot cache root>/trees/<leaf>-<hash8>/routes/<route>

where the slot cache root is ``<base>/<project-slug>/<slot>/``, so ``remove`` of the slot deletes every
tree root with it, and ``<route>`` is the checkout-relative path of the link itself (``app/target``), so
two routes can never share a store. The marker names the checkout and lists its routes, which is what
lets removal and migration prove a root is the caller's.

A symlink alone is not durable: ``cargo clean`` and ``git clean -fdx`` remove the link itself, and the
next build then creates a real directory in the checkout; a dangling link makes Cargo fail. So
``ensure`` is idempotent, repairs what it finds, and is called at provisioning (a git post-checkout
hook), at use (the cargo shim), and by whatever stages a checkout. It refuses by name what it must not
touch: a non-empty real target, a link to anywhere else, a cache base that shares a mount or a device
with the checkout or the home directory (an unmounted scratch image would otherwise put the central root
on the worktree filesystem, the very leak).

Limits stated plainly: the guard's fast path (``is_routed``) trusts a link whose store carries a marker
naming the checkout and does not re-derive the root; holder detection sees only processes this user can
read, and no mmap-only use; a build that starts after a removal's last holder scan can still lose its
target; a migration is not fsynced, so a power loss mid-migration can lose a build cache, never source.

What the cargo guard does NOT cover (so no caller assumes it does): a Cargo alias whose expansion carries a
``--target-dir`` (the guard sees the alias name, not its expansion, so the default route is ensured and the
expansion's directory is not policed); a ``--config <file>.toml`` that sets ``build.target-dir`` (only a
``--config build.target-dir=...`` value is read; the environment and ``.cargo/config.toml`` files are seen
through ``cargo metadata``); a build script or test binary that runs the Cargo executable named by the
``CARGO`` variable Cargo exports (that path is not the shim; a plain ``cargo`` run through ``PATH`` is
guarded, nested or not); a Cargo that nothing places first on ``PATH``. ``check`` is how those leaks are found.

An empty directory, or one holding only Cargo's cache tag and the temporary tag file a wrapper writes
before it renames it, is replaced by the link without waiting on any clock: its entries are carried into
the store first, so a wrapper still working through the path finds its file there and its rename
succeeds, and the swap starts over when the wrapper puts something back between two of its steps.

A marker is trusted only when it is valid UTF-8 and strict JSON (``NaN`` and the infinities are refused:
Python alone reads them), an object with a ``checkout`` string and a ``routes`` list of strings. Anything
else is ``bad-marker``: never claimed, rewritten or deleted through, and a link beside it is not an exact
routed link. A checkout whose path is not valid UTF-8 has no tree key, so none of its links is exact and
``ensure`` refuses it by name.

What "verified" means for a migration: the copy's content signature (every regular file's SHA-256, link
targets, links to directories, the executable bit) equals the source's, and the source's names, sizes and
modification times are unchanged when it is set aside; only then is the source removed.
"""

from __future__ import annotations

import argparse
import contextlib
import ctypes
import errno
import fcntl
import hashlib
import json
import os
import posixpath
import re
import shutil
import stat
import subprocess
import sys
import time
from collections.abc import Callable, Iterator, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from wrkslots import cli

SCHEMA = 2
#: Checkout-relative locations a default pass routes: the three Cargo workspaces
#: of this repository. Any other workspace is routed by naming it.
DEFAULT_ROUTES = ("rs/target", "vibe-talk/target", "ext/minibeads/target")
#: The only link name a route may have. This tool routes Cargo output; it is not
#: a general symlink maker.
ROUTE_NAME = "target"
TREES = "trees"
#: A slot directory a removal has renamed aside: ``.<slot>.fenced.<generation>.<32 hex>``.
FENCED_SLOT = re.compile(r"\.(.+)\.fenced\.\d+\.[0-9a-f]{32}")
LOCKS = ".locks"
ROUTES = "routes"
MARKER = ".target-route.json"
#: Set to ``off`` to disable the guard and the post-checkout hook (the rollback
#: switch, as ``build_cache_root: none`` is for #2946).
SWITCH = "WRKSLOTS_TARGET_ROUTE"
#: Set to ``1`` by a disposable fixture whose cache base shares its filesystem (a
#: test); production never sets it. It is ``--allow-same-filesystem`` for callers
#: that cannot pass flags, and it says so on stderr every time it takes effect,
#: because it disables the one check that catches an unmounted image.
FIXTURE_SWITCH = "WRKSLOTS_TARGET_ROUTE_ALLOW_SAME_FILESYSTEM"
CARGO_TAG_SIGNATURE = "Signature: 8a477f597d28d172789f06886806bc55"
#: Cargo subcommands that never write a target directory. Anything else, an alias
#: or an external ``cargo-foo`` included, is treated as building: ensuring a route
#: that was not needed costs nothing, and ignoring one that was leaks. ``clean``
#: is in the list on purpose: it must work on a real target, which every other
#: command would refuse. ``install`` is NOT in the list: ``cargo install --path .`` builds in
#: place (the guard handles it, and leaves ``install`` of a registry crate alone).
NON_BUILDING = frozenset({
    "", "help", "version", "new", "init", "search", "login", "logout", "owner", "yank", "metadata",
    "locate-project", "pkgid", "tree", "read-manifest", "verify-project", "config", "fmt",
    "generate-lockfile", "update", "vendor", "fetch", "add", "remove", "rm", "uninstall",
    "clean", "report",
})
#: Cargo's global options that take a separate value (``--color always``).
VALUE_GLOBALS = frozenset({"-C", "--color", "--config", "-Z"})
LOCK_TIMEOUT_SECONDS = 900.0
MAX_WALK_DEPTH = 12
#: The file name prefix of the temporary tag a wrapper writes into a directory it just created, before it
#: renames the file to ``CACHEDIR.TAG`` (``scripts/case_timings.py`` does this for a missing target parent).
TAG_TEMP_PREFIX = ".CACHEDIR.TAG."
#: How many times replacing an empty or tag-only directory with the link starts over because another
#: process (a tagging wrapper) put something back between two of its steps. No clock decides anything: every
#: attempt re-reads the directory, carries what is in it into the store, and the swap is retried until it holds.
SWAP_ATTEMPTS = 20
#: The refusal codes, each a named reason a caller can match on.
CODES = (
    "feature-off", "no-slot", "same-filesystem", "real-directory", "foreign-link",
    "not-a-directory", "marker-mismatch", "held", "no-floor", "below-floor",
    "outside-root", "bad-route", "migrate-failed", "migrate-incomplete", "lock-timeout",
    "store-not-empty", "io-error", "misplaced-target", "remove-incomplete", "orphan", "bad-marker",
)


class RouteError(Exception):
    """A named refusal: ``code`` is one of :data:`CODES`."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(f"{code}: {message}")
        self.code = code
        self.message = message


@dataclass(frozen=True)
class Plan:
    """The derived identity of one checkout's routes (nothing here is stored)."""

    base: Path
    project_slug: str
    slot: str
    slot_dir: Path
    checkout: Path
    #: Where the checkout physically is when that is not its logical path: a removal
    #: renames the slot to ``.<slot>.fenced.<generation>.<hash>`` before it looks again.
    #: The store and the marker always name the logical checkout.
    present: Path | None = None

    @property
    def where(self) -> Path:
        """The checkout's physical location (its logical path unless the slot is fenced)."""

        return self.present if self.present is not None else self.checkout

    @property
    def cache_slot_root(self) -> Path:
        """The slot's build cache root, derived exactly as the slot cache roots are."""

        return self.base / self.project_slug / self.slot

    @property
    def key(self) -> str:
        """The tree's directory name: the checkout's own name and a hash of its path in the slot."""

        rel = self.checkout.relative_to(self.slot_dir).as_posix()
        leaf = "root" if rel == "." else self.checkout.name
        leaf = re.sub(r"[^A-Za-z0-9._-]", "_", leaf).lstrip(".") or "tree"
        try:
            digest = hashlib.sha256(rel.encode()).hexdigest()[:8]
        except UnicodeEncodeError:
            raise RouteError(
                "bad-route", f"{self.checkout} is not valid UTF-8, so no tree key can be derived for it"
            ) from None
        return f"{leaf}-{digest}"

    @property
    def tree_root(self) -> Path:
        """This checkout's root below the slot's cache root; the routes' stores live inside it."""

        return self.cache_slot_root / TREES / self.key

    def store(self, route: str) -> Path:
        """The store behind ``route``: the same relative path under ``routes/``, so no two
        routes share one (a path is its own injective encoding)."""

        return self.tree_root / ROUTES / route


@dataclass(frozen=True)
class RouteResult:
    """What one route came to: ``state`` is one of ok, created, repaired,
    replaced-empty, relinked, migrated, skipped, refused."""

    route: str
    state: str
    detail: str = ""
    code: str = ""


def derive_plan(checkout: Path, *, base: Path, project_slug: str, slots: Path) -> Plan:
    """The plan for ``checkout``, which must sit inside a slot below ``slots``."""

    real = Path(os.path.realpath(checkout))
    slots_real = Path(os.path.realpath(slots))
    try:
        rel = real.relative_to(slots_real)
    except ValueError:
        raise RouteError("no-slot", f"{checkout} is not inside a slot below {slots_real}") from None
    if not rel.parts:
        raise RouteError("no-slot", f"{checkout} is the slots directory, not a slot")
    slot = rel.parts[0]
    fenced = FENCED_SLOT.fullmatch(slot)
    if fenced is not None:
        # A removal's fence: judge the checkout by the slot it was routed under.
        logical = slots_real / fenced.group(1)
        return Plan(
            base=base, project_slug=project_slug, slot=fenced.group(1), slot_dir=logical,
            checkout=logical.joinpath(*rel.parts[1:]), present=real,
        )
    return Plan(base=base, project_slug=project_slug, slot=slot, slot_dir=slots_real / slot, checkout=real)


def plan_from_config(checkout: Path, project_root: Path | None = None) -> Plan:
    """The plan for ``checkout`` from the project's wrkslots configuration, through
    the same base and slug derivation as #2946's slot roots (never a second one)."""

    from wrkslots import cli  # heavy import, kept off the fast paths

    real = Path(os.path.realpath(checkout))
    root = project_root
    if root is None:
        for parent in (real, *real.parents):
            if (parent / cli.CONFIG_NAME).is_file():
                root = parent
                break
    if root is None:
        raise RouteError("no-slot", f"no {cli.CONFIG_NAME} above {checkout}")
    config = cli._load_config(str(root), None, mount_images=False, establish_binds=False)
    plan = plan_for_config(config, real)
    if plan is None:
        raise RouteError("feature-off", "the build cache base is off (build_cache_root: none)")
    return plan


def plan_for_config(config: "cli.Config", checkout: Path) -> Plan | None:
    """The plan for ``checkout`` under an already loaded configuration, or None when the build
    cache is off or ``checkout`` is not inside one of the configuration's slots. The lifecycle
    commands use this to recognize the links ``ensure`` made (:func:`exact_routed_link`)."""

    from wrkslots import cli  # heavy import, kept off the fast paths

    base = cli._build_cache_base(config)
    if base is None:
        return None
    try:
        return derive_plan(
            checkout, base=base, project_slug=cli._build_cache_project_slug(config), slots=config.worktrees
        )
    except RouteError:
        return None


def exact_routed_link(link: Path, plan: Plan) -> bool:
    """Whether ``link`` is exactly the link :func:`ensure` makes for its route.

    It is a symlink at a canonical route of ``plan``'s checkout whose lexical target is the
    derived store of that route, inside a tree root whose marker, when one is present, names
    this checkout. Nothing is followed or resolved, so a store that is gone (a dangling link)
    is still exact, while a foreign link, a link to a copied or moved store, a link into another
    checkout's root and a corrupt marker are not. Both lifecycle editions treat an exact link as
    the kept cache link it is: never traversed, never archived, dropped with its checkout."""

    try:
        relative = link.relative_to(plan.where).as_posix()
        # The physical checkout is judged: while a slot is fenced the logical one does not exist, and a
        # route directory that is a symlink out of the checkout must not read as inside it.
        check_route(plan.where, relative)
        if not stat.S_ISLNK(os.lstat(link).st_mode):
            return False
        target = os.readlink(link)
        store = plan.store(relative)
    except (ValueError, RouteError, OSError):
        return False  # a checkout whose path is not valid UTF-8 has no key, so no link of it is exact
    if Path(os.path.normpath(os.path.join(link.parent, target))) != store:
        return False
    try:
        text = (plan.tree_root / MARKER).read_text(encoding="utf-8")
    except FileNotFoundError:
        return True
    except (OSError, ValueError):  # unreadable, or bytes that are not UTF-8
        return False
    try:
        recorded: object = _strict_json(text)
    except ValueError:
        return False
    return isinstance(recorded, dict) and recorded.get("checkout") == str(plan.checkout)


def routed_link_in(link: Path, *, base: Path, project_slug: str, slots: Path) -> bool:
    """Whether ``link`` is an exact routed link of the checkout that holds it (#3472).

    The enclosing git checkouts, the directories below ``slots`` that hold a ``.git``, are tried
    nearest first: a nested worktree and an initialized submodule each carry their own routes, and
    a directory without a ``.git`` is never a checkout. This is the one walk both lifecycle
    editions share in meaning; the shared link matrix pins it (``routed_link_matrix.json``)."""

    for ancestor in link.parents:
        if ancestor == slots or slots not in ancestor.parents:
            break
        if not (ancestor / ".git").exists():
            continue
        try:
            plan = derive_plan(ancestor, base=base, project_slug=project_slug, slots=slots)
        except RouteError:
            return False
        if exact_routed_link(plan.where / link.relative_to(ancestor), plan):
            return True
    return False


# ---------------------------------------------------------------- guards ----


def mount_point(path: Path) -> Path:
    """The mount point holding ``path`` (or the nearest existing ancestor of it)."""

    current = Path(os.path.realpath(path))
    while not os.path.ismount(current) and current != current.parent:
        current = current.parent
    return current


def device_of(path: Path) -> int:
    """The device of ``path``, or of its nearest existing ancestor."""

    current = Path(os.path.realpath(path))
    while not current.exists() and current != current.parent:
        current = current.parent
    return os.stat(current).st_dev


def check_filesystem(
    plan: Plan,
    *,
    allow_same_filesystem: bool = False,
    home: Path | None = None,
    mount_of: Callable[[Path], Path] = mount_point,
    dev_of: Callable[[Path], int] = device_of,
) -> None:
    """Refuse a cache base that shares a mount or a device with the checkout or the
    home directory: the central image is a separate filesystem, and when it is not
    mounted the base resolves to the host filesystem it was meant to spare. Two
    distinct mount points can still be one device (bind mounts), so both are compared."""

    if allow_same_filesystem:
        print(
            f"target-route: {FIXTURE_SWITCH}/--allow-same-filesystem is in effect: the check that "
            "the build cache is a separate filesystem is OFF",
            file=sys.stderr,
        )
        return
    base_mount = mount_of(plan.base)
    base_device = dev_of(plan.base)
    for label, other in (("the checkout", plan.checkout), ("the home directory", home or Path.home())):
        if mount_of(other) == base_mount or dev_of(other) == base_device:
            raise RouteError(
                "same-filesystem",
                f"the build cache base {plan.base} is on {base_mount}, the same filesystem as "
                f"{label}; the central build image is not mounted there (mount it, or name "
                "--allow-same-filesystem for a disposable fixture)",
            )


# ------------------------------------------------------- measuring, holding ---


def tree_bytes(path: Path, *, deadline: float | None = None) -> tuple[int, bool]:
    """Allocated bytes under ``path`` (links not followed) and whether it is complete."""

    total = 0
    stack = [path]
    while stack:
        if deadline is not None and time.monotonic() > deadline:
            return total, False
        try:
            with os.scandir(stack.pop()) as entries:
                for entry in entries:
                    info = entry.stat(follow_symlinks=False)
                    total += info.st_blocks * 512
                    if stat.S_ISDIR(info.st_mode):
                        stack.append(Path(entry.path))
        except OSError:
            continue
    return total, True


def _file_digest(path: Path) -> str:
    """SHA-256 of one regular file's bytes, read in chunks, never following a link."""

    digest = hashlib.sha256()
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW), "rb") as handle:
        while chunk := handle.read(1 << 20):
            digest.update(chunk)
    return digest.hexdigest()


def _raise(error: OSError) -> None:
    """``os.walk``'s ``onerror``: a directory it cannot list must stop a digest, not vanish from it."""

    raise error


def _tree_digest(path: Path, *, contents: bool) -> str:
    """One digest over every entry under ``path``, links never followed. A link to a directory is
    an entry of its own (``os.walk`` lists it among the directories and does not enter it), so a
    copy that lost one does not match. ``contents`` hashes file bytes; without it the entry's
    size and modification time stand in, which is cheap and sees a tree that changed."""

    digest = hashlib.sha256()
    for current, dirs, files in os.walk(path, followlinks=False, onerror=_raise):
        dirs.sort()
        here = Path(current)
        rel = here.relative_to(path).as_posix()
        digest.update(f"d\0{rel}\n".encode())
        for name in sorted([*files, *(item for item in dirs if os.path.islink(here / item))]):
            entry = here / name
            info = os.lstat(entry)
            if stat.S_ISLNK(info.st_mode):
                digest.update(f"l\0{rel}/{name}\0{os.readlink(entry)}\n".encode())
            elif stat.S_ISREG(info.st_mode):
                detail = _file_digest(entry) if contents else f"{info.st_size}\0{info.st_mtime_ns}"
                digest.update(f"f\0{rel}/{name}\0{info.st_size}\0{info.st_mode & 0o111}\0{detail}\n".encode())
            else:
                digest.update(f"o\0{rel}/{name}\0{stat.S_IFMT(info.st_mode)}\n".encode())
    return digest.hexdigest()


def signature(path: Path) -> str:
    """The content signature of ``path``: every entry's relative name and kind, each regular file's
    size, executable bit and SHA-256, each link's target (links to directories included). Two
    trees with the same signature hold the same bytes, which is what a migration verifies before
    it removes the original. Reads every file, so it costs a read of the tree. A directory it
    cannot list raises (``OSError``) rather than being left out of the digest, since an entry
    nobody could see must not count as equal."""

    return _tree_digest(path, contents=True)


def fingerprint(path: Path) -> str:
    """A metadata-only digest (names, kinds, sizes, modification times, link targets): equal
    before and after means nothing under ``path`` was written in between."""

    return _tree_digest(path, contents=False)


def force_rmtree(path: Path) -> OSError | None:
    """Remove a tree even when it holds read-only directories (a Cargo target copied
    with its modes can); links are not followed. Returns the failure, never raises."""

    try:
        for current, dirs, _files in os.walk(path, followlinks=False):
            with contextlib.suppress(OSError):
                os.chmod(current, 0o700)
            dirs[:] = [name for name in dirs if not os.path.islink(os.path.join(current, name))]
        shutil.rmtree(path)
    except OSError as exc:
        return exc
    return None if not os.path.lexists(path) else OSError(f"{path} is still present")


def default_holders(root: Path) -> list[int]:
    """Processes whose cwd, root, executable or open file is under ``root``."""

    prefix = os.path.realpath(root)
    found: list[int] = []
    with os.scandir("/proc") as entries:
        for entry in entries:
            if not entry.name.isdigit() or int(entry.name) == os.getpid():
                continue
            proc = Path(entry.path)
            paths: list[str] = []
            for name in ("cwd", "exe", "root"):
                with contextlib.suppress(OSError):
                    paths.append(os.readlink(proc / name))
            with contextlib.suppress(OSError):
                for fd in os.listdir(proc / "fd"):
                    with contextlib.suppress(OSError):
                        paths.append(os.readlink(proc / "fd" / fd))
            if any(item == prefix or item.startswith(prefix + os.sep) for item in paths):
                found.append(int(entry.name))
    return found


def default_held_locks(root: Path, *, locks_file: Path = Path("/proc/locks")) -> list[Path]:
    """Cargo ``.cargo-lock`` files under ``root`` (to depth 6) that some process holds.

    Read from /proc/locks, never by trying the lock: a try beside a live build is
    itself interference. Matched by inode number, so a collision across filesystems
    can only refuse, never wrongly allow. An unreadable /proc/locks reports none."""

    inodes: dict[int, Path] = {}
    base_depth = len(Path(os.path.realpath(root)).parts)
    for current, dirs, files in os.walk(root, followlinks=False):
        if len(Path(current).parts) - base_depth >= 6:
            dirs[:] = []
        if ".cargo-lock" in files:
            with contextlib.suppress(OSError):
                inodes[os.stat(Path(current) / ".cargo-lock").st_ino] = Path(current) / ".cargo-lock"
    held: list[Path] = []
    try:
        lines = locks_file.read_text(encoding="utf-8").splitlines()
    except OSError:
        return held
    for line in lines:
        for token in line.split():
            parts = token.split(":")
            if len(parts) == 3 and parts[2].isdigit() and int(parts[2]) in inodes:
                held.append(inodes[int(parts[2])])
    return held


HoldersFn = Callable[[Path], Sequence[int]]
LocksFn = Callable[[Path], Sequence[Path]]


@contextlib.contextmanager
def tree_lock(plan: Plan, *, timeout: float = LOCK_TIMEOUT_SECONDS) -> Iterator[None]:
    """One advisory lock per tree, beside (not inside) its tree root."""

    locks = plan.cache_slot_root / TREES / LOCKS
    locks.mkdir(parents=True, exist_ok=True)
    descriptor = os.open(locks / f"{plan.key}.lock", os.O_CREAT | os.O_RDWR, 0o600)
    deadline = time.monotonic() + timeout
    try:
        while True:
            try:
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                if time.monotonic() > deadline:
                    raise RouteError("lock-timeout", f"the lock for {plan.key} stayed held") from None
                time.sleep(0.05)
        yield
    finally:
        os.close(descriptor)


# ------------------------------------------------------------- the marker ----


def _not_strict_json(constant: str) -> object:
    raise ValueError(f"the constant {constant} is not JSON")


def _finite_float(text: str) -> float:
    """A JSON number Python reads as infinity (``1e999``) is one a strict parser refuses."""

    value = float(text)
    if value in (float("inf"), float("-inf")):
        raise ValueError(f"JSON number out of range: {text}")
    return value


def _strict_json(text: str) -> object:
    """``json.loads`` that refuses what Python alone reads and a strict parser (the other edition's)
    does not: ``NaN``, ``Infinity`` and ``-Infinity``, a number that overflows to infinity, and a lone
    surrogate escape in a string. A marker must mean the same to both editions."""

    loaded: object = json.loads(text, parse_constant=_not_strict_json, parse_float=_finite_float)
    try:
        json.dumps(loaded, ensure_ascii=False).encode("utf-8")
    except UnicodeEncodeError as error:
        raise ValueError(f"JSON string holds a lone surrogate: {error}") from error
    return loaded


def _read_marker(tree_root: Path) -> dict[str, object]:
    """The marker as the cheap, lenient fast paths read it: ``{}`` for none or a broken one (bytes
    that are not UTF-8 included). Anything that claims, extends or deletes a root reads it with
    :func:`_load_marker` instead."""

    try:
        loaded: object = _strict_json((tree_root / MARKER).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    return dict(loaded) if isinstance(loaded, dict) else {}


def _marker_routes(marker: dict[str, object]) -> list[str]:
    routes = marker.get("routes")
    return [item for item in routes if isinstance(item, str)] if isinstance(routes, list) else []


def _load_marker(tree_root: Path) -> dict[str, object] | None:
    """The owner marker of ``tree_root``: ``None`` when there is none, the record when it is
    well formed (a JSON object with a ``checkout`` string and a ``routes`` list of strings), and a
    ``bad-marker`` refusal otherwise. A marker that cannot be trusted is never claimed over,
    extended or half obeyed: whoever asks stops there and nothing is changed."""

    path = tree_root / MARKER
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return None
    except UnicodeDecodeError as exc:
        raise RouteError("bad-marker", f"{path} is not valid UTF-8 ({exc}); nothing was changed") from exc
    except OSError as exc:
        raise RouteError("bad-marker", f"{path} cannot be read ({exc}); nothing was changed") from exc
    try:
        loaded: object = _strict_json(text)
    except ValueError as exc:
        raise RouteError("bad-marker", f"{path} is not valid JSON ({exc}); nothing was changed") from exc
    if not isinstance(loaded, dict):
        raise RouteError("bad-marker", f"{path} is not a JSON object; nothing was changed")
    record = dict(loaded)
    routes = record.get("routes")
    if (
        not isinstance(record.get("checkout"), str)
        or not isinstance(routes, list)
        or not all(isinstance(item, str) for item in routes)
    ):
        raise RouteError(
            "bad-marker", f"{path} lacks a checkout string or a routes list of strings; nothing was changed"
        )
    return record


def _write_marker(plan: Plan, route: str) -> None:
    """Create or extend the owner marker; the caller holds the tree lock. A marker that is present
    but broken is refused (``bad-marker``), never claimed."""

    recorded = _load_marker(plan.tree_root)
    if recorded is not None and recorded.get("checkout") != str(plan.checkout):
        raise RouteError(
            "marker-mismatch",
            f"{plan.tree_root} belongs to {recorded.get('checkout')!r}, not {str(plan.checkout)!r}",
        )
    routes = sorted({*_marker_routes(recorded or {}), route})
    if recorded is not None and _marker_routes(recorded) == routes and recorded.get("schema") == SCHEMA:
        return
    plan.tree_root.mkdir(parents=True, exist_ok=True)
    temporary = plan.tree_root / f".{MARKER}.{os.getpid()}"
    temporary.write_text(
        json.dumps({"schema": SCHEMA, "checkout": str(plan.checkout), "slot": plan.slot, "key": plan.key,
                    "routes": routes}, sort_keys=True) + "\n",
        encoding="utf-8",
    )
    os.replace(temporary, plan.tree_root / MARKER)


# ---------------------------------------------------------------- routes ----


def check_route(checkout: Path, route: str) -> None:
    """A route is a canonical checkout-relative path whose last component is
    ``target`` and which holds no other ``target`` (a route inside another route's
    store would be written through the first link)."""

    parts = route.split("/")
    if (not route or route != posixpath.normpath(route) or route.startswith("/") or ".." in parts
            or ".git" in parts or parts[-1] != ROUTE_NAME or ROUTE_NAME in parts[:-1]):
        raise RouteError("bad-route", f"{route!r} is not a canonical checkout-relative path ending in {ROUTE_NAME!r}")
    parent = Path(os.path.realpath(checkout / Path(route).parent))
    if parent != checkout and checkout not in parent.parents:
        raise RouteError("outside-root", f"{route!r} leaves the checkout through a symlink")


def _git(directory: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", "--no-optional-locks", "-C", str(directory), *args],
        capture_output=True, text=True, check=False, timeout=60,
    )


def skip_reason(checkout: Path, route: str) -> str | None:
    """Why a route has nothing to link yet, or None. A symlink inside an
    uninitialized submodule's empty directory would make it non-empty and break
    ``git submodule update``. Only a gitlink AT the route's parent counts."""

    parent_rel = Path(route).parent
    parent = checkout / parent_rel
    if not parent.is_dir():
        return "parent-absent"
    if parent_rel != Path(".") and not (parent / ".git").exists():
        listing = _git(checkout, "ls-files", "-s", "--", parent_rel.as_posix())
        for line in listing.stdout.splitlines():
            meta, _tab, name = line.partition("\t")
            if meta.startswith("160000") and name == parent_rel.as_posix():
                return "submodule-uninitialized"
    return None


def _glob_escape(text: str) -> str:
    return re.sub(r"([\\*?\[\]])", r"\\\1", text)


def _ensure_ignored(checkout: Path, route: str) -> None:
    """A symlink named ``target`` is not matched by the directory-only ignore
    patterns (``/app/target/``), so git would see it as untracked. Add an exact
    exclude when the checkout's own ignore rules do not already cover it. Linked
    worktrees share one ``info/exclude``; the line is anchored at the repository
    top, so it is right for every worktree, and the file keeps its own newlines."""

    parent = checkout / Path(route).parent
    if _git(parent, "check-ignore", "-q", "--", ROUTE_NAME).returncode == 0:
        return
    where = _git(parent, "rev-parse", "--path-format=absolute", "--git-path", "info/exclude")
    if where.returncode != 0 or not where.stdout.strip():
        return
    prefix = _git(parent, "rev-parse", "--show-prefix").stdout.strip()
    exclude = Path(where.stdout.strip())
    exclude.parent.mkdir(parents=True, exist_ok=True)
    line = f"/{_glob_escape(prefix)}{ROUTE_NAME}"
    with open(exclude, "a+", encoding="utf-8") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        handle.seek(0)
        content = handle.read()
        if line in content.splitlines():
            return
        handle.write(("\n" if content and not content.endswith("\n") else "") + f"{line}\n")


def _symlink_atomic(link: Path, store: Path) -> None:
    temporary = link.with_name(f".{link.name}.route-{os.getpid()}")
    with contextlib.suppress(FileNotFoundError):
        temporary.unlink()
    os.symlink(store, temporary)
    os.replace(temporary, link)


def _same_target(link: Path, store: Path) -> bool:
    raw = os.readlink(link)
    absolute = raw if os.path.isabs(raw) else os.path.join(link.parent, raw)
    return os.path.normpath(absolute) == os.path.normpath(store)


def _is_cargo_tag(path: Path) -> bool:
    try:
        head = (path / "CACHEDIR.TAG").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return False
    lowered = head.lower()
    # Cargo's own tag, and the tags this repository's launchers and wrappers write on Cargo's behalf;
    # another tool's cache (a type checker's, a test runner's) carries the same signature and is not Cargo output.
    return head.startswith(CARGO_TAG_SIGNATURE) and ("cargo" in lowered or "agent-utils" in lowered)


def _tag_only(path: Path) -> bool:
    """A directory holding nothing but Cargo's cache-directory tag and, possibly, the temporary
    file a tagging wrapper writes before it renames that file into place
    (``.CACHEDIR.TAG.<random>``): what a wrapper that tags a missing parent before it runs Cargo
    leaves after a clean, or is in the middle of leaving right now."""

    try:
        names = os.listdir(path)
        temporaries = [name for name in names if name.startswith(TAG_TEMP_PREFIX)]
        others = [name for name in names if name not in temporaries]
        if not names or others not in ([], ["CACHEDIR.TAG"]):
            return False
        if others and not _is_cargo_tag(path):
            return False
        for name in temporaries:
            try:
                info = os.lstat(path / name)
            except FileNotFoundError:
                continue  # the wrapper renamed it into place after the listing: it is not a stranger's file
            if not stat.S_ISREG(info.st_mode) or info.st_size > 1024:
                return False
        return True
    except OSError:
        return False


#: What a Cargo cache-directory tag says, written for a wrapper's temporary file that was copied while it
#: was still empty (the wrapper creates the file and writes it a moment later through a descriptor that
#: no longer reaches the copy).
_TAG_BODY = (
    CARGO_TAG_SIGNATURE + "\n# This file is a cache directory tag created by cargo.\n"
    "# For information about cache directory tags see https://bford.info/cachedir/\n"
)


def _copy_into(source: Path, target: Path) -> None:
    """Copy one small file of a tag-only directory into the store, leaving the original where it is. A
    wrapper's temporary file that is not yet a tag (it was copied before the wrapper wrote it) becomes a
    whole one, so the rename the wrapper makes through the link afterwards puts a valid tag in place."""

    try:
        data = source.read_bytes()
    except FileNotFoundError:
        return  # renamed away meanwhile: what it became is found by the next look
    if source.name.startswith(TAG_TEMP_PREFIX) and not data.startswith(CARGO_TAG_SIGNATURE.encode()):
        data = _TAG_BODY.encode()
    target.write_bytes(data)


def _carry(source: Path, target: Path) -> None:
    """Move one small file into the store: copy, then unlink (the store is on another filesystem, so a
    rename cannot do it)."""

    _copy_into(source, target)
    with contextlib.suppress(FileNotFoundError):
        source.unlink()


def _exchange(first: Path, second: Path) -> bool:
    """Atomically swap two paths of one filesystem (``renameat2`` with ``RENAME_EXCHANGE``). False when
    this kernel, libc or filesystem cannot, so the caller uses the plain sequence; any other error is
    an ``OSError``."""

    try:
        function = ctypes.CDLL(None, use_errno=True).renameat2
    except (OSError, AttributeError):
        return False
    function.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    function.restype = ctypes.c_int
    if function(-100, os.fsencode(first), -100, os.fsencode(second), 2) == 0:  # AT_FDCWD, RENAME_EXCHANGE
        return True
    code = ctypes.get_errno()
    if code in (errno.ENOSYS, errno.EINVAL, errno.EOPNOTSUPP, errno.EPERM):
        return False
    raise OSError(code, os.strerror(code), str(first))


def _drain(old: Path, store: Path) -> None:
    """Empty the directory a swap set aside into the store (what landed in it after it was copied: a tag
    the wrapper renamed into place just before the swap), then remove it. A name the store already has
    keeps the store's copy."""

    for name in os.listdir(old):
        if not os.path.lexists(store / name):
            _copy_into(old / name, store / name)
        with contextlib.suppress(FileNotFoundError):
            (old / name).unlink()
    os.rmdir(old)


def _swap_in_link(link: Path, store: Path) -> bool:
    """Replace an empty or tag-only real directory with the link into ``store``, deterministically.

    A tagging wrapper may be using the directory at this very moment (it makes it, writes
    ``.CACHEDIR.TAG.<temp>`` and renames it). No clock decides what to do about that. Every entry is
    copied into the store first, so a wrapper that opens or renames through the path once it is the
    link finds its file in the store and its rename succeeds; then the link, made beside the
    directory, is exchanged with it in one atomic step (``renameat2``), so there is no instant at which
    the path is missing or the wrapper's own temporary file is gone; what landed in the old directory
    after the copy is carried over and the old directory removed. Where the exchange is unavailable the
    entries are moved, the empty directory removed and the link created, starting over from a fresh
    look when the wrapper put something back in between (:data:`SWAP_ATTEMPTS` times). Returns True once
    ``link`` is the link, False when the path stopped being an empty or tag-only directory (the caller
    looks at it again), and raises ``RouteError`` (``lock-timeout``) when the wrapper never let go."""

    store.mkdir(parents=True, exist_ok=True)
    stage = link.with_name(f".{link.name}.swap-{os.getpid()}")
    for _attempt in range(SWAP_ATTEMPTS):
        try:
            info: os.stat_result | None = os.lstat(link)
        except FileNotFoundError:
            info = None
        if info is not None:
            if stat.S_ISLNK(info.st_mode):
                return _same_target(link, store)
            if not stat.S_ISDIR(info.st_mode):
                return False
            names = os.listdir(link)
            if names and not _tag_only(link):
                return False
            for name in names:
                _copy_into(link / name, store / name)
            if os.path.lexists(stage):
                if os.path.islink(stage) or not os.path.isdir(stage):
                    os.unlink(stage)
                else:
                    _drain(stage, store)
            os.symlink(store, stage)
            if _exchange(stage, link):
                _drain(stage, store)  # the old directory is at `stage` now
                return True
            os.unlink(stage)
            for name in names:
                with contextlib.suppress(FileNotFoundError):
                    (link / name).unlink()
            try:
                os.rmdir(link)
            except FileNotFoundError:
                pass
            except OSError as exc:
                if exc.errno in (errno.ENOTEMPTY, errno.EEXIST):
                    continue  # something was put back after the listing: carry it too
                raise
        try:
            os.symlink(store, link)
            return True
        except FileExistsError:
            continue  # the wrapper made the directory again before the link went in
    raise RouteError("lock-timeout", f"{link} kept being recreated by another process; run ensure again")


def _orphans(link: Path) -> list[Path]:
    """Migration leftovers beside ``link``: the old directory renamed aside."""

    prefix = f".{link.name}.migrated-"
    try:
        return sorted(link.parent / name for name in os.listdir(link.parent) if name.startswith(prefix))
    except OSError:
        return []


def _migrate(
    plan: Plan, link: Path, store: Path, *, floor_bytes: int | None, holders: HoldersFn, locks: LocksFn
) -> None:
    """Copy a real target into ``store`` and switch the link, recoverably: a crash
    after the copy leaves a twin that the next call recognizes (equal signature) and
    resumes from; a crash after the old directory is renamed aside leaves a named
    orphan that ``ensure`` removes once the link is in place."""

    if floor_bytes is None:
        raise RouteError("no-floor", f"migrating {link} needs a named free-space floor (--floor-bytes)")
    busy = list(holders(link))
    held = list(locks(link))
    if busy or held:
        raise RouteError(
            "held",
            f"{link} is in use (pids {busy[:5]}, cargo locks {[str(p) for p in held[:3]]}); "
            "finish the build and retry",
        )
    store.parent.mkdir(parents=True, exist_ok=True)
    # The fingerprint is taken on both sides of the content signature: a write that lands while the
    # source is being read must not become the baseline the later check compares against.
    unchanged = fingerprint(link)
    wanted = signature(link)
    if fingerprint(link) != unchanged:
        raise RouteError(
            "migrate-failed",
            f"{link} was written while its contents were read; the source is untouched, finish the build and retry",
        )
    made = False
    if store.exists() and any(store.iterdir()):
        twin_before = fingerprint(store)
        twin = signature(store)
        if fingerprint(store) != twin_before:
            raise RouteError("migrate-failed", f"{store} changed while it was read; the source is untouched")
        if twin != wanted:
            raise RouteError("store-not-empty", f"{store} already holds different files; move or remove them first")
    else:
        size, _complete = tree_bytes(link)
        free = shutil.disk_usage(store.parent).free
        if free - size < floor_bytes:
            raise RouteError(
                "below-floor",
                f"migrating {size} bytes of {link} would leave {free - size} bytes free, under the "
                f"named floor of {floor_bytes}",
            )
        partial = store.with_name(store.name + ".migrating")
        if os.path.lexists(partial):
            failure = force_rmtree(partial)
            if failure is not None:
                raise RouteError("migrate-failed", f"a stale partial copy {partial} cannot be removed ({failure})")
        try:
            shutil.copytree(link, partial, symlinks=True)
            if signature(partial) != wanted:
                raise OSError("the copy does not match its source")
            if store.exists():
                store.rmdir()
            os.replace(partial, store)
            made = True
        except OSError as exc:
            force_rmtree(partial)
            raise RouteError("migrate-failed", f"copying {link} failed ({exc}); the source is untouched") from exc
    busy_now = list(holders(link)) + [str(item) for item in locks(link)]
    if busy_now or fingerprint(link) != unchanged:
        if made:
            force_rmtree(store)  # the copy this call made is stale; the source is the only truth
        raise RouteError(
            "migrate-failed",
            f"{link} was in use or written while it was copied ({busy_now[:3] or 'files changed'}); the "
            "source is untouched, finish the build and retry",
        )
    aside = link.with_name(f".{link.name}.migrated-{os.getpid()}")
    try:
        os.rename(link, aside)
    except OSError as exc:
        raise RouteError("migrate-failed", f"setting {link} aside failed ({exc}); the source is untouched") from exc
    try:
        _symlink_atomic(link, store)
    except OSError as exc:
        os.rename(aside, link)
        raise RouteError("migrate-failed", f"linking {link} failed ({exc}); the source is restored") from exc
    failure = force_rmtree(aside)
    if failure is not None:
        raise RouteError(
            "migrate-incomplete",
            f"the link is in place and the copy is verified, but the old directory {aside} could not be "
            f"removed ({failure}); remove it by hand or run ensure again",
        )


def _store_proved(plan: Plan, route: str, store: Path) -> bool:
    """Whether ``route``'s store exists as a directory and a well-formed marker, read before this call
    changed anything, names this checkout and lists the route: what a migration leftover must be set
    against before anyone deletes it, since the leftover can be the only copy."""

    try:
        if not stat.S_ISDIR(os.lstat(store).st_mode):
            return False
        recorded = _load_marker(plan.tree_root)
    except (OSError, RouteError):
        return False
    return (
        recorded is not None and recorded.get("checkout") == str(plan.checkout)
        and route in _marker_routes(recorded)
    )


def _orphan_block(plan: Plan, route: str, link: Path, store: Path) -> RouteResult | None:
    """A refusal when migration leftovers sit beside ``link`` and the store is not proved. It runs
    before anything is created, so a refused call leaves every byte, the leftover and the missing
    store alike, exactly as it found them (a store created now would make the next call "prove" it)."""

    orphans = _orphans(link)
    if not orphans or _store_proved(plan, route, store):
        return None
    return RouteResult(
        route, "refused",
        f"{orphans[0]} (of {len(orphans)} migration leftover(s)) may hold the only copy of this route's build "
        f"output: its store {store} or the marker naming this checkout is missing. Nothing was deleted or "
        f"changed. To keep it, remove the link, rename {orphans[0].name} back to {link.name}, and migrate it "
        f"again (--migrate --floor-bytes N); otherwise delete {orphans[0]} by hand and run ensure again",
        "orphan",
    )


def _sweep_orphans(route: str, link: Path) -> RouteResult | None:
    """Remove migration leftovers beside a correctly linked, proved route; a refusal when one resists.
    Only called after :func:`_orphan_block` found the store proved (or no leftover)."""

    for orphan in _orphans(link):
        failure = force_rmtree(orphan)
        if failure is not None:
            return RouteResult(
                route, "refused", f"migration leftover {orphan} cannot be removed ({failure})", "orphan"
            )
    return None


def _ensure_one(
    plan: Plan, route: str, *, relink: bool, migrate: bool, floor_bytes: int | None,
    holders: HoldersFn, locks: LocksFn,
) -> RouteResult:
    reason = skip_reason(plan.checkout, route)
    if reason is not None:
        return RouteResult(route, "skipped", reason)
    link = plan.checkout / route
    store = plan.store(route)
    for _attempt in range(3):
        # Before any branch that creates a store, writes a marker, relinks, replaces a directory or
        # migrates: those are exactly the steps that would make the store look proved, and a leftover
        # migration directory may be the only copy of the build output.
        blocked = _orphan_block(plan, route, link, store)
        if blocked is not None:
            return blocked
        try:
            info = os.lstat(link)
        except FileNotFoundError:
            _write_marker(plan, route)
            store.mkdir(parents=True, exist_ok=True)
            try:
                os.symlink(store, link)
            except FileExistsError:
                continue
            _ensure_ignored(plan.checkout, route)
            return _sweep_orphans(route, link) or RouteResult(route, "created")
        if stat.S_ISLNK(info.st_mode):
            if _same_target(link, store):
                _write_marker(plan, route)
                _ensure_ignored(plan.checkout, route)
                swept = _sweep_orphans(route, link)
                if swept is not None:
                    return swept
                if store.is_dir():
                    return RouteResult(route, "ok")
                store.mkdir(parents=True, exist_ok=True)
                return RouteResult(route, "repaired", "the link's store was missing")
            if not relink:
                return RouteResult(
                    route, "refused",
                    f"{link} points at {os.readlink(link)}, not at {store}; pass --relink to replace it",
                    "foreign-link",
                )
            _write_marker(plan, route)
            store.mkdir(parents=True, exist_ok=True)
            _symlink_atomic(link, store)
            _ensure_ignored(plan.checkout, route)
            return RouteResult(route, "relinked")
        if stat.S_ISDIR(info.st_mode):
            if not os.listdir(link) or _tag_only(link):
                if busy := list(holders(link)):
                    return RouteResult(route, "refused", f"{link} is in use (pids {busy[:5]})", "held")
                _write_marker(plan, route)
                if not _swap_in_link(link, store):
                    continue  # it stopped being an empty or tag-only directory: look at it again
                _ensure_ignored(plan.checkout, route)
                return RouteResult(route, "replaced-empty")
            if not migrate:
                size, complete = tree_bytes(link, deadline=time.monotonic() + 20)
                return RouteResult(
                    route, "refused",
                    f"{link} is a real directory holding {'' if complete else 'at least '}{size} bytes "
                    "of build output on the worktree filesystem; migrate it (--migrate --floor-bytes N) "
                    "or delete it, then ensure again",
                    "real-directory",
                )
            _write_marker(plan, route)
            _migrate(plan, link, store, floor_bytes=floor_bytes, holders=holders, locks=locks)
            _ensure_ignored(plan.checkout, route)
            return RouteResult(route, "migrated")
        return RouteResult(route, "refused", f"{link} is neither a directory nor a link", "not-a-directory")
    return RouteResult(route, "refused", f"{link} kept changing under the lock", "lock-timeout")


def ensure(
    plan: Plan,
    routes: Sequence[str] = DEFAULT_ROUTES,
    *,
    relink: bool = False,
    migrate: bool = False,
    floor_bytes: int | None = None,
    allow_same_filesystem: bool = False,
    holders: HoldersFn = default_holders,
    locks: LocksFn = default_held_locks,
    mount_of: Callable[[Path], Path] = mount_point,
    dev_of: Callable[[Path], int] = device_of,
    home: Path | None = None,
) -> list[RouteResult]:
    """Make each route a link into the tree root, repairing what it finds. Raises
    :class:`RouteError` for a bad route or a cache base on the wrong filesystem;
    every other refusal, an unexpected I/O error included, comes back as a
    ``refused`` result so one bad route does not hide the rest and a caller never
    has to guess at a crash."""

    for route in routes:
        check_route(plan.checkout, route)
    check_filesystem(plan, allow_same_filesystem=allow_same_filesystem, home=home, mount_of=mount_of, dev_of=dev_of)
    with tree_lock(plan):
        results: list[RouteResult] = []
        for route in routes:
            try:
                results.append(
                    _ensure_one(plan, route, relink=relink, migrate=migrate, floor_bytes=floor_bytes,
                                holders=holders, locks=locks)
                )
            except RouteError as exc:
                results.append(RouteResult(route, "refused", exc.message, exc.code))
            except OSError as exc:
                results.append(RouteResult(route, "refused", f"{type(exc).__name__}: {exc}", "io-error"))
        return results


def is_routed(checkout: Path, route: str) -> bool:
    """The cheap check the guard runs before anything slower: the route is a link
    to a directory whose tree marker names this checkout. No configuration read and
    no re-derivation, so a stale root with a copied marker passes it."""

    link = checkout / route
    try:
        if not stat.S_ISLNK(os.lstat(link).st_mode):
            return False
        store = Path(os.path.normpath(os.path.join(link.parent, os.readlink(link))))
        tree_root = store.parents[len(Path(route).parts)]
        return store.is_dir() and _read_marker(tree_root).get("checkout") == str(Path(os.path.realpath(checkout)))
    except (OSError, IndexError):
        return False


# ----------------------------------------------------------------- check ----


def _walk(checkout: Path, *, max_depth: int = MAX_WALK_DEPTH) -> Iterator[tuple[Path, list[str], list[str]]]:
    base_depth = len(checkout.parts)
    for current, dirs, files in os.walk(checkout, followlinks=False):
        here = Path(current)
        dirs[:] = [name for name in dirs if name not in (".git", "node_modules") and not os.path.islink(here / name)]
        too_deep = len(here.parts) - base_depth >= max_depth
        # The caller judges ``here`` with its children visible (a ``target`` at the last level
        # is judged by its profile directories); only then are they not entered.
        yield here, dirs, files
        if too_deep:
            dirs[:] = []


def find_real_targets(checkout: Path, *, max_depth: int = MAX_WALK_DEPTH) -> list[Path]:
    """Every real (not symlink) Cargo output directory below ``checkout`` to
    ``max_depth``: a directory carrying Cargo's cache-directory tag wherever it sits
    (Cargo tags the directory it was given, so validation-only output sits below an
    untagged ``app/target``), or a ``target`` holding ``.rustc_info.json`` or a
    profile directory. Links are not followed; ``.git`` and ``node_modules`` are
    skipped; other tools' tagged caches (a type checker's) are not Cargo's."""

    found: list[Path] = []
    for here, dirs, files in _walk(checkout, max_depth=max_depth):
        if ("CACHEDIR.TAG" in files and _is_cargo_tag(here)) or (
            here.name == ROUTE_NAME
            and (".rustc_info.json" in files or any(profile in dirs for profile in ("debug", "release")))
        ):
            found.append(here)
            dirs[:] = []
    return sorted(found)


def find_orphans(checkout: Path, *, max_depth: int = MAX_WALK_DEPTH) -> list[Path]:
    """Migration leftovers below ``checkout`` (``.target.migrated-<pid>``)."""

    prefix = f".{ROUTE_NAME}.migrated-"
    found: list[Path] = []
    for here, dirs, _files in _walk(checkout, max_depth=max_depth):
        for name in list(dirs):
            if name.startswith(prefix):
                found.append(here / name)
                dirs.remove(name)
    return sorted(found)


# ---------------------------------------------------------------- remove ----


def _prove_root(plan: Plan) -> list[str]:
    """Identity proofs for the tree root; returns the marker's validated routes."""

    root = plan.tree_root
    trees = Path(os.path.realpath(plan.cache_slot_root / TREES))
    real = Path(os.path.realpath(root))
    if real.parent != trees or root.parent.name != TREES:
        raise RouteError("outside-root", f"{root} does not resolve to a tree root below {trees}")
    marker = _load_marker(root)  # a corrupt or malformed marker is refused here, before anything is deleted
    if marker is None:
        raise RouteError("marker-mismatch", f"{root} carries no marker, so it is not provably this checkout's")
    if marker.get("checkout") != str(plan.checkout):
        raise RouteError("marker-mismatch", f"{root} belongs to {marker.get('checkout')!r}, not {str(plan.checkout)!r}")
    routes = _marker_routes(marker)
    for route in routes:
        check_route(plan.checkout, route)
    return routes


def remove_tree(
    plan: Plan, *, holders: HoldersFn = default_holders, locks: LocksFn = default_held_locks
) -> list[str]:
    """Delete this checkout's tree root and the checkout's links into it, and
    nothing else. Identity, marker, holders and Cargo locks are proved, and proved
    again under the tree lock just before the deletion. A build that starts after
    that last scan can still lose its target: the guard's fast path takes no lock."""

    if not os.path.lexists(plan.tree_root):
        return []
    _prove_root(plan)
    removed: list[str] = []
    with tree_lock(plan):
        routes = _prove_root(plan)
        busy = list(holders(plan.tree_root))
        held = list(locks(plan.tree_root))
        if busy or held:
            raise RouteError("held", f"{plan.tree_root} is in use (pids {busy[:5]}, {len(held)} cargo locks)")
        for route in routes:
            link = plan.checkout / route
            if os.path.islink(link) and _same_target(link, plan.store(route)):
                link.unlink()
                removed.append(str(link))
        failure = force_rmtree(plan.tree_root)
        if failure is not None:
            raise RouteError("remove-incomplete", f"{plan.tree_root} could not be removed ({failure})")
        removed.append(str(plan.tree_root))
    return removed


def retire_links(
    checkout: Path, *, cache_slot_root: Path, refused: list[str] | None = None
) -> list[str]:
    """Unlink every route below ``checkout`` (nested worktrees included) that points into this
    slot's tree roots and is provably this checkout's, and nothing else; the stores stay for the
    slot's own removal to delete. A link whose root has a broken marker is not provable: it is left
    alone and named in ``refused`` (when given) as ``bad-marker``. This is a tool, not something a
    removal must wait on: it works whatever ``WRKSLOTS_TARGET_ROUTE`` says, because the rollback
    switch must never disable the cleanup a rollback needs."""

    trees = Path(os.path.realpath(cache_slot_root / TREES))
    top = Path(os.path.realpath(checkout))
    removed: list[str] = []
    for here, _dirs, _files in _walk(top):
        link = here / ROUTE_NAME
        if not os.path.islink(link):
            continue
        real = Path(os.path.realpath(link))
        if trees not in real.parents or len(real.relative_to(trees).parts) < 3:
            continue
        root = trees / real.relative_to(trees).parts[0]
        try:
            recorded = _load_marker(root)
        except RouteError as exc:
            if refused is not None:
                refused.append(f"{link}: {exc}")
            continue
        owner = Path(str((recorded or {}).get("checkout", "")))
        if owner == top or top in owner.parents:
            link.unlink()
            removed.append(str(link))
    return removed


# ------------------------------------------------------------------ guard ----


def _toplevel(directory: Path) -> Path | None:
    """The outermost Git working tree containing ``directory``: a submodule's
    superproject is the checkout the slot owns."""

    top = _git(directory, "rev-parse", "--show-toplevel")
    if top.returncode != 0 or not top.stdout.strip():
        return None
    current = Path(top.stdout.strip())
    for _depth in range(4):
        outer = _git(current, "rev-parse", "--show-superproject-working-tree")
        if outer.returncode != 0 or not outer.stdout.strip():
            break
        current = Path(outer.stdout.strip())
    return current


@dataclass(frozen=True)
class CargoArgv:
    """What the guard needs from a Cargo command line."""

    command: str
    toolchain: str | None
    chdir: str | None
    manifest: str | None
    target_dir: str | None
    config_target_dir: str | None
    path: str | None = None


def _config_target(value: str) -> str | None:
    compact = value.replace(" ", "")
    return value.split("=", 1)[1].strip().strip("\"'") if compact.startswith("build.target-dir=") else None


def parse_cargo_argv(args: Sequence[str]) -> CargoArgv:
    """Cargo's argument shape: ``[+toolchain] [global options] subcommand [options] [-- rest]``.
    A global option that takes a separate value (``--color always``) does not hide the
    subcommand, and nothing after ``--`` is Cargo's (it belongs to the program run)."""

    toolchain: str | None = None
    chdir: str | None = None
    config_target: str | None = None
    command = ""
    rest_start = len(args)
    index = 0
    while index < len(args):
        item = args[index]
        if item == "--":
            break
        if item.startswith("+") and index == 0:
            toolchain = item
            index += 1
            continue
        value: str | None = None
        step = 1
        if item in VALUE_GLOBALS:
            value = args[index + 1] if index + 1 < len(args) else ""
            step = 2
        elif any(item.startswith(f"{name}=") for name in VALUE_GLOBALS if name.startswith("--")):
            value = item.split("=", 1)[1]
        if value is not None:
            name = item.split("=", 1)[0]
            if name == "-C":
                chdir = value
            elif name == "--config":
                config_target = _config_target(value) or config_target
            index += step
            continue
        if item.startswith("-"):
            index += 1
            continue
        command = item
        rest_start = index + 1
        break
    manifest: str | None = None
    target_dir: str | None = None
    path: str | None = None
    scan = list(args[rest_start:])
    for position, item in enumerate(scan):
        if item == "--":
            break
        following = scan[position + 1] if position + 1 < len(scan) else None
        if item == "--manifest-path" and following is not None:
            manifest = following
        elif item.startswith("--manifest-path="):
            manifest = item.split("=", 1)[1]
        elif item == "--target-dir" and following is not None:
            target_dir = following
        elif item.startswith("--target-dir="):
            target_dir = item.split("=", 1)[1]
        elif item == "--config" and following is not None:
            config_target = _config_target(following) or config_target
        elif item.startswith("--config="):
            config_target = _config_target(item.split("=", 1)[1]) or config_target
        elif item == "--path" and following is not None:
            path = following
        elif item.startswith("--path="):
            path = item.split("=", 1)[1]
    return CargoArgv(command, toolchain, chdir, manifest, target_dir, config_target, path)


def _within(path: str, root: Path | str) -> bool:
    return path == str(root) or path.startswith(str(root) + os.sep)


def _spelled_in(checkout: Path, path: str) -> str:
    """``path`` as an absolute lexical path with the checkout's own spelling: when it reaches the
    checkout through a symlinked alias (``/alias/app/target`` for ``/real/app/target``) the alias
    prefix is replaced by the checkout's real path. Nothing below the checkout is resolved, so the
    route link itself, which leads out of the checkout, keeps the name it is policed by."""

    absolute = Path(os.path.abspath(path))
    for ancestor in (absolute, *absolute.parents):
        try:
            if os.path.realpath(ancestor) == str(checkout):
                return str(checkout / absolute.relative_to(ancestor))
        except OSError:
            continue
    return str(absolute)


def guard(
    cargo_args: Sequence[str], *, cwd: Path, real_cargo: str, environ: dict[str, str],
    plan_for: Callable[[Path], Plan] = plan_from_config,
    allow_same_filesystem: bool = False,
) -> tuple[int, str]:
    """The cargo shim's decision: ``(0, "")`` to run Cargo, ``(3, message)`` to
    refuse. Anything it cannot place (no workspace, no slot, the feature off, a
    target directory outside the checkout) is left to Cargo; a target directory
    inside the checkout anywhere but under the workspace's own route is refused,
    and a route found missing, dangling or tag-only is repaired first. ``install``
    is guarded only with ``--path`` (it builds in place; a registry install builds in a
    temporary directory). What it cannot see is listed in the module docstring (aliases,
    ``--config <file>``, the ``CARGO`` executable)."""

    if environ.get(SWITCH) == "off":
        return 0, ""
    parsed = parse_cargo_argv(cargo_args)
    if parsed.command in NON_BUILDING:
        return 0, ""
    if parsed.command == "install" and parsed.path is None:
        return 0, ""  # a registry or git install builds in a temporary directory; only --path builds in place
    here = Path(os.path.realpath(cwd))
    if parsed.chdir:
        here = Path(os.path.realpath(here / parsed.chdir))
    start = Path(os.path.realpath(here / parsed.manifest)).parent if parsed.manifest else here
    if parsed.command == "install" and parsed.path is not None:
        start = Path(os.path.realpath(here / parsed.path))
    metadata_args = [real_cargo, *([parsed.toolchain] if parsed.toolchain else []),
                     "metadata", "--no-deps", "--offline", "--format-version", "1"]
    try:
        described = subprocess.run(
            metadata_args, cwd=start if start.is_dir() else here, capture_output=True, text=True,
            check=False, timeout=120, env={**os.environ, **environ},
        )
        loaded: object = json.loads(described.stdout) if described.returncode == 0 else None
    except (OSError, ValueError, subprocess.SubprocessError):
        return 0, ""
    if not isinstance(loaded, dict):
        return 0, ""
    workspace_root, default_target = loaded.get("workspace_root"), loaded.get("target_directory")
    if not isinstance(workspace_root, str) or not isinstance(default_target, str):
        return 0, ""
    workspace = Path(os.path.realpath(workspace_root))
    checkout = _toplevel(workspace)
    if checkout is None:
        return 0, ""
    checkout = Path(os.path.realpath(checkout))
    chosen = parsed.target_dir or parsed.config_target_dir
    effective = default_target if chosen is None else os.path.abspath(os.path.join(here, chosen))
    lexical = _spelled_in(checkout, effective)
    if not (_within(lexical, checkout) or _within(os.path.realpath(effective), checkout)):
        return 0, ""
    route = (workspace.relative_to(checkout) / ROUTE_NAME).as_posix()
    link = checkout / route
    if not _within(lexical, link):
        return 3, (
            f"target-route: refusing to build: misplaced-target: the target directory {effective} is inside "
            f"the checkout but not under {link}, the routed target of this workspace, so its output would "
            "stay on the worktree filesystem; drop the override or point it below the route"
        )
    if is_routed(checkout, route):
        return 0, ""
    try:
        results = ensure(plan_for(checkout), [route], allow_same_filesystem=allow_same_filesystem)
    except RouteError as exc:
        if exc.code in ("no-slot", "feature-off"):
            return 0, ""
        return 3, f"target-route: refusing to build: {exc}"
    refused = [item for item in results if item.state == "refused"]
    if refused:
        return 3, "target-route: refusing to build: " + "; ".join(f"{item.code}: {item.detail}" for item in refused)
    return 0, ""


# -------------------------------------------------------------------- cli ----


def _render(results: Sequence[RouteResult]) -> str:
    return "\n".join(
        f"{item.state:14} {item.route}" + (f"  ({item.detail})" if item.detail else "") for item in results
    )


def _resolve_plan(args: argparse.Namespace) -> Plan:
    checkout = Path(args.checkout)
    if args.base is not None:
        return derive_plan(
            checkout, base=Path(args.base), project_slug=args.project_slug, slots=Path(args.slots)
        )
    return plan_from_config(checkout, Path(args.project_root) if args.project_root else None)


def _routes(args: argparse.Namespace) -> list[str]:
    routes = list(args.route or [])
    for workspace in args.workspace or []:
        routes.append(posixpath.normpath(f"{workspace}/{ROUTE_NAME}"))
    return routes or list(DEFAULT_ROUTES)


def build_parser() -> argparse.ArgumentParser:
    """The command line: ensure, check, remove, retire, show and the cargo shim's guard."""

    parser = argparse.ArgumentParser(
        prog="python3 -m wrkslots.targetroute",
        description="Route a checkout's Cargo output to the central build cache (#3472).",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    def common(item: argparse.ArgumentParser) -> None:
        item.add_argument("--checkout", default=".", help="the checkout (default: the current directory)")
        item.add_argument("--project-root", help="the project root holding .wrkslots.yml (default: found above the checkout)")
        item.add_argument("--base", help="explicit cache base (with --project-slug and --slots; skips the configuration)")
        item.add_argument("--project-slug", default="project")
        item.add_argument("--slots", default=".", help="the slots directory (with --base)")
        item.add_argument("--json", action="store_true")

    ensure_parser = sub.add_parser("ensure", help="link each route into the tree root, repairing what it finds")
    common(ensure_parser)
    ensure_parser.add_argument("--route", action="append", help="a canonical checkout-relative path ending in target (repeatable)")
    ensure_parser.add_argument("--workspace", action="append", help="a Cargo workspace directory whose target to route")
    ensure_parser.add_argument("--relink", action="store_true", help="replace a link that points elsewhere")
    ensure_parser.add_argument("--migrate", action="store_true", help="move an existing real target into the tree root")
    ensure_parser.add_argument("--floor-bytes", type=int, help="free bytes a migration must leave (required with --migrate)")
    ensure_parser.add_argument("--allow-same-filesystem", action="store_true", help="a disposable fixture only")
    ensure_parser.add_argument("--best-effort", action="store_true", help="never fail (for a git hook)")
    check_parser = sub.add_parser("check", help="name every real Cargo output directory and migration leftover below the checkout")
    common(check_parser)
    remove_parser = sub.add_parser("remove", help="delete this checkout's tree root and its links, nothing else")
    common(remove_parser)
    retire_parser = sub.add_parser("retire", help="unlink every route below the checkout, nested worktrees included (a pre-remove hook)")
    common(retire_parser)
    show_parser = sub.add_parser("show", help="print the derived tree root")
    common(show_parser)
    guard_parser = sub.add_parser("guard", help="the cargo shim's pre-flight (exit 3 refuses)")
    guard_parser.add_argument("--real-cargo", required=True)
    guard_parser.add_argument("--cwd", default=".")
    guard_parser.add_argument("--allow-same-filesystem", action="store_true", help="a disposable fixture only")
    guard_parser.add_argument("cargo_args", nargs=argparse.REMAINDER)
    return parser


def _main(argv: Sequence[str] | None = None) -> int:
    """Run one subcommand; exit 0 on success, 1 on a refusal or a violation, 3 from ``guard`` to refuse a build."""

    args = build_parser().parse_args(list(sys.argv[1:] if argv is None else argv))
    fixture = os.environ.get(FIXTURE_SWITCH) == "1"
    if args.command == "guard":
        cargo_args = list(args.cargo_args)
        if cargo_args[:1] == ["--"]:
            cargo_args = cargo_args[1:]
        code, message = guard(
            cargo_args, cwd=Path(args.cwd), real_cargo=args.real_cargo, environ=dict(os.environ),
            allow_same_filesystem=args.allow_same_filesystem or fixture,
        )
        if message:
            print(message, file=sys.stderr)
        return code
    best_effort = bool(getattr(args, "best_effort", False))
    try:
        if args.command == "check":
            checkout = Path(os.path.realpath(args.checkout))
            targets, orphans = find_real_targets(checkout), find_orphans(checkout)
            if args.json:
                print(json.dumps({"violations": [str(p) for p in targets],
                                  "migration_orphans": [str(p) for p in orphans]}, indent=2))
            else:
                for path in targets:
                    print(f"real-target {path}")
                for path in orphans:
                    print(f"migration-orphan {path}")
            return 1 if targets or orphans else 0
        if os.environ.get(SWITCH) == "off" and args.command == "ensure":
            return 0  # the rollback switch stops routing; it never stops cleanup (remove, retire)
        plan = _resolve_plan(args)
        if args.command == "show":
            print(json.dumps({"base": str(plan.base), "slot": plan.slot, "key": plan.key,
                              "tree_root": str(plan.tree_root)}, indent=2))
            return 0
        if args.command == "remove":
            for item in remove_tree(plan):
                print(f"removed {item}")
            return 0
        if args.command == "retire":
            skipped: list[str] = []
            for item in retire_links(plan.checkout, cache_slot_root=plan.cache_slot_root, refused=skipped):
                print(f"unlinked {item}")
            for item in skipped:
                print(f"refused {item}", file=sys.stderr)
            return 1 if skipped else 0
        results = ensure(
            plan, _routes(args), relink=args.relink, migrate=args.migrate, floor_bytes=args.floor_bytes,
            allow_same_filesystem=args.allow_same_filesystem or fixture,
        )
        if args.json:
            print(json.dumps([item.__dict__ for item in results], indent=2))
        else:
            print(_render(results))
        return 0 if best_effort or all(item.state != "refused" for item in results) else 1
    except RouteError as exc:
        print(f"target-route: {exc}", file=sys.stderr)
        return 0 if best_effort else 1


if __name__ == "__main__":
    raise SystemExit(_main())
