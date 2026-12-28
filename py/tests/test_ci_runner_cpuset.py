"""The hosted runner's cpuset setup: refuses elsewhere, reads back, never goes on without it."""
from __future__ import annotations

import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import ci_runner_cpuset as setup

HOSTED = {"RUNNER_ENVIRONMENT": "github-hosted"}


def _manager(root: Path, controllers: str) -> Path:
    path = root / "user.slice/user-7.slice/user@7.service/cgroup.controllers"
    path.parent.mkdir(parents=True)
    path.write_text(controllers)
    return path


@pytest.mark.parametrize("environ", [{}, {"RUNNER_ENVIRONMENT": "self-hosted"}])
def test_nothing_runs_off_a_hosted_runner(tmp_path: Path, environ: dict[str, str]) -> None:
    _manager(tmp_path, "cpu memory pids\n")
    assert setup.delegate(7, "u", environ, lambda *_: pytest.fail("ran a command"), tmp_path) == 2


def test_a_manager_that_has_it_is_left_alone(tmp_path: Path) -> None:
    _manager(tmp_path, "cpuset cpu memory\n")
    assert setup.delegate(7, "u", HOSTED, lambda *_: pytest.fail("ran a command"), tmp_path) == 0


@pytest.mark.parametrize("works", [True, False])
def test_the_result_is_read_back(tmp_path: Path, works: bool) -> None:
    path, ran = _manager(tmp_path, "cpu memory pids\n"), []

    def run(argv: list[str], text: str) -> tuple[int, str]:
        ran.append((argv, text))
        if works and "restart" in argv:
            path.write_text("cpuset cpu io memory pids\n")
        return 0, ""

    assert setup.delegate(7, "u", HOSTED, run, tmp_path) == (0 if works else 1)
    assert all(argv[:2] == ["sudo", "-n"] for argv, _ in ran)
    assert (["sudo", "-n", "tee", setup.DROP_IN], setup.SETTING) in ran
    assert ran[-1][0][2:] == ["systemctl", "restart", "user@7.service"]


def test_a_failed_command_stops_it(tmp_path: Path) -> None:
    _manager(tmp_path, "cpu\n")
    ran = []

    def run(argv: list[str], _text: str) -> tuple[int, str]:
        ran.append(argv)
        return 1, "no"

    assert setup.delegate(7, "u", HOSTED, run, tmp_path) == 1 and len(ran) == 1
