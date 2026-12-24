"""The Rust-only meter and functional smoke contracts.

#542 rust-primary-rust-only-check owns the meter, and #3427
rust-only-smoke-cli adds the smoke's command line and its
known-answer assertions, driven here by scripted fakes.
"""

from __future__ import annotations

import json
import os
import shlex
import shutil
import subprocess
import sys
from pathlib import Path

import pytest


AU_ROOT = Path(__file__).resolve().parents[2]


def test_rust_only_self_test_passes() -> None:
    result = subprocess.run(
        [sys.executable, "scripts/check_rust_only.py", "--self-test"],
        cwd=AU_ROOT,
        capture_output=True,
        text=True,
        check=False,
        timeout=120,
    )
    assert result.returncode == 0, result.stderr
    assert "PASSED" in result.stdout


SMOKE = AU_ROOT / "validation" / "rust-only" / "smoke.sh"
FIXTURES = AU_ROOT / "validation" / "rust-only" / "fixtures"
CORE_TOOLS = ("mktemp", "rm", "mkdir", "cp", "cmp", "grep", "head", "date", "cat")
# Walked rather than listed, so a fixture somebody adds tomorrow
# can't slip past the smoke's refusal list the way four of the nine
# already there did.
FIXTURE_FILES = tuple(
    sorted(
        path.relative_to(FIXTURES).as_posix()
        for path in FIXTURES.rglob("*")
        if path.is_file()
    )
)

def _echo(text: str) -> str:
    return f"echo {shlex.quote(text)}\n"


def _json(value: object) -> str:
    return _echo(json.dumps(value))


def _case(*arms: tuple[str, str]) -> str:
    body = " ".join(f"{pattern}) {command.strip()} ;;" for pattern, command in arms)
    return f'case "$*" in {body} esac\n'


FAKES: dict[str, str] = {
    "dagrun": "mkdir -p out\nprintf 'one\\ntwo\\nthree\\n' > out/three.txt\n",
    "cpuset-alloc": _case(
        ("run*", "printf ran > ran.txt"),
        ("status*", _json({"held_count": 0})),
    ),
    "tick-hub": _echo('ACTION: backlog-triage count=42 title="backlog"'),
    "pr-landing-planner": _json(
        {
            "edges": [{"a": 987, "b": 942, "paths": ["src/shared.rs"]}],
            "nodes": [{"pr": 1043}, {"pr": 942, "action": "refire-stale-gate"}],
        }
    ),
    "agentctl": _case(
        ("*capabilities*", _json({"interactive": "herdr", "harnesses": ["muse"]})),
        ("*list*", _echo("[]")),
        ("*post*", _json({"outcome": "stored"})),
        ("*deliver*", _echo("Review done")),
    ),
    "agent-teams": _case(
        ("*init*", _echo("declared team smoke-team on node (path)")),
        ("*", _echo("check: OK")),
    ),
    "agent-usage": _case(
        ("path*", 'echo "$AGENT_USAGE_DIR"'),
        ("*", _json({"provider": "claude", "label": "Current session"})),
    ),
    "gh-paced": _case(
        ("*merge*", _json({"class": "write"})), ("*", _json({"class": "read"}))
    ),
    "herdr-run": _case(("check*", _echo("ALLOWED: program=git subcommand=status"))),
    "wrkslotsd": _case(
        ("doctor*", _json({"findings": [], "slot": "slot-a"})),
        ("*", _json({"slot": "slot-a"})),
    ),
    "wrkvizd": _json({"agents": 1, "phases": 1, "events": 1}),
    "dirsize": _json({"bytes": 8, "files": 2, "dirs": 2, "incomplete": False}),
    "herdr-agent": _echo("help"),
}

