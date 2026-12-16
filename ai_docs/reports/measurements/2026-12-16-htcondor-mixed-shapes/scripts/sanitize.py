#!/usr/bin/env python3
"""Sanitize a run log for publication with a private mapping.

The private half lives outside the repository, because a sanitizer that
lists the real hostnames and addresses it removes would publish them
itself. Supply it as JSON:

    {"replacements": {"<real hostname>": "host-a.invalid", ...},
     "drop": ["<substring of a line to drop whole>", ...]}

Replacements run longest first, so a scratch path beats the username
inside it. Generic patterns then catch a specific list of shapes, and
only that list: ws:// and wss:// endpoints, non-documentation IPv6 with
at least three colon groups in colon and HTCondor dash form, home
directories, user ids of four digits or more, any --user uid:gid
(short ids included), and an invocation ID. IPv4, compressed IPv6 with
fewer groups, https:// endpoints, /run/user/<uid>, and short uids
outside --user all pass through. A JWT, a PEM private-key block, or a
labelled password, secret, pool-key or signing-key assignment whose
value has eight or more non-space characters refuses the whole file
instead of redacting around it, because a log carrying one shouldn't be
cleaned up and shipped; it should be investigated. A shorter labelled
value passes, and other token spellings don't refuse anything here either:
token=..., IDTOKEN: ..., Bearer ..., and a bare token_urlsafe pool key
all pass straight through.

This doesn't prove a log is clean, and it isn't a secret scanner. The
private mapping and the operator's grep of the output for the real names
carry that claim; this script just makes the mapped replacements and the
shapes above explicit and repeatable.

Usage: sanitize.py --map PRIVATE.json INPUT OUTPUT
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

SECRET_SHAPES = (
    re.compile(r"eyJ[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{10,}"),  # JWT / IDTOKEN
    re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
    re.compile(r"(?i)\b(pool[_ ]?key|signing[_ ]?key|password|secret)\s*[:=]\s*\S{8,}"),
)

GENERIC = (
    # Endpoints first, while the scheme still identifies them.
    (re.compile(r"wss?://\S+"), "<endpoint>"),
    # IPv6, sparing the documentation prefix the mapping introduces and
    # loopback. Three or more colons keeps clock times out of it.
    (
        re.compile(r"(?<![0-9a-fA-F:])(?!2001:db8[:/])(?:[0-9a-fA-F]{1,4}:){3,}[0-9a-fA-F:]*"),
        "2001:db8::dead",
    ),
    # HTCondor writes the same address dash-joined inside addrs=[...].
    (
        re.compile(r"\[(?!2001-db8-)(?:[0-9a-fA-F]{1,4}-){3,}[0-9a-fA-F-]+\]"),
        "[2001-db8-0-0-0-0-0-dead]",
    ),
    (re.compile(r"/home/[^/\s\"']+"), "/home/operator"),
    (re.compile(r"\b(uid|si_uid|RealUID|gid)=?\s*\d{4,}\b"), r"\1=<uid>"),
    (re.compile(r"\buser[-@]\d{4,}\b"), lambda _m: "user" + _m.group(0)[4] + "<uid>"),
    (re.compile(r"--user \d+:\d+"), "--user <uid>:<gid>"),
    (re.compile(r"invocation ID: [0-9a-f]+"), "invocation ID: <id>"),
)


def sanitize(text: str, replacements: dict[str, str], drop: list[str]) -> str:
    for shape in SECRET_SHAPES:
        if shape.search(text):
            raise SystemExit(f"sanitize: refusing input matching {shape.pattern!r}")
    lines = [line for line in text.splitlines() if not any(d in line for d in drop)]
    out = "\n".join(lines) + ("\n" if lines else "")
    for real in sorted(replacements, key=len, reverse=True):
        out = out.replace(real, replacements[real])
    for pattern, replacement in GENERIC:
        out = pattern.sub(replacement, out)
    return out


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--map", required=True, help="private JSON, kept outside the repo")
    parser.add_argument("input")
    parser.add_argument("output")
    args = parser.parse_args()
    spec = json.loads(Path(args.map).read_text())
    text = Path(args.input).read_text(errors="replace")
    Path(args.output).write_text(
        sanitize(text, spec.get("replacements", {}), spec.get("drop", []))
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
