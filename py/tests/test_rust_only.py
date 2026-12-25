"""The Rust-only meter and functional smoke contracts.

#542 rust-primary-rust-only-check owns the meter, and #3427
rust-only-smoke-cli adds the smoke's command line and its
known-answer assertions, driven here by scripted fakes.
"""

from __future__ import annotations

import ast
import importlib.util
import inspect
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import textwrap
from pathlib import Path
from types import ModuleType

import pytest


AU_ROOT = Path(__file__).resolve().parents[2]


def _meter() -> ModuleType:
    spec = importlib.util.spec_from_file_location(
        "check_rust_only", AU_ROOT / "scripts" / "check_rust_only.py"
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


METER = _meter()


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


def test_meter_definition_is_pinned_to_the_shell_scan() -> None:
    """The pinned interpreter definition can't move quietly.

    The smoke can't import the meter, since its whole job is running
    where no interpreter exists, so the shell scan is a second copy
    of the definition whether anyone likes it or not. The corpus
    below proves the current translation, but a corpus catches a
    redefinition only where the redefinition crosses a name the
    corpus already holds: a `-abi3` or `-static` suffix, a `cpython`
    stem, or an extra acceptance in the body of `is_python_name`
    would move no name the corpus holds, and the next shape is by
    definition one nobody listed. The predicate alone doesn't carry
    the alarm either, because `scrubbed_path` is its sole caller and
    decides what the scrub removes: a `graalpy` condition there, a
    separate continue, or normalising case or a `.exe` suffix where
    the name arrives would drop names the smoke keeps while the
    predicate stood still. A wrapper would do the same work from
    outside, and `inspect.getsource` unwraps `functools.wraps` by
    design, so it'll happily show the original function while the
    wrapper runs. The compiled pattern at runtime doesn't carry it
    either, because the gate runs Linux. An `.exe` suffix or
    case-insensitive flags added only where `os.name` reads `nt`
    still shows exactly the pinned pattern and flags here, whether
    the branch sits in the one assignment itself, in a variable it
    reads, or in a helper that compiles for it, and a pattern read
    from the environment with the pinned one as its default does
    the same.

    So this pins the assignment that compiles the expression as
    its syntax tree beside the runtime expression and flags, the
    predicate whole, the bindings of all three names, and every
    filter in the scrub. The scrub goes in as its whole syntax
    tree rather than as a list of the conditions known today,
    which means a new condition, a seeded `seen`, a helper call or
    a deletion before the return can't slip between the checks,
    while comments and formatting there don't red. It isn't a pin
    on the whole meter, on purpose: `_probe_environ` and the rest
    of the probe environment sit outside the alarm, so changing
    what PATH the probe hands the scrub, or unlinking names from
    the shim afterwards, won't red here. Deliberately dynamic
    moves sit outside it too -- a `setattr` or `exec` rebinding, or
    replacing a builtin or import the pinned code resolves, isn't
    how an innocent edit drifts, and chasing those would pin the
    whole file. Formatting the predicate does red, though, and so
    do a caching wrapper over a pinned name and moving the pattern
    into a named constant, since the assignment has to hold the
    compile itself. That's the alarm working.
    """
    resync = (
        "the meter's interpreter definition moved: re-sync the shell "
        "scan in validation/rust-only/smoke.sh and update this pin in "
        "the same change"
    )
    pattern = r"(?:python|pypy)(?:[0-9]+(?:\.[0-9]+)*)?(?:[a-z]|-(?:config|dbg))?"
    assert isinstance(getattr(METER, "_INTERPRETER", None), re.Pattern), resync
    assert METER._INTERPRETER.pattern == pattern, resync
    assert METER._INTERPRETER.flags == re.UNICODE, resync
    assert inspect.getsource(METER.is_python_name) == (
        "def is_python_name(name: str) -> bool:\n"
        '    """Interpreter names the scrub removes: python, python3.12,\n'
        '    python3.12-config, pypy3, and their kin, never pythonic."""\n'
        "    return _INTERPRETER.fullmatch(name) is not None\n"
    ), resync

    # Exactly one binding each, anywhere in the file and in the
    # runtime-binding forms the walk below names, so a conditional
    # or runtime rebind counts even where the gate's Linux never
    # runs it. A type parameter isn't one of them, since its scope
    # is the annotations and it can't rebind the runtime global
    # (`ast.TypeVar` doesn't exist on 3.10, either). Attribute and
    # string-subscript stores join the list, since
    # `globals()["is_python_name"] = ...` is the same rebinding
    # spelled sideways. The scrub's own name is protected beside the
    # predicate's: a wraps wrapper over either function would leave
    # the pinned source standing while other code ran.
    tree = ast.parse(
        (AU_ROOT / "scripts" / "check_rust_only.py").read_text(encoding="utf-8")
    )
    protected = ("_INTERPRETER", "is_python_name", "scrubbed_path")
    bindings: list[tuple[str, str]] = []
    for node in ast.walk(tree):
        bound: list[tuple[str, str]] = []
        if isinstance(node, ast.Name) and isinstance(node.ctx, (ast.Store, ast.Del)):
            bound = [(node.id, "name")]
        elif isinstance(
            node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)
        ):
            bound = [(node.name, "definition")]
        elif isinstance(node, ast.arg):
            bound = [(node.arg, "parameter")]
        elif isinstance(node, ast.alias):
            # A star import could bind any of the three, so it counts
            # against all of them rather than against none.
            bound = (
                [(name, "import") for name in protected]
                if node.name == "*"
                else [(node.asname or node.name.split(".")[0], "import")]
            )
        elif isinstance(node, ast.ExceptHandler) and node.name is not None:
            bound = [(node.name, "except")]
        elif (
            isinstance(node, (ast.MatchAs, ast.MatchStar))
            and node.name is not None
        ):
            bound = [(node.name, "match")]
        elif isinstance(node, ast.MatchMapping) and node.rest is not None:
            bound = [(node.rest, "match")]
        elif isinstance(node, ast.Attribute) and isinstance(
            node.ctx, (ast.Store, ast.Del)
        ):
            bound = [(node.attr, "attribute")]
            if isinstance(node.value, ast.Name):
                # `is_python_name.__code__ = ...` redefines the pinned
                # function without ever storing to its name.
                bound.append((node.value.id, "attribute"))
        elif (
            isinstance(node, ast.Subscript)
            and isinstance(node.ctx, (ast.Store, ast.Del))
            and isinstance(node.slice, ast.Constant)
            and isinstance(node.slice.value, str)
        ):
            bound = [(node.slice.value, "subscript")]
        bindings.extend(item for item in bound if item[0] in protected)
    assert sorted(bindings) == [
        ("_INTERPRETER", "name"),
        ("is_python_name", "definition"),
        ("scrubbed_path", "definition"),
    ], resync

    # The one binding each has to be the top-level definition, not a
    # nested or conditional one the runtime checks couldn't see move.
    definitions = {
        node.name: node
        for node in tree.body
        if isinstance(node, ast.FunctionDef) and node.name in protected
    }
    assert sorted(definitions) == ["is_python_name", "scrubbed_path"], resync
    assignments = [
        node
        for node in tree.body
        if (
            isinstance(node, ast.Assign)
            and len(node.targets) == 1
            and isinstance(node.targets[0], ast.Name)
            and node.targets[0].id == "_INTERPRETER"
        )
        or (
            isinstance(node, ast.AnnAssign)
            and isinstance(node.target, ast.Name)
            and node.target.id == "_INTERPRETER"
        )
    ]
    assert len(assignments) == 1, resync

    # The assignment's right side whole, tree against tree, because
    # the runtime checks above see only what Linux compiled. Only
    # the compile itself passes, with an explicit `re.UNICODE` as
    # its one other form, so a platform branch can't hide where the
    # walk wouldn't look for one: a check for branches or for the
    # names the right side mentions would miss a helper that
    # compiles for the assignment and a pattern read from the
    # environment, since neither carries a branch here. Comments,
    # layout and an annotation on the assignment stay free.
    assignment_value = assignments[0].value
    assert assignment_value is not None, resync
    accepted_values = {
        ast.dump(ast.parse(source, mode="eval").body)
        for source in (
            f"re.compile({pattern!r})",
            f"re.compile({pattern!r}, re.UNICODE)",
        )
    }
    assert ast.dump(assignment_value) in accepted_values, resync

    # The scrub whole, tree against tree. Parsing the expected source
    # on the running interpreter keeps this honest across the
    # supported Pythons, whose syntax trees don't all carry the same
    # fields, and it leaves comments and layout in the scrub free.
    expected = ast.parse(textwrap.dedent('''\
        def scrubbed_path(source_path: str, shim_dir: Path) -> str:
            """A PATH of symlinks to everything on `source_path` except interpreters.

            Only absolute entries count, since an empty or relative one names
            wherever the caller happened to stand, and a name is claimed only
            once its link stands, so a broken first entry can't shadow a working
            command further along the path. Only an executable file counts
            either, as it does in the smoke's scan, since command search
            skips past a plain file and a shim that claimed the name for one
            would hold a dead shell and nothing else.
            """
            seen: set[str] = set()
            for directory in source_path.split(os.pathsep):
                if not directory or not Path(directory).is_absolute():
                    continue
                try:
                    entries = sorted(Path(directory).iterdir())
                except OSError:
                    continue
                for entry in entries:
                    if entry.name in seen or is_python_name(entry.name):
                        continue
                    try:
                        if not entry.is_file() or not os.access(entry, os.X_OK):
                            continue
                        (shim_dir / entry.name).symlink_to(entry.resolve())
                    except OSError:
                        continue
                    seen.add(entry.name)
            return str(shim_dir)
        ''')).body[0]
    assert ast.dump(definitions["scrubbed_path"]) == ast.dump(expected), resync


