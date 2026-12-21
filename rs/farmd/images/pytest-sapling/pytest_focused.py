#!/usr/bin/env python3
"""Fixed offline pytest runner for a farm profile (#3188).

Arguments come from the profile's argv, never from the bundle:

    pytest-focused [-k EXPRESSION] TARGET [TARGET ...]

A target is a path or node id under `/checkout`, and `-k` is the one
option the runner passes through, so the bundle can't choose the
command or reach a network the profile didn't give it. That's an
argv boundary, not a code one. Pytest loads the checkout's
`conftest.py` and its ini `addopts` by design — a conftest may
deselect quarantined cases, and `addopts = -p something` reaches
pluggy — so job code stays trusted code, and the deselected count
exists precisely because collection isn't the runner's alone.

The runner's whole job past that is refusing to manufacture evidence.
A suite that skips itself because `sl` is missing looks exactly like
a green run in a result file that only carries an exit code, so a
missing or broken binary, a malformed machine identity, zero JUnit
tests, and any skip at all each refuse by name as unevaluated. When
pytest ran and left readable JUnit, counts land in `out/result.txt`
beside the toolchain whether the run passed or not. A refusal before
the run, and unreadable JUnit after one, write the result and log but
no counts, and a pre-run refusal leaves `out/junit.xml` absent rather
than inventing one.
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

    The JUnit total keeps its own name, because it isn't collection:
    a filter leaves it below the collected figure, while one failing
    test beside its teardown error leaves two JUnit rows for one
    collected test, so no arithmetic on deselection repairs it into
    the other number. Deselection itself comes only from the first
    anchored collection line, which pytest prints before any test
    runs. Captured test output later in the log can print anything,
    including that line, and it isn't evidence. Quarantined cases a
    conftest deselects land on the real line too.

    Raises `OSError`, `ET.ParseError`, or `ValueError` for a record
    that isn't coherent JUnit; `run_evidence` turns that into the
    named refusal.
    """
    root = ET.parse(junit).getroot()
    if root.tag == "testsuite":
        suites = [root]
    elif root.tag == "testsuites":
        suites = list(root.iter("testsuite"))
    else:
        raise ValueError(f"root is {root.tag!r}, want JUnit testsuites")
    if not suites:
        raise ValueError("no testsuite in the JUnit")
    total = {"tests": 0, "failures": 0, "errors": 0, "skipped": 0}
    for suite in suites:
        for key in total:
            raw = suite.get(key)
            if raw is None:
                raise ValueError(f"a testsuite carries no {key} count")
            value = int(raw)
            if value < 0:
                raise ValueError(f"a testsuite carries {key}={value}")
            total[key] += value
    outcomes = total["failures"] + total["errors"] + total["skipped"]
    if outcomes > total["tests"]:
        raise ValueError(f"{outcomes} outcomes beside {total['tests']} JUnit tests")
    line = re.search(r"(?m)^collecting \.\.\. collected \d+ items?\b.*$", log)
    named = re.search(r" / (\d+) deselected\b", line.group(0)) if line else None
    return {
        "junit_tests": total["tests"],
        "passed": total["tests"] - outcomes,
        "failed": total["failures"],
        "errors": total["errors"],
        "skipped": total["skipped"],
        "deselected": int(named.group(1)) if named else 0,
    }


def verdict(got: dict[str, int], pytest_rc: int) -> tuple[int, str | None]:
    """Unevaluated beats red, and red beats nothing.

    Zero JUnit tests and any skip refuse whatever pytest said,
    because both mean the suite somebody asked for wasn't the suite
    that ran. Zero keys on JUnit rather than the collection line, and
    that cuts both ways: a filter that deselects everything still
    refuses, while a collection error, which collects nothing but
    leaves one JUnit error row, keeps pytest's own red code. A plain
    failure keeps that code too, since it's real evidence and
    shouldn't be dressed up as a runner problem — except where the
    two records disagree, where taking the greener one would be
    exactly the evidence this runner exists not to manufacture.
    """
    if got["junit_tests"] == 0:
        return EXIT_ZERO_COLLECTED, "REFUSED unevaluated: zero JUnit tests (nothing selected ran)"
    if got["skipped"]:
        return (
            EXIT_SKIPPED,
            f"REFUSED unevaluated: {got['skipped']} skipped test(s) present "
            "(a suite that skips for a missing tool isn't coverage, and an "
            "expected failure lands in the same JUnit count)",
        )
    if pytest_rc == 0 and (got["failed"] or got["errors"]):
        return (
            EXIT_NO_JUNIT,
            "REFUSED unevaluated: the JUnit disagrees with pytest, which "
            f"exited 0 beside {got['failed']} failure(s) and {got['errors']} error(s)",
        )
    return pytest_rc, None


