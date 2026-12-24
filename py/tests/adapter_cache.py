"""A content-keyed host cache for the Rust adapter executables the Python differentials run (#2340).

Three helpers release-build an adapter executable into a private target under
``rs/target/validation-adapters/``: ``tests.rust_binary`` (agentctl and the fake chat plugin),
``wrkslots.tests.rust_binary`` (wrkslotsd) and ``tests.wrkviz_rust_binary`` (wrkvizd). Each
gate runs in its own worktree, so those targets are usually cold, and Cargo keys a workspace
crate's artifacts by its source path, so even a host-shared target would rebuild the crate
itself, which is most of the cost. Many gates build an executable whose inputs are identical to
one already built on this host; this cache returns that one instead.

The key is a SHA-256 over everything that decides the executable:

- the cache name, the packages and binaries, and the Cargo arguments;
- ``rustc -vV`` and ``cargo -V``;
- the Git blob ids of ``rs/Cargo.lock`` and ``rs/Cargo.toml``;
- the Git tree id of every workspace crate in the packages' dependency closure (from
  ``cargo metadata``);
- the blob ids of the extra inputs: files in the repository outside those crates that the build
  reads (wrkviz embeds files from ``py/wrkviz/`` and ``common/docs/wrkviz/``). They are learned
  from Cargo's dep-info files at each publish and kept per cache name in ``index.json``;
- the values of the environment variables the build's scripts declare with
  ``rerun-if-env-changed`` (learned the same way), and of the ``CARGO_*`` and ``RUST*``
  variables that can change the output;
- the worktree's own path, only for a build whose executable holds that path (learned the same
  way, per cache name). wrkvizd does: it finds a built gh-paced through
  ``env!("CARGO_MANIFEST_DIR")``, so an executable built in another worktree would look there.
HEAD isn't in the key. No build script reads Git (#3199 head-provenance-stamping): a set
``<TOOL>_SOURCE_COMMIT`` is keyed by value above, and an unset one means the commit lives
in the stamp beside the executable, so an unrelated commit is the same executable. That
stamp is never stored in an entry either, because it would name the commit that happened
to build the bytes rather than this checkout's. A spec that names a ``stamp_package``
gets the stamp written when the executable arrives here instead, through
``scripts/build_stamped.py``: a hit has already been proven against this checkout (the
key is computed from HEAD's own Git objects and refuses uncommitted inputs, and the copy
hashes as the manifest recorded), a miss has just been built by Cargo, and either way a
snapshot taken before anything else proves HEAD and the package's inputs didn't move in
between. The dirty flag comes from the shared input table, so it can say dirty for a file
the key doesn't cover; that's the conservative answer a hand build gives too.

If any of those paths has uncommitted changes, including untracked files, there is no key: the
helper builds exactly as before and nothing is published.

An entry is ``<root>/<name>/<key>/`` holding the executables (mode 0555) and ``manifest.json``,
which is written before the directory is renamed into place, so a reader never sees a partial
entry. The manifest records where under the helper's target directory each executable was
built. A hit copies each verified executable back to that place (unless the file there already
hashes the same), hashes the copy, and returns it; the entry itself is never run, and only its
mtime, which is its age, is refreshed. An adapter may find its own files from its executable's
path (wrkslotsd looks for ``py/wrkslots/__main__.py`` above it), so a hit must leave the
executable exactly where a Cargo build in this worktree would.

Pruning deletes entries only while no gate ticket is queued, running or deferred on this host
(gate.py's admission directory is empty). While any ticket exists and the cache is at its size
cap, or the disk is short of its free-space floor, nothing new is published: the cache never
grows past its cap and never loses an entry under a running ticket.

Environment: ``AGENT_UTILS_ADAPTER_CACHE`` (``off`` disables the cache; any other non-empty
value is the cache root, default ``$XDG_CACHE_HOME/agent-utils/validation-adapters``),
``AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES`` (default 1.5 GiB),
``AGENT_UTILS_ADAPTER_CACHE_MAX_ENTRIES`` (per name, default 12),
``AGENT_UTILS_ADAPTER_CACHE_MAX_AGE_DAYS`` (default 7) and
``AGENT_UTILS_ADAPTER_CACHE_MIN_FREE_BYTES`` (default 20 GiB). A limit somebody set must
be a finite number in range: a typo doesn't silently take the default, and ``nan`` or a
negative cap doesn't read as a cache that's always over its cap, which used to delete
every entry a prune could reach. The cache still never fails a build, since the build
path catches the refusal and simply doesn't publish.

Run as a script, ``prune`` prunes now (refusing while a ticket exists, ``--dry-run``
showing the plan either way) and ``stats`` prints each entry; both answer ``--json``
with one document, refusals included. The whole command line is judged first, so a
disabled cache doesn't answer a bogus line with success, and a removal only counts
once the entry is actually gone.
"""

from __future__ import annotations

import errno
import hashlib
import importlib.util
import json
import math
import os
import re
import shutil
import stat
import subprocess
import sys
import time
import uuid
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[2]
# The stamping machinery lives with the other checkout scripts, and this
# module is imported as ``tests.adapter_cache`` with only ``py/`` promised
# on the path.
if str(REPO_ROOT / "scripts") not in sys.path:
    sys.path.append(str(REPO_ROOT / "scripts"))

import build_stamped  # noqa: E402

#: 2: entries record each executable's place in the target and a hit runs a copy there.
VERSION = 2
MANIFEST = "manifest.json"
INDEX = "index.json"

#: ``CARGO_*`` variables that never change what Cargo builds.
_OUTPUT_NEUTRAL = frozenset({
    "CARGO_BUILD_JOBS", "CARGO_TARGET_DIR", "CARGO_HOME", "CARGO_MAKEFLAGS",
    "CARGO_HTTP_TIMEOUT", "CARGO_NET_RETRY", "CARGO_NET_OFFLINE", "RUSTUP_HOME",
})
_OUTPUT_NEUTRAL_PREFIXES = ("CARGO_TERM_", "CARGO_HTTP_", "CARGO_NET_", "CARGO_REGISTRIES_")


class CacheConfigError(ValueError):
    """A cache limit somebody set can't be used as written."""


