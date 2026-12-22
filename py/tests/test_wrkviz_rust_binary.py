"""The wrkviz differential's shared Rust build helper (#2318)."""

from __future__ import annotations

import json
import subprocess
from pathlib import Path
from typing import Protocol

import pytest

from tests import adapter_cache
from tests.wrkviz_rust_binary import main, normalized_argparse, rust_wrkvizd


@pytest.fixture(autouse=True)
def _no_adapter_cache(monkeypatch: pytest.MonkeyPatch) -> None:
    """These tests fake Cargo; the host cache (#2340) has its own tests."""
    monkeypatch.setattr(adapter_cache, "ROOT", None)


class _CargoFake(Protocol):
    def __call__(
        self, command: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]: ...


def _fake_cargo(monkeypatch: pytest.MonkeyPatch, cargo: _CargoFake) -> None:
    """Fake Cargo only; the provenance stamp's Git reads stay real.

    ``adapter_cache.ROOT = None`` is the disabled cache, not a stamp
    opt-out: a binary Cargo just built here still gets this checkout's
    commit (#3199), so the helper snapshots HEAD and the package's inputs
    around the build. Sending those Git calls to the Cargo fake would
    either break on its arguments or, worse, answer with something that
    isn't a commit and quietly leave the binary unstamped. Real Git
    keeps the stamp honest, and anything that is neither Cargo nor Git
    is a subprocess this test never meant to allow.
    """
    real_run = subprocess.run

    def run(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        if command[0] == "cargo":
            return cargo(command, **kwargs)
        assert command[0] == "git", f"unexpected subprocess {command!r}"
        return real_run(command, **kwargs)  # type: ignore[call-overload, no-any-return]

    monkeypatch.setattr(subprocess, "run", run)


def _artifact(binary: Path) -> str:
    return json.dumps({
        "reason": "compiler-artifact", "target": {"name": "wrkvizd", "kind": ["bin"]},
        "executable": str(binary),
    })


def test_builds_a_private_locked_job_capped_target_once_per_process(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    binary = tmp_path / "release" / "wrkvizd"
    binary.parent.mkdir(parents=True)
    binary.touch()
    builds: list[tuple[list[str], dict[str, str]]] = []

    def build(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        assert kwargs["check"] is True
        env = kwargs["env"]
        assert isinstance(env, dict)
        builds.append((command, env))
        return subprocess.CompletedProcess(command, 0, _artifact(binary))

    _fake_cargo(monkeypatch, build)
    rust_wrkvizd.cache_clear()
    try:
        assert rust_wrkvizd() == binary
        assert rust_wrkvizd() == binary
        assert len(builds) == 1
        # A new test process must check source freshness, even with an existing executable.
        rust_wrkvizd.cache_clear()
        assert rust_wrkvizd() == binary
        assert len(builds) == 2
    finally:
        rust_wrkvizd.cache_clear()
    command, env = builds[0]
    assert command[:2] == ["cargo", "build"]
    assert "--locked" in command and "--release" in command
    assert command[command.index("-p") + 1] == "wrkviz"
    assert command[command.index("--bin") + 1] == "wrkvizd"
    assert command[command.index("--target-dir") + 1].endswith("/validation-adapters/wrkviz")
    assert env["CARGO_BUILD_JOBS"] == "2"


def test_a_failed_build_cannot_use_an_old_binary(monkeypatch: pytest.MonkeyPatch) -> None:
    def fail(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        del kwargs
        raise subprocess.CalledProcessError(1, command, stderr="compile failed")

    _fake_cargo(monkeypatch, fail)
    rust_wrkvizd.cache_clear()
    try:
        with pytest.raises(subprocess.CalledProcessError):
            rust_wrkvizd()
        assert rust_wrkvizd.cache_info().currsize == 0
    finally:
        rust_wrkvizd.cache_clear()


def test_a_build_that_reports_no_executable_is_refused(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def build(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        del kwargs
        return subprocess.CompletedProcess(
            command, 0, json.dumps({"reason": "build-finished", "success": True})
        )

    _fake_cargo(monkeypatch, build)
    rust_wrkvizd.cache_clear()
    try:
        with pytest.raises(RuntimeError, match="did not report a wrkvizd executable"):
            rust_wrkvizd()
    finally:
        rust_wrkvizd.cache_clear()


def test_build_step_builds_the_executable_and_names_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """``python.wrkviz.build-rust`` runs the helper as a script before the shards."""
    binary = tmp_path / "release" / "wrkvizd"
    binary.parent.mkdir(parents=True)
    binary.touch()
    _fake_cargo(
        monkeypatch,
        lambda command, **kwargs: subprocess.CompletedProcess(command, 0, _artifact(binary)),
    )
    rust_wrkvizd.cache_clear()
    try:
        assert main() == 0
    finally:
        rust_wrkvizd.cache_clear()
    assert capsys.readouterr().out == f"{binary}\nadapter-cache: disabled\n"


def test_build_step_failure_shows_the_compiler_diagnostics(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    rendered = "error[E0425]: cannot find value `x` in this scope\n"
    stdout = "\n".join([
        json.dumps({"reason": "compiler-message", "message": {"rendered": rendered}}),
        "not json",
        json.dumps({"reason": "build-finished", "success": False}),
    ])

    def fail(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        del kwargs
        raise subprocess.CalledProcessError(
            101, command, output=stdout, stderr="error: could not compile `wrkviz`\n"
        )

    _fake_cargo(monkeypatch, fail)
    rust_wrkvizd.cache_clear()
    try:
        assert main() == 1
    finally:
        rust_wrkvizd.cache_clear()
    err = capsys.readouterr().err
    assert rendered in err
    assert "error: could not compile `wrkviz`" in err
    assert "Cargo exited 101" in err


def test_normalized_argparse_erases_only_choice_quoting() -> None:
    """The quote rule can't excuse a different refusal.

    Python 3.10 (and 3.14) quotes every choice while 3.12 and the
    Rust edition don't, so the hosted query-list case went red on
    quotes alone. Normalizing has to close exactly that gap: a
    different value, a different choice list, or a quote anywhere
    else in the message still compares as a difference.
    """
    quoted = ("usage: wrkviz query list [-h] {teams,agents}\n"
              "wrkviz query list: error: argument resource: "
              "invalid choice: 'bogus' (choose from 'teams', 'agents')\n")
    bare = ("usage: wrkviz query list [-h] {teams,agents}\n"
            "wrkviz query list: error: argument resource: "
            "invalid choice: 'bogus' (choose from teams, agents)\n")
    assert normalized_argparse(quoted) == normalized_argparse(bare)
    for different in (
        bare.replace("'bogus'", "'other'"),
        bare.replace("teams, agents", "teams"),
        bare.replace("teams, agents", "agents, teams"),
        bare + "wrkviz: no archive at '/tmp/x'\n",
        quoted.replace("[-h]", "[-h] '--help'"),
    ):
        assert normalized_argparse(different) != normalized_argparse(bare), different
    # A message with no invalid choice passes through untouched.
    plain = "wrkviz: no archive at '/tmp/x'\n"
    assert normalized_argparse(plain) == plain