class Smoke:
    """One fake binary directory, a Python-free PATH, and the smoke run."""

    def __init__(self, root: Path) -> None:
        self.root = root
        self.bin = root / "bin"
        self.tools = root / "tools"
        self.bin.mkdir(parents=True)
        self.tools.mkdir()
        (root / "t").mkdir()
        for tool in CORE_TOOLS:
            found = shutil.which(tool)
            assert found is not None, tool
            (self.tools / tool).symlink_to(found)
        for name, body in FAKES.items():
            self.fake(name, body)

    def fake(self, name: str, body: str) -> None:
        path = self.bin / name
        path.write_text("#!/bin/sh\n" + body)
        path.chmod(0o755)

    def run(
        self,
        *args: str,
        env: dict[str, str] | None = None,
        cwd: Path | None = None,
    ) -> subprocess.CompletedProcess[str]:
        environ = {
            "PATH": str(self.tools),
            "BIN_DIR": str(self.bin),
            "SMOKE_FIXTURES": str(FIXTURES),
            "TMPDIR": str(self.root / "t"),
            "HOME": str(self.root),
        }
        environ.update(env or {})
        return subprocess.run(
            ["/bin/sh", str(SMOKE), *args],
            cwd=cwd or self.root,
            env=environ,
            capture_output=True,
            text=True,
            check=False,
            timeout=60,
        )


@pytest.fixture
def smoke(tmp_path: Path) -> Smoke:
    return Smoke(tmp_path)


def test_smoke_fakes_all_pass(smoke: Smoke) -> None:
    result = smoke.run()
    assert result.returncode == 0, result.stdout + result.stderr
    assert "13 flows passed, 1 help-only excluded, 0 failed, 0 blocked" in result.stdout
    assert "whole-repo no-python verdict: NOT YET" in result.stdout


def test_smoke_relative_directories_mean_the_callers(smoke: Smoke) -> None:
    """The documented host run: dagrun and herdr-run change directory."""
    shutil.copytree(FIXTURES, smoke.root / "fixtures")
    result = smoke.run(env={"BIN_DIR": "bin", "SMOKE_FIXTURES": "fixtures"})
    assert result.returncode == 0, result.stdout + result.stderr
    assert "PASS dagrun" in result.stdout
    assert "PASS herdr-run" in result.stdout


def test_smoke_positional_directory_wins_over_the_environment(smoke: Smoke) -> None:
    result = smoke.run("bin", env={"BIN_DIR": "/nonexistent"})
    assert result.returncode == 0, result.stdout + result.stderr


def test_smoke_dash_directory_is_spelled_with_a_prefix(smoke: Smoke) -> None:
    smoke.bin.rename(smoke.root / "-bin")
    result = smoke.run("./-bin")
    assert result.returncode == 0, result.stdout + result.stderr


@pytest.mark.parametrize("flag", ["-h", "--help"])
def test_smoke_help_runs_nothing(smoke: Smoke, flag: str) -> None:
    result = smoke.run(flag, env={"BIN_DIR": "/nonexistent", "SMOKE_FIXTURES": "/nonexistent"})
    assert result.returncode == 0
    assert "usage: smoke.sh [BIN_DIR]" in result.stdout
    assert "scrub it before a host run" in result.stdout
    assert "exit codes: 0" in result.stdout
    assert "PASS environment" not in result.stdout
    assert list((smoke.root / "t").iterdir()) == []


@pytest.mark.parametrize(
    "args",
    [
        ("--help", "extra"),
        ("bin", "extra"),
        ("--json",),
        ("-x",),
        ("",),
        ("--",),
    ],
)
def test_smoke_bad_line_refuses_before_any_flow(smoke: Smoke, args: tuple[str, ...]) -> None:
    result = smoke.run(*args)
    assert result.returncode == 2
    assert "rust-only smoke:" in result.stderr
    assert "PASS" not in result.stdout
    assert list((smoke.root / "t").iterdir()) == []


@pytest.mark.parametrize(
    "env",
    [
        {"BIN_DIR": ""},
        {"SMOKE_FIXTURES": ""},
        {"BIN_DIR": "/nonexistent"},
        {"SMOKE_FIXTURES": "/nonexistent"},
    ],
)
def test_smoke_unusable_setup_is_not_a_tool_failure(
    smoke: Smoke, env: dict[str, str]
) -> None:
    result = smoke.run(env=env)
    assert result.returncode == 2
    assert "FAIL" not in result.stdout


