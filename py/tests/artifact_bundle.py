"""Separable validation artifacts for the Rust adapter producers (#3114 distributed-dag-partitioning).

A producer exports only executables, never its Cargo target tree. Each
spec carries the adapter cache's own input key and learned index, so a
consumer inherits its platform, toolchain, environment, closure, and
worktree terms exactly. Any mismatch, disabled cache, dirty input, or
missing git identity falls back to the cache or Cargo.

The bundle doesn't carry a provenance stamp, for the same reason a cache
entry doesn't: the stamp names the checkout the executable arrives in,
not the one that built it (#3199 head-provenance-stamping). A spec that
names a ``stamp_package`` gets stamped here once the bundle has matched
this checkout's key and every file has hashed as recorded.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import sys
import uuid
from collections.abc import Mapping, Sequence
from pathlib import Path

from tests import adapter_cache

REPO_ROOT = Path(__file__).resolve().parents[2]
VERSION = 2


def bundle_dir(name: str, root: Path = REPO_ROOT) -> Path:
    return root / "rs" / "target" / "validation-artifacts" / name


def _sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def _identity(
    spec: adapter_cache.Spec,
    root: Path,
    index: Mapping[str, list[str]] | None = None,
) -> tuple[str, dict[str, list[str]]] | None:
    cache = adapter_cache.ROOT
    if cache is None:
        return None
    if index is not None and any(
        not isinstance(index.get(field, []), list)
        or not all(isinstance(item, str) for item in index.get(field, []))
        for field in ("extras", "env", "worktree_bound")
    ):
        return None  # a manifest index we can't read plainly keys nothing
    try:
        local = adapter_cache.learned_index(cache, spec.name)
        # Union, never either side alone: re-exporting a restored bundle
        # on a cold cache keeps the manifest's terms, while a stronger
        # local index changes the key and fails closed into a rebuild.
        learned = {
            field: sorted({*local[field], *((index or {}).get(field, []))})
            for field in ("extras", "env", "worktree_bound")
        }
        keyed = adapter_cache.inputs(spec, root, cache, learned)
    except Exception:  # noqa: BLE001 - an artifact must never fail a build
        return None
    return None if keyed is None else (keyed.key, learned)


def _prior_specs(name: str, destination: Path) -> dict[str, dict[str, object]] | None:
    """The existing bundle's specs, or ``None`` when nothing usable is there.

    A delivered bundle can be corrupt in any shape, and an artifact must
    never fail a build, so export treats an unreadable manifest exactly
    like an absent one.
    """
    try:
        old = json.loads((destination / "manifest.json").read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if not isinstance(old, dict) or old.get("version") != VERSION or old.get("name") != name:
        return None
    specs = old.get("specs")
    if not isinstance(specs, dict):
        return None
    return {key: value for key, value in specs.items() if isinstance(value, dict)}


def _signal(name: str) -> None:
    directory = os.environ.get("DAGRUN_ARTIFACT_READY_DIR")
    tag = os.environ.get("DAGRUN_OUTER_RUN")
    if not directory or not tag:
        return
    subdir = Path(directory) / tag
    subdir.mkdir(parents=True, exist_ok=True)
    temporary = subdir / f"{name}.tmp-{os.getpid()}"
    temporary.write_bytes(b"")
    os.replace(temporary, subdir / name)


def export(
    name: str,
    builds: Sequence[tuple[adapter_cache.Spec, Mapping[str, Path]]],
    target_dir: Path,
    *,
    root: Path = REPO_ROOT,
    merge: bool = False,
    signal: bool = True,
) -> Path | None:
    """Replace ``name`` with a complete bundle, then signal it if listened for.

    An executable that wasn't built under ``target_dir`` has no place a
    consumer could restore it to, so the whole export is declined before
    anything is staged — the same answer the adapter cache's ``publish``
    gives — leaving any delivered bundle untouched and unsignalled. A
    DAG producer that hits this therefore fails as an unsignalled
    declared artifact, while a standalone or fake-Cargo build keeps its
    executables and its success.
    """
    target = target_dir.resolve()
    placed: list[tuple[adapter_cache.Spec, Mapping[str, Path], dict[str, str]]] = []
    for spec, built in builds:
        places: dict[str, str] = {}
        for binary, source in sorted(built.items()):
            try:
                places[binary] = str(source.resolve().relative_to(target))
            except ValueError:
                print(
                    f"validation-artifact: {name} not exported, "
                    f"{binary} was not built under {target_dir}",
                    file=sys.stderr, flush=True,
                )
                return None
        placed.append((spec, built, places))
    destination = bundle_dir(name, root)
    staging = destination.with_name(f".{name}.{os.getpid()}.{uuid.uuid4().hex[:8]}")
    specs: dict[str, dict[str, object]] = {}
    try:
        staging.mkdir(parents=True)
        existing = _prior_specs(name, destination) or {}
        if merge and existing:
            shutil.copytree(destination, staging, dirs_exist_ok=True)
            specs.update(existing)
        for spec, built, places in placed:
            prior = existing.get(spec.name) or {}
            prior_index = prior.get("index")
            identity = _identity(
                spec, root, prior_index if isinstance(prior_index, dict) else None
            )
            files: dict[str, dict[str, object]] = {}
            for binary, source in sorted(built.items()):
                digest = _sha256(source)
                copied = staging / "files" / digest
                copied.parent.mkdir(parents=True, exist_ok=True)
                if not copied.exists():
                    shutil.copyfile(source, copied)
                    os.chmod(copied, 0o755)
                files[binary] = {
                    "bytes": copied.stat().st_size,
                    "place": places[binary],
                    "sha256": digest,
                }
            specs[spec.name] = {
                "files": files,
                "index": identity[1] if identity else {},
                "key": identity[0] if identity else None,
            }
        manifest: dict[str, object] = {
            "name": name, "specs": specs, "total_bytes": 0, "version": VERSION
        }
        for _ in range(4):
            text = json.dumps(manifest, indent=2, sort_keys=True) + "\n"
            total = len(text.encode()) + sum(
                path.stat().st_size
                for path in staging.rglob("*")
                if path.is_file() and path != staging / "manifest.json"
            )
            if manifest["total_bytes"] == total:
                break
            manifest["total_bytes"] = total
        (staging / "manifest.json").write_text(
            json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        destination.parent.mkdir(parents=True, exist_ok=True)
        retired = destination.with_name(f".{name}.old-{uuid.uuid4().hex[:8]}")
        if destination.exists():
            os.replace(destination, retired)
        try:
            os.replace(staging, destination)
        except BaseException:
            if retired.exists() and not destination.exists():
                os.replace(retired, destination)
            raise
        shutil.rmtree(retired, ignore_errors=True)
    finally:
        shutil.rmtree(staging, ignore_errors=True)
    if signal:
        _signal(name)
    return destination


def restore(
    name: str, spec: adapter_cache.Spec, target_dir: Path, *, root: Path = REPO_ROOT
) -> dict[str, Path] | None:
    """Place a bundle matching ``spec`` exactly, or return ``None``.

    Every file verifies before any is placed, so a rejected bundle
    touches nothing; an I/O failure partway through placing can still
    leave earlier files in place, and the caller falls back either way.
    A stamp refusal is the exception, as it is in the cache: the bundle
    matched, so a tree that moved underneath it or bytes that no longer
    hash as recorded raise rather than quietly rebuilding.
    """
    before = adapter_cache.stamp_before(spec, root)
    source = bundle_dir(name, root)
    try:
        manifest = json.loads((source / "manifest.json").read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if not isinstance(manifest, dict) or manifest.get("version") != VERSION:
        return None
    specs = manifest.get("specs")
    entry = specs.get(spec.name) if isinstance(specs, dict) else None
    if manifest.get("name") != name or not isinstance(entry, dict):
        return None
    index, files = entry.get("index"), entry.get("files")
    if not isinstance(index, dict) or not isinstance(files, dict):
        return None
    identity = _identity(spec, root, index)
    if identity is None or entry.get("key") != identity[0]:
        return None
    verified: list[tuple[str, Path, Path, str]] = []
    for binary in spec.binaries:
        item = files.get(binary)
        if not isinstance(item, dict):
            return None
        place, expected, size = item.get("place"), item.get("sha256"), item.get("bytes")
        if (
            not isinstance(place, str) or not isinstance(expected, str)
            or not isinstance(size, int) or Path(place).is_absolute()
            or ".." in Path(place).parts
        ):
            return None
        copied = source / "files" / expected
        try:
            if copied.stat().st_size != size or _sha256(copied) != expected:
                return None
        except OSError:
            return None
        verified.append((binary, copied, target_dir / place, expected))
    placed: dict[str, Path] = {}
    for binary, copied, destination, expected in verified:
        try:
            if not (os.access(destination, os.X_OK) and _sha256(destination) == expected):
                destination.parent.mkdir(parents=True, exist_ok=True)
                temporary = destination.with_name(
                    f".{destination.name}.{os.getpid()}.{uuid.uuid4().hex[:8]}"
                )
                try:
                    shutil.copyfile(copied, temporary)
                    os.chmod(temporary, 0o755)
                    if _sha256(temporary) != expected:
                        return None
                    os.replace(temporary, destination)
                finally:
                    temporary.unlink(missing_ok=True)
        except OSError:
            return None
        placed[binary] = destination
    # Past every fallback above, holding the destinations to the hashes
    # the manifest recorded: what arrived here is what this checkout's
    # key describes, so this checkout's commit is the honest stamp.
    adapter_cache.apply_stamp(
        spec, root, before, placed,
        {binary: expected for binary, _copied, _destination, expected in verified},
    )
    return placed
