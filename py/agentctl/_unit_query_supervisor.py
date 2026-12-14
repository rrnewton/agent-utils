#!/usr/bin/env python3
"""Trusted supervisor for one bounded kill-pid unit query (#3051).

This process is single-threaded and the query's only waiter, so a
competing reaper in the parent cannot reap the query leader and
release its process-group number while a descendant holds a pipe.
The leader stays live or zombie, pinning that number, until this
supervisor has ended the group and only then reaped it within the
fixed cleanup bound. The lifeline descriptor is the parent's: an
interrupt or a dead parent closes it, and the group ends here.
"""

from __future__ import annotations

import os
import signal
import sys
from collections.abc import Sequence
from pathlib import Path

_PKG_PARENT = str(Path(__file__).resolve().parent.parent)
if _PKG_PARENT not in sys.path:
    sys.path.insert(0, _PKG_PARENT)

from agentctl.killpid import _supervise_unit_query, _write_all


def main(argv: Sequence[str] | None = None) -> int:
    """Run one query from its deadline, timeout and lifeline arguments."""
    arguments = tuple(sys.argv[1:] if argv is None else argv)
    if len(arguments) < 4:
        return 125
    try:
        deadline, timeout, lifeline = (
            float(arguments[0]), float(arguments[1]), int(arguments[2]))
    except ValueError:
        return 125
    if lifeline < 0:
        return 125
    # The parent proved its own disposition waitable; prove this one
    # too, whatever a thread there changed after that proof.
    signal.signal(signal.SIGCHLD, signal.SIG_DFL)
    try:
        result = _supervise_unit_query(
            list(arguments[3:]), timeout, deadline, lifeline)
    finally:
        os.close(lifeline)
    if result is not None:
        try:
            _write_all(1, result)
        except OSError:
            return 125
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
