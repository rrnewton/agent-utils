"""#3444: one load quarantine, checked in sessions that load both conftests.

Every session here collects the dated samples from ``py/wrkslots/tests``
and ``py/tests`` together, which is the shape every wrkslots component
shard has and the one that used to lose expired cases: the wrkslots hook
kept a case past its date, the ``py/tests`` hook deselected it without
reading the date, and the summary still said it ran again. The samples
cover both directions in both trees, so a hook that only fixes one side
fails here.

The shard test goes through the real ``scripts/run_pytest_shard.py`` and
reads its per-case timing inventory, because that inventory is where the
original gap was visible at all -- 49 of 52 cases, with nothing red.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
PY_ROOT = REPO_ROOT / "py"
SCRIPTS = REPO_ROOT / "scripts"
sys.path.insert(0, str(SCRIPTS))

import case_timings  # noqa: E402

_FILES = (
    "wrkslots/tests/test_load_quarantine.py",
    "tests/test_load_quarantine_agentctl.py",
)
_WRK = "wrkslots/tests/test_load_quarantine.py::"
_PY = "tests/test_load_quarantine_agentctl.py::"
_EXPIRED = (_WRK + "test_quarantine_sample_expired", _PY + "test_quarantine_sample_expired")
_FUTURE = (_WRK + "test_quarantine_sample_future", _PY + "test_quarantine_sample_future")
_MARKED = (_WRK + "test_quarantine_sample_marked", _PY + "test_quarantine_sample_marked")
_PLAIN = (_WRK + "test_quarantine_sample_plain", _PY + "test_quarantine_sample_plain")
_STAND_IN = _WRK + "test_quarantine_sample_stand_in"
_EXPIRED_STAND_IN = _WRK + "test_quarantine_sample_expired_stand_in"
_HOST_DEPENDENT = {_STAND_IN, _EXPIRED_STAND_IN}
_FOREIGN_FILE = "agentctl/foreign/tests/test_load_quarantine_foreign.py"
_FOREIGN = _FOREIGN_FILE + "::"
_OPT_INS = ("WRKSLOTS_INCLUDE_QUARANTINED", "AGENTCTL_INCLUDE_QUARANTINED")


def _environment(extra: dict[str, str]) -> dict[str, str]:
    env = dict(os.environ)
    for name in _OPT_INS:
        env.pop(name, None)
    env.update(extra)
    return env


def _collect(
    *args: str, extra_env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            sys.executable, "-m", "pytest", "--collect-only", "-q",
            "-c", "pyproject.toml", "--rootdir=.", "-p", "no:cacheprovider",
            *_FILES, *args,
        ],
        cwd=PY_ROOT,
        capture_output=True,
        text=True,
        env=_environment(extra_env or {}),
        timeout=300,
        check=False,
    )


def _collected(output: str) -> list[str]:
    """The nodeids --collect-only listed, without the summary below them."""

    return [
        line
        for line in output.splitlines()
        if "::" in line and not line.startswith((" ", "="))
    ]


def _summary(output: str, prefix: str) -> list[str]:
    return [
        line.strip().removeprefix(prefix).strip()
        for line in output.splitlines()
        if line.strip().startswith(prefix)
    ]


def test_mixed_session_runs_expired_and_excludes_the_rest() -> None:
    # The gate's own mark expression rides along: a fault check that
    # gives up whenever -m is present would be useless in a shard.
    result = _collect("-k", "sample", "-m", "not ordinary_environment")
    out = result.stdout + result.stderr
    assert result.returncode == 0, out
    collected = _collected(out)
    for nodeid in _EXPIRED + _PLAIN:
        assert collected.count(nodeid) == 1, nodeid
    for nodeid in _FUTURE + _MARKED:
        assert nodeid not in collected, nodeid

    # Each case is named once, and the blocks say only what happened:
    # expired cases aren't also quarantined, whichever tree they're in.
    expired = _summary(out, "expired:")
    quarantined = _summary(out, "quarantined:")
    assert sorted(
        nodeid
        for nodeid in (line.split(" (")[0] for line in expired)
        if nodeid not in _HOST_DEPENDENT
    ) == sorted(_EXPIRED)
    # The stand-in sample rides with the host: on a host where the
    # stand-in can't start it's quarantined too, and its own test below
    # pins that shape with the compiler taken away.
    assert sorted(nodeid for nodeid in quarantined if nodeid not in _HOST_DEPENDENT) == sorted(
        _FUTURE + _MARKED
    )
    assert "run again (wrkslots)" in out and "run again (py/tests)" in out
    assert "#1267" in out and "#1403" in out
    assert "runner fault" not in out


@pytest.mark.parametrize(
    ("env", "restored", "still_out"),
    [
        ("WRKSLOTS_INCLUDE_QUARANTINED", (_FUTURE[0], _MARKED[0]), (_FUTURE[1], _MARKED[1])),
        ("AGENTCTL_INCLUDE_QUARANTINED", (_FUTURE[1], _MARKED[1]), (_FUTURE[0], _MARKED[0])),
    ],
)
def test_each_opt_in_restores_only_its_own_cases(
    env: str, restored: tuple[str, ...], still_out: tuple[str, ...]
) -> None:
    result = _collect("-k", "sample", extra_env={env: "1"})
    out = result.stdout + result.stderr
    assert result.returncode == 0, out
    collected = _collected(out)
    for nodeid in restored + _EXPIRED:
        assert collected.count(nodeid) == 1, nodeid
    for nodeid in still_out:
        assert nodeid not in collected, nodeid
    assert sorted(
        nodeid for nodeid in _summary(out, "quarantined:") if nodeid not in _HOST_DEPENDENT
    ) == sorted(still_out)


def test_mark_expression_still_asks_for_the_marked_cases() -> None:
    result = _collect("-k", "sample", "-m", "load_quarantine")
    out = result.stdout + result.stderr
    assert result.returncode == 0, out
    collected = _collected(out)
    assert sorted(collected) == sorted(_EXPIRED + _FUTURE + _MARKED + (_EXPIRED_STAND_IN,))
    # On a host where the stand-in can't start, its sample is quarantined too, as above.
    assert [nodeid for nodeid in _summary(out, "quarantined:") if nodeid not in _HOST_DEPENDENT] == []
    # Expired cases are tracked however they were kept, so this session
    # names them too rather than leaving a rogue removal green.
    assert sorted(line.split(" (")[0] for line in _summary(out, "expired:")) == sorted(
        _EXPIRED + (_EXPIRED_STAND_IN,)
    )


def test_selection_away_is_neither_a_claim_nor_a_fault() -> None:
    # -k keeps one tree's expired sample. The other one wasn't removed
    # by the runner, so the summary neither claims it ran nor faults.
    result = _collect("-k", "sample_expired and wrkslots and not stand_in")
    out = result.stdout + result.stderr
    assert result.returncode == 0, out
    assert _collected(out) == [_EXPIRED[0]]
    assert [line.split(" (")[0] for line in _summary(out, "expired:")] == [_EXPIRED[0]]
    assert "runner fault" not in out


@pytest.mark.parametrize("deselect", ["1", "0"])
def test_expired_case_removed_later_is_a_named_runner_fault(
    tmp_path: Path, deselect: str
) -> None:
    """A later hook removing an expired case fails, quietly or not.

    The deselecting shape is the original bug -- the second conftest
    called ``pytest_deselected`` like any polite plugin -- so attribution
    has to tell it from pytest's own filtering, not just notice that
    something said deselected.
    """

    (tmp_path / "rogue_quarantine.py").write_text(
        "import os\n\n\n"
        "def pytest_collection_modifyitems(config, items):\n"
        "    target = os.environ['ROGUE_TARGET']\n"
        "    removed = [item for item in items if item.nodeid == target]\n"
        "    items[:] = [item for item in items if item.nodeid != target]\n"
        "    if os.environ.get('ROGUE_DESELECT') == '1':\n"
        "        config.hook.pytest_deselected(items=removed)\n",
        encoding="utf-8",
    )
    result = _collect(
        "-k", "sample", "-p", "rogue_quarantine",
        extra_env={
            "PYTHONPATH": str(tmp_path),
            "ROGUE_TARGET": _EXPIRED[0],
            "ROGUE_DESELECT": deselect,
        },
    )
    out = result.stdout + result.stderr
    assert result.returncode != 0, out
    faults = _summary(out, "runner fault:")
    assert len(faults) == 1, out
    assert faults[0].startswith(_EXPIRED[0])
    assert ("rogue_quarantine" in faults[0]) if deselect == "1" else (
        "without a deselection" in faults[0]
    )
    # And it isn't claimed as running, in the same summary that faults.
    assert _EXPIRED[0] not in [line.split(" (")[0] for line in _summary(out, "expired:")]


def test_expired_case_appears_once_in_its_shards_timing_inventory(tmp_path: Path) -> None:
    """Two real shards over both trees, judged by their timing records.

    Each expired sample belongs to exactly one shard's inventory and
    passes there, the shard that holds it lists it once, and the other
    shard doesn't mention it. Future and undated samples reach no
    inventory at all, which is the half a green run can't show by itself.
    """

    inventories: list[list[str]] = []
    outputs: list[str] = []
    for index in range(2):
        timing_dir = tmp_path / f"timings-{index}"
        env = _environment(
            {
                case_timings.TIMING_DIR_ENV: str(timing_dir),
                "DAGRUN_OUTER_RUN": f"python.fixture.quarantine-shard-{index}",
                "TMPDIR": str(tmp_path),
            }
        )
        env.pop(case_timings.TIMING_NESTED_ENV, None)
        result = subprocess.run(
            [
                sys.executable, str(SCRIPTS / "run_pytest_shard.py"),
                "--shard", f"{index}/2", "--",
                "-q", "-c", "pyproject.toml", "--rootdir=.",
                "-p", "no:cacheprovider", *_FILES,
                "-k", "sample", "-m", "not ordinary_environment",
            ],
            cwd=PY_ROOT,
            capture_output=True,
            text=True,
            env=env,
            timeout=300,
            check=False,
        )
        out = result.stdout + result.stderr
        assert result.returncode == 0, out
        assert "runner fault" not in out
        report = case_timings.verify_directory(timing_dir)
        assert report.problems == [], report.problems
        assert all(case.outcome == "pass" for case in report.primary_cases)
        inventories.append([case.case_id for case in report.primary_cases])
        outputs.append(out)

    for nodeid in _EXPIRED + _PLAIN:
        holders = [index for index, inventory in enumerate(inventories) if nodeid in inventory]
        assert len(holders) == 1, (nodeid, inventories)
        assert inventories[holders[0]].count(nodeid) == 1
    for nodeid in _FUTURE + _MARKED:
        assert all(nodeid not in inventory for inventory in inventories), nodeid
    for nodeid in _EXPIRED:
        listed = [
            index
            for index, out in enumerate(outputs)
            if nodeid in [line.split(" (")[0] for line in _summary(out, "expired:")]
        ]
        holders = [index for index, inventory in enumerate(inventories) if nodeid in inventory]
        assert listed == holders, nodeid


def test_git_stand_in_cases_stay_quarantined_while_it_is_off(tmp_path: Path) -> None:
    """The wrkslots source's extra cases survive the shared decision.

    A PATH holding git and no compiler turns the stand-in off for the
    nested session, whatever the host would otherwise do, and the
    sample lands in the wrkslots list beside the load cases.
    """

    git = shutil.which("git")
    assert git is not None
    (tmp_path / "git").symlink_to(git)
    env = _environment({"PATH": str(tmp_path)})
    env.pop("WRKSLOTS_TEST_GIT_STAND_IN", None)
    result = subprocess.run(
        [
            sys.executable, "-m", "pytest", "--collect-only", "-q",
            "-c", "pyproject.toml", "--rootdir=.", "-p", "no:cacheprovider",
            *_FILES, "-k", "sample",
        ],
        cwd=PY_ROOT,
        capture_output=True,
        text=True,
        env=env,
        timeout=300,
        check=False,
    )
    out = result.stdout + result.stderr
    assert result.returncode == 0, out
    assert _STAND_IN not in _collected(out)
    assert _summary(out, "quarantined:").count(_STAND_IN) == 1
    # Safety wins over expiry: a case past its date that needs the
    # stand-in still can't run safely without it.
    assert _EXPIRED_STAND_IN not in _collected(out)
    assert _summary(out, "quarantined:").count(_EXPIRED_STAND_IN) == 1
    assert _EXPIRED_STAND_IN not in [
        line.split(" (")[0] for line in _summary(out, "expired:")
    ]
    # The expired cases still run in that same session.
    for nodeid in _EXPIRED:
        assert nodeid in _collected(out), nodeid

    # A negated mark expression isn't an opt-in: pytest drops the marked
    # cases itself, while the plain stand-in sample stays excluded.
    result = subprocess.run(
        [
            sys.executable, "-m", "pytest", "--collect-only", "-q",
            "-c", "pyproject.toml", "--rootdir=.", "-p", "no:cacheprovider",
            *_FILES, "-k", "sample", "-m", "not load_quarantine",
        ],
        cwd=PY_ROOT,
        capture_output=True,
        text=True,
        env=env,
        timeout=300,
        check=False,
    )
    out = result.stdout + result.stderr
    assert result.returncode == 0, out
    assert _STAND_IN not in _collected(out)
    assert _summary(out, "quarantined:").count(_STAND_IN) == 1
    for nodeid in _PLAIN:
        assert nodeid in _collected(out), nodeid


@pytest.mark.parametrize("hook", ["collection_finish", "runtestloop"])
def test_expired_case_deleted_after_collection_is_a_runner_fault(
    tmp_path: Path, hook: str
) -> None:
    """The judgement runs at session finish, not collection finish.

    A hook in either later shape can delete an expired case from
    ``session.items`` after collection, and a snapshot taken there left
    the run green under a banner saying the case ran again.
    """

    if hook == "collection_finish":
        body = "def pytest_collection_finish(session):\n"
    else:
        body = "def pytest_runtestloop(session):\n"
    (tmp_path / "late_rogue.py").write_text(
        "import os\n\n\n"
        + body
        + "    target = os.environ['ROGUE_TARGET']\n"
        + "    session.items[:] = [i for i in session.items if i.nodeid != target]\n",
        encoding="utf-8",
    )
    result = subprocess.run(
        [
            sys.executable, "-m", "pytest", "-q",
            "-c", "pyproject.toml", "--rootdir=.", "-p", "no:cacheprovider",
            *_FILES, "-k", "sample", "-p", "late_rogue",
        ],
        cwd=PY_ROOT,
        capture_output=True,
        text=True,
        env=_environment(
            {"PYTHONPATH": str(tmp_path), "ROGUE_TARGET": _EXPIRED[0]}
        ),
        timeout=300,
        check=False,
    )
    out = result.stdout + result.stderr
    assert result.returncode != 0, out
    faults = _summary(out, "runner fault:")
    assert len(faults) == 1 and faults[0].startswith(_EXPIRED[0]), out
    assert _EXPIRED[0] not in [line.split(" (")[0] for line in _summary(out, "expired:")]


@pytest.mark.parametrize(
    "marker",
    [
        'load_quarantine(issue="#3444", expire="2000-01-01")',
        'load_quarantine("#3444")',
        'load_quarantine(issue="#3444", expires="soon")',
        'load_quarantine(expires="2000-01-01")',
    ],
)
def test_broken_marker_refuses_by_name(tmp_path: Path, marker: str) -> None:
    """A typo can't make a quarantine permanent under a tidy summary."""

    bad = tmp_path / "test_bad_marker.py"
    bad.write_text(
        f"import pytest\n\n\n@pytest.mark.{marker}\ndef test_bad() -> None:\n    pass\n",
        encoding="utf-8",
    )
    # The opt-in rides along on purpose: validation sits before it, so a
    # leaked opt-in can't hide the marker from the session that ran it.
    result = subprocess.run(
        [
            sys.executable, "-m", "pytest", "--collect-only", "-q",
            "-c", "pyproject.toml", "--rootdir=.", "-p", "no:cacheprovider",
            _FILES[1], str(bad), "-k", "bad or sample_plain",
        ],
        cwd=PY_ROOT,
        capture_output=True,
        text=True,
        env=_environment({"AGENTCTL_INCLUDE_QUARANTINED": "1"}),
        timeout=300,
        check=False,
    )
    out = result.stdout + result.stderr
    assert result.returncode != 0, out
    assert "::test_bad: load_quarantine" in out, out