def _absolute(path: Path) -> Path:
    # Resolved when the module loads, so a relative root keeps meaning
    # the directory it meant then, whatever the caller changes into
    # later. A home that can't be expanded, or a working directory
    # that's gone, keeps the path as written: importing the cache
    # must never be what fails a build.
    try:
        return path.expanduser().absolute()
    except (OSError, RuntimeError):
        return path


def _default_root() -> Path | None:
    setting = os.environ.get("AGENT_UTILS_ADAPTER_CACHE", "")
    if setting == "off":
        return None
    if setting:
        return _absolute(Path(setting))
    base = os.environ.get("XDG_CACHE_HOME") or str(Path.home() / ".cache")
    return _absolute(Path(base) / "agent-utils" / "validation-adapters")


#: Resolved once, when the helpers import this module: a test that later points HOME at a
#: temporary directory must not get a cache of its own there.
ROOT = _default_root()


def _limit(name: str, default: float, *, allow_zero: bool = False) -> float:
    """One environment limit, judged before anything acts on it.

    An empty variable still reads as unset, since timers export blanks
    they never meant. Anything else must be finite and in range: every
    comparison against NaN is false, so a NaN cap read as a cache that
    was always over it and a prune deleted everything it could reach,
    while a typo quietly took the default somebody thought they'd
    replaced.
    """
    raw = os.environ.get(name, "")
    if not raw:
        return default
    try:
        value = float(raw)
    except ValueError:
        value = math.nan
    floor = "non-negative" if allow_zero else "positive"
    if not math.isfinite(value) or (value < 0 if allow_zero else value <= 0):
        shown = raw if len(raw) <= 40 else raw[:37] + "..."
        raise CacheConfigError(f"{name} must be a finite, {floor} number, not {shown!r}")
    return value


def _entry_limit() -> int:
    value = _limit("AGENT_UTILS_ADAPTER_CACHE_MAX_ENTRIES", 12)
    if value != int(value):
        raise CacheConfigError(
            f"AGENT_UTILS_ADAPTER_CACHE_MAX_ENTRIES must be a whole number, not {value:g}")
    return int(value)


@dataclass(frozen=True)
class _Limits:
    max_age_seconds: float
    max_entries: int
    max_bytes: float
    min_free_bytes: float


def _limits() -> _Limits:
    # All four at once, before a prune or a publish acts on any of
    # them: a bad free-space floor shouldn't be discovered after the
    # prune it was supposed to bound has already deleted entries.
    return _Limits(
        max_age_seconds=_limit("AGENT_UTILS_ADAPTER_CACHE_MAX_AGE_DAYS", 7) * 86400,
        max_entries=_entry_limit(),
        max_bytes=_limit("AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES", 1.5 * 2**30),
        min_free_bytes=_limit("AGENT_UTILS_ADAPTER_CACHE_MIN_FREE_BYTES", 20 * 2**30,
                              allow_zero=True),
    )


def _note(message: str) -> None:
    print(f"adapter-cache: {message}", file=sys.stderr, flush=True)


@dataclass(frozen=True)
class Spec:
    """One cached build: the Cargo packages it builds and the executables it must produce.

    ``stamp_package`` names this build's row in ``rs/build-stamp/inputs.tsv``
    when its executables should carry a provenance stamp for this checkout.
    It stays out of the key document, the manifest and ``VERSION`` on
    purpose: the stamp is written on arrival and names the receiving
    checkout, so it isn't part of what the cached bytes are.
    """

    name: str
    packages: tuple[str, ...]
    binaries: tuple[str, ...]
    cargo_args: tuple[str, ...]
    env: Mapping[str, str]
    stamp_package: str | None = None


@dataclass(frozen=True)
class Inputs:
    """What a key is computed from; ``None`` from :func:`inputs` means there is no key."""

    key: str
    extras: tuple[str, ...]


def _git(repo: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(repo), *args], check=True, capture_output=True, text=True, timeout=120,
    ).stdout


def cargo_metadata(repo: Path) -> dict[str, object]:
    """The workspace's resolved package graph, offline and against the committed lock."""
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--offline", "--locked",
         "--manifest-path", str(repo / "rs" / "Cargo.toml")],
        cwd=repo, check=True, capture_output=True, text=True, timeout=300,
    ).stdout
    data: object = json.loads(out)
    if not isinstance(data, dict):
        raise ValueError("cargo metadata did not print an object")
    return data


def toolchain(repo: Path) -> str:
    """``rustc -vV`` and ``cargo -V`` as the workspace sees them (directory overrides included)."""
    parts = []
    for command in (["rustc", "-vV"], ["cargo", "-V"]):
        parts.append(subprocess.run(
            command, cwd=repo / "rs", check=True, capture_output=True, text=True, timeout=120,
        ).stdout)
    return "".join(parts)


def crate_dirs(metadata: Mapping[str, object], repo: Path, packages: Sequence[str]) -> list[str]:
    """Repository-relative directories of the workspace crates ``packages`` are built from.

    Normal and build dependencies are followed through workspace (path) packages only; registry
    and Git dependencies are pinned by ``Cargo.lock``. Dev-only dependencies are not built.
    """
    raw_packages = metadata.get("packages")
    resolve = metadata.get("resolve")
    if not isinstance(raw_packages, list) or not isinstance(resolve, dict):
        raise ValueError("cargo metadata lacks packages or resolve")
    local: dict[str, tuple[str, str]] = {}
    for package in raw_packages:
        if isinstance(package, dict) and package.get("source") is None:
            manifest = Path(str(package["manifest_path"])).resolve()
            local[str(package["id"])] = (str(package["name"]), str(manifest.parent))
    deps: dict[str, list[str]] = {}
    nodes = resolve.get("nodes")
    for node in nodes if isinstance(nodes, list) else []:
        if not isinstance(node, dict):
            continue
        wanted = []
        for dep in node.get("deps") or []:
            kinds = dep.get("dep_kinds") or [{"kind": None}]
            if any(kind.get("kind") != "dev" for kind in kinds):
                wanted.append(str(dep["pkg"]))
        deps[str(node["id"])] = wanted
    by_name = {name: package_id for package_id, (name, _) in local.items()}
    missing = [name for name in packages if name not in by_name]
    if missing:
        raise ValueError(f"not workspace packages: {missing}")
    seen: set[str] = set()
    todo = [by_name[name] for name in packages]
    while todo:
        package_id = todo.pop()
        if package_id in seen or package_id not in local:
            continue
        seen.add(package_id)
        todo.extend(deps.get(package_id, []))
    root = repo.resolve()
    return sorted(str(Path(local[package_id][1]).relative_to(root)) for package_id in seen)