# The meter sorts this corpus, because restating its verdict here
# is how the cases and the shell scan once agreed with each other
# after the meter had moved, and the pin above is what makes the
# pinned definition's movement loud rather than the sorting, since
# a new shape the corpus doesn't hold moves no name between the two
# tests below.
# The names probe both stems, a version that's absent, dotted or
# malformed, and every suffix shape beside its near misses,
# `-abi3`, `-static` and a `cpython` stem among them, so together
# they prove the translation the pin freezes.
INTERPRETER_CANDIDATES = (
    "python", "pypy", "python2", "python3", "pypy3", "python2.7",
    "python3.12", "python311", "python3.12.4", "pypy3.10",
    "python-config", "python3-config", "python2.7-config",
    "python3.12-config", "pypy3-config", "python3-dbg", "pypy-dbg",
    "pythonx", "python3x", "python3.12x", "pypy3x",
    "pythonic", "pypyic", "python.", "python..", "python.12",
    "python.3", "python..3", "python2.", "python3.", "python3..12",
    "python3.12.", "pypy.3", "pypy3.", "python3xy", "python3X",
    "Python3", "python3-configx", "python3-conf", "python3-dbgx",
    "python3-", "python-3", "python3_12", "python3.12-config-config",
    "python3-abi3", "python3-static", "cpython3",
    "python\u0663", "python3\u00e9",
)
INTERPRETERS = tuple(n for n in INTERPRETER_CANDIDATES if METER.is_python_name(n))
KEPT_NAMES = tuple(n for n in INTERPRETER_CANDIDATES if not METER.is_python_name(n))


