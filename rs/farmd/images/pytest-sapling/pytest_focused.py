#!/usr/bin/env python3
"""Fixed offline pytest runner for a farm profile (#3188).

Arguments come from the profile's argv, never from the bundle:

    pytest-focused [-k EXPRESSION] TARGET [TARGET ...]

A target is a path or node id under `/checkout`, and `-k` is the one
option the runner passes through. A bundle can therefore carry any
tree, but it can't choose the command, add a plugin, widen the
options, or reach a network the profile didn't give it.

The runner's whole job past that is refusing to manufacture evidence.
A suite that skips itself because `sl` is missing looks exactly like
a green run in a result file that only carries an exit code, so a
missing binary, an empty machine identity, zero collected tests, and
any skip at all each refuse by name as unevaluated. Counts land in
`out/result.txt` beside the toolchain, whether the run passed or not.
"""

from __future__ import annotations

import hashlib
import os
import pathlib
import re
import shutil
import subprocess
import sys
import xml.etree.ElementTree as ET

PREFIX = pathlib.Path("/opt/pytest-sapling")
CHECKOUT = pathlib.Path("/checkout")
WORK = pathlib.Path("/work")
REQUIRED = ("sl", "git")

EXIT_MISSING_BINARY = 78
EXIT_ZERO_COLLECTED = 79
EXIT_SKIPPED = 80
EXIT_NO_JUNIT = 81
EXIT_NO_MACHINE_ID = 82
EXIT_BAD_ARGV = 83


def parse_argv(argv: list[str]) -> tuple[str | None, list[str]]:
    """The profile's terms, judged before anything runs."""
    expression: str | None = None
    rest = list(argv)
    if rest[:1] == ["-k"]:
        if len(rest) < 2 or not rest[1]:
            raise ValueError("-k needs an expression")
        expression, rest = rest[1], rest[2:]
    if not rest:
        raise ValueError("no test target named")
    for target in rest:
        path = target.split("::", 1)[0]
        if (
            not path
            or target.startswith("-")
            or "\0" in target
            or pathlib.PurePosixPath(path).is_absolute()
            or ".." in pathlib.PurePosixPath(path).parts
        ):
            raise ValueError(
                f"{target!r} isn't a relative target under the checkout "
                "(options other than one leading -k aren't the profile's to pass)"
            )
    return expression, rest


def counts(junit: pathlib.Path, log: str) -> dict[str, int]:
    """JUnit's counts, plus deselection, which JUnit doesn't carry.

    A filter that deselected most of a suite is ordinary, and it's
    also exactly the number a reader needs beside `collected`, so it
    comes out of pytest's own summary line rather than staying
    invisible. Quarantined cases a conftest deselects land here too.
    """
    root = ET.parse(junit).getroot()
    suites = [root] if root.tag == "testsuite" else list(root.iter("testsuite"))
    total = {
        key: sum(int(suite.get(key, "0")) for suite in suites)
        for key in ("tests", "failures", "errors", "skipped")
    }
    deselected = [int(n) for n in re.findall(r"(\d+) deselected", log)]
    return {
        "collected": total["tests"],
        "passed": total["tests"] - total["failures"] - total["errors"] - total["skipped"],
        "failed": total["failures"],
        "errors": total["errors"],
        "skipped": total["skipped"],
        "deselected": deselected[-1] if deselected else 0,
    }


def verdict(got: dict[str, int], pytest_rc: int) -> tuple[int, str | None]:
    """Unevaluated beats red, and red beats nothing.

    Zero collected and any skip refuse whatever pytest said, because
    both mean the suite somebody asked for wasn't the suite that ran.
    A plain failure keeps pytest's own exit code, since that one is
    real evidence and shouldn't be dressed up as a runner problem.
    """
    if got["collected"] == 0:
        return EXIT_ZERO_COLLECTED, "REFUSED unevaluated: zero tests collected"
    if got["skipped"]:
        return (
            EXIT_SKIPPED,
            f"REFUSED unevaluated: {got['skipped']} skipped test(s) present "
            "(a suite that skips for a missing tool isn't coverage)",
        )
    return pytest_rc, None


def checkout_target(target: str) -> str:
    """One profile target as the absolute path pytest is given.

    The suite runs with `/work` as its directory, not the checkout,
    and the first real farm job is why. Sapling sniffs the repository
    it's standing in before it honours the path it was given, so
    `sl init /work/.../backing` from inside a read-only git checkout
    tried to create `/checkout/.git/sl` and aborted, failing 28 of
    33 salvage cases that had nothing wrong with them. A checkout
    without `.git`, which is what the transient proof used, never
    showed it.
    """
    path, sep, node = target.partition("::")
    return str(CHECKOUT / path) + (sep + node if sep else "")


def machine_id_refusal(path: pathlib.Path) -> str | None:
    """Whether the container got a host identity, without reporting it."""
    try:
        value = path.read_bytes()
    except OSError as exc:
        return f"REFUSED unevaluated: {path} can't be read ({exc})"
    if not value.strip():
        return (
            f"REFUSED unevaluated: {path} is empty; the profile didn't name "
            'the executor\'s "host_machine_id": true, or the image baked no mountpoint'
        )
    return None