def _keyed_env(spec: Spec, declared: Sequence[str]) -> list[tuple[str, str | None]]:
    names = {
        name for name in spec.env
        if (name.startswith("CARGO_") or name.startswith("RUST"))
        and name not in _OUTPUT_NEUTRAL and not name.startswith(_OUTPUT_NEUTRAL_PREFIXES)
    }
    names.update(declared)
    return [(name, spec.env.get(name)) for name in sorted(names)]


#: What ``index.json`` learns per cache name: extra input paths, declared variables, and the
#: executables found holding their build worktree's path.
_INDEX_FIELDS = ("extras", "env", "worktree_bound")


def _index(root: Path, name: str) -> dict[str, list[str]]:
    result: dict[str, list[str]] = {field: [] for field in _INDEX_FIELDS}
    try:
        data: object = json.loads((root / name / INDEX).read_text())
    except (OSError, ValueError):
        return result
    if isinstance(data, dict):
        for field in result:
            value = data.get(field)
            if isinstance(value, list):
                result[field] = sorted({str(item) for item in value})
    return result


def learned_index(root: Path, name: str) -> dict[str, list[str]]:
    return _index(root, name)


def inputs(
    spec: Spec, repo: Path, root: Path, index: Mapping[str, list[str]] | None = None
) -> Inputs | None:
    """The key for ``spec`` at ``repo``'s HEAD, or ``None`` when a key input is uncommitted."""
    index = _index(root, spec.name) if index is None else {
        field: list(index.get(field, [])) for field in _INDEX_FIELDS
    }
    crates = crate_dirs(cargo_metadata(repo), repo, spec.packages)
    workspace = ["rs/Cargo.lock", "rs/Cargo.toml"]
    extras = [path for path in index["extras"] if not any(
        path == crate or path.startswith(crate + "/") for crate in crates)]
    paths = [*workspace, *crates, *extras]
    if _git(repo, "status", "--porcelain", "--untracked-files=all", "--", *paths).strip():
        return None
    listed = {}
    for line in _git(repo, "ls-tree", "HEAD", "--", *paths).splitlines():
        meta, _, path = line.partition("\t")
        listed[path] = meta.split()[-1]
    document = {
        "version": VERSION,
        "name": spec.name,
        "packages": list(spec.packages),
        "binaries": list(spec.binaries),
        "cargo_args": list(spec.cargo_args),
        "toolchain": toolchain(repo),
        "objects": [[path, listed.get(path)] for path in sorted(set(paths))],
        "env": _keyed_env(spec, index["env"]),
    }
    if index["worktree_bound"]:
        # An executable that holds its build worktree's path is reused only in that worktree.
        document["worktree"] = str(repo.resolve())
    digest = hashlib.sha256(json.dumps(document, sort_keys=True).encode()).hexdigest()
    return Inputs(key=digest, extras=tuple(extras))


def _sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def stamp_before(spec: Spec, repo: Path) -> tuple[str, bool, str] | None:
    """The snapshot an arrival is stamped against, taken before anything else.

    ``None`` means the spec asks for no stamp, or the checkout has no HEAD
    to name. The arrival paths take this first, ahead of computing a key,
    reading a bundle or running Cargo, so the window the stamp later
    proves unmoved covers every proof in between.
    """
    if spec.stamp_package is None:
        return None
    return build_stamped.package_snapshot(repo, spec.stamp_package)


def apply_stamp(
    spec: Spec,
    repo: Path,
    before: tuple[str, bool, str] | None,
    paths: Mapping[str, Path],
    expected: Mapping[str, str] | None = None,
) -> None:
    """Stamp executables that have just arrived here, or refuse out loud.

    ``expected`` carries the hashes a cache entry or a bundle recorded for
    these bytes. They're checked again at the destination, right before
    stamping, because placing a file and stamping it are two moments and
    only the second one gets to name a commit. Callers run this outside
    their broad cache-failure handlers: a refusal here means the tree
    moved or the bytes aren't the proven ones, and quietly rebuilding
    over that would hide exactly the race the stamp exists to catch.

    Without a HEAD there's no honest commit, so the executables stay
    unstamped and any stamp an earlier checkout left at the destination
    goes, rather than being believed for bytes it never described.
    """
    if spec.stamp_package is None:
        return
    missing = [binary for binary in spec.binaries if binary not in paths]
    if missing:
        raise build_stamped.Refusal(
            f"{spec.name}: no {', '.join(missing)} arrived to stamp"
        )
    binaries = [paths[binary] for binary in spec.binaries]
    if before is None:
        for path in binaries:
            path.with_name(path.name + ".provenance").unlink(missing_ok=True)
        return
    if expected is not None:
        for binary in spec.binaries:
            if binary in paths and _sha256(paths[binary]) != expected.get(binary):
                for path in binaries:
                    path.with_name(path.name + ".provenance").unlink(missing_ok=True)
                raise build_stamped.Refusal(
                    f"{spec.name}: {binary} at {paths[binary]} doesn't hash as recorded, "
                    "so nothing here can stamp it with this checkout's commit"
                )
    build_stamped.stamp_after_build(repo, spec.stamp_package, binaries, before)


def _verified(spec: Spec, key: str, entry: Path) -> dict[str, Path] | None:
    """The entry's executables if its manifest names ``key`` and every file hashes as recorded."""
    if entry.is_symlink() or entry.parent.is_symlink():
        return None  # a link isn't an entry a publisher wrote; see _entries
    try:
        manifest: object = json.loads((entry / MANIFEST).read_text())
    except (OSError, ValueError):
        return None
    if not isinstance(manifest, dict) or manifest.get("key") != key:
        return None
    hashes = manifest.get("sha256")
    if not isinstance(hashes, dict):
        return None
    found = {binary: entry / binary for binary in spec.binaries}
    for binary, path in found.items():
        try:
            if not os.access(path, os.X_OK) or _sha256(path) != hashes.get(binary):
                return None
        except OSError:
            return None
    return found


