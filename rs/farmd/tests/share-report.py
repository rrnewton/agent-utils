#!/usr/bin/env python3
"""S1-7: box-time per accounting group inside a window.

    share-report.py START_EPOCH END_EPOCH    (on the server; reads condor_history and condor_q)
"""
import subprocess
import sys
from typing import Iterable


def shares(lines: Iterable[str], start: int, end: int) -> dict[str, int]:
    """Lines are `group job_start job_end`; end `undefined` means still running."""
    total: dict[str, int] = {}
    for line in lines:
        parts = line.split()
        if len(parts) != 3 or not parts[1].isdigit():
            continue  # never started
        stop = int(parts[2]) if parts[2].isdigit() and int(parts[2]) > 0 else end
        seconds = min(stop, end) - max(int(parts[1]), start)
        if seconds > 0:
            total[parts[0]] = total.get(parts[0], 0) + seconds
    return total


def main() -> int:
    start, end = int(sys.argv[1]), int(sys.argv[2])
    fields = ["-af", "AcctGroup", "JobCurrentStartDate", "CompletionDate"]
    lines: list[str] = []
    for command in (["condor_history", *fields], ["condor_q", "-allusers", *fields]):
        lines += subprocess.run(command, check=True, capture_output=True, text=True).stdout.splitlines()
    total = shares(lines, start, end)
    everything = sum(total.values())
    for group, seconds in sorted(total.items()):
        print(f"{group} {seconds} s {100 * seconds / everything:.1f}%")
    got = total.get("group_consumer_a", 0) / everything if everything else 0.0
    passed = abs(got - 0.75) <= 0.075  # within 10% of the 3:1 target
    print("PASS" if passed else "FAIL", f"primary group share {got:.3f}, target 0.750 +/- 0.075")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