@pytest.mark.parametrize("name", INTERPRETERS)
def test_smoke_interpreter_spellings(smoke: Smoke, name: str) -> None:
    """One interpreter at a time, since one found would mask one missed."""
    path = smoke.tools / name
    path.write_text("#!/bin/sh\n")
    path.chmod(0o755)
    result = smoke.run()
    assert result.returncode == 1
    assert "FAIL environment" in result.stdout
    assert str(path) in result.stdout, result.stdout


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


def test_smoke_names_the_meter_keeps_are_not_interpreters(smoke: Smoke) -> None:
    """Kept names can share a run, unlike interpreters.

    A scan that counts any one of them names it in the failure,
    while separate runs couldn't show more.
    """
    assert INTERPRETERS and KEPT_NAMES
    for name in KEPT_NAMES:
        path = smoke.tools / name
        path.write_text("#!/bin/sh\n")
        path.chmod(0o755)
    result = smoke.run()
    assert "PASS environment" in result.stdout, result.stdout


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


class Checker:
    """The real checker and smoke, copied into a repository of their own.

    The caller stands somewhere else with the fakes in its ``bin``,
    while the repository root holds a complete ``bin`` of its own
    whose tools answer nothing. A relative spelling that the checker
    hands over as given therefore runs the decoy once the smoke starts
    from the root, which is exactly the failure these cases exist to
    catch; an absolute one can't.
    """

    def __init__(self, root: Path) -> None:
        self.repo = root / "repo"
        self.caller = root / "caller"
        self.tools = root / "tools"
        (self.repo / "scripts").mkdir(parents=True)
        shutil.copy2(AU_ROOT / "scripts" / "check_rust_only.py",
                     self.repo / "scripts" / "check_rust_only.py")
        shutil.copytree(AU_ROOT / "validation" / "rust-only",
                        self.repo / "validation" / "rust-only")
        self.caller.mkdir()
        self.tools.mkdir()
        (root / "t").mkdir()
        self.tmp = root / "t"
        for tool in (*CORE_TOOLS, "sh"):
            found = shutil.which(tool)
            assert found is not None, tool
            (self.tools / tool).symlink_to(found)
        self.bin = self.caller / "bin"
        self.bin.mkdir()
        (self.caller / "sub").mkdir()
        (self.caller / "link").symlink_to(self.bin)
        decoy = self.repo / "bin"
        decoy.mkdir()
        (self.repo / "sub").mkdir()
        (self.repo / "link").symlink_to(decoy)
        for name, body in FAKES.items():
            fake = self.bin / name
            fake.write_text("#!/bin/sh\n" + body)
            fake.chmod(0o755)
            wrong = decoy / name
            wrong.write_text("#!/bin/sh\nexit 0\n")
            wrong.chmod(0o755)

    def interpreter(self, directory: Path, name: str = "python3") -> None:
        path = directory / name
        path.write_text("#!/bin/sh\necho leaked\n")
        path.chmod(0o755)

    def guard_environment(self) -> None:
        """Make one flow fail on any interpreter the checker let through.

        The smoke's own environment flow reads PATH alone, so an
        absolute interpreter variable, an engine switch or a shell
        startup file would travel past a PATH-only scrub unnoticed.
        """
        names = ("AGENT_UTILS_PYTHON", "CI_HUB_PYTHON", "WRKSLOTS_PYTHON_BIN",
                  "DAGRUN_ENGINE", "AGENT_UTILS_ENGINE", "PYTHONPATH",
                  "VIRTUAL_ENV", "BASH_ENV", "ENV", "PYTHONXYZ", "SOMETHING_ENGINE")
        guards = "".join(
            f'[ -z "${{{name}-}}" ] || exit 9\n' for name in names)
        guards += "command -v python3 >/dev/null && exit 9\n"
        guards += "command -v pypy3 >/dev/null && exit 9\n"
        path = self.bin / "dirsize"
        path.write_text("#!/bin/sh\n" + guards + FAKES["dirsize"])
        path.chmod(0o755)

    def run(
        self,
        *args: str,
        env: dict[str, str | None] | None = None,
    ) -> subprocess.CompletedProcess[str]:
        environ = {
            "PATH": str(self.tools),
            "TMPDIR": str(self.tmp),
            "HOME": str(self.caller),
        }
        for key, value in (env or {}).items():
            if value is None:
                environ.pop(key, None)
            else:
                environ[key] = value
        return subprocess.run(
            [sys.executable,
             str(self.repo / "scripts" / "check_rust_only.py"),
             "--functional", *args],
            cwd=self.caller,
            env=environ,
            capture_output=True,
            text=True,
            check=False,
            timeout=60,
        )


