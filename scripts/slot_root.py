"""Refuse a stale slot root hosting nested worktrees (#2044)."""

from __future__ import annotations

import subprocess
from pathlib import Path


def checkout_head(root: Path) -> str:
    def git(*words: str) -> str | None:
        try:
            done = subprocess.run(
                ["git", "-C", str(root), *words],
                capture_output=True, text=True, timeout=10,
            )
        except (OSError, subprocess.TimeoutExpired):
            return None
        return done.stdout.strip() if done.returncode == 0 else None

    return f"{git('rev-parse', '--short=12', 'HEAD') or 'unknown'} on {git('branch', '--show-current') or 'detached'}"


def slot_root_problem(root: Path, *, allow: bool = False) -> str | None:
    if allow:
        return None
    try:
        done = subprocess.run(
            ["git", "-C", str(root), "worktree", "list", "--porcelain"],
            capture_output=True, text=True, timeout=10,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if done.returncode != 0:
        return None
    resolved = root.resolve()
    nested: list[Path] = []
    for block in done.stdout.split("\n\n"):
        lines = block.splitlines()
        if any(line.startswith("prunable") for line in lines):
            continue
        for line in lines:
            if line.startswith("worktree "):
                path = Path(line.removeprefix("worktree ")).resolve()
                if path != resolved and path.is_relative_to(resolved):
                    nested.append(path)
    if not nested:
        return None
    return (
        f"{resolved} hosts nested worktrees ({', '.join(str(p) for p in nested)}), "
        "so its own branch may be stale; run it in the lane worktree, "
        "or pass --allow-slot-root"
    )