def run_evidence(junit: pathlib.Path, log: pathlib.Path, pytest_rc: int) -> tuple[int, list[str]]:
    """One finished run judged into result lines, never a traceback.

    A disk that filled, or a process killed mid-write, leaves an empty
    or truncated JUnit file: present, and worth nothing. That's the
    named refusal, with the result still written by the caller, rather
    than a crash farmd can only read as a failed job with no outputs.
    """
    if not junit.is_file():
        return EXIT_NO_JUNIT, [
            f"REFUSED unevaluated: pytest exited {pytest_rc} and wrote no JUnit"
        ]
    try:
        text = log.read_text(errors="replace")
    except OSError as exc:
        return EXIT_NO_JUNIT, [
            f"REFUSED unevaluated: pytest exited {pytest_rc} and the log can't be read ({exc})"
        ]
    try:
        got = counts(junit, text)
    except (OSError, ET.ParseError, ValueError) as exc:
        return EXIT_NO_JUNIT, [
            f"REFUSED unevaluated: pytest exited {pytest_rc} and left unreadable JUnit ({exc})"
        ]
    lines = ["COUNTS " + " ".join(f"{k}={got[k]}" for k in got) + f" pytest_rc={pytest_rc}"]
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

    Farmd's shape, mirrored rather than approximated: 32 lowercase
    hex digits and an optional newline, nothing else. The pinned base
    is empty, so anything non-empty reaches here only through the
    grant today, but a future image that baked a shared name should
    refuse instead of running every worker under it. Shape can't
    prove provenance, though — a well-formed baked id would pass this
    check, and only the bake's own terms can rule that one out.
    """
    try:
        value = path.read_bytes()
    except OSError as exc:
        return f"REFUSED unevaluated: {path} can't be read ({exc})"
    if not value:
        return (
            f"REFUSED unevaluated: {path} is empty; the profile didn't name "
            'the executor\'s "host_machine_id": true, or the image baked no mountpoint'
        )
    if not re.fullmatch(rb"[0-9a-f]{32}\n?", value):
        return (
            f"REFUSED unevaluated: {path} isn't 32 lowercase hex digits with an "
            "optional newline (the value isn't reported), so it isn't a host "
            "identity this runner will run under"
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


def version_line(argv: list[str], env: dict[str, str]) -> str:
    """One toolchain version, or `ValueError` where it won't answer.

    `shutil.which` proves a name resolves, not that the binary runs,
    and a present but broken `sl` would otherwise surface as a suite
    full of fixture failures rather than the missing-binary refusal.
    """
    try:
        done = subprocess.run(argv, capture_output=True, text=True, env=env, check=False)
    except OSError as exc:
        raise ValueError(f"{argv[0]} can't run ({exc})") from exc
    lines = (done.stdout or done.stderr).strip().splitlines()
    if done.returncode != 0:
        detail = f": {lines[0]}" if lines else ""
        raise ValueError(f"{' '.join(argv)} exited {done.returncode}{detail}")
    if not lines:
        raise ValueError(f"{' '.join(argv)} printed no version")
    return lines[0]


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
    try:
        for argv_version in (
            [sys.executable, "-m", "pytest", "--version"],
            ["sl", "--version"],
            ["git", "--version"],
        ):
            lines.append(version_line(argv_version, env))
    except ValueError as exc:
        lines.append(f"REFUSED unevaluated: broken required binary: {exc}")
        (out / "pytest.log").write_text("")
        return finish(EXIT_MISSING_BINARY)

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
    code, evidence = run_evidence(junit, out / "pytest.log", done.returncode)
    lines.extend(evidence)
    return finish(code)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
