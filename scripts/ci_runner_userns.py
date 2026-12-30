#!/usr/bin/env python3
"""Let a hosted job's disposable runner create the user namespaces its steps need (#3460).

Some validation steps can't pass on a runner that refuses unprivileged user namespaces: the
standalone wrkslots check and the wrkslotsd library tests refuse without one, and the 22
namespace shards take the host shape on a refusing runner until #2685 slice 2 removes that
fallback. A probe on 2026-12-25 found the refusal on the hosted image
`ubuntu26/20261214.36.1` (kernel 7.0.0-1024-azure): `kernel.apparmor_restrict_unprivileged_userns`
was 1 and the shards' own `unshare` failed with "write failed /proc/self/uid_map: Operation not
permitted", and `sudo -n sysctl -w kernel.apparmor_restrict_unprivileged_userns=0` made the same
command succeed. That is one image on one day, and no real shard had run on it.

A hosted job that chooses any step labelled `needs-user-namespace` runs this first.
`ci_plan.py` and `nightly_partition.py` decide that from the plan. MSRV tests ask per crate
shard. The minimum-Python matrix shards the whole tree, including namespace cases, so it
runs this before pytest on every runner. The script

  * prints the runner image, the kernel and the sysctl before and after, in the log and the job
    summary;
  * changes nothing when the key is absent (no such AppArmor setting is visible here) or already
    0;
  * otherwise writes 0 with `sudo -n sysctl -w`, which is the only command it can build and all
    it ever runs against the runner's settings, reads the value back, and exits 1 when the write
    fails, times out, or doesn't read back as 0; and
  * then runs the shards' own namespace command once and prints the uid and gid maps inside it.
    A probe that fails or can't answer fails the job too: a job chosen because its steps need a
    namespace must not go green on a runner that has none, whatever policy (this key, a
    `max_user_namespaces` of 0, a seccomp or AppArmor profile) is refusing it, and a timeout is
    no result, never a pass.

The maps it prints are the probe's, from its own namespace; no shard prints them.

Run anywhere else it either finds no such key (and prints that) or its `sudo -n` fails and it
says so; don't.
"""

from __future__ import annotations

import os
import subprocess
import sys
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import TextIO

KEY = "kernel.apparmor_restrict_unprivileged_userns"
PROC_PATH = Path("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
#: The command the shards run first, with a payload that reads the maps they will prove.
NAMESPACE_PROBE = (
    "unshare", "--user", "--map-root-user", "--pid", "--fork", "--mount-proc",
    "sh", "-c", "id -u; id -g; echo 'uid_map:'; cat /proc/self/uid_map; "
                "echo 'gid_map:'; cat /proc/self/gid_map",
)
#: A backstop, never a verdict: a command that can't answer is a failure (owner rule 346).
TIMEOUT_SECONDS = 60
NO_ANSWER = 124

#: Runs argv and returns (exit status, output). Injected so every branch is testable off a runner.
Runner = Callable[[list[str]], tuple[int, str]]


def _run(argv: list[str]) -> tuple[int, str]:
    try:
        done = subprocess.run(argv, capture_output=True, text=True, errors="replace",
                              check=False, timeout=TIMEOUT_SECONDS)
    except subprocess.TimeoutExpired:
        return NO_ANSWER, f"no answer within {TIMEOUT_SECONDS}s"
    except OSError as exc:
        return 127, f"could not start {argv[0]}: {exc}"
    return done.returncode, (done.stdout + done.stderr).strip()


def _read(proc: Path) -> str | None:
    """The sysctl's text, or None when this kernel has no such key.

    Any other failure to read it (permission, a directory, bytes that aren't text) is raised: a
    value that can't be read is not "absent".
    """
    try:
        return proc.read_text(encoding="utf-8").strip()
    except FileNotFoundError:
        return None


def relax(proc: Path, run: Runner, out: TextIO, summary: TextIO | None,
          environ: Mapping[str, str]) -> int:
    """Apply the setting if it is needed, then prove a namespace can be made. 0 only if so."""
    lines: list[str] = []

    def say(text: str) -> None:
        lines.append(text)
        print(text, file=out, flush=True)

    def fail(title: str, message: str) -> int:
        print(f"::error title={title}::{message}", file=out, flush=True)
        lines.append(f"ERROR: {message}")
        write_summary()
        return 1

    def write_summary() -> None:
        if summary is not None:
            print("### user namespaces on this runner\n", file=summary)
            print("\n".join(f"- {line}" for line in lines), file=summary)

    image = f"{environ.get('ImageOS', 'unknown')}/{environ.get('ImageVersion', 'unknown')}"
    say(f"runner image {image}, kernel {os.uname().release}")
    try:
        before = _read(proc)
    except (OSError, UnicodeDecodeError) as exc:
        return fail("user namespace setting unreadable", f"could not read {proc}: {exc}")
    say(f"before: {KEY} = {'absent' if before is None else before}")
    applied = True
    if before is None:
        say("the key is absent (no such AppArmor setting is visible here); nothing to apply")
    elif before == "0":
        say("already 0; nothing to apply")
    else:
        code, text = run(["sudo", "-n", "sysctl", "-w", f"{KEY}=0"])
        say(f"sudo -n sysctl -w {KEY}=0: exit {code}" + (f": {text}" if text else ""))
        applied = code == 0
    try:
        after = _read(proc)
    except (OSError, UnicodeDecodeError) as exc:
        say(f"could not read {proc} after the attempt: {exc}")
        return fail("user namespace setting unreadable", f"could not read {proc} afterwards")
    say(f"after: {KEY} = {'absent' if after is None else after}")
    if before is not None and (not applied or after != "0"):
        return fail("user namespaces stay restricted",
                    f"could not set {KEY} to 0 (it reads {after!r} after the attempt); the steps "
                    "that need a user namespace cannot run on this runner")
    code, text = run(list(NAMESPACE_PROBE))
    shown = text.replace("\n", "\n    ")
    say(f"namespace probe (the shards' own command): exit {code}"
        + (f"\n    {shown}" if text else ""))
    if code != 0:
        verdict = "gave no answer" if code == NO_ANSWER else f"failed (exit {code})"
        return fail("user namespace probe failed",
                    f"the shards' own unshare command {verdict} on this runner; the steps that "
                    "need a user namespace cannot run here")
    write_summary()
    return 0


def main(argv: list[str]) -> int:
    if argv:
        print("usage: ci_runner_userns.py   (no arguments)", file=sys.stderr)
        return 2
    path = os.environ.get("GITHUB_STEP_SUMMARY")
    if path:
        with open(path, "a", encoding="utf-8") as summary:
            return relax(PROC_PATH, _run, sys.stdout, summary, os.environ)
    return relax(PROC_PATH, _run, sys.stdout, None, os.environ)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
