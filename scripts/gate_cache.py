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
    cargo_rs: Path
    cargo_vibe_talk: Path
    minibeads: Path
    node: Path
    private_tmp: Path

    def environment(self) -> dict[str, str]:
        return {
            ENV: str(self.root),
            "CARGO_TARGET_DIR": str(self.cargo_rs),
            "AGENT_UTILS_VIBE_TARGET_DIR": str(self.cargo_vibe_talk),
            "AGENT_UTILS_MINIBEADS_TARGET_DIR": str(self.minibeads),
            "AGENT_UTILS_NODE_MODULES": str(self.node),
            "TMPDIR": str(self.private_tmp),
            "TMP": str(self.private_tmp),
            "TEMP": str(self.private_tmp),
        }


def _key(value: str) -> str:
    clean = re.sub(r"[^A-Za-z0-9_.-]+", "-", value).strip(".-")
    return clean or hashlib.sha256(value.encode()).hexdigest()[:12]


def resolve(
    *,
    build_cache_root: Path,
    project_slug: str,
    slot: str,
    checkout: Path,
    minibeads_commit: str,
    node_manifest_sha256: str,
) -> GateCache:
    # Slot identity comes from wrkslots, never cwd. The tree key separates
    # nested gate trees whose manifests can disagree, without letting any
    # of them fall back into the slot image.
    tree = hashlib.sha256(str(checkout.resolve()).encode()).hexdigest()[:12]
    root = build_cache_root / _key(project_slug) / _key(slot) / "gates" / tree
    return GateCache(
        root=root,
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
    """Refuse a configured cache that isn't on its mounted image.

    Falling back to the checkout would look successful while putting
    targets back on home. Adoption passes the mount points gate.py read
    from /proc/mounts; tests can therefore prove the refusal without
    mounting anything.
    """
    if not any(cache.root.is_relative_to(root) for root in mounted_roots):
        raise ValueError(
            f"configured gate cache {cache.root} isn't below a mounted build cache; "
            "refusing to fall back into the checkout"
        )
    return cache