@pytest.mark.parametrize("fixture", FIXTURE_FILES)
def test_smoke_missing_fixture_is_named(smoke: Smoke, fixture: str) -> None:
    shutil.copytree(FIXTURES, smoke.root / "fixtures")
    (smoke.root / "fixtures" / fixture).unlink()
    result = smoke.run(env={"SMOKE_FIXTURES": "fixtures"})
    assert result.returncode == 2, result.stdout + result.stderr
    assert f"fixture {fixture} is missing" in result.stderr
    assert "FAIL" not in result.stdout


def test_smoke_binary_directory_that_is_a_file_says_so(smoke: Smoke) -> None:
    (smoke.root / "afile").write_text("not a directory\n")
    result = smoke.run(env={"BIN_DIR": str(smoke.root / "afile")})
    assert result.returncode == 2
    assert "isn't a directory" in result.stderr
    assert "doesn't exist" not in result.stderr


@pytest.mark.parametrize(
    ("tool", "body", "line"),
    [
        # Every answer here shares a prefix with the known one, which is
        # all the old greps judged.
        ("dirsize", _json({"bytes": 80, "files": 2, "dirs": 2, "incomplete": False}), "FAIL dirsize"),
        ("dirsize", _json({"bytes": 8, "files": 20, "dirs": 2, "incomplete": False}), "FAIL dirsize"),
        ("dirsize", _echo('{"bytes": 8, "files": 2, "dirs": 2, "incomplete": falsey}'), "FAIL dirsize"),
        ("wrkvizd", _json({"agents": 10, "phases": 1, "events": 1}), "FAIL wrkvizd"),
        ("tick-hub", _echo("ACTION: backlog-triage count=420"), "FAIL tick-hub"),
        ("tick-hub", _echo("NOTE: ACTION: backlog-triage count=42"), "FAIL tick-hub"),
        ("herdr-run", _case(("check*", _echo("NOT ALLOWED: program=git"))), "FAIL herdr-run"),
        ("herdr-run", _case(("check*", _echo("ALLOWED: program=gitx"))), "FAIL herdr-run"),
        # The PASS line says the check admitted 'git status', so a check
        # that admitted git push, a longer subcommand, or no subcommand
        # at all can't stand in for it.
        ("herdr-run", _case(("check*", _echo("ALLOWED: program=git subcommand=push"))), "FAIL herdr-run"),
        ("herdr-run", _case(("check*", _echo("ALLOWED: program=git subcommand=statusx"))), "FAIL herdr-run"),
        ("herdr-run", _case(("check*", _echo("ALLOWED: program=git"))), "FAIL herdr-run"),
        ("wrkslotsd", _json({"findings": [], "slot": "slot-abc"}), "FAIL wrkslotsd"),
        (
            "agent-teams",
            _case(("*init*", _echo("declared team smoke-teamx")), ("*", _echo("check: OK"))),
            "FAIL agent-teams",
        ),
        (
            "agent-teams",
            _case(("*init*", _echo("declared team smoke-team")), ("*", _echo("check: OK-ish"))),
            "FAIL agent-teams",
        ),
        (
            "cpuset-alloc",
            _case(("run*", "printf rancid > ran.txt"), ("status*", _json({"held_count": 0}))),
            "FAIL cpuset-alloc",
        ),
        (
            "pr-landing-planner",
            _json(
                {
                    "a": 987,
                    "b": 942,
                    "paths": ["src/shared.rs.bak"],
                    "pr": 10430,
                    "action": "refire-stale-gate",
                }
            ),
            "FAIL pr-landing-planner",
        ),
    ],
)
def test_smoke_wrong_answer_with_the_right_prefix_fails(
    smoke: Smoke, tool: str, body: str, line: str
) -> None:
    smoke.fake(tool, body)
    result = smoke.run()
    assert result.returncode == 1
    assert line in result.stdout