@pytest.fixture
def checker(tmp_path: Path) -> Checker:
    return Checker(tmp_path)


def test_checker_functional_scrubs_an_ordinary_path(checker: Checker) -> None:
    """The DAG's own shape: built binaries and a PATH nobody scrubbed.

    Interpreters sit in the same directory as the ordinary tools, in
    several of the meter's spellings, and the variables that name one
    outright ride along. The checker used to hand the smoke that
    environment whole, so the environment flow failed however the
    tools did.
    """
    for name in ("python3", "python3.12", "python3-config", "pypy3"):
        checker.interpreter(checker.tools, name)
    checker.guard_environment()
    leaked = str(checker.tools / "python3")
    result = checker.run(
        "--bin-dir", str(checker.bin),
        env={"AGENT_UTILS_PYTHON": leaked, "CI_HUB_PYTHON": leaked,
             "WRKSLOTS_PYTHON_BIN": leaked, "DAGRUN_ENGINE": "python",
             "AGENT_UTILS_ENGINE": "python", "PYTHONPATH": str(checker.caller),
             "VIRTUAL_ENV": str(checker.caller),
             "BASH_ENV": str(checker.caller / "bash-env"),
             "ENV": str(checker.caller / "env"),
             "SMOKE_FIXTURES": "/nonexistent", "PYTHONXYZ": leaked,
             "SOMETHING_ENGINE": "python"},
    )
    assert result.returncode == 0, result.stdout + result.stderr
    assert "PASS environment" in result.stdout
    assert "13 flows passed, 1 help-only excluded, 0 failed" in result.stdout
    assert list(checker.tmp.iterdir()) == []


