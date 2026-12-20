"""Supported cache paths for one gate tree (#3333).

This module is the contract before gate.py adopts it. One shared
CARGO_TARGET_DIR isn't enough: validation names rs/target explicitly,
vibe-talk has another workspace, and the pinned minibeads checker expects
its binary under ext/minibeads/target. Each consumer therefore gets its
own directory below the slot cache, while nested trees of one slot share
the slot identity and separate only by a stable tree key.
"""

from __future__ import annotations

import hashlib
import os
import re
from dataclasses import dataclass
from pathlib import Path

ENV = "AGENT_UTILS_GATE_CACHE_ROOT"


@dataclass(frozen=True)
class GateCache:
    root: Path
    configured_root: Path
    expected_mount_root: Path
    cargo_rs: Path
    cargo_vibe_talk: Path
    minibeads: Path
    node: Path
    private_tmp: Path

    def environment(self, consumer: str) -> dict[str, str]:
        """Routing for one named consumer, never the whole gate.

        A gate-wide CARGO_TARGET_DIR would let a missed consumer quietly
        share rs. Unknown consumers refuse, so adoption has to name them.
        """
        paths = {
            "rs": ("CARGO_TARGET_DIR", self.cargo_rs),
            "vibe-talk": ("AGENT_UTILS_VIBE_TARGET_DIR", self.cargo_vibe_talk),
            "minibeads": ("AGENT_UTILS_MINIBEADS_TARGET_DIR", self.minibeads),
            "node": ("AGENT_UTILS_NODE_MODULES", self.node),
            "tmp": ("TMPDIR", self.private_tmp),
        }
        if consumer not in paths:
            raise ValueError(f"unrouted gate cache consumer {consumer!r}; name it before running")
        key, path = paths[consumer]
        result = {ENV: str(self.root), key: str(path)}
        if consumer == "tmp":
            result.update(TMP=str(path), TEMP=str(path))
        return result

    def apply(self, parent: dict[str, str], consumers: set[str]) -> dict[str, str]:
        # A hostile or stale parent can't smuggle another target in.
        routed = {
            ENV, "CARGO_TARGET_DIR", "AGENT_UTILS_VIBE_TARGET_DIR",
            "AGENT_UTILS_MINIBEADS_TARGET_DIR", "AGENT_UTILS_NODE_MODULES",
            "TMPDIR", "TMP", "TEMP",
        }
        return {
            **{k: v for k, v in parent.items() if k not in routed},
            **{k: str(self.private_tmp) for k in ("TMPDIR", "TMP", "TEMP")},
            **{k: v for consumer in consumers for k, v in self.environment(consumer).items()},
        }


def _key(value: str) -> str:
    clean = re.sub(r"[^A-Za-z0-9_.-]+", "-", value).strip(".-")
    return clean or hashlib.sha256(value.encode()).hexdigest()[:12]


def resolve(
    *,
    build_cache_root: Path,
    expected_mount_root: Path,
    project_slug: str,
    slot: str,
    checkout: Path,
    minibeads_commit: str,
    node_manifest_sha256: str,
) -> GateCache:
    # Slot identity comes from wrkslots, never cwd. The tree key separates
    # nested gate trees whose manifests can disagree, without letting any
    # of them fall back into the slot image.
    if expected_mount_root.resolve() == Path("/"):
        raise ValueError("expected gate cache mount can't be /; wrkslots must name the image")
    tree = hashlib.sha256(str(checkout.resolve()).encode()).hexdigest()[:12]
    root = build_cache_root.resolve() / _key(project_slug) / _key(slot) / "gates" / tree
    return GateCache(
        root=root,
        configured_root=build_cache_root.resolve(),
        expected_mount_root=expected_mount_root.resolve(),
        cargo_rs=root / "cargo-rs",
        cargo_vibe_talk=root / "cargo-vibe-talk",
        minibeads=root / f"minibeads-{_key(minibeads_commit[:12])}",
        node=root / f"node-{_key(node_manifest_sha256[:16])}",
        private_tmp=root / "tmp",
    )


def from_environment(env: dict[str, str] | None = None) -> Path | None:
    value = (env if env is not None else os.environ).get(ENV)
    return Path(value).expanduser().resolve() if value else None


def require_usable(cache: GateCache, *, mounted_roots: set[Path]) -> GateCache:
    """Refuse a configured cache that isn't writable on its mounted image.

    Wrkslots supplies the expected mount root, and the longest mount
    containing the cache must equal it. Root or /data alone doesn't prove
    a build image, and a sibling prefix isn't containment.
    """
    mounts = [root.resolve() for root in mounted_roots if cache.root.is_relative_to(root.resolve())]
    longest = max(mounts, key=lambda root: len(root.parts), default=None)
    if (
        longest is None
        or longest != cache.expected_mount_root
        or not cache.configured_root.is_relative_to(longest)
    ):
        raise ValueError(
            f"configured gate cache {cache.root} isn't below a mounted build cache; "
            "refusing to fall back into the checkout"
        )
    ancestor = cache.root
    while not ancestor.exists():
        ancestor = ancestor.parent
    if not os.access(ancestor, os.W_OK | os.X_OK):
        raise ValueError(f"configured gate cache {cache.root} isn't writable at {ancestor}")
    return cache