def lookup(spec: Spec, key: str, root: Path) -> dict[str, Path] | None:
    """The cached executables for ``key``, or ``None``; a hit refreshes the entry's age.

    Every executable is hashed against the manifest first, so a corrupted or altered entry is
    never run.
    """
    entry = root / spec.name / key
    if not (entry / MANIFEST).is_file():
        return None
    found = _verified(spec, key, entry)
    if found is None:
        _note(f"{spec.name}: entry {key[:12]} fails verification; ignored")
        return None
    try:
        os.utime(entry)
    except OSError:
        pass
    return found


def _place(
    spec: Spec, entry: Path, target_dir: Path
) -> tuple[dict[str, Path], dict[str, str]] | None:
    """Place an entry's executables, with the hashes its manifest recorded for them.

    The hashes come back beside the paths so the caller can hold the
    destination to them again at the moment it stamps, instead of
    trusting that nothing replaced the file in between.
    """
    try:
        manifest: object = json.loads((entry / MANIFEST).read_text())
    except (OSError, ValueError):
        return None
    if not isinstance(manifest, dict):
        return None
    paths, hashes = manifest.get("paths"), manifest.get("sha256")
    if not isinstance(paths, dict) or not isinstance(hashes, dict):
        return None
    placed: dict[str, Path] = {}
    recorded: dict[str, str] = {}
    for binary in spec.binaries:
        relative, expected = paths.get(binary), hashes.get(binary)
        if (
            not isinstance(relative, str) or not isinstance(expected, str)
            or Path(relative).is_absolute() or ".." in Path(relative).parts
        ):
            return None
        recorded[binary] = expected
        destination = target_dir / relative
        try:
            if os.access(destination, os.X_OK) and _sha256(destination) == expected:
                placed[binary] = destination
                continue
            destination.parent.mkdir(parents=True, exist_ok=True)
            temporary = destination.with_name(
                f".{destination.name}.{os.getpid()}.{uuid.uuid4().hex[:8]}"
            )
            try:
                shutil.copyfile(entry / binary, temporary)
                os.chmod(temporary, 0o755)
                if _sha256(temporary) != expected:
                    _note(f"{spec.name}: the copy of {binary} does not hash as recorded")
                    return None
                os.replace(temporary, destination)
            finally:
                temporary.unlink(missing_ok=True)
        except OSError as error:
            _note(f"{spec.name}: cannot place {binary} at {destination}: {error}")
            return None
        placed[binary] = destination
    return placed, recorded


def place(spec: Spec, entry: Path, target_dir: Path) -> dict[str, Path] | None:
    """Copy a verified entry's executables to where the build wrote them under ``target_dir``.

    Returns those paths, or ``None`` when the manifest names no place inside ``target_dir`` or a
    copy does not hash as recorded. A file already there that hashes the same is kept. Each copy
    is written beside its destination and renamed over it, so a process that runs the path sees
    the old executable or the new one, never a partial file.
    """
    placed = _place(spec, entry, target_dir)
    return None if placed is None else placed[0]


def _embeds_worktree(executable: Path, repo: Path) -> bool:
    """Whether ``executable`` holds ``repo``'s absolute path (so it is reused only there).

    A crate that reads ``env!("CARGO_MANIFEST_DIR")`` outside its tests compiles its source
    path into the executable; Cargo rebuilds it in each worktree, so the cache must too. An
    executable this cannot read counts as holding the path: never shared on a guess.
    """
    needles = {os.fsencode(str(repo.resolve())), os.fsencode(str(repo.absolute()))}
    keep = max(len(needle) for needle in needles) - 1
    tail = b""
    try:
        with executable.open("rb") as handle:
            for block in iter(lambda: handle.read(1 << 20), b""):
                window = tail + block
                if any(needle in window for needle in needles):
                    return True
                tail = window[-keep:] if keep > 0 else b""
    except OSError as error:
        _note(f"cannot scan {executable} for its worktree path ({error}); reused only here")
        return True
    return False


def _dep_info_paths(path: Path) -> list[Path]:
    """The prerequisites a Cargo ``.d`` file lists (``target: dep dep ...``)."""
    try:
        text = path.read_text()
    except OSError:
        return []
    text = text.replace("\\\n", " ")
    found: list[Path] = []
    for line in text.splitlines():
        head, sep, rest = line.partition(": ")
        if not sep:
            continue
        token = ""
        for word in rest.split(" "):
            if word.endswith("\\"):
                token += word[:-1] + " "
                continue
            token += word
            if token:
                found.append(Path(token))
            token = ""
    return found


def learn(
    built: Mapping[str, Path], target_dir: Path, repo: Path, crates: Sequence[str],
) -> tuple[list[str], list[str]]:
    """Extra inputs and declared environment variables, from the build's own records.

    Extra inputs are the files in ``repo`` outside ``crates`` and ``target_dir`` that Cargo's
    dep-info for each executable lists (``include_str!`` targets, for example). Declared
    variables are every ``rerun-if-env-changed`` a build script under ``target_dir`` printed.
    """
    root = repo.resolve()
    target = target_dir.resolve()
    extras: set[str] = set()
    for executable in built.values():
        for dependency in _dep_info_paths(executable.with_name(executable.name + ".d")):
            try:
                resolved = dependency.resolve()
                relative = resolved.relative_to(root)
            except (OSError, ValueError):
                continue
            if resolved == target or target in resolved.parents:
                continue
            text = str(relative)
            if not any(text == crate or text.startswith(crate + "/") for crate in crates):
                extras.add(text)
    env: set[str] = set()
    # A build script's captured output, in either layout (#3001
    # cargo-build-dir-layout): build/<pkg>-<hash>/output, or cargo 1.100's
    # build/<pkg>/<16hex>/run/stdout.
    outputs = [*target.glob("*/build/*/output"),
               *(path for path in target.glob("*/build/*/*/run/stdout")
                 if re.fullmatch(r"[0-9a-f]{16}", path.parents[1].name))]
    for output in outputs:
        try:
            lines = output.read_text(errors="replace").splitlines()
        except OSError:
            continue
        for line in lines:
            for prefix in ("cargo:rerun-if-env-changed=", "cargo::rerun-if-env-changed="):
                if line.startswith(prefix):
                    env.add(line[len(prefix):].strip())
    return sorted(extras), sorted(env)