@pytest.mark.parametrize(
    "body",
    [
        # Compact, and pretty with the value last, are both real JSON.
        _echo('{"bytes":8,"files":2,"dirs":2,"incomplete":false}'),
        _echo(json.dumps({"bytes": 8, "files": 2, "dirs": 2, "incomplete": False}, indent=2)),
    ],
)
def test_smoke_json_spacing_still_passes(smoke: Smoke, body: str) -> None:
    smoke.fake("dirsize", body)
    result = smoke.run()
    assert "PASS dirsize" in result.stdout, result.stdout


def test_smoke_cpuset_blocked_needs_the_signature(smoke: Smoke) -> None:
    smoke.fake(
        "cpuset-alloc",
        "echo 'systemd-run --user --scope is unavailable here' >&2\nexit 1\n",
    )
    result = smoke.run()
    assert result.returncode == 0, result.stdout
    assert "BLOCKED cpuset-alloc" in result.stdout
    assert "1 blocked" in result.stdout


def test_smoke_missing_binary_is_a_flow_failure(smoke: Smoke) -> None:
    (smoke.bin / "dirsize").unlink()
    result = smoke.run()
    assert result.returncode == 1
    assert "FAIL dirsize" in result.stdout


@pytest.mark.parametrize(
    "name",
    [
        "python",
        "python2",
        "python3",
        "python3.12",
        "python311",
        "python2.7",
        # The meter's is_python_name counts these too: dots anywhere
        # around a digit, and anything at all after python3.
        "python.12",
        "python.3",
        "python..3",
        "python2.",
        "python3.",
        "python3.12-config",
    ],
)
def test_smoke_interpreter_spellings(smoke: Smoke, name: str) -> None:
    path = smoke.tools / name
    path.write_text("#!/bin/sh\n")
    path.chmod(0o755)
    result = smoke.run()
    assert result.returncode == 1
    assert "FAIL environment" in result.stdout


@pytest.mark.parametrize("path", ["{tools}:", ":{tools}", "{tools}::{tools}"])
def test_smoke_empty_path_entry_is_the_current_directory(smoke: Smoke, path: str) -> None:
    here = smoke.root / "python3"
    here.write_text("#!/bin/sh\n")
    here.chmod(0o755)
    result = smoke.run(env={"PATH": path.format(tools=smoke.tools)})
    assert "FAIL environment" in result.stdout, result.stdout + result.stderr


@pytest.mark.parametrize("kind", ["plain", "directory", "broken-link"])
def test_smoke_unrunnable_python_name_is_not_an_interpreter(smoke: Smoke, kind: str) -> None:
    path = smoke.tools / "python3"
    if kind == "plain":
        path.write_text("not a program\n")
    elif kind == "directory":
        path.mkdir()
    else:
        path.symlink_to(smoke.root / "gone")
    result = smoke.run()
    assert "PASS environment" in result.stdout


def test_smoke_scratch_does_not_survive(smoke: Smoke) -> None:
    smoke.run()
    assert list((smoke.root / "t").iterdir()) == []


def test_smoke_pythonic_is_not_an_interpreter(smoke: Smoke) -> None:
    path = smoke.tools / "pythonic"
    path.write_text("#!/bin/sh\n")
    path.chmod(0o755)
    assert "PASS environment" in smoke.run().stdout


@pytest.mark.parametrize(
    "name", ["python.", "python..", "python3-config", "python3x", "python2.7-config"]
)
def test_smoke_names_the_meter_keeps_are_not_interpreters(smoke: Smoke, name: str) -> None:
    """Dots alone aren't a version, and a suffix only counts after python3."""
    path = smoke.tools / name
    path.write_text("#!/bin/sh\n")
    path.chmod(0o755)
    assert "PASS environment" in smoke.run().stdout


