"""The agentctl differential builds its Rust executables once per process."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

from tests import adapter_cache, artifact_bundle, rust_binary
from tests.rust_binary import main, rust_agentctl, rust_agentctl_with_fake


@pytest.fixture(autouse=True)
def _no_adapter_cache(monkeypatch: pytest.MonkeyPatch) -> None:
    """These tests fake Cargo; the host cache (#2340) has its own tests."""
    monkeypatch.setattr(adapter_cache, "ROOT", None)


def test_rust_agentctl_builds_once_per_process(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    binary = tmp_path / "explicit-target" / "release" / "agentctl"
    binary.parent.mkdir(parents=True)
    binary.touch()
    builds: list[list[str]] = []

    def build(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        assert kwargs["check"] is True
        assert command[command.index("--target-dir") + 1].endswith(
            "/validation-adapters/agentctl"
        )
        builds.append(command)
        return subprocess.CompletedProcess(command, 0, json.dumps({
            "reason": "compiler-artifact", "target": {"name": "agentctl", "kind": ["bin"]},
            "executable": str(binary),
        }))

    monkeypatch.setattr(subprocess, "run", build)
    rust_agentctl.cache_clear()
    try:
        assert rust_agentctl() == binary
        assert rust_agentctl() == binary
        assert len(builds) == 1
        # A new test process must check source freshness, even with an existing executable.
        rust_agentctl.cache_clear()
        assert rust_agentctl() == binary
        assert len(builds) == 2
    finally:
        rust_agentctl.cache_clear()


def test_rust_agentctl_failed_build_cannot_use_an_old_binary(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def fail(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        del kwargs
        raise subprocess.CalledProcessError(1, command, stderr="compile failed")

    monkeypatch.setattr(subprocess, "run", fail)
    rust_agentctl.cache_clear()
    try:
        with pytest.raises(subprocess.CalledProcessError):
            rust_agentctl()
        assert rust_agentctl.cache_info().currsize == 0
    finally:
        rust_agentctl.cache_clear()


def test_build_step_builds_every_adapter_and_names_them(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    # The DAG's python.agentctl.build-rust step (#2306) runs this module as a script, so the
    # shards' own calls find both builds current instead of compiling under their caps.
    release = tmp_path / "release"
    release.mkdir()
    executables = {name: release / name for name in ("agentctl", "chat-subscription-fake-plugin")}
    for executable in executables.values():
        executable.touch()
    packages: list[list[str]] = []

    def build(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        del kwargs
        packages.append([command[i + 1] for i, item in enumerate(command) if item == "-p"])
        lines = [
            json.dumps({
                "reason": "compiler-artifact", "target": {"name": name, "kind": ["bin"]},
                "executable": str(path),
            })
            for name, path in executables.items()
        ]
        return subprocess.CompletedProcess(command, 0, "\n".join(lines))

    monkeypatch.setattr(subprocess, "run", build)
    rust_agentctl.cache_clear()
    rust_agentctl_with_fake.cache_clear()
    try:
        assert main() == 0
        assert packages == [["agentctl"], ["agentctl", "chat-subscription-fake"]]
        assert capsys.readouterr().out.splitlines() == [
            str(executables["agentctl"]),
            str(executables["agentctl"]),
            str(executables["chat-subscription-fake-plugin"]),
            "adapter-cache: disabled",
        ]
    finally:
        rust_agentctl.cache_clear()
        rust_agentctl_with_fake.cache_clear()


def test_build_step_failure_shows_the_compiler_diagnostics(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    diagnostic = json.dumps({
        "reason": "compiler-message",
        "message": {"rendered": "error[E0425]: cannot find value `x`\n"},
    })

    def fail(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        del kwargs
        raise subprocess.CalledProcessError(
            101, command, output=diagnostic + "\nnot json\n", stderr="error: could not compile\n"
        )

    monkeypatch.setattr(subprocess, "run", fail)
    rust_agentctl.cache_clear()
    try:
        assert main() == 1
        stderr = capsys.readouterr().err
        assert "error[E0425]: cannot find value `x`" in stderr
        assert "error: could not compile" in stderr
        assert "Cargo exited 101" in stderr
    finally:
        rust_agentctl.cache_clear()


def _executables(tmp_path: Path, *names: str) -> dict[str, Path]:
    release = tmp_path / "release"
    release.mkdir(exist_ok=True)
    paths = {name: release / name for name in names}
    for path in paths.values():
        path.write_bytes(b"executable")
    return paths


def _cargo_answer(monkeypatch: pytest.MonkeyPatch, lines: list[str]) -> list[list[str]]:
    calls: list[list[str]] = []

    def build(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        del kwargs
        calls.append(command)
        return subprocess.CompletedProcess(command, 0, "\n".join(lines))

    monkeypatch.setattr(subprocess, "run", build)
    return calls


def _artifact(name: str, path: Path) -> str:
    return json.dumps({"reason": "compiler-artifact",
                       "target": {"name": name, "kind": ["bin"]},
                       "executable": str(path)})


def _clear() -> None:
    rust_agentctl.cache_clear()
    rust_agentctl_with_fake.cache_clear()


@pytest.mark.parametrize("words", [["--help"], ["-h"]])
def test_help_builds_nothing(words: list[str], monkeypatch: pytest.MonkeyPatch,
                             capsys: pytest.CaptureFixture[str]) -> None:
    monkeypatch.setattr(subprocess, "run",
                        lambda *a, **k: (_ for _ in ()).throw(AssertionError("Cargo ran")))
    assert main(words) == 0
    out = capsys.readouterr().out
    assert "usage: rust_binary.py [--json] | --help" in out
    assert "Exit codes:" in out and "python3 py/tests/rust_binary.py --json" in out


@pytest.mark.parametrize("words", [["--bogus"], ["extra"], ["--help", "--json"],
                                   ["--json", "--json"], ["--"], ["-h", "x"]])
def test_a_bogus_command_line_builds_nothing(words: list[str],
                                              monkeypatch: pytest.MonkeyPatch,
                                              capsys: pytest.CaptureFixture[str]) -> None:
    monkeypatch.setattr(subprocess, "run",
                        lambda *a, **k: (_ for _ in ()).throw(AssertionError("Cargo ran")))
    assert main(words) == 2
    captured = capsys.readouterr()
    assert "usage: rust_binary.py" in captured.err
    if "--json" in words:
        document = json.loads(captured.out)
        assert document["schema"] == "agentctl-adapter-error/v1"
        assert document["exit_code"] == 2
    else:
        assert captured.out == ""


def test_the_script_judges_its_own_arguments(tmp_path: Path) -> None:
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


@pytest.mark.parametrize("words", [[], ["--json"]])
@pytest.mark.parametrize("cargo_exit,stream,payload", [
    (0, "stdout", b"\xff\xfe not utf8\n"),
    (101, "stderr", b"error: could not compile caf\xe9 \xff\xfe\n"),
])
def test_cargo_bytes_that_arent_utf8_still_fail_cleanly(
        words: list[str], cargo_exit: int, stream: str, payload: bytes,
        tmp_path: Path) -> None:
    # A real fake Cargo through the entry point, because a mocked
    # subprocess.run replaces the decode along with the process and
    # can't see a strict one. The cache is off, so neither a bundle
    # nor a cache entry can answer before Cargo runs.
    cargo = tmp_path / "cargo"
    cargo.write_text(
        f"#!{sys.executable}\nimport sys\n"
        f"sys.{stream}.buffer.write({payload!r})\n"
        f"sys.exit({cargo_exit})\n", encoding="utf-8")
    cargo.chmod(0o755)
    env = dict(os.environ, PATH=str(tmp_path), PYTHONDONTWRITEBYTECODE="1",
               AGENT_UTILS_ADAPTER_CACHE="off", PYTHONIOENCODING="utf-8")
    run = subprocess.run([sys.executable, str(Path(rust_binary.__file__)), *words],
                         capture_output=True, text=True, encoding="utf-8",
                         errors="replace", env=env, timeout=60)
    assert run.returncode == 1
    assert "Traceback" not in run.stderr and "UnicodeDecodeError" not in run.stderr
    if cargo_exit == 0:
        # Garbled stdout reaches the judging and reads as what it is.
        assert "isn't JSON" in run.stderr
    else:
        # The diagnostic itself survives on stderr, replacement
        # characters and all, beside the one failure line.
        assert "error: could not compile caf\ufffd" in run.stderr
        assert "Cargo exited 101" in run.stderr
    if words == ["--json"]:
        document = json.loads(run.stdout)
        assert document["schema"] == "agentctl-adapter-error/v1"
        assert document["exit_code"] == 1
        assert ("isn't JSON" if cargo_exit == 0 else "Cargo exited 101") \
            in document["message"]
    else:
        assert run.stdout == ""


def test_only_the_requested_binaries_come_back(tmp_path: Path,
                                               monkeypatch: pytest.MonkeyPatch) -> None:
    # -p agentctl builds every binary the package declares. The other
    # two used to ride along into the cache publish, which counted
    # their bytes against its cap although no spec names them.
    paths = _executables(tmp_path, "agentctl", "herdr-agent", "herdr-subagents")
    _cargo_answer(monkeypatch, [_artifact(n, p) for n, p in paths.items()])
    built = rust_binary._cargo_build(["agentctl"], ["agentctl"], {})
    assert built == {"agentctl": paths["agentctl"]}


def test_a_repeated_artifact_at_one_path_is_one_executable(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    paths = _executables(tmp_path, "agentctl")
    line = _artifact("agentctl", paths["agentctl"])
    _cargo_answer(monkeypatch, [line, "", line])
    assert rust_binary._cargo_build(["agentctl"], ["agentctl"], {}) == paths


@pytest.mark.parametrize("lines,words", [
    (["cargo says hi"], "isn't JSON"),
    (["[]"], "non-object"),
    ([], "did not report"),
])
def test_cargos_answer_is_judged_whole(lines: list[str], words: str,
                                       monkeypatch: pytest.MonkeyPatch,
                                       capsys: pytest.CaptureFixture[str]) -> None:
    _cargo_answer(monkeypatch, lines)
    _clear()
    try:
        assert main([]) == 1
        captured = capsys.readouterr()
        assert captured.out == "" and words in captured.err
        assert "Traceback" not in captured.err
    finally:
        _clear()


def test_two_paths_for_one_binary_refuse(tmp_path: Path,
                                         monkeypatch: pytest.MonkeyPatch,
                                         capsys: pytest.CaptureFixture[str]) -> None:
    paths = _executables(tmp_path, "agentctl", "herdr-agent")
    _cargo_answer(monkeypatch, [_artifact("agentctl", paths["agentctl"]),
                                _artifact("agentctl", paths["herdr-agent"])])
    _clear()
    try:
        assert main(["--json"]) == 1
        captured = capsys.readouterr()
        document = json.loads(captured.out)
        assert document["exit_code"] == 1 and "two paths" in document["message"]
    finally:
        _clear()


def test_an_executable_we_cant_stat_is_missing(tmp_path: Path,
                                               monkeypatch: pytest.MonkeyPatch) -> None:
    hidden = tmp_path / "hidden"
    hidden.mkdir()
    binary = hidden / "agentctl"
    binary.write_bytes(b"x")
    _cargo_answer(monkeypatch, [_artifact("agentctl", binary)])
    hidden.chmod(0)
    try:
        with pytest.raises(RuntimeError, match="did not report"):
            rust_binary._cargo_build(["agentctl"], ["agentctl"], {})
    finally:
        hidden.chmod(0o755)


def test_json_names_each_build(tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
                               capsys: pytest.CaptureFixture[str]) -> None:
    paths = _executables(tmp_path, "agentctl", "chat-subscription-fake-plugin")
    _cargo_answer(monkeypatch, [_artifact(n, p) for n, p in paths.items()])
    _clear()
    try:
        assert main(["--json"]) == 0
        document = json.loads(capsys.readouterr().out)
        assert document["schema"] == "agentctl-adapter-build/v1"
        # The fake Cargo built outside the target, so the export was
        # declined; a standalone run keeps its success and says so.
        assert document["bundle"] is None
        assert [b["spec"] for b in document["builds"]] == [
            "agentctl", "agentctl-chat-subscription-fake"]
        assert document["builds"][1]["executables"][
            "chat-subscription-fake-plugin"] == str(paths["chat-subscription-fake-plugin"])
        assert document["cache_summary"] == "adapter-cache: disabled"
    finally:
        _clear()


def test_the_bundle_leads_the_text_answer(tmp_path: Path,
                                          monkeypatch: pytest.MonkeyPatch,
                                          capsys: pytest.CaptureFixture[str]) -> None:
    paths = _executables(tmp_path, "agentctl", "chat-subscription-fake-plugin")
    _cargo_answer(monkeypatch, [_artifact(n, p) for n, p in paths.items()])
    monkeypatch.setattr(artifact_bundle, "export", lambda *a, **k: tmp_path / "bundle")
    _clear()
    try:
        assert main([]) == 0
        assert capsys.readouterr().out.splitlines() == [
            str(tmp_path / "bundle"), str(paths["agentctl"]), str(paths["agentctl"]),
            str(paths["chat-subscription-fake-plugin"]), "adapter-cache: disabled"]
    finally:
        _clear()


def test_an_export_the_disk_refused_is_one_line(tmp_path: Path,
                                                monkeypatch: pytest.MonkeyPatch,
                                                capsys: pytest.CaptureFixture[str]) -> None:
    paths = _executables(tmp_path, "agentctl", "chat-subscription-fake-plugin")
    _cargo_answer(monkeypatch, [_artifact(n, p) for n, p in paths.items()])

    def refuse(*args: object, **kwargs: object) -> Path:
        raise OSError("No space left on device")

    monkeypatch.setattr(artifact_bundle, "export", refuse)
    _clear()
    try:
        assert main([]) == 1
        assert "No space left" in capsys.readouterr().err
    finally:
        _clear()


def test_a_cargo_that_never_finishes_shows_its_diagnostics(
        monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]) -> None:
    diagnostic = json.dumps({"reason": "compiler-message",
                             "message": {"rendered": "warning: slow\n"}})

    def hang(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        del kwargs
        raise subprocess.TimeoutExpired(command, 1200, output=diagnostic,
                                        stderr="still compiling\n")

    monkeypatch.setattr(subprocess, "run", hang)
    _clear()
    try:
        assert main(["--json"]) == 1
        captured = capsys.readouterr()
        assert "1200 seconds" in json.loads(captured.out)["message"]
        assert "warning: slow" in captured.err and "still compiling" in captured.err
    finally:
        _clear()


def test_a_missing_cargo_is_one_line(monkeypatch: pytest.MonkeyPatch,
                                     capsys: pytest.CaptureFixture[str]) -> None:
    def absent(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        del kwargs
        raise FileNotFoundError(2, "No such file or directory", "cargo")

    monkeypatch.setattr(subprocess, "run", absent)
    _clear()
    try:
        assert main([]) == 1
        assert "cargo" in capsys.readouterr().err
    finally:
        _clear()


def test_output_that_cant_be_written_doesnt_keep_its_exit(
        monkeypatch: pytest.MonkeyPatch) -> None:
    full = open("/dev/full", "w", encoding="utf-8")  # noqa: SIM115 - closing it raises too
    monkeypatch.setattr(sys, "stdout", full)
    assert main(["--help"]) == 2
    assert main(["--bogus", "--json"]) == 2