def _write_json(path: Path, value: object) -> None:
    temporary = path.with_name(f".{path.name}.{os.getpid()}.{uuid.uuid4().hex}")
    with temporary.open("w") as handle:
        json.dump(value, handle, indent=2, sort_keys=True)
        handle.write("\n")
        handle.flush()
        os.fsync(handle.fileno())
    os.replace(temporary, path)


def tickets_present(admission_dir: Path | None = None) -> bool:
    """Whether any gate ticket is queued, running or deferred on this host.

    The directory is gate.py's own (``GATE_ADMISSION_DIR`` or its default). Anything unreadable
    counts as present, so a doubt never lets a prune run.
    """
    if admission_dir is None:
        try:
            spec = importlib.util.spec_from_file_location(
                "_adapter_cache_gate", REPO_ROOT / "scripts" / "gate.py")
            if spec is None or spec.loader is None:
                return True
            gate = sys.modules.get(spec.name) or importlib.util.module_from_spec(spec)
            if spec.name not in sys.modules:
                sys.modules[spec.name] = gate  # its dataclasses look their module up by name
                spec.loader.exec_module(gate)
            directory: object = gate.state_dir()
        except Exception:  # noqa: BLE001 - any failure to read gate.py means "assume busy"
            return True
        if not isinstance(directory, Path):
            return True
        admission_dir = directory
    for folder in ("queue", "runs", "deferred"):
        try:
            if any(not item.name.startswith(".") for item in (admission_dir / folder).iterdir()):
                return True
        except FileNotFoundError:
            continue
        except OSError:
            return True
    return False


def _size(path: Path) -> int:
    total = 0
    for dirpath, _, filenames in os.walk(path):
        for filename in filenames:
            try:
                total += (Path(dirpath) / filename).lstat().st_size
            except OSError:
                pass
    return total


def _root_is_directory(root: Path) -> bool | None:
    """True for a directory, False when nothing is there, None for anything else.

    Raises ``OSError`` when the script can't tell, as with a root
    under a parent that can't be searched, and the caller decides
    whether that's a refusal or a build that simply wasn't cached.
    ``stat`` rather than the pathlib predicates, because those raise
    there on Python 3.12 and answer False on 3.14, so they'd trace
    back in one place and read a real cache as missing in another. A
    link to a directory is a directory; a dangling or looping link
    is something else, as a file is, while a root under a file isn't
    there, which is how the predicates had it.
    """
    try:
        info = root.stat()
    except (FileNotFoundError, NotADirectoryError):
        try:
            root.lstat()  # a dangling link is there; its target isn't
        except (FileNotFoundError, NotADirectoryError):
            return False
        return None
    except OSError as error:
        if error.errno == errno.ELOOP:
            return None
        raise
    return True if stat.S_ISDIR(info.st_mode) else None


def _real_directory(path: Path) -> os.stat_result | None:
    """``path``'s own stat if it's a real directory, else None.

    One ``lstat`` answers the whole question: a link, a file, or a
    child that vanished between the listing and the look — publishers
    and rival prunes move entries all the time — simply isn't a
    directory here, and the entry's age comes back in the same call.
    Anything the script can't tell raises, as with a child under a
    directory that can be listed but not searched, because the
    pathlib predicates raise there on Python 3.12 and answer False
    on 3.14, which read a real cache as empty there and let a prune
    delete the half of a mixed cache it happened to see.
    """
    try:
        info = path.lstat()
    except (FileNotFoundError, NotADirectoryError):
        return None
    return info if stat.S_ISDIR(info.st_mode) else None


def _listing(path: Path) -> list[Path]:
    # A directory that went between the look and its listing holds
    # nothing the walk can claim; one it can't read raises, which is
    # the caller's refusal to make.
    try:
        return list(path.iterdir())
    except (FileNotFoundError, NotADirectoryError):
        return []


def _entries(root: Path) -> list[tuple[float, Path]]:
    # Links aren't entries, at either level. A publisher only ever
    # renames a real staging directory into place, so a link here
    # points at something the cache didn't write, and neither the
    # statistics nor a prune should claim it. The root itself may
    # still be a link, since that's the operator's own choice.
    if not _root_is_directory(root):
        return []
    found = []
    for name_dir in _listing(root):
        if _real_directory(name_dir) is None:
            continue
        for entry in _listing(name_dir):
            if (info := _real_directory(entry)) is not None:
                found.append((info.st_mtime, entry))
    return sorted(found)


def _remove(entry: Path) -> bool:
    """Remove an entry; whether it's actually gone afterward.

    The tree removal ignores its own errors, so a read-only parent
    used to leave the entry standing while the prune reported it
    removed and the size accounting spent its bytes anyway. Only a
    genuine not-there counts as gone: an entry that became
    unreachable between the plan and the removal can't be checked,
    and the pathlib predicates called that a traceback on Python
    3.12 and a removal on 3.14. This never raises, since a publish
    cleaning up its staging directory shouldn't die here either.
    """
    for dirpath, dirnames, filenames in os.walk(entry):
        for name in [*dirnames, *filenames]:
            try:
                os.chmod(Path(dirpath) / name, 0o755, follow_symlinks=False)
            except (OSError, NotImplementedError):
                pass
    shutil.rmtree(entry, ignore_errors=True)
    try:
        entry.lstat()
    except (FileNotFoundError, NotADirectoryError):
        return True
    except OSError:
        return False  # can't tell isn't gone
    return False


