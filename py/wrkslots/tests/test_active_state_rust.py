"""Differential: wrkslotsd parse-state against the Python shard loader.

#562 rust-primary-wrkslots slice 3. Fixture projects carry an
ACTIVE.<machine>.json shard; the Python loader's normalized state
(`_active_to_obj` over `_load_active_snapshot(..., require_repository=False)`)
and the Rust command must agree, including refusal messages.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from collections.abc import Callable
from pathlib import Path
from typing import Protocol, cast

import pytest
from wrkslots import cli as wrkslots_cli

from tests import adapter_cache, artifact_bundle

import build_stamped  # noqa: E402  (the cache module puts scripts/ on the path)
from wrkslots.tests import rust_binary
from wrkslots.tests.rust_binary import main as rust_binary_main
from wrkslots.tests.rust_binary import rust_wrkslotsd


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


def test_rust_adapter_build_is_checked_once_per_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    binary = tmp_path / "explicit-target" / "release" / "wrkslotsd"
    binary.parent.mkdir(parents=True)
    binary.touch()
    binary.chmod(0o755)
    builds: list[list[str]] = []

    def build(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        assert kwargs["check"] is True
        assert command[command.index("--target-dir") + 1].endswith(
            "/validation-adapters/wrkslotsd"
        )
        builds.append(command)
        return subprocess.CompletedProcess(command, 0, json.dumps({
            "reason": "compiler-artifact", "target": {"name": "wrkslotsd", "kind": ["bin"]},
            "executable": str(binary),
        }))

    monkeypatch.setattr(adapter_cache, "ROOT", None)  # these fake Cargo; #2340 has its own tests
    _fake_cargo(monkeypatch, build)
    rust_wrkslotsd.cache_clear()
    try:
        assert rust_wrkslotsd() == binary
        assert rust_wrkslotsd() == binary
        assert len(builds) == 1
        # A new test process must check source freshness, even with an existing executable.
        rust_wrkslotsd.cache_clear()
        assert rust_wrkslotsd() == binary
        assert len(builds) == 2
    finally:
        rust_wrkslotsd.cache_clear()


def test_rust_adapter_failed_build_cannot_use_an_old_binary(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def fail(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        del kwargs
        raise subprocess.CalledProcessError(1, command, stderr="compile failed")

    monkeypatch.setattr(adapter_cache, "ROOT", None)  # these fake Cargo; #2340 has its own tests
    _fake_cargo(monkeypatch, fail)
    rust_wrkslotsd.cache_clear()
    try:
        with pytest.raises(subprocess.CalledProcessError):
            rust_wrkslotsd()
        assert rust_wrkslotsd.cache_info().currsize == 0
    finally:
        rust_wrkslotsd.cache_clear()


def test_build_step_builds_the_adapter_and_names_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """``python.wrkslots.build-rust`` runs the helper as a script before the shards (#2318)."""
    binary = tmp_path / "release" / "wrkslotsd"
    binary.parent.mkdir(parents=True)
    binary.touch()
    binary.chmod(0o755)
    builds: list[list[str]] = []

    def build(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        del kwargs
        builds.append(command)
        return subprocess.CompletedProcess(command, 0, json.dumps({
            "reason": "compiler-artifact", "target": {"name": "wrkslotsd", "kind": ["bin"]},
            "executable": str(binary),
        }))

    monkeypatch.setattr(adapter_cache, "ROOT", None)  # these fake Cargo; #2340 has its own tests
    _fake_cargo(monkeypatch, build)
    rust_wrkslotsd.cache_clear()
    try:
        assert rust_binary_main() == 0
    finally:
        rust_wrkslotsd.cache_clear()
    assert [command[command.index("-p") + 1] for command in builds] == ["wrkslotsd"]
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
            101, command, output=stdout, stderr="error: could not compile `wrkslotsd`\n"
        )

    monkeypatch.setattr(adapter_cache, "ROOT", None)  # these fake Cargo; #2340 has its own tests
    _fake_cargo(monkeypatch, fail)
    rust_wrkslotsd.cache_clear()
    try:
        assert rust_binary_main() == 1
    finally:
        rust_wrkslotsd.cache_clear()
    err = capsys.readouterr().err
    assert rendered in err
    assert "error: could not compile `wrkslotsd`" in err
    assert "Cargo exited 101" in err



def _adapter_binary(tmp_path: Path, name: str = "wrkslotsd") -> Path:
    binary = tmp_path / "release" / name
    binary.parent.mkdir(exist_ok=True)
    binary.write_bytes(b"executable")
    binary.chmod(0o755)
    return binary


def _artifact(path: Path, name: str = "wrkslotsd") -> str:
    return json.dumps({"reason": "compiler-artifact",
                       "target": {"name": name, "kind": ["bin"]},
                       "executable": str(path)})


def _cargo_answer(monkeypatch: pytest.MonkeyPatch, lines: list[str],
                  *, stamp: bool = False) -> list[list[str]]:
    # The stamp's Git snapshot is the slow part of a fake build, and the
    # cases above already keep it real. One case below does too, to show
    # the provenance lands; the rest say there's no HEAD to stamp with,
    # which is a shape the cache already handles on purpose.
    if not stamp:
        monkeypatch.setattr(adapter_cache, "stamp_before", lambda *a, **k: None)
    calls: list[list[str]] = []

    def build(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        del kwargs
        calls.append(command)
        return subprocess.CompletedProcess(command, 0, "\n".join(lines))

    monkeypatch.setattr(adapter_cache, "ROOT", None)
    _fake_cargo(monkeypatch, build)
    return calls


def _no_subprocess(monkeypatch: pytest.MonkeyPatch) -> None:
    def refuse(*args: object, **kwargs: object) -> subprocess.CompletedProcess[str]:
        raise AssertionError("a subprocess ran")

    monkeypatch.setattr(subprocess, "run", refuse)


@pytest.mark.parametrize("words", [["--help"], ["-h"]])
def test_adapter_help_builds_nothing(words: list[str], monkeypatch: pytest.MonkeyPatch,
                                     capsys: pytest.CaptureFixture[str]) -> None:
    _no_subprocess(monkeypatch)
    assert rust_binary_main(words) == 0
    out = capsys.readouterr().out
    assert "usage: rust_binary.py [--json] | --help" in out
    assert "Exit codes:" in out
    assert "python3 py/wrkslots/tests/rust_binary.py --json" in out


@pytest.mark.parametrize("words", [["--bogus"], ["extra"], ["--help", "--json"],
                                   ["--json", "--json"], ["--"], ["-h", "x"],
                                   ["--json", "extra"]])
def test_a_bogus_adapter_command_line_builds_nothing(
        words: list[str], monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    _no_subprocess(monkeypatch)
    assert rust_binary_main(words) == 2
    captured = capsys.readouterr()
    assert "usage: rust_binary.py" in captured.err
    if "--json" in words:
        document = json.loads(captured.out)
        assert document["schema"] == "wrkslots-adapter-error/v1"
        assert document["exit_code"] == 2
    else:
        assert captured.out == ""


def test_the_adapter_script_judges_its_own_arguments(tmp_path: Path) -> None:
    # The entry point, not just main(): a script that never passed
    # sys.argv along would build here, and there's no Cargo to build with.
    script = Path(rust_binary.__file__)
    env = dict(os.environ, PATH=str(tmp_path), PYTHONDONTWRITEBYTECODE="1",
               AGENT_UTILS_ADAPTER_CACHE="off")
    help_run = subprocess.run([sys.executable, str(script), "--help"],
                              capture_output=True, text=True, env=env, timeout=60)
    assert help_run.returncode == 0 and "usage:" in help_run.stdout
    bogus = subprocess.run([sys.executable, str(script), "--bogus", "--json"],
                           capture_output=True, text=True, env=env, timeout=60)
    assert bogus.returncode == 2
    assert json.loads(bogus.stdout)["exit_code"] == 2
    missing = subprocess.run([sys.executable, str(script)],
                             capture_output=True, text=True, env=env, timeout=60)
    assert missing.returncode == 1
    assert "Traceback" not in missing.stderr and "cargo" in missing.stderr


def _run_adapter_script(tmp_path: Path, words: list[str], *,
                        stdout: bytes, stderr: bytes,
                        cargo_exit: int) -> subprocess.CompletedProcess[str]:
    # A real fake Cargo script through the entry point, because a mocked
    # subprocess.run replaces the decode along with the process and can't
    # see a strict one. The cache is off, so neither a bundle nor a cache
    # entry can answer before Cargo runs, while Git stays on the path
    # behind the fake so the stamp's reads stay real where there's a HEAD.
    cargo = tmp_path / "cargo"
    cargo.write_text(
        f"#!{sys.executable}\nimport sys\n"
        f"sys.stdout.buffer.write({stdout!r})\n"
        f"sys.stderr.buffer.write({stderr!r})\n"
        f"sys.exit({cargo_exit})\n", encoding="utf-8")
    cargo.chmod(0o755)
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1",
               AGENT_UTILS_ADAPTER_CACHE="off", PYTHONIOENCODING="utf-8",
               PATH=str(tmp_path) + os.pathsep + os.environ.get("PATH", ""))
    env.pop("DAGRUN_ARTIFACT_READY_DIR", None)
    env.pop("DAGRUN_OUTER_RUN", None)
    return subprocess.run([sys.executable, str(Path(rust_binary.__file__)), *words],
                          capture_output=True, text=True, encoding="utf-8",
                          errors="replace", env=env, timeout=60)


@pytest.mark.parametrize("words", [[], ["--json"]])
@pytest.mark.parametrize("shape", ["garbled-warning", "garbled-stdout",
                                   "garbled-diagnostic"])
def test_cargo_bytes_that_arent_utf8_dont_lose_the_build(
        shape: str, words: list[str], tmp_path: Path) -> None:
    binary = _adapter_binary(tmp_path)
    diagnostic = json.dumps({"reason": "compiler-message", "message": {
        "rendered": "error[E0425]: cannot find value `x` in this scope\n"}})
    stdout, stderr, cargo_exit = {
        # A valid artifact beside a warning in Latin-1: the strict decode
        # turned this successful build into exit 1 with only a codec line.
        "garbled-warning": ((_artifact(binary) + "\n").encode(),
                            b"warning: caf\xe9 path \xff\n", 0),
        "garbled-stdout": (b"\xff\xfe not utf8\n", b"", 0),
        "garbled-diagnostic": ((diagnostic + "\n").encode(),
                               b"error: could not compile caf\xe9 \xff\xfe\n", 101),
    }[shape]
    run = _run_adapter_script(tmp_path, words, stdout=stdout, stderr=stderr,
                              cargo_exit=cargo_exit)
    assert "Traceback" not in run.stderr and "codec can't decode" not in run.stderr
    if shape == "garbled-warning":
        # The build itself survives, in whichever answer was asked for.
        assert run.returncode == 0
        if words == ["--json"]:
            document = json.loads(run.stdout)
            assert document["schema"] == "wrkslots-adapter-build/v1"
            assert document["executables"] == {"wrkslotsd": str(binary)}
            assert document["bundle"] is None
            assert document["cache_summary"] == "adapter-cache: disabled"
        else:
            assert run.stdout == f"{binary}\nadapter-cache: disabled\n"
        return
    assert run.returncode == 1
    if shape == "garbled-stdout":
        # Garbled stdout reaches the judging and reads as what it is.
        assert "isn't JSON" in run.stderr
    else:
        # The diagnostic itself survives on stderr, replacement
        # characters and all, beside the one failure line.
        assert "error[E0425]" in run.stderr
        assert "error: could not compile caf\ufffd" in run.stderr
        assert "Cargo exited 101" in run.stderr
    if words == ["--json"]:
        document = json.loads(run.stdout)
        assert document["schema"] == "wrkslots-adapter-error/v1"
        assert document["exit_code"] == 1
        expected = "isn't JSON" if shape == "garbled-stdout" else "Cargo exited 101"
        assert expected in document["message"]
    else:
        assert run.stdout == ""


@pytest.mark.parametrize("words", [[], ["--json"]])
def test_a_deeply_nested_cargo_line_doesnt_erase_the_diagnostics(
        words: list[str], tmp_path: Path) -> None:
    # _diagnostics runs inside the CalledProcessError handler, where no
    # sibling handler can rescue it, so a line nested past the recursion
    # limit used to traceback after printing the first diagnostic.
    lines = [
        json.dumps({"reason": "compiler-message",
                    "message": {"rendered": "error[E0425]: first\n"}}),
        "[" * 10000,
        json.dumps({"reason": "compiler-message",
                    "message": {"rendered": "error[E0308]: second\n"}}),
    ]
    run = _run_adapter_script(
        tmp_path, words, stdout=("\n".join(lines) + "\n").encode(),
        stderr=b"error: could not compile `wrkslotsd`\n", cargo_exit=101)
    assert run.returncode == 1
    assert "Traceback" not in run.stderr and "RecursionError" not in run.stderr
    assert "error[E0425]: first" in run.stderr
    assert "error[E0308]: second" in run.stderr
    assert "error: could not compile `wrkslotsd`" in run.stderr
    if words == ["--json"]:
        document = json.loads(run.stdout)
        assert document["schema"] == "wrkslots-adapter-error/v1"
        assert document["exit_code"] == 1
        assert "Cargo exited 101" in document["message"]
    else:
        assert run.stdout == "" and "Cargo exited 101" in run.stderr


def test_a_deeply_nested_cargo_line_isnt_json_to_a_library_caller(
        monkeypatch: pytest.MonkeyPatch) -> None:
    # RecursionError is a RuntimeError already, so main() relabelled it at
    # exit 1; a library caller still wants the named refusal instead.
    _cargo_answer(monkeypatch, ["[" * 10000])
    with pytest.raises(RuntimeError, match="isn't JSON"):
        rust_binary._cargo_build({})


@pytest.mark.parametrize("lines,words", [
    (["cargo says hi"], "isn't JSON"),
    (["42"], "non-object"),
    (["[]"], "non-object"),
    ([], "did not report"),
])
def test_cargos_answer_is_judged_whole(lines: list[str], words: str,
                                       monkeypatch: pytest.MonkeyPatch,
                                       capsys: pytest.CaptureFixture[str]) -> None:
    _cargo_answer(monkeypatch, lines)
    rust_wrkslotsd.cache_clear()
    try:
        assert rust_binary_main([]) == 1
        captured = capsys.readouterr()
        assert captured.out == "" and words in captured.err
        assert "Traceback" not in captured.err
    finally:
        rust_wrkslotsd.cache_clear()


def test_a_bad_line_after_the_binary_still_counts(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    # Returning at the first match never read the rest of Cargo's answer.
    binary = _adapter_binary(tmp_path)
    _cargo_answer(monkeypatch, [_artifact(binary), "cargo says hi"])
    rust_wrkslotsd.cache_clear()
    try:
        assert rust_binary_main([]) == 1
        assert "isn't JSON" in capsys.readouterr().err
    finally:
        rust_wrkslotsd.cache_clear()


def test_two_paths_for_wrkslotsd_refuse(tmp_path: Path,
                                        monkeypatch: pytest.MonkeyPatch,
                                        capsys: pytest.CaptureFixture[str]) -> None:
    binary = _adapter_binary(tmp_path)
    other = _adapter_binary(tmp_path, "other")
    _cargo_answer(monkeypatch, [_artifact(binary), _artifact(other)])
    rust_wrkslotsd.cache_clear()
    try:
        assert rust_binary_main(["--json"]) == 1
        document = json.loads(capsys.readouterr().out)
        assert document["exit_code"] == 1 and "two paths" in document["message"]
    finally:
        rust_wrkslotsd.cache_clear()


def test_a_repeated_artifact_and_a_blank_line_are_one_executable(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    binary = _adapter_binary(tmp_path)
    line = _artifact(binary)
    _cargo_answer(monkeypatch, ["", line, _artifact(binary, "other"), line])
    assert rust_binary._cargo_build({}) == binary


def test_an_executable_we_cant_stat_is_missing(tmp_path: Path,
                                               monkeypatch: pytest.MonkeyPatch) -> None:
    hidden = tmp_path / "hidden"
    hidden.mkdir()
    binary = hidden / "wrkslotsd"
    binary.write_bytes(b"x")
    _cargo_answer(monkeypatch, [_artifact(binary)])
    hidden.chmod(0)
    try:
        try:
            present = binary.is_file()
        except OSError:
            present = False
        if present:
            pytest.skip("this process can stat through a mode-000 parent")
        with pytest.raises(RuntimeError, match="did not report"):
            rust_binary._cargo_build({})
    finally:
        hidden.chmod(0o755)


def test_adapter_json_names_the_executable(tmp_path: Path,
                                           monkeypatch: pytest.MonkeyPatch,
                                           capsys: pytest.CaptureFixture[str]) -> None:
    binary = _adapter_binary(tmp_path)
    _cargo_answer(monkeypatch, [_artifact(binary)], stamp=True)
    rust_wrkslotsd.cache_clear()
    try:
        assert rust_binary_main(["--json"]) == 0
        document = json.loads(capsys.readouterr().out)
        assert document["schema"] == "wrkslots-adapter-build/v1"
        # The fake Cargo built outside the target, so the export was
        # declined; a standalone run keeps its success and says so.
        assert document["bundle"] is None
        assert document["executables"] == {"wrkslotsd": str(binary)}
        assert document["cache_summary"] == "adapter-cache: disabled"
        # The stamp still landed beside the fake's binary, since the
        # disabled cache isn't a stamp opt-out.
        assert binary.with_name("wrkslotsd.provenance").is_file()
    finally:
        rust_wrkslotsd.cache_clear()


def test_the_bundle_leads_the_adapter_text_answer(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    binary = _adapter_binary(tmp_path)
    _cargo_answer(monkeypatch, [_artifact(binary)])
    monkeypatch.setattr(artifact_bundle, "export", lambda *a, **k: tmp_path / "bundle")
    rust_wrkslotsd.cache_clear()
    try:
        assert rust_binary_main([]) == 0
        assert capsys.readouterr().out.splitlines() == [
            str(tmp_path / "bundle"), str(binary), "adapter-cache: disabled"]
    finally:
        rust_wrkslotsd.cache_clear()


def test_an_export_the_disk_refused_is_one_line(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    binary = _adapter_binary(tmp_path)
    _cargo_answer(monkeypatch, [_artifact(binary)])

    def refuse(*args: object, **kwargs: object) -> Path:
        raise OSError("No space left on device")

    monkeypatch.setattr(artifact_bundle, "export", refuse)
    rust_wrkslotsd.cache_clear()
    try:
        assert rust_binary_main([]) == 1
        captured = capsys.readouterr()
        assert captured.out == "" and "No space left" in captured.err
    finally:
        rust_wrkslotsd.cache_clear()


def test_a_stamp_refusal_fails_rather_than_rebuilding(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    # A tree that moved during the build has no honest revision. The
    # script reports that once instead of quietly building again over
    # the race, and it isn't a traceback.
    binary = _adapter_binary(tmp_path)
    calls = _cargo_answer(monkeypatch, [_artifact(binary)])

    def refuse(*args: object, **kwargs: object) -> None:
        raise build_stamped.Refusal("HEAD or the build's inputs moved")

    monkeypatch.setattr(adapter_cache, "apply_stamp", refuse)
    rust_wrkslotsd.cache_clear()
    try:
        assert rust_binary_main(["--json"]) == 1
        captured = capsys.readouterr()
        assert "moved" in json.loads(captured.out)["message"]
        assert "Traceback" not in captured.err and len(calls) == 1
    finally:
        rust_wrkslotsd.cache_clear()


def test_a_bundle_without_wrkslotsd_isnt_handed_to_the_shards(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    monkeypatch.setattr(adapter_cache, "ROOT", None)
    monkeypatch.setattr(artifact_bundle, "restore",
                        lambda *a, **k: {"other": _adapter_binary(tmp_path, "other")})
    rust_wrkslotsd.cache_clear()
    try:
        assert rust_binary_main([]) == 1
        assert "carries no wrkslotsd" in capsys.readouterr().err
    finally:
        rust_wrkslotsd.cache_clear()


def test_a_cargo_that_never_finishes_shows_its_diagnostics(
        monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]) -> None:
    # A line nested past the recursion limit sits between the warnings,
    # since _diagnostics runs inside the TimeoutExpired handler too.
    diagnostic = "\n".join([
        json.dumps({"reason": "compiler-message",
                    "message": {"rendered": "warning: slow\n"}}),
        "[" * 10000,
        json.dumps({"reason": "compiler-message",
                    "message": {"rendered": "warning: slower\n"}}),
    ])

    def hang(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        del kwargs
        raise subprocess.TimeoutExpired(command, 900, output=diagnostic,
                                        stderr="still compiling\n")

    monkeypatch.setattr(adapter_cache, "ROOT", None)
    monkeypatch.setattr(adapter_cache, "stamp_before", lambda *a, **k: None)
    _fake_cargo(monkeypatch, hang)
    rust_wrkslotsd.cache_clear()
    try:
        assert rust_binary_main(["--json"]) == 1
        captured = capsys.readouterr()
        assert "900 seconds" in json.loads(captured.out)["message"]
        assert "warning: slow\n" in captured.err and "warning: slower\n" in captured.err
        assert "still compiling" in captured.err and "RecursionError" not in captured.err
    finally:
        rust_wrkslotsd.cache_clear()


def test_adapter_output_that_cant_be_written_doesnt_keep_its_exit(
        monkeypatch: pytest.MonkeyPatch) -> None:
    class Gone:
        def write(self, text: str) -> int:
            raise OSError("No space left on device")

        def flush(self) -> None:
            raise OSError("No space left on device")

    _no_subprocess(monkeypatch)
    monkeypatch.setattr(sys, "stdout", Gone())
    assert rust_binary_main(["--help"]) == 2
    assert rust_binary_main(["--bogus", "--json"]) == 2


AU_ROOT = Path(__file__).resolve().parents[3]
SHA = "a" * 40
DIGEST = "b" * 64


def _root(tmp_path: Path) -> Path:
    root = tmp_path / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
    )
    return root


def _identity(pid: int) -> dict[str, object]:
    return {
        "pid": pid,
        "start_ticks": 1000 + pid,
        "boot_id": "boot-1",
        "host_id": "host-1",
        "cgroup_path": "/user.slice/session.scope",
    }


def _checkout(slot: str) -> dict[str, object]:
    return {
        "name": "repo",
        "path": f"worktrees/{slot}/repo",
        "repository": "../upstream-repo",
        "branch": "suite/work",
        "start_point": SHA,
        "remote": "origin",
        "remote_url_sha256": DIGEST,
        "landed_ref": "refs/remotes/origin/main",
        "head": SHA,
        "containing_remote_refs": ["refs/remotes/origin/main"],
        "vcs": "git",
    }


def _record(slot: str, agent: str) -> dict[str, object]:
    return {
        "slot": slot,
        "agent": agent,
        "task": "do work",
        "purpose": "testing",
        "machine": "node-a",
        "generation": 1,
        "created_at": "2026-10-26T00:00:00Z",
        "heartbeat_at": "2026-10-26T01:00:00Z",
        "heartbeat_ttl_seconds": 60,
        "owner": _identity(123),
        "coordinator_lease": _identity(456),
        "coordinator_recovery_note": None,
        "handoff": None,
        "checkouts": [_checkout(slot)],
    }


def _write_state(root: Path, state: dict[str, object]) -> Path:
    path = root / "worktrees" / "ACTIVE.node-a.json"
    path.write_text(json.dumps(state))
    return path


def _state(*records: dict[str, object]) -> dict[str, object]:
    return {"schema": 2, "machine": "node-a", "revision": 7, "slots": list(records)}


def _expected(root: Path) -> dict[str, object]:
    config = wrkslots_cli._load_config(str(root), None)
    state = wrkslots_cli._load_active_snapshot(config, require_repository=False)
    return wrkslots_cli._active_to_obj(state)


def _rust(root: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(rust_wrkslotsd()), "parse-state", "--root", str(root)],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
    )


def test_parse_state_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _write_state(root, _state(_record("slot-b", "agent-b"), _record("slot-a", "agent-a")))
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root)


def test_parse_state_harness_reason_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    record = _record("slot-a", "agent-a")
    record["harness_checkout_reason"] = "need harness docs"
    _write_state(root, _state(record))
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root)


def test_parse_state_imported_record_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    record = _record("slot-old", "agent-old")
    record["checkouts"] = []
    record["layout"] = "nested"
    owner = record["owner"]
    assert isinstance(owner, dict)
    row: dict[str, object] = {
        "status": "active",
        "allocated": record["created_at"],
        "task": record["task"],
        "purpose": record["purpose"],
        "agents": [{"name": "agent-old", "read_only": False, "task": record["task"]}],
        "owner_sidecar": {
            "supervisor_pid": owner["pid"],
            "start_ticks": owner["start_ticks"],
            "boot_id": owner["boot_id"],
            "cgroup_path": owner["cgroup_path"],
            "slot": "slot-old",
            "agent": "agent-old",
        },
    }
    record["import_source"] = {
        "format": "worktree-state-v3",
        "path": "worktree-state.json",
        "file_sha256": DIGEST,
        "row_sha256": wrkslots_cli._event_digest(row),
        "status": "active",
        "row": row,
    }
    _write_state(root, _state(record))
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root)


def _slots(state: dict[str, object]) -> list[dict[str, object]]:
    return cast(list[dict[str, object]], state["slots"])


def _checkout0(state: dict[str, object]) -> dict[str, object]:
    return cast(list[dict[str, object]], _slots(state)[0]["checkouts"])[0]


@pytest.mark.parametrize(
    ("mutate", "fragment"),
    [
        (lambda state: state.update(schema=3), "unsupported active state schema in"),
        (lambda state: _slots(state)[0].pop("task"), "has invalid fields"),
        (lambda state: _slots(state).append(_slots(state)[0]), "duplicate slot in"),
        (lambda state: _slots(state)[0].update(machine="node-b"), "expected shard"),
        (lambda state: _slots(state)[0].update(coordinator_lease=None), "has no coordinator lease"),
        (lambda state: _slots(state)[0].update(created_at="soon"), "invalid timestamp in"),
        (
            lambda state: _checkout0(state).update(path="worktrees/slot-a/other"),
            "path does not match its slot",
        ),
        (
            lambda state: _checkout0(state).update(remote_url_sha256="zz"),
            "must be a lowercase SHA-256",
        ),
    ],
)
def test_parse_state_refusals_name_the_same_problem(
    tmp_path: Path, mutate: Callable[[dict[str, object]], None], fragment: str
) -> None:
    root = _root(tmp_path)
    state = _state(_record("slot-a", "agent-a"))
    mutate(state)
    _write_state(root, state)
    with pytest.raises(Exception) as caught:
        _expected(root)
    assert fragment in str(caught.value)
    result = _rust(root)
    assert result.returncode == 1
    assert fragment in result.stderr


def _with_eden_backing_config(root: Path) -> Path:
    """Name one in-image Eden backing in the fixture configuration (#2102)."""
    config_path = root / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8")
        + "worktrees_image:\n"
        + "  path: wt.img\n"
        + "  size_bytes: 1073741824\n"
        + "  eden_backing_repo: source-repo\n",
        encoding="utf-8",
    )
    # Nested layout: control is the worktrees directory itself, so the
    # binds mount point is <worktrees>/.slots-image.
    return root / "worktrees" / ".slots-image" / ".eden-backing" / "source-repo"


def test_parse_state_configured_eden_backing_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    backing = _with_eden_backing_config(root)
    record = _record("slot-a", "agent-a")
    checkouts = record["checkouts"]
    assert isinstance(checkouts, list)
    checkouts[0]["repository"] = str(backing)
    _write_state(root, _state(record))
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root)


@pytest.mark.parametrize(
    "repository_of",
    [
        lambda tmp_path, backing: str(tmp_path / "outside" / "external-repo"),
        lambda tmp_path, backing: str(backing.parent / "unconfigured"),
    ],
)
def test_parse_state_non_configured_external_repository_refusals_match(
    tmp_path: Path, repository_of: Callable[[Path, Path], str]
) -> None:
    root = _root(tmp_path)
    backing = _with_eden_backing_config(root)
    record = _record("slot-a", "agent-a")
    checkouts = record["checkouts"]
    assert isinstance(checkouts, list)
    checkouts[0]["repository"] = repository_of(tmp_path, backing)
    _write_state(root, _state(record))
    fragment = "must name one direct sibling"
    with pytest.raises(Exception) as caught:
        _expected(root)
    assert fragment in str(caught.value)
    result = _rust(root)
    assert result.returncode == 1
    assert fragment in result.stderr


def test_parse_state_missing_shard(tmp_path: Path) -> None:
    root = _root(tmp_path)
    with pytest.raises(Exception) as caught:
        _expected(root)
    assert "missing active state" in str(caught.value)
    result = _rust(root)
    assert result.returncode == 1
    assert "missing active state" in result.stderr