def environment(work: pathlib.Path) -> dict[str, str]:
    """What the suite runs under, fixed here rather than in a profile.

    `TESTTMP` and `SL_REPO_IDENTITY=hg` are the declared conditions
    of this image, not a detail to leave to whoever writes the next
    profile. Public Sapling offers only its `sl` repo identity
    outside its test mode, so `sl init` makes `.sl`, while suites
    that mimic a real internal checkout look for `.hg` and `hgrc`.
    `TESTTMP` is that test mode, and it may change more than the dot
    directory, which is why the terms say so in words and the result
    file names it on every run.
    """
    return {
        "HOME": str(work / "home"),
        "TMPDIR": str(work / "tmp"),
        "TESTTMP": str(work / "testtmp"),
        "SL_REPO_IDENTITY": "hg",
        "PYTHONPATH": str(PREFIX / "site"),
        # The checkout is read-only, so a bytecode cache has nowhere
        # to go and shouldn't be attempted beside every module.
        "PYTHONDONTWRITEBYTECODE": "1",
        "PATH": os.pathsep.join(
            [
                str(PREFIX / "sapling"),
                str(PREFIX / "site" / "bin"),
                "/usr/local/sbin",
                "/usr/local/bin",
                "/usr/sbin",
                "/usr/bin",
                "/sbin",
                "/bin",
            ]
        ),
    }


def _version(argv: list[str], env: dict[str, str]) -> str:
    try:
        done = subprocess.run(argv, capture_output=True, text=True, env=env, check=False)
    except OSError as exc:
        return f"{argv[0]}: {exc}"
    lines = (done.stdout or done.stderr).strip().splitlines()
    return lines[0] if lines else f"{argv[0]}: no version output"


def main(argv: list[str]) -> int:
    out = WORK / "out"
    for directory in (out, WORK / "home", WORK / "tmp", WORK / "testtmp"):
        directory.mkdir(parents=True, exist_ok=True)
    result = out / "result.txt"
    lines: list[str] = []

    def finish(code: int) -> int:
        lines.append(f"runner_rc={code}")
        result.write_text("\n".join(lines) + "\n")
        print("\n".join(lines), flush=True)
        return code

    env = dict(os.environ)
    env.update(environment(WORK))
    manifest = PREFIX / "inputs.json"
    lines.append(
        "inputs_manifest_sha256="
        + (hashlib.sha256(manifest.read_bytes()).hexdigest() if manifest.is_file() else "absent")
    )
    lines.append(f"python {sys.version.split()[0]}")
    lines.append("TESTTMP=/work/testtmp SL_REPO_IDENTITY=hg (Sapling test mode, declared)")
    head = CHECKOUT / ".git" / "HEAD"
    lines.append(
        "checkout_head=" + (head.read_text().strip() if head.is_file() else "unknown")
    )

    try:
        expression, targets = parse_argv(argv)
    except ValueError as exc:
        lines.append(f"REFUSED unevaluated: {exc}")
        (out / "pytest.log").write_text("")
        return finish(EXIT_BAD_ARGV)
    lines.append(f"targets={' '.join(targets)}")
    if expression is not None:
        lines.append(f"filter=-k {expression}")
    absent = [t for t in targets if not (CHECKOUT / t.split("::", 1)[0]).exists()]
    if absent:
        lines.append(f"REFUSED unevaluated: target not in the checkout: {', '.join(absent)}")
        (out / "pytest.log").write_text("")
        return finish(EXIT_BAD_ARGV)

    missing = [c for c in REQUIRED if shutil.which(c, path=env["PATH"]) is None]
    if missing:
        lines.append(f"REFUSED unevaluated: missing required binary: {', '.join(missing)}")
        (out / "pytest.log").write_text("")
        return finish(EXIT_MISSING_BINARY)
    refusal = machine_id_refusal(pathlib.Path("/etc/machine-id"))
    if refusal is not None:
        lines.append(refusal)
        (out / "pytest.log").write_text("")
        return finish(EXIT_NO_MACHINE_ID)
    lines.append("host_machine_id=present (the value isn't reported)")
    for argv_version in (
        [sys.executable, "-m", "pytest", "--version"],
        ["sl", "--version"],
        ["git", "--version"],
    ):
        lines.append(_version(argv_version, env))

    junit = out / "junit.xml"
    command = [
        sys.executable,
        "-m",
        "pytest",
        "-rs",
        "-v",
        "-p",
        "no:cacheprovider",
        f"--junitxml={junit}",
        f"--basetemp={WORK / 'pytest-tmp'}",
    ]
    if expression is not None:
        command += ["-k", expression]
    command += [checkout_target(t) for t in targets]
    lines.append("+ " + " ".join(command))
    with (out / "pytest.log").open("w") as log:
        done = subprocess.run(
            command, cwd=WORK, env=env, stdout=log, stderr=subprocess.STDOUT, check=False
        )
    if not junit.is_file():
        lines.append(f"REFUSED unevaluated: pytest exited {done.returncode} and wrote no JUnit")
        return finish(EXIT_NO_JUNIT)
    got = counts(junit, (out / "pytest.log").read_text(errors="replace"))
    lines.append(
        "COUNTS " + " ".join(f"{k}={got[k]}" for k in got) + f" pytest_rc={done.returncode}"
    )
    code, refusal = verdict(got, done.returncode)
    if refusal is not None:
        lines.append(refusal)
    return finish(code)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