def _prune_plan(root: Path, clock: float, limits: _Limits) -> list[Path]:
    """What a prune would remove, judged whole before anything goes.

    The size pass works from the root's size less the plan's own
    bytes, because a plan has to assume its removals work if a dry
    run is to name the entries the real prune takes. A failed
    removal is where that differs from deleting as you go and
    measuring again: the stuck entry's bytes are spent, so the cache
    can stay over its cap without another entry being taken to
    compensate, and the next prune or publish measures what's really
    there. Apart from that, and whatever another publisher changes
    in between, a dry run and the real thing name the same entries.
    """
    planned: list[Path] = []
    entries = _entries(root)
    per_name: dict[Path, int] = {}
    for mtime, entry in reversed(entries):  # newest first
        if entry.name.startswith("."):
            # A damaged entry set aside, or a staging directory a publisher left behind; a
            # staging directory younger than an hour may still be in use.
            if entry.name.startswith(".corrupt-") or clock - mtime > 3600:
                planned.append(entry)
            continue
        count = per_name[entry.parent] = per_name.get(entry.parent, 0) + 1
        if clock - mtime > limits.max_age_seconds or count > limits.max_entries:
            planned.append(entry)
    total = _size(root) - sum(_size(entry) for entry in planned)
    for _, entry in entries:  # oldest first
        if total <= limits.max_bytes:
            break
        if entry.name.startswith(".") or entry in planned:
            continue
        total -= _size(entry)
        planned.append(entry)
    return planned


@dataclass(frozen=True)
class _PruneOutcome:
    ticket_present: bool
    planned: list[Path]
    removed: list[Path]


def _prune(root: Path, admission_dir: Path | None = None, now: float | None = None,
           *, dry_run: bool = False, limits: _Limits | None = None) -> _PruneOutcome:
    judged = _limits() if limits is None else limits
    # The ticket first, so the outcome says what was there when the
    # prune looked rather than whether the root gave it anything to
    # do. A ticket therefore holds a real prune of a missing root
    # too, exactly as it holds one of an empty root.
    ticket = tickets_present(admission_dir)
    if ticket and not dry_run:
        return _PruneOutcome(True, [], [])
    if not _root_is_directory(root):
        return _PruneOutcome(ticket, [], [])
    planned = _prune_plan(root, time.time() if now is None else now, judged)
    if dry_run:
        return _PruneOutcome(ticket, planned, [])
    return _PruneOutcome(False, planned, [entry for entry in planned if _remove(entry)])


def prune(root: Path, admission_dir: Path | None = None, now: float | None = None) -> list[Path]:
    """Remove stale, surplus and oversize entries; nothing while a gate ticket exists.

    Only entries that are actually gone come back. A limit that can't
    be used raises :class:`CacheConfigError` before anything is
    deleted, which the build path catches like any cache failure,
    and a cache the walk can't see into raises ``OSError`` the same
    way — unless a ticket is queued, since the ticket comes first
    and a held prune doesn't look at the root at all.
    """
    return _prune(root, admission_dir, now).removed


def publish(
    spec: Spec, built: Mapping[str, Path], target_dir: Path, repo: Path, root: Path,
    admission_dir: Path | None = None,
) -> Path | None:
    """Publish a clean build's executables under the key its inputs give; the entry, or None."""
    limits = _limits()  # judged whole, before learning, pruning or writing anything
    if (root / spec.name).is_symlink():
        raise CacheConfigError(f"{root / spec.name} is a link, not a cache directory")
    target = target_dir.resolve()
    places: dict[str, str] = {}
    for binary in spec.binaries:
        try:
            places[binary] = str(built[binary].resolve().relative_to(target))
        except ValueError:
            _note(f"{spec.name}: not published, {binary} was not built under {target_dir}")
            return None
    crates = crate_dirs(cargo_metadata(repo), repo, spec.packages)
    extras, env = learn(built, target_dir, repo, crates)
    bound = [binary for binary in spec.binaries if _embeds_worktree(built[binary], repo)]
    (root / spec.name).mkdir(parents=True, exist_ok=True)
    index = _index(root, spec.name)
    learned = {
        "extras": sorted({*index["extras"], *extras}),
        "env": sorted({*index["env"], *env}),
        "worktree_bound": sorted({*index["worktree_bound"], *bound}),
    }
    if learned != index:
        _write_json(root / spec.name / INDEX, learned)
    # The key is computed after learning, so the next lookup on this tree finds this entry.
    keyed = inputs(spec, repo, root)
    if keyed is None:
        return None
    entry = root / spec.name / keyed.key
    if entry.exists():
        if _verified(spec, keyed.key, entry) is not None:
            return entry
        # A damaged entry is moved aside (pruned later, never deleted here) and replaced.
        os.rename(entry, entry.with_name(f".corrupt-{keyed.key}-{uuid.uuid4().hex[:8]}"))
    busy = tickets_present(admission_dir)
    if not busy:
        _prune(root, admission_dir, limits=limits)
    incoming = sum(path.stat().st_size for path in built.values())
    if _size(root) + incoming > limits.max_bytes:
        _note(f"{spec.name}: not published, the cache is at its "
              f"{limits.max_bytes / 2**30:.2f} GiB cap"
              + (" and a gate ticket exists, so nothing is pruned" if busy else ""))
        return None
    if shutil.disk_usage(root).free - incoming < limits.min_free_bytes:
        _note(f"{spec.name}: not published, under {limits.min_free_bytes / 2**30:.0f} GiB "
              "of disk would be free")
        return None
    staging = root / spec.name / f".tmp-{keyed.key}-{os.getpid()}-{uuid.uuid4().hex[:8]}"
    staging.mkdir()
    try:
        for binary in spec.binaries:
            copied = staging / binary
            shutil.copyfile(built[binary], copied)
            os.chmod(copied, 0o555)
        _write_json(staging / MANIFEST, {
            "key": keyed.key, "version": VERSION, "name": spec.name,
            "packages": list(spec.packages), "binaries": list(spec.binaries),
            "sha256": {binary: _sha256(staging / binary) for binary in spec.binaries},
            "paths": places, "extras": list(keyed.extras), "created": time.time(),
        })
        try:
            os.rename(staging, entry)
        except OSError:
            if _verified(spec, keyed.key, entry) is None:
                raise
            # Another process published this key first: keep its complete entry.
            _remove(staging)
    except BaseException:
        _remove(staging)
        raise
    return entry


