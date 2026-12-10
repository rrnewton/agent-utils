#!/usr/bin/env python3
"""Seconds from submission to process start on an idle box (target 30 s, pass 60 s).

    start-time.py BOX [TRIALS]    (on the server, as the submitting Unix user)
Each trial first waits for the box's slot to be Unclaimed, so no claim is reused.
It never removes a job: a stuck one is reported for a person to look at.
"""
import subprocess
import sys
import tempfile
import time

SUBMIT = """universe = vanilla
executable = /bin/sleep
transfer_executable = false
arguments = 5
requirements = (Arch == "X86_64") && (FarmBox == "{box}")
+FarmProject = "consumer-a"
max_retries = 2
request_cpus = 1
request_memory = 128
should_transfer_files = yes
queue
"""
TIMEOUT_S = 180


def out(*command: str) -> str:
    return subprocess.run(command, check=True, capture_output=True, text=True).stdout.strip()


def wait_for_idle_slot(box: str) -> None:
    deadline = time.monotonic() + 1800
    while time.monotonic() < deadline:
        ready = out("condor_status", "-constraint",
                    f'FarmBox == "{box}" && State == "Unclaimed" && FarmBackfillAllowed =?= true', "-af", "Name")
        if ready:
            return
        time.sleep(5)
    raise SystemExit(f"{box}: no idle slot that accepts work within 30 minutes")


def trial(box: str) -> int:
    with tempfile.NamedTemporaryFile("w", suffix=".sub") as handle:
        handle.write(SUBMIT.format(box=box))
        handle.flush()
        job = out("condor_submit", "-terse", handle.name).split()[0]
    deadline = time.monotonic() + TIMEOUT_S
    while time.monotonic() < deadline:
        for tool in ("condor_q", "condor_history"):
            fields = out(tool, job, "-af", "QDate", "JobStartDate").split()
            if len(fields) == 2 and fields[1].isdigit():
                return int(fields[1]) - int(fields[0])
        time.sleep(2)
    raise SystemExit(f"job {job} did not start in {TIMEOUT_S} s; left in the queue (condor_q -better-analyze {job})")


def main() -> int:
    box = sys.argv[1]
    results: list[int] = []
    for number in range(1, int(sys.argv[2]) + 1 if len(sys.argv) > 2 else 6):
        wait_for_idle_slot(box)
        results.append(trial(box))
        print(f"trial {number}: {results[-1]} s", flush=True)
    worst = max(results)
    print("PASS" if worst <= 60 else "FAIL", f"{box}: max {worst} s over {len(results)} trials (target 30, pass 60)")
    return 0 if worst <= 60 else 1


if __name__ == "__main__":
    sys.exit(main())