def _collect_files(
    files: tuple[str, ...], extra_env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            sys.executable, "-m", "pytest", "--collect-only", "-q",
            "-c", "pyproject.toml", "--rootdir=.", "-p", "no:cacheprovider",
            *files, "-k", "sample",
        ],
        cwd=PY_ROOT,
        capture_output=True,
        text=True,
        env=_environment(extra_env or {}),
        timeout=300,
        check=False,
    )


@pytest.mark.parametrize("order", ["foreign-first", "trees-first"])
@pytest.mark.parametrize(
    ("trees", "owner_env", "other_env"),
    [
        (_FILES, "AGENTCTL_INCLUDE_QUARANTINED", "WRKSLOTS_INCLUDE_QUARANTINED"),
        ((_FILES[1],), "AGENTCTL_INCLUDE_QUARANTINED", "WRKSLOTS_INCLUDE_QUARANTINED"),
        ((_FILES[0],), "WRKSLOTS_INCLUDE_QUARANTINED", "AGENTCTL_INCLUDE_QUARANTINED"),
    ],
)
def test_foreign_tree_ownership(
    order: str, trees: tuple[str, ...], owner_env: str, other_env: str
) -> None:
    """Items outside both trees follow the stated rule, in either order.

    The general ``py/tests`` source owns a foreign tree whenever it's
    loaded, and the only source owns it otherwise -- so adding
    ``py/tests`` to a wrkslots-only session does move the owner, in that
    one direction. Argument and registration order don't matter, which
    is the property that counts. A foreign tree collected alone loads
    no conftest at all, so that shape enforces nothing and isn't here.
    """

    files = (_FOREIGN_FILE, *trees) if order == "foreign-first" else (*trees, _FOREIGN_FILE)
    expired = _FOREIGN + "test_quarantine_sample_expired"
    future = _FOREIGN + "test_quarantine_sample_future"

    result = _collect_files(files)
    out = result.stdout + result.stderr
    assert result.returncode == 0, out
    assert expired in _collected(out) and future not in _collected(out)
    assert _summary(out, "quarantined:").count(future) == 1

    result = _collect_files(files, {owner_env: "1"})
    out = result.stdout + result.stderr
    assert result.returncode == 0, out
    assert future in _collected(out), out

    result = _collect_files(files, {other_env: "1"})
    out = result.stdout + result.stderr
    assert result.returncode == 0, out
    assert future not in _collected(out), out