def test_checker_functional_drops_the_entries_the_scrub_drops(
        checker: Checker) -> None:
    """Empty, relative and unreadable entries can't smuggle one in.

    An empty entry names the smoke's own directory and a relative one
    names wherever it stands, so both hold a python3 here, beside an
    unreadable entry the scrub can't iterate and the smoke couldn't
    have proved clean on its own.
    """
    checker.interpreter(checker.tools)
    checker.interpreter(checker.repo)
    relative = checker.repo / "relative"
    relative.mkdir()
    checker.interpreter(relative)
    unreadable = checker.caller / "unreadable"
    unreadable.mkdir()
    checker.interpreter(unreadable)
    unreadable.chmod(0o111)
    try:
        result = checker.run(
            "--bin-dir", str(checker.bin),
            env={"PATH": f":{checker.tools}:relative:{unreadable}"},
        )
    finally:
        unreadable.chmod(0o755)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "PASS environment" in result.stdout


@pytest.mark.parametrize(("how", "directory"), [
    ("arg", "bin"), ("env", "bin"),
    ("arg", "sub/../bin"), ("env", "sub/../bin"),
    ("arg", "link"), ("env", "link"),
])
def test_checker_relative_directory_means_the_callers(
        checker: Checker, how: str, directory: str) -> None:
    """A relative directory is the caller's, not the root's decoy.

    The checker judged its candidate from the caller's directory and
    then ran the smoke from the repository root with the spelling as
    given, so ``--bin-dir`` and ``$BIN_DIR`` alike meant the caller's
    only from the root itself.
    """
    if how == "arg":
        result = checker.run("--bin-dir", directory)
    else:
        result = checker.run(env={"BIN_DIR": directory})
    assert result.returncode == 0, result.stdout + result.stderr
    assert f"against {checker.caller}/" in result.stdout
    assert "13 flows passed, 1 help-only excluded, 0 failed" in result.stdout