@pytest.mark.parametrize("holding", ["a[1]", "a1"])
def test_smoke_path_entry_is_not_pathname_expanded(smoke: Smoke, holding: str) -> None:
    """A PATH entry called a[1] is that directory, not its sibling a1.

    Splitting PATH used to pathname-expand the entries afterwards, so
    the python3 really on PATH went unseen while the sibling's would
    have counted.
    """
    for name in ("a[1]", "a1"):
        (smoke.root / name).mkdir()
    path = smoke.root / holding / "python3"
    path.write_text("#!/bin/sh\n")
    path.chmod(0o755)
    result = smoke.run(env={"PATH": f"{smoke.tools}:{smoke.root}/a[1]"})
    if holding == "a[1]":
        assert "FAIL environment" in result.stdout, result.stdout
    else:
        assert "PASS environment" in result.stdout, result.stdout


def test_smoke_unreadable_path_entry_fails_by_name(smoke: Smoke) -> None:
    """Command search needs only +x, while the glob needs +r.

    A runnable python3 in a searchable but unreadable entry is one
    the shell will happily run and the scan can't see, so the
    environment flow fails by name instead of proving a negative it
    can't prove. It doesn't claim it found an interpreter, either.
    """
    entry = smoke.root / "entry"
    entry.mkdir()
    path = entry / "python3"
    path.write_text("#!/bin/sh\necho ran-python3\n")
    path.chmod(0o755)
    entry.chmod(0o111)
    try:
        if os.access(entry, os.R_OK):
            pytest.skip("the entry is readable anyway, as it is for root")
        result = smoke.run(env={"PATH": f"{smoke.tools}:{entry}"})
    finally:
        entry.chmod(0o755)
    assert result.returncode == 1, result.stdout + result.stderr
    assert "FAIL environment" in result.stdout
    assert "couldn't read a searchable but unreadable PATH entry" in result.stdout
    assert f": {entry}" in result.stdout
    assert "a Python interpreter is present" not in result.stdout
    assert "PASS environment" not in result.stdout


def test_smoke_empty_path_entry_in_an_unreadable_directory_fails(smoke: Smoke) -> None:
    """An empty entry is the current directory, unreadable or not."""
    here = smoke.root / "here"
    here.mkdir()
    path = here / "python3"
    path.write_text("#!/bin/sh\necho ran-python3\n")
    path.chmod(0o755)
    here.chmod(0o111)
    try:
        if os.access(here, os.R_OK):
            pytest.skip("the directory is readable anyway, as it is for root")
        result = smoke.run(env={"PATH": f":{smoke.tools}"}, cwd=here)
    finally:
        here.chmod(0o755)
    assert result.returncode == 1, result.stdout + result.stderr
    assert "FAIL environment" in result.stdout
    assert "couldn't read a searchable but unreadable PATH entry" in result.stdout
    assert result.stdout.splitlines()[0].endswith(": .")
    assert "a Python interpreter is present" not in result.stdout


@pytest.mark.parametrize("kind", ["readable-unsearchable", "neither", "missing", "file"])
def test_smoke_path_entry_that_cant_hand_the_shell_a_command(
    smoke: Smoke, kind: str
) -> None:
    """Nothing else moves: these entries can't supply a command."""
    entry = smoke.root / "entry"
    if kind == "file":
        entry.write_text("not a directory\n")
    result: subprocess.CompletedProcess[str] | None = None
    if kind in ("readable-unsearchable", "neither"):
        entry.mkdir()
        path = entry / "python3"
        path.write_text("#!/bin/sh\necho ran-python3\n")
        path.chmod(0o755)
        entry.chmod(0o444 if kind == "readable-unsearchable" else 0o000)
        try:
            try:
                path.stat()
            except OSError:
                pass
            else:
                pytest.skip("the entry is traversable anyway, as it is for root")
            result = smoke.run(env={"PATH": f"{smoke.tools}:{entry}"})
        finally:
            entry.chmod(0o755)
    else:
        result = smoke.run(env={"PATH": f"{smoke.tools}:{entry}"})
    assert result is not None
    assert result.returncode == 0, result.stdout + result.stderr
    assert "PASS environment" in result.stdout
