#!/usr/bin/env python3
"""Repair a headless Muse turn-runner worker onto a permission bypass.

Usage:
  herdr-subagents repair-permission-bypass NAME
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from agentctl.foreign import lib


def main() -> int:
    """Repair a named worker and report the recorded harness arguments."""
    ap = argparse.ArgumentParser(
        description="Repair a headless Muse subagent onto an effective permission bypass."
    )
    ap.add_argument("name", help="live agent name")
    args = ap.parse_args()
    try:
        result = lib.repair_permission_bypass(args.name)
    except lib.AgentOperationError as exc:
        lib.die(exc.message)
    state = "repaired" if result.repaired else "already on a bypass"
    print(f"agent {result.name!r} permission bypass {state}: {' '.join(result.arguments)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