def test_checker_default_binaries_run_from_another_directory(
        checker: Checker) -> None:
    """The default directory stays the root's, and the PATH still scrubs."""
    checker.interpreter(checker.tools)
    shutil.copytree(checker.bin, checker.repo / "rs" / "target" / "release")
    result = checker.run()
    assert result.returncode == 0, result.stdout + result.stderr
    assert "PASS environment" in result.stdout
    assert "13 flows passed" in result.stdout


def test_checker_missing_relative_directory_is_named_absolute(
        checker: Checker) -> None:
    result = checker.run("--bin-dir", "nope")
    assert result.returncode == 1
    assert f"--bin-dir {checker.caller / 'nope'}" in result.stderr
    assert "PASS" not in result.stdout


def test_checker_empty_bin_dir_refuses_and_the_argument_wins(
        checker: Checker) -> None:
    """Set but empty names nothing, rather than the caller's directory."""
    result = checker.run(env={"BIN_DIR": ""})
    assert result.returncode == 2, result.stdout + result.stderr
    assert "$BIN_DIR is set but empty" in result.stderr
    assert "PASS" not in result.stdout and "SKIP" not in result.stdout
    result = checker.run("--bin-dir", "bin", env={"BIN_DIR": ""})
    assert result.returncode == 0, result.stdout + result.stderr


def test_checker_functional_without_a_path_uses_the_system_default(
        checker: Checker) -> None:
    """No PATH at all means the system default, not an empty shim."""
    result = checker.run("--bin-dir", "bin", env={"PATH": None})
    assert result.returncode == 0, result.stdout + result.stderr
    assert "PASS environment" in result.stdout


def test_checker_skip_needs_no_shell_and_a_run_without_one_fails_by_name(
        checker: Checker) -> None:
    """The named skip comes first, since it runs nothing at all."""
    empty = checker.caller / "empty"
    empty.mkdir()
    result = checker.run(env={"PATH": str(empty)})
    assert result.returncode == 0, result.stdout + result.stderr
    assert "SKIP functional smoke" in result.stdout
    result = checker.run("--bin-dir", "bin", env={"PATH": str(empty)})
    assert result.returncode == 1, result.stdout + result.stderr
    assert "the functional smoke couldn't run" in result.stderr
    assert "PASS environment" not in result.stdout


def test_checker_a_dead_file_cant_shadow_a_working_tool(
        checker: Checker) -> None:
    """A plain file first on PATH isn't a command, in either reader.

    Command search skips past a non-executable ``sh`` to the real one,
    and the smoke's scan already counts only executable files, but
    the scrub claimed the name for any regular file and left the shim
    holding a dead shell and nothing else. The meter inherited that
    quietly; the functional smoke runs real flows through the shim.
    """
    checker.interpreter(checker.tools)
    shadow = checker.caller / "shadow"
    shadow.mkdir()
    for name in ("sh", "mktemp", "grep"):
        (shadow / name).write_text("not a program\n")
        (shadow / name).chmod(0o644)
    result = checker.run(
        "--bin-dir", "bin", env={"PATH": f"{shadow}:{checker.tools}"})
    assert result.returncode == 0, result.stdout + result.stderr
    assert "13 flows passed" in result.stdout


def test_checker_relative_root_means_the_callers_too(
        checker: Checker, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    """The internal API can name a relative root; the CLI never does."""
    spec = importlib.util.spec_from_file_location(
        "check_rust_only_copied", checker.repo / "scripts" / "check_rust_only.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    monkeypatch.chdir(checker.caller.parent)
    monkeypatch.setenv("PATH", str(checker.tools))
    monkeypatch.setenv("TMPDIR", str(checker.tmp))
    monkeypatch.delenv("BIN_DIR", raising=False)
    assert module.run_functional(Path("repo"), bin_dir=Path("caller/bin")) == 0
    assert "PASS environment" in capfd.readouterr().out
