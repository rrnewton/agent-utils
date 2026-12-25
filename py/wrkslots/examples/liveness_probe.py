#!/usr/bin/env python3
"""Example project-owned running check for ``wrkslots init``.

Replace the fixture file lookup with the coordinator's durable agent registry. wrkslots calls this
as ``PATH AGENT``, and the exit status carries the answer: 0 dead, 1 alive, 2 unverifiable. Exit
status 1 counts as alive only when the whole output is one line naming ``agent=AGENT`` and
``rc=1``, because an uncaught Python exception also exits 1, while exit status 0 is trusted on its
own. Both facts shape the command line. There are no options, because the argument is a wire
format rather than a person's line, and there is no ``--help`` that exits 0, because 0 already
means dead; a line this probe can't judge prints its usage on stderr and answers 2.

The fixture is ``$WRKSLOTS_PROJECT_ROOT/.agent-liveness/AGENT``, one regular file per agent holding
exactly ``dead``, ``alive`` or ``unverifiable``, with nothing around the word but whitespace. The
probe judges that word instead of echoing it. An unknown state is never copied into the verdict
line, where a file holding ``x reason=no-agentctl-record`` would otherwise come back as the one
bound line that lets a coordinator attest an agent stopped, and a long or multiline file can't
make the output long or multiline either. AGENT is one name in wrkslots' own grammar, so it can't
walk out of the fixture directory with a slash or a pair of dots, and a missing or empty project
root is unverifiable rather than a guess at the current directory.
"""

from __future__ import annotations

import os
import re
import stat
import sys
from pathlib import Path

#: wrkslots' general name grammar (``NAME_RE``). The narrower agent-name rule isn't used here,
#: because a project that doesn't run agentctl may still have slots recorded under older names,
#: and this probe is the only thing that can ever prove one of those free.
NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}")
#: A state file holds one word. Anything far past that isn't a state with padding, and reading a
#: bound keeps a stray log copied over the fixture out of memory and out of the output.
STATE_BYTES = 4096
CODES = {b"dead": 0, b"alive": 1, b"unverifiable": 2}

USAGE = """\
usage: liveness_probe.py AGENT  (rc=2)

wrkslots calls this probe as PATH AGENT. It reads one word -- dead, alive or
unverifiable -- from $WRKSLOTS_PROJECT_ROOT/.agent-liveness/AGENT and prints
exactly one line naming agent=AGENT and rc=CODE. The exit status is the
answer: 0 dead, 1 alive, 2 unverifiable, and a line the probe can't judge,
--help included, answers 2 rather than spending the status that means dead.
"""


def _write_all(descriptor: int, text: str) -> bool:
    """Write `text` whole to a descriptor, and say whether all of it arrived.

    The bytes go straight to the descriptor, through no buffered stream at all. A buffered stream
    keeps what a failed flush couldn't write, so interpreter shutdown retries those bytes, fails
    again and exits 120 instead of the status this probe returned -- unless the shell that launched
    it happened to export ``PYTHONUNBUFFERED``, which isn't a promise a copied example can rest on.
    An unbuffered stream isn't enough either, because a write that lands only part of a line can
    still look like a success to the code that asked for it.

    A write can also be short, or interrupted, without having failed: a disk fills part-way
    through a line, or a signal arrives while the kernel is working. So the remainder goes again
    until the text is whole, the kernel refuses it, or a write makes no progress at all, which is a
    failure rather than a reason to spin. Only the whole text counts as received.
    """

    try:
        view = memoryview(text.encode("utf-8", errors="surrogateescape"))
    except ValueError:
        return False  # text no encoding can carry hasn't reached anyone either
    while view:
        try:
            written = os.write(descriptor, view)
        except InterruptedError:
            continue
        except OSError:
            return False
        if not written:
            return False
        view = view[written:]
    return True


def verdict(agent: str, code: int, reason: str | None = None) -> int:
    """Print the one result line wrkslots parses and return its exit status.

    A verdict nobody received isn't a verdict. wrkslots trusts exit status 0 on its own, so a line
    that didn't arrive whole answers unverifiable whatever the fixture said, instead of
    authorising a removal on evidence that never arrived.
    """

    state = {0: "dead", 1: "alive", 2: "unverifiable"}[code]
    line = f"{state} agent={agent} rc={code}"
    if reason is not None:
        line += f" reason={reason}"
    return code if _write_all(1, line + "\n") else 2


def main(argv: list[str]) -> int:
    """Judge the whole line, then read one fixture result and return its exit status."""

    if len(argv) != 2 or NAME.fullmatch(argv[1]) is None:
        _write_all(2, USAGE)  # a usage nobody received still answers 2, never 1 or 120
        return 2
    agent = argv[1]
    root = os.environ.get("WRKSLOTS_PROJECT_ROOT")
    if not root or not Path(root).is_dir():
        # An unset or empty root used to mean the current directory, which let whatever
        # .agent-liveness happened to sit there answer dead for a project nobody named.
        return verdict(agent, 2, "no-project-root")
    result = Path(root) / ".agent-liveness" / agent
    try:
        # A pipe or device where the fixture should be would otherwise block the probe until
        # wrkslots' own timeout, so the file has to be a regular one before anything is read.
        descriptor = os.open(result, os.O_RDONLY | os.O_NONBLOCK)
    except FileNotFoundError:
        return verdict(agent, 2, "no-liveness-file")
    except OSError:
        return verdict(agent, 2, "unreadable-liveness-file")
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            return verdict(agent, 2, "unreadable-liveness-file")
        with os.fdopen(descriptor, "rb") as fixture:
            descriptor = -1
            raw = fixture.read(STATE_BYTES + 1)
    except OSError:
        return verdict(agent, 2, "unreadable-liveness-file")
    finally:
        if descriptor >= 0:
            os.close(descriptor)
    code = CODES.get(raw.strip()) if len(raw) <= STATE_BYTES else None
    if code is None:
        # The file's contents stay in the file. Echoing them would let the fixture write
        # tokens -- reason=, agent=, rc= -- into a line wrkslots reads as protocol.
        return verdict(agent, 2, "unknown-liveness-state")
    return verdict(agent, code)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
