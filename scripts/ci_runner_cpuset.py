#!/usr/bin/env python3
"""Let a hosted job's disposable runner make the hard CPU pin that `cross.dagrun.live-scope` checks.

A pin is a transient user scope with `AllowedCPUs`, and works only where the user's systemd
manager was given the cpuset controller. By default it isn't: on the hosted image both engines
refused the pin, so the seven live-scope cases ran nowhere (run 52268203923). A trial on
2026-12-28 (run 52303922407) gave the manager the controller and the pins held.

A hosted job that chooses a step labelled `needs-user-cpuset` runs this first
(`nightly_partition.py` reads the label). It prints the controllers before and after, changes
nothing when cpuset is already there, and exits 1 when it still isn't afterwards: a job chosen
because its step needs the pin must not go on without it.

It restarts the user's systemd manager, which ends everything that runs under it. So it refuses
anywhere but on a GitHub-hosted runner.
"""

from __future__ import annotations

import os
import subprocess
import sys
from collections.abc import Callable, Mapping
from pathlib import Path

DROP_IN = "/etc/systemd/system/user@.service.d/50-cpuset.conf"
SETTING = "[Service]\nDelegate=cpu cpuset io memory pids\n"
#: A backstop, never a verdict: a command that can't answer is a failure.
TIMEOUT_SECONDS = 60

#: Runs argv with this standard input and returns (exit status, output).
Runner = Callable[[list[str], str], tuple[int, str]]


def _run(argv: list[str], text: str) -> tuple[int, str]:
    try:
        done = subprocess.run(argv, input=text, capture_output=True, text=True, errors="replace",
                              check=False, timeout=TIMEOUT_SECONDS)
    except (OSError, subprocess.TimeoutExpired) as exc:
        return 124, str(exc)
    return done.returncode, (done.stdout + done.stderr).strip()


def delegate(uid: int, user: str, environ: Mapping[str, str], run: Runner = _run,
             cgroups: Path = Path("/sys/fs/cgroup")) -> int:
    """Give the user's manager the cpuset controller. 0 only when it has it."""
    if environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        print("ci_runner_cpuset: not a GitHub-hosted runner; nothing changed. This would end "
              "everything your login runs.", file=sys.stderr)
        return 2
    path = cgroups / f"user.slice/user-{uid}.slice/user@{uid}.service/cgroup.controllers"

    def controllers() -> list[str]:
        return path.read_text(encoding="utf-8").split() if path.is_file() else []

    print(f"before: {' '.join(controllers()) or 'no user manager'}", flush=True)
    if "cpuset" not in controllers():
        for argv, text in (
            (["mkdir", "-p", str(Path(DROP_IN).parent)], ""),
            (["tee", DROP_IN], SETTING),
            (["systemctl", "daemon-reload"], ""),
            (["loginctl", "enable-linger", user], ""),
            (["systemctl", "restart", f"user@{uid}.service"], ""),
        ):
            code, said = run(["sudo", "-n", *argv], text)
            print(f"sudo -n {' '.join(argv)}: exit {code}" + (f": {said}" if code else ""), flush=True)
            if code:
                print(f"::error title=no cpuset controller::{argv[0]} failed: {said}")
                return 1
    print(f"after: {' '.join(controllers()) or 'no user manager'}", flush=True)
    if "cpuset" not in controllers():
        print("::error title=no cpuset controller::the user manager still has no cpuset; the steps "
              "that need a hard CPU pin cannot run on this runner")
        return 1
    return 0


if __name__ == "__main__":
    import pwd
    sys.exit(delegate(os.getuid(), pwd.getpwuid(os.getuid()).pw_name, os.environ))
