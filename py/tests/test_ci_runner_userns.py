"""The hosted runner's user-namespace setup (#3460), every branch off a runner.

The sysctl is a file in a temporary directory and the commands are scripted, so nothing here
touches a real kernel setting or runs sudo.
"""

from __future__ import annotations

import io
import subprocess
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))

import ci_runner_userns as setup  # noqa: E402

SUDO = ["sudo", "-n", "sysctl", "-w", f"{setup.KEY}=0"]
PROBE = list(setup.NAMESPACE_PROBE)
MAPS = "0\n0\nuid_map:\n0 1001 1\ngid_map:\n0 1001 1"


class Runner:
    """Scripted commands against a sysctl that is a file."""

    def __init__(self, proc: Path, *, sudo: tuple[int, str] = (0, ""), applies: bool = True,
                 probe: tuple[int, str] = (0, MAPS)) -> None:
        self.proc, self.sudo, self.applies, self.probe = proc, sudo, applies, probe
        self.calls: list[list[str]] = []

    def __call__(self, argv: list[str]) -> tuple[int, str]:
        self.calls.append(list(argv))
        if argv == SUDO:
            if self.applies:
                self.proc.write_text("0\n")
            return self.sudo
        assert argv == PROBE, argv
        return self.probe


def _proc(tmp_path: Path, value: str | None) -> Path:
    proc = tmp_path / "apparmor_restrict_unprivileged_userns"
    if value is not None:
        proc.write_text(value + "\n")
    return proc


def _go(proc: Path, runner: Runner, env: dict[str, str] | None = None) -> tuple[int, str, str]:
    out, summary = io.StringIO(), io.StringIO()
    status = setup.relax(proc, runner, out, summary, env or {})
    return status, out.getvalue(), summary.getvalue()


def test_a_restricted_runner_is_relaxed_and_says_before_and_after(tmp_path: Path) -> None:
    proc = _proc(tmp_path, "1")
    runner = Runner(proc)
    status, out, summary = _go(proc, runner,
                               {"ImageOS": "ubuntu26", "ImageVersion": "20261214.36.1"})
    assert status == 0
    # Exactly the command the probe proved, then the shards' own namespace command: nothing else.
    assert runner.calls == [SUDO, PROBE]
    assert "runner image ubuntu26/20261214.36.1" in out
    assert f"before: {setup.KEY} = 1" in out
    assert f"after: {setup.KEY} = 0" in out
    assert out.index("before:") < out.index("sysctl -w") < out.index("after:")
    assert "uid_map:\n    0 1001 1" in out          # the maps the probe's namespace shows
    assert "::error" not in out and "::warning" not in out
    assert summary.startswith("### user namespaces on this runner")
    assert f"before: {setup.KEY} = 1" in summary and f"after: {setup.KEY} = 0" in summary


@pytest.mark.parametrize("value", ["2", "restricted", ""])
def test_any_value_but_zero_is_a_restriction_to_lift(tmp_path: Path, value: str) -> None:
    proc = _proc(tmp_path, value)
    runner = Runner(proc)
    status, out, _ = _go(proc, runner)
    assert status == 0 and runner.calls[0] == SUDO
    assert f"after: {setup.KEY} = 0" in out


def test_an_unrestricted_runner_is_left_alone(tmp_path: Path) -> None:
    proc = _proc(tmp_path, "0")
    runner = Runner(proc)
    status, out, _ = _go(proc, runner)
    assert status == 0
    assert runner.calls == [PROBE]                  # no sudo when there is nothing to apply
    assert f"before: {setup.KEY} = 0" in out and f"after: {setup.KEY} = 0" in out
    assert "already 0" in out


def test_a_kernel_without_the_key_is_left_alone_and_says_what_it_saw(tmp_path: Path) -> None:
    proc = _proc(tmp_path, None)
    runner = Runner(proc)
    status, out, _ = _go(proc, runner)
    assert status == 0
    assert runner.calls == [PROBE]
    assert f"before: {setup.KEY} = absent" in out and f"after: {setup.KEY} = absent" in out
    # An absent key is a reading, not a finding about the kernel: a masked /proc looks the same.
    assert "no such AppArmor setting is visible here" in out
    assert "has no AppArmor restriction" not in out