#: One line per cached build this process asked for, for :func:`summary`.
EVENTS: list[str] = []


def summary() -> str:
    """One line for a build step's log: each build's outcome and the cache's size."""
    if ROOT is None:
        return "adapter-cache: disabled"
    try:
        entries = [entry for _, entry in _entries(ROOT) if not entry.name.startswith(".")]
        size = f"{_size(ROOT) / 2**20:.0f} MiB in {len(entries)} entries"
    except OSError:
        size = "size unknown"
    try:
        cap = f"{_limit('AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES', 1.5 * 2**30) / 2**30:.2f} GiB"
    except CacheConfigError:
        cap = "unusable"  # a log line mustn't be what fails a build step
    return f"adapter-cache: {'; '.join(EVENTS) or 'unused'}; cache {size}, cap {cap}"


def fetch_or_build(
    spec: Spec, build: Callable[[], dict[str, Path]], target_dir: Path,
    repo: Path = REPO_ROOT, root: Path | None = None,
) -> dict[str, Path]:
    """The executables for ``spec``: from the cache when its inputs match, else from ``build``.

    ``root`` defaults to :data:`ROOT` (``None`` there disables the cache). Any failure of the
    cache itself is reported and falls back to building; a failed build raises as before and
    publishes nothing, and neither does a build during which HEAD moved. A spec that names a
    ``stamp_package`` is the one exception to falling back: its stamp refusal raises, since
    the cache didn't fail there, the proof did.
    """
    before = stamp_before(spec, repo)
    cache = ROOT if root is None else root
    keyed: Inputs | None = None
    head = ""
    if cache is not None:
        try:
            keyed = inputs(spec, repo, cache)
            head = _git(repo, "rev-parse", "HEAD").strip()
            if keyed is None:
                EVENTS.append(f"{spec.name} built (uncommitted inputs, no key)")
        except Exception as error:  # noqa: BLE001 - the cache must never fail a build
            keyed = None
            EVENTS.append(f"{spec.name} built (no key: {error})")
        if keyed is not None:
            placed: tuple[dict[str, Path], dict[str, str]] | None = None
            try:
                if lookup(spec, keyed.key, cache) is not None:
                    placed = _place(spec, cache / spec.name / keyed.key, target_dir)
                    if placed is None:
                        EVENTS.append(f"{spec.name} built (entry {keyed.key[:12]} not placed)")
            except Exception as error:  # noqa: BLE001 - the cache must never fail a build
                EVENTS.append(f"{spec.name} built (entry not placed: {error})")
            if placed is not None:
                # Out here, past the handler above: the key came from HEAD's
                # own Git objects with no uncommitted inputs, and the copy
                # hashed as recorded, so these bytes are this checkout's.
                # Only the stamp can still refuse, and it must be heard.
                apply_stamp(spec, repo, before, placed[0], placed[1])
                EVENTS.append(f"{spec.name} hit {keyed.key[:12]}")
                _note(EVENTS[-1])
                return placed[0]
    built = build()
    # Before publishing, and whether or not there's a cache or a key: a
    # dirty tree and a disabled cache still return a binary Cargo just
    # built here, and that binary gets this checkout's stamp like any
    # other. The entry itself never carries one.
    apply_stamp(spec, repo, before, built)
    if cache is not None and keyed is not None:
        outcome = "not published"
        try:
            if _git(repo, "rev-parse", "HEAD").strip() != head:
                outcome = "not published, HEAD moved during the build"
            elif (entry := publish(spec, built, target_dir, repo, cache)) is not None:
                outcome = f"published {entry.name[:12]}"
        except Exception as error:  # noqa: BLE001 - the cache must never fail a build
            outcome = f"not published ({error})"
        EVENTS.append(f"{spec.name} miss {keyed.key[:12]}, {outcome}")
    if cache is not None and EVENTS:
        _note(EVENTS[-1])
    return built


_HELP = """usage: adapter_cache.py stats [--json]
       adapter_cache.py prune [--dry-run] [--json]

The host cache of validation adapter executables. `stats` prints each
entry and the cache's total; a root that doesn't exist yet is an empty
cache, while a root that isn't a directory, can't be reached at
all, or holds a directory the walk can't see into refuses, since a
cache that's only half seen must not read as empty. `prune` removes
stale, surplus and oversize entries, and nothing while a gate
ticket is queued, running or deferred;
`--dry-run` names what a prune would remove without removing it,
ticket or not. `ticket_present` in the prune document says whether
a ticket was there when the prune looked, a missing root or a
disabled cache included. Links under the root
aren't entries at either level, since a publisher only renames real
directories into place.

  --json      one versioned document on stdout, refusals included
  --dry-run   prune only: show the plan, delete nothing
  -h, --help  this help, on its own

Environment: AGENT_UTILS_ADAPTER_CACHE (`off`, or the cache root;
default $XDG_CACHE_HOME/agent-utils/validation-adapters),
AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES (1.5 GiB),
AGENT_UTILS_ADAPTER_CACHE_MAX_ENTRIES (12 per name),
AGENT_UTILS_ADAPTER_CACHE_MAX_AGE_DAYS (7) and
AGENT_UTILS_ADAPTER_CACHE_MIN_FREE_BYTES (20 GiB). A limit somebody
set must be finite and in range; an empty variable reads as unset.

Exit 0 done, 1 a prune a ticket held or an entry that couldn't be
removed, 2 a command line, limit or root that can't be used, or
output that can't be written.

Example: python3 py/tests/adapter_cache.py prune --dry-run --json
"""


def _shown(value: object) -> object:
    """Strings with each lone surrogate spelled out, recursively.

    A path that isn't UTF-8 arrives surrogateescaped, which no strict
    JSON caller can read back. Valid text is unchanged.
    """
    if isinstance(value, str):
        return "".join(f"\\u{ord(c):04x}" if 0xD800 <= ord(c) <= 0xDFFF else c
                       for c in value)
    if isinstance(value, dict):
        return {key: _shown(item) for key, item in value.items()}
    if isinstance(value, list):
        return [_shown(item) for item in value]
    return value


