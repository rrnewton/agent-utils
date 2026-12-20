#!/usr/bin/env python3
"""Fixed offline pytest runner for a farm profile (#3188).

Arguments come from the profile's argv, never from the bundle:

    pytest-focused [-k EXPRESSION] TARGET [TARGET ...]

A target is a path or node id under `/checkout`, and `-k` is the one
option the runner passes through. That's the whole argv boundary, and
it isn't a boundary over what pytest loads: the checkout's
`conftest.py` and its ini `addopts` run by design, so trusted job
code can add a plugin, widen its own options, and deselect cases a
profile named. A bundle can't choose the command or reach a network
the profile didn't give it.

The runner's whole job past that is refusing to manufacture evidence.
A suite that skips itself because `sl` is missing looks exactly like
a green run in a result file that only carries an exit code, so a
missing binary, a machine identity that isn't 32 lowercase hex
digits, an empty JUnit, any skip at all, and a record the runner can't read each refuse by name as
unevaluated. Counts land in `out/result.txt` beside the toolchain on
every run whose record reads at all, whether it passed or not.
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
EXIT_ZERO_JUNIT_TESTS = 79
EXIT_SKIPPED = 80
EXIT_BAD_RECORD = 81
EXIT_NO_MACHINE_ID = 82
EXIT_BAD_ARGV = 83

# Pytest's collection line, whole and anchored. It reads "collecting
# ... collected 36 items / 2 deselected / 34 selected", loses the
# prefix under an ini addopts of -q, and carries "/ 1 error" or
# "/ 1 skipped" where collection itself didn't finish clean.
COLLECTION_LINE = re.compile(
    r"^(?:collecting \.\.\. )?collected (\d+) items?((?: / \d+ [a-z]+)*)\r?$",
    re.MULTILINE,
)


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
    """Collection from the log, outcomes from JUnit, neither renamed.

    JUnit's `tests` isn't a collected count and can't be repaired into
    one. Deselected cases aren't in it, while a teardown error adds a
    testcase of its own, so `tests + deselected` overstates one run
    for the same reason it understates another. The counts therefore
    carry `collected` and `deselected` from pytest's collection line
    beside `junit_tests` under its own name. The first line that
    matches whole is pytest's, because it writes that line before any
    case runs, while captured output printing one of its own only
    reaches the log afterwards. Quarantined cases a conftest deselects
    land in `deselected` too, which is the point of counting it.

    A record that isn't there in a shape pytest writes raises
    `ValueError` here and refuses by name in `judge_record`, rather
    than defaulting its missing pieces to zero.
    """
    try:
        root = ET.parse(junit).getroot()
    except ET.ParseError as exc:
        raise ValueError(f"JUnit isn't well-formed XML ({exc})") from exc
    suites = [root] if root.tag == "testsuite" else list(root.iter("testsuite"))
    if not suites:
        raise ValueError("JUnit holds no testsuite")
    total = dict.fromkeys(("tests", "failures", "errors", "skipped"), 0)
    for suite in suites:
        row: dict[str, int] = {}
        for key in total:
            raw = suite.get(key)
            if raw is None:
                raise ValueError(f"JUnit testsuite doesn't carry {key}")
            try:
                row[key] = int(raw)
            except ValueError:
                raise ValueError(f"JUnit {key}={raw!r} isn't an integer") from None
            if row[key] < 0:
                raise ValueError(f"JUnit {key}={row[key]} is negative")
        if row["failures"] + row["errors"] + row["skipped"] > row["tests"]:
            raise ValueError(
                f"JUnit failures, errors and skipped come to more than its {row['tests']} tests"
            )
        for key in total:
            total[key] += row[key]
    line = COLLECTION_LINE.search(log)
    if line is None:
        raise ValueError(
            "the pytest log holds no collection line, so how much ran "
            "can't be read from it (an ini addopts that suppresses it does this)"
        )
    deselected = re.search(r" / (\d+) deselected\b", line.group(2))
    return {
        "collected": int(line.group(1)),
        "junit_tests": total["tests"],
        "passed": total["tests"] - total["failures"] - total["errors"] - total["skipped"],
        "failed": total["failures"],
        "errors": total["errors"],
        "skipped": total["skipped"],
        "deselected": int(deselected.group(1)) if deselected else 0,
    }


def verdict(got: dict[str, int], pytest_rc: int) -> tuple[int, str | None]:
    """Unevaluated beats red, and red beats nothing.

    An empty JUnit and any skip refuse whatever pytest said, because
    both mean the suite somebody asked for wasn't the suite that ran.
    The zero keys on JUnit rather than collection, since a filter can
    deselect every case pytest collected and that run judged nothing.
    A green exit beside failures or errors in the JUnit refuses too,
    because a runner that cross-checks two records shouldn't quietly
    keep the greener one. A plain failure keeps pytest's own exit
    code, since that one is real evidence and shouldn't be dressed up
    as a runner problem.
    """
    if got["junit_tests"] == 0:
        return (
            EXIT_ZERO_JUNIT_TESTS,
            "REFUSED unevaluated: zero tests in the JUnit, so nothing selected ran",
        )
    if got["skipped"]:
        return (
            EXIT_SKIPPED,
            f"REFUSED unevaluated: {got['skipped']} skipped test(s) present "
            "(a suite that skips for a missing tool isn't coverage)",
        )
    if pytest_rc == 0 and (got["failed"] or got["errors"]):
        return (
            EXIT_BAD_RECORD,
            f"REFUSED unevaluated: pytest exited 0 but the JUnit carries "
            f"{got['failed']} failed and {got['errors']} error(s), "
            "so the records disagree",
        )
    return pytest_rc, None


def judge_record(junit: pathlib.Path, log: str, pytest_rc: int) -> tuple[int, list[str]]:
    """The run's record as an exit code and its lines in the result.

    The disk-full or killed-mid-write case lands here. An absent,
    empty, or truncated JUnit refuses by name at 81 with the result
    still written, instead of leaving a traceback and no `result.txt`
    for farmd to report as missing output.
    """
    if not junit.is_file():
        return EXIT_BAD_RECORD, [
            f"REFUSED unevaluated: pytest wrote no JUnit pytest_rc={pytest_rc}"
        ]
    try:
        got = counts(junit, log)
    except (OSError, ValueError) as exc:
        return EXIT_BAD_RECORD, [
            f"REFUSED unevaluated: pytest's record isn't readable: {exc} "
            f"pytest_rc={pytest_rc}"
        ]
    lines = [
        "COUNTS " + " ".join(f"{key}={got[key]}" for key in got) + f" pytest_rc={pytest_rc}"
    ]
    code, refusal = verdict(got, pytest_rc)
    if refusal is not None:
        lines.append(refusal)
    return code, lines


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
    """Whether the container got a host identity, without reporting it.

    The shape is farmd's own probe, mirrored: 32 lowercase hex digits
    and an optional newline, nothing else. Non-empty isn't enough,
    because a placeholder like `synthetic-shared-id` baked into a
    future image would otherwise run under a name every worker
    shares, which is the failure the grant exists to avoid. The
    mirror has a limit worth naming, though: a baked id that already
    has the systemd shape looks exactly like the host's file from
    inside the container, so this catches placeholders and malformed
    bytes, while keeping synthetic ids out of images stays with the
    recipe and whoever bakes it.
    """
    try:
        with path.open("rb") as handle:
            # Bounded, on the probe's treatment: 33 bytes is a whole
            # identity, and anything much larger isn't one.
            value = handle.read(65)
    except OSError as exc:
        return f"REFUSED unevaluated: {path} can't be read ({exc})"
    if not value:
        return (
            f"REFUSED unevaluated: {path} is empty; the profile didn't name "
            'the executor\'s "host_machine_id": true, or the image baked no mountpoint'
        )
    digits = value.removesuffix(b"\n")
    if len(digits) != 32 or any(c not in b"0123456789abcdef" for c in digits):
        held = "at least 65 bytes" if len(value) == 65 else f"{len(value)} bytes"
        return (
            f"REFUSED unevaluated: {path} holds {held}, want 32 lowercase hex "
            "digits and an optional newline (the value isn't reported); a "
            "placeholder baked into the image isn't a host identity, so the "
            'profile needs the executor\'s "host_machine_id": true'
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
        # The command line comes after an ini addopts, so this keeps
        # escape codes out of the collection line the counts read.
        "--color=no",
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
    try:
        log_text = (out / "pytest.log").read_text(errors="replace")
    except OSError:
        log_text = ""
    code, record = judge_record(junit, log_text, done.returncode)
    lines.extend(record)
    return finish(code)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