def test_the_after_line_is_a_second_reading_even_when_nothing_was_applied(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    proc = _proc(tmp_path, "0")
    seen: list[str] = []
    original = setup._read

    def reading(path: Path) -> str | None:
        seen.append("read")
        return original(path)

    monkeypatch.setattr(setup, "_read", reading)
    status, _, _ = _go(proc, Runner(proc))
    assert status == 0 and len(seen) == 2           # before and after


@pytest.mark.parametrize("sudo", [(1, "sudo: a password is required"),
                                  (124, "no answer within 60s"),
                                  (127, "could not start sudo: [Errno 2]")])
def test_a_setting_that_cannot_be_applied_reds_the_job_by_name(
        tmp_path: Path, sudo: tuple[int, str]) -> None:
    proc = _proc(tmp_path, "1")
    runner = Runner(proc, sudo=sudo, applies=False)
    status, out, summary = _go(proc, runner)
    assert status == 1
    assert runner.calls == [SUDO]                    # no namespace probe after a failed apply
    assert f"::error title=user namespaces stay restricted::could not set {setup.KEY} to 0" in out
    assert "the steps that need a user namespace cannot run on this runner" in out
    assert f"after: {setup.KEY} = 1" in out and sudo[1] in out
    assert "ERROR: could not set" in summary


def test_a_failed_command_is_red_even_when_the_value_reads_zero_afterwards(
        tmp_path: Path) -> None:
    """The attempt itself didn't succeed, so nothing here says why the value is 0."""
    proc = _proc(tmp_path, "1")
    runner = Runner(proc, sudo=(1, "sysctl: setting key: Operation not permitted"), applies=True)
    status, out, _ = _go(proc, runner)
    assert status == 1 and runner.calls == [SUDO]
    assert f"after: {setup.KEY} = 0" in out and "::error" in out


def test_a_command_that_says_ok_but_changed_nothing_is_still_red(tmp_path: Path) -> None:
    proc = _proc(tmp_path, "1")
    runner = Runner(proc, applies=False)
    status, out, _ = _go(proc, runner)
    assert status == 1
    assert "::error" in out and f"after: {setup.KEY} = 1" in out


def test_a_setting_that_cannot_be_read_is_not_absent(tmp_path: Path) -> None:
    unreadable = tmp_path / "unreadable"
    unreadable.mkdir()                               # reading a directory is an OSError
    runner = Runner(unreadable)
    status, out, summary = _go(unreadable, runner)
    assert status == 1 and runner.calls == []
    assert "::error title=user namespace setting unreadable::" in out
    assert "ERROR:" in summary

    binary = tmp_path / "binary"
    binary.write_bytes(b"\xff\xfe\n")                # not text: a named red, not a traceback
    status, out, _ = _go(binary, Runner(binary))
    assert status == 1 and "::error title=user namespace setting unreadable::" in out

    (tmp_path / "later").mkdir()
    later = _proc(tmp_path / "later", "1")

    class Vanishing(Runner):
        def __call__(self, argv: list[str]) -> tuple[int, str]:
            self.calls.append(list(argv))
            self.proc.unlink()
            self.proc.mkdir()                        # readable before, unreadable after
            return 0, ""

    status, out, _ = _go(later, Vanishing(later))
    assert status == 1 and "could not read" in out and "::error" in out


@pytest.mark.parametrize("value", ["1", "0", None])
def test_a_namespace_that_cannot_be_made_reds_the_job_on_every_route(
        tmp_path: Path, value: str | None) -> None:
    """Relaxed, already 0 or absent: a refusal by any other policy is still a red job."""
    proc = _proc(tmp_path, value)
    runner = Runner(proc, probe=(1, "unshare: write failed /proc/self/uid_map: Operation not "
                                    "permitted"))
    status, out, summary = _go(proc, runner)
    assert status == 1
    assert runner.calls[-1] == PROBE
    assert "::error title=user namespace probe failed::" in out
    assert "failed (exit 1)" in out and "Operation not permitted" in out
    assert "ERROR:" in summary


def test_a_probe_that_gives_no_answer_is_no_result_not_a_pass(tmp_path: Path) -> None:
    proc = _proc(tmp_path, "0")
    status, out, _ = _go(proc, Runner(proc, probe=(setup.NO_ANSWER, "no answer within 60s")))
    assert status == 1 and "gave no answer" in out


def test_the_probe_is_the_shards_own_namespace_command() -> None:
    assert setup.NAMESPACE_PROBE[:6] == ("unshare", "--user", "--map-root-user", "--pid",
                                         "--fork", "--mount-proc")
    assert "/proc/self/uid_map" in setup.NAMESPACE_PROBE[-1]
    assert "/proc/self/gid_map" in setup.NAMESPACE_PROBE[-1]
    assert setup.KEY == "kernel.apparmor_restrict_unprivileged_userns"
    assert setup.PROC_PATH == Path("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")


def test_the_real_runner_reports_a_command_that_cannot_answer(
        monkeypatch: pytest.MonkeyPatch) -> None:
    assert setup._run(["definitely-not-a-command-3460"])[0] == 127
    assert setup._run([sys.executable, "-c", "print('hi')"]) == (0, "hi")
    assert setup._run([sys.executable, "-c", "import sys; sys.exit(3)"])[0] == 3

    def hang(argv: list[str], **_: object) -> subprocess.CompletedProcess[str]:
        raise subprocess.TimeoutExpired(argv, 1)

    monkeypatch.setattr(subprocess, "run", hang)
    code, text = setup._run(["sudo", "-n", "true"])
    assert code == setup.NO_ANSWER and "no answer within" in text


def test_main_takes_no_arguments(capsys: pytest.CaptureFixture[str]) -> None:
    assert setup.main(["--force"]) == 2
    assert "usage:" in capsys.readouterr().err
