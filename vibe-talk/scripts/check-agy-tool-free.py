#!/usr/bin/env python3
"""Daily probe: check whether the installed `agy` CLI gained a tool-free mode.

Vibe Talk keeps `agy` disabled as a summarizer backend until `agy` supports disabling
all local and server-side tools (including file reads and Google-hosted `search_web`).
Run this from daily ops checks; when a new `agy` version advertises a tool-disabling
flag, it prints an ACTION line so an operator can run the attack + positive-control
harness before enabling `agy` in `vibe-talk-summarizerd`.
"""

from __future__ import annotations

import argparse
import re
import shutil
import subprocess
import sys

TOOL_FREE_PATTERNS = (
    r"--tools\b",
    r"--no-tools\b",
    r"--disable-tools\b",
    r"--disable-all-tools\b",
    r"--allowed-tools\b",
)


def probe_agy(agy_bin: str) -> tuple[str, list[str]]:
    ver = subprocess.run([agy_bin, "--version"], capture_output=True, text=True, timeout=10, check=False)
    version = (ver.stdout or ver.stderr or "unknown").strip().splitlines()[0].strip()
    hlp = subprocess.run([agy_bin, "--help"], capture_output=True, text=True, timeout=10, check=False)
    help_text = (hlp.stdout or "") + "\n" + (hlp.stderr or "")
    hits = [pat for pat in TOOL_FREE_PATTERNS if re.search(pat, help_text)]
    return version, hits


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--agy-bin", default=shutil.which("agy") or "agy")
    args = parser.parse_args()

    if not shutil.which(args.agy_bin):
        print("NOTE: agy binary not found; agy summarizer remains disabled.")
        return 0

    version, hits = probe_agy(args.agy_bin)
    if hits:
        print(
            f"ACTION: agy ({version}) advertises candidate tool-control flags {hits}; "
            "run attack + positive-control isolation test before enabling in vibe-talk-summarizerd."
        )
        return 2
    print(f"OK: agy ({version}) still has no tool-free mode; agy summarizer stays disabled.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