def _write(fd: int, text: str) -> OSError | None:
    data = text.encode("utf-8", "backslashreplace")
    while data:
        try:
            written = os.write(fd, data)
        except OSError as error:
            return error
        if written <= 0:
            return OSError("the write made no progress")
        data = data[written:]
    return None


def _stdout(text: str, what: str) -> bool:
    """The answer, checked: a broken pipe can't keep its exit."""
    failure = _write(1, text)
    if failure is None:
        return True
    _write(2, f"adapter-cache: cannot write {what} to stdout: {failure}\n")
    return False


def _emit(document: dict[str, object], what: str) -> bool:
    return _stdout(json.dumps(_shown(document), sort_keys=True, allow_nan=False) + "\n", what)


def _refuse(command: str | None, message: str, as_json: bool) -> int:
    if as_json:
        _emit({"schema": "adapter-cache-error/v1", "command": command,
               "message": message, "exit_code": 2}, "the error document")
    _write(2, f"adapter-cache: {message}\n")
    if command is None:
        _write(2, "usage: adapter_cache.py stats [--json] | "
                  "prune [--dry-run] [--json] | --help\n")
    return 2


def _kind(entry: Path) -> str:
    if entry.name.startswith(".tmp-"):
        return "staging"
    if entry.name.startswith(".corrupt-"):
        return "corrupt"
    return "hidden" if entry.name.startswith(".") else "entry"


def main(argv: Sequence[str]) -> int:
    words = list(argv)
    if words in (["-h"], ["--help"]):
        return 0 if _stdout(_HELP, "the help") else 2
    # The whole line first, whatever the cache's state: a disabled
    # cache used to answer any words at all with success.
    as_json = "--json" in words
    if not words:
        return _refuse(None, "a command is required: stats or prune", as_json)
    command = words[0]
    if command not in ("stats", "prune"):
        return _refuse(None, f"unknown command {command!r}: stats or prune", as_json)
    allowed = ("--json", "--dry-run") if command == "prune" else ("--json",)
    flags: list[str] = []
    for word in words[1:]:
        if word not in allowed:
            return _refuse(command, f"{command} doesn't take {word!r}", as_json)
        if word in flags:
            return _refuse(command, f"{word} was given more than once", as_json)
        flags.append(word)
    dry_run = "--dry-run" in flags
    root = ROOT
    # One classification, inside a handler: a root under a parent
    # that can't be searched refuses at exit 2 with the one document,
    # and the document's exists field is this answer rather than a
    # second look after the work, which could raise or flip.
    root_exists = False
    if root is not None:
        try:
            classified = _root_is_directory(root)
        except OSError as error:
            return _refuse(command, f"cache root {root} can't be read: {error}", as_json)
        if classified is None:
            return _refuse(command, f"cache root {root} is not a directory", as_json)
        root_exists = classified

    if command == "stats":
        try:
            entries = [] if root is None else _entries(root)
        except OSError as error:
            return _refuse(command, f"cache root {root} can't be read: {error}", as_json)
        if as_json:
            document: dict[str, object] = {
                "schema": "adapter-cache-stats/v1", "command": "stats",
                "disabled": root is None, "root": None if root is None else str(root),
                "exists": root_exists,
                "entries": [{"name": entry.parent.name, "key": entry.name,
                             "path": str(entry), "kind": _kind(entry),
                             "bytes": _size(entry), "modified_at": mtime}
                            for mtime, entry in entries],
                "total_bytes": 0 if root is None else _size(root),
            }
            return 0 if _emit(document, "the statistics") else 2
        if root is None:
            text = "adapter-cache: disabled (AGENT_UTILS_ADAPTER_CACHE=off)\n"
        else:
            lines = [f"{time.strftime('%Y-%m-%d %H:%M', time.localtime(mtime))}  "
                     f"{_size(entry) / 2**20:8.1f} MiB  {entry.parent.name}/{entry.name}"
                     for mtime, entry in entries]
            lines.append(f"total {_size(root) / 2**20:.1f} MiB in {root}")
            text = "\n".join(lines) + "\n"
        return 0 if _stdout(text, "the statistics") else 2

    if root is None:
        if as_json:
            document = {"schema": "adapter-cache-prune/v1", "command": "prune",
                        "disabled": True, "root": None, "exists": False,
                        "dry_run": dry_run, "ticket_present": tickets_present(),
                        "planned": [], "removed": [], "failed": []}
            return 0 if _emit(document, "the prune result") else 2
        text = "adapter-cache: disabled (AGENT_UTILS_ADAPTER_CACHE=off)\n"
        return 0 if _stdout(text, "the prune result") else 2
    try:
        limits = _limits()
    except CacheConfigError as error:
        return _refuse(command, str(error), as_json)
    try:
        outcome = _prune(root, dry_run=dry_run, limits=limits)
    except OSError as error:
        return _refuse(command, f"cache root {root} can't be read: {error}", as_json)
    failed = [] if dry_run else [entry for entry in outcome.planned
                                 if entry not in outcome.removed]
    code = 1 if failed or outcome.ticket_present and not dry_run else 0
    if as_json:
        document = {"schema": "adapter-cache-prune/v1", "command": "prune",
                    "disabled": False, "root": str(root), "exists": root_exists,
                    "dry_run": dry_run, "ticket_present": outcome.ticket_present,
                    "planned": [str(entry) for entry in outcome.planned],
                    "removed": [str(entry) for entry in outcome.removed],
                    "failed": [str(entry) for entry in failed]}
        return code if _emit(document, "the prune result") else 2
    if outcome.ticket_present and not dry_run:
        text = "adapter-cache: a gate ticket is queued or running; nothing pruned\n"
    elif dry_run:
        text = "".join(f"would remove {entry}\n" for entry in outcome.planned)
        if outcome.ticket_present:
            text += "adapter-cache: a gate ticket is queued or running, " \
                    "so a real prune would remove nothing\n"
    else:
        text = "".join(f"removed {entry}\n" for entry in outcome.removed)
    written = _stdout(text, "the prune result") if text else True
    for entry in failed:
        _write(2, f"adapter-cache: could not remove {entry}\n")
    return code if written else 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
