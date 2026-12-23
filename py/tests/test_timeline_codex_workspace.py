"""Contracts for isolated repository-backed Codex workspaces."""

from __future__ import annotations

import subprocess
from collections.abc import Sequence
from pathlib import Path

import pytest

from wrkviz.gh_resolve import GhResolveError
from wrkviz.codex_workspace import (
    CodexWorkspaceError,
    codex_failure_detail,
    initialize_codex_workspace,
)


def _completed(
    command: Sequence[str], returncode: int = 0, stderr: str = ""
) -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess(command, returncode, "", stderr)


def test_workspace_initializes_git_and_available_hg(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    calls: list[tuple[str, ...]] = []

    def fake_run(
        command: Sequence[str],
        *,
        cwd: Path,
        text: bool,
        capture_output: bool,
        check: bool,
    ) -> subprocess.CompletedProcess[str]:
        assert cwd == tmp_path
        assert text and capture_output and not check
        normalized = tuple(command)
        calls.append(normalized)
        return _completed(normalized)

    def fake_program(command: str) -> str:
        if command in ("git", "hg"):
            return f"/tools/{command}"
        raise GhResolveError(f"{command} isn't in a nonempty PATH entry")

    monkeypatch.setattr("wrkviz.codex_workspace.subprocess.run", fake_run)
    monkeypatch.setattr("wrkviz.codex_workspace.program_on_path", fake_program)

    initialize_codex_workspace(tmp_path)

    assert calls == [("/tools/git", "init", "--quiet"), ("/tools/hg", "init")]


def test_workspace_remains_portable_without_hg_or_sl(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    calls: list[tuple[str, ...]] = []

    def fake_run(
        command: Sequence[str],
        *,
        cwd: Path,
        text: bool,
        capture_output: bool,
        check: bool,
    ) -> subprocess.CompletedProcess[str]:
        del cwd, text, capture_output, check
        normalized = tuple(command)
        calls.append(normalized)
        return _completed(normalized)

    monkeypatch.setattr("wrkviz.codex_workspace.subprocess.run", fake_run)
    def fake_program(command: str) -> str:
        if command == "git":
            return "/tools/git"
        raise GhResolveError(f"{command} isn't in a nonempty PATH entry")

    monkeypatch.setattr("wrkviz.codex_workspace.program_on_path", fake_program)

    initialize_codex_workspace(tmp_path)

    assert calls == [("/tools/git", "init", "--quiet")]


@pytest.mark.parametrize(
    ("failing_command", "expected"),
    [
        ("/tools/git", "git init failed with exit 5"),
        ("/tools/hg", "hg init failed with exit 5"),
    ],
)
def test_workspace_reports_initializer_failure(
    failing_command: str,
    expected: str,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def fake_run(
        command: Sequence[str],
        *,
        cwd: Path,
        text: bool,
        capture_output: bool,
        check: bool,
    ) -> subprocess.CompletedProcess[str]:
        del cwd, text, capture_output, check
        normalized = tuple(command)
        if normalized[0] == failing_command:
            return _completed(normalized, 5, "initializer diagnostic")
        return _completed(normalized)

    monkeypatch.setattr("wrkviz.codex_workspace.subprocess.run", fake_run)
    def fake_program(command: str) -> str:
        if command in ("git", "hg"):
            return f"/tools/{command}"
        raise GhResolveError(f"{command} isn't in a nonempty PATH entry")

    monkeypatch.setattr("wrkviz.codex_workspace.program_on_path", fake_program)

    with pytest.raises(CodexWorkspaceError, match=expected):
        initialize_codex_workspace(tmp_path)


def test_failure_detail_prefers_final_structured_provider_error() -> None:
    provider_error = (
        "unexpected status 404 Not Found: The API deployment for this resource "
        "does not exist. If you created the deployment within the last 5 minutes, "
        "please wait a moment and try again."
    )
    stdout = "\n".join(
        (
            '{"type":"thread.started","thread_id":"test"}',
            '{"type":"error","message":"Reconnecting... 1/5 ('
            + provider_error
            + ')"}',
            '{"type":"error","message":"Reconnecting... 5/5 ('
            + provider_error
            + ')"}',
            '{"type":"turn.failed","error":{"message":"'
            + provider_error
            + '"}}',
        )
    )

    detail = codex_failure_detail(
        stdout,
        "Codex CLI at Meta. Using AI Gateway. Promotional launcher banner.",
    )

    assert "404 Not Found" in detail
    assert "does not exist" in detail
    assert "turn.failed" in detail
    assert "Promotional launcher banner" not in detail
    assert len(detail) <= 320


def test_failure_detail_retains_stderr_when_jsonl_has_no_diagnostic() -> None:
    detail = codex_failure_detail(
        '{"type":"thread.started","thread_id":"test"}\n',
        "backend exited before the first response",
    )
    assert detail == "backend exited before the first response"


def _recording_program(path: Path, record: Path, label: str, body: str = "") -> Path:
    import sys

    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        f"#!{sys.executable}\nimport json, os, sys\n"
        f"open({str(record)!r}, 'a').write(json.dumps("
        f"[{label!r}, os.getcwd(), *sys.argv[1:]]) + '\\n')\n" + body
    )
    path.chmod(0o755)
    return path


def test_the_version_stamp_never_runs_a_planted_git(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    # --version ran a bare "git" twice, so a planted ./git behind an
    # empty PATH entry answered both calls just to print a version,
    # while the planner had fixed the same seat rounds earlier. The
    # stamp resolves through program_on_path now, and every shape that
    # doesn't name a real git answers "unknown" instead of spawning
    # the bare name.
    import json
    import sys

    from wrkviz import __version__, cli

    record, stray = tmp_path / "record", tmp_path / "stray"
    work = tmp_path / "work"
    tools = work / "tools"
    _recording_program(
        tools / "git", record, "git",
        "print('b' * 40) if 'rev-parse' in sys.argv else None\n",
    )
    _recording_program(work / "git", stray, "planted")
    monkeypatch.chdir(work)
    monkeypatch.setattr(sys, "argv", ["wrkviz", "--version"])
    monkeypatch.delenv("WRKVIZ_TEST_COMMIT", raising=False)
    monkeypatch.delenv("WRKVIZ_SOURCE_COMMIT", raising=False)

    # An empty entry, a relative entry and both together all name the
    # tools git, and the CLI prints a sensible version from it.
    for path in (f":{tools}", "tools", ":tools", f"{tools}:"):
        monkeypatch.setenv("PATH", path)
        assert cli._build_commit("WRKVIZ_TEST_COMMIT") == "b" * 40, path
    monkeypatch.setenv("PATH", f":{tools}")
    with pytest.raises(SystemExit) as exit_:
        cli.main(["--version"])
    assert exit_.value.code == 0
    assert capsys.readouterr().out == f"wrkviz {__version__}\ncommit {'b' * 40}\n"
    calls = [json.loads(line) for line in record.read_text().splitlines()]
    assert {call[0] for call in calls} == {"git"}
    assert calls[-2][2:] == ["-C", calls[-2][3], "ls-files", "--error-unmatch", "cli.py"]
    assert calls[-1][4:] == ["rev-parse", "HEAD"]

    # Unset, empty, colon-only, missing and git-less entries refuse the
    # resolution, and the stamp degrades exactly as an absent git did.
    empty_tools = tmp_path / "empty-tools"
    empty_tools.mkdir()
    for path in ("", ":", "::", ":/no-such-dir", "no-such-relative", str(empty_tools)):
        monkeypatch.setenv("PATH", path)
        assert cli._build_commit("WRKVIZ_TEST_COMMIT") == "unknown", path
    monkeypatch.delenv("PATH", raising=False)
    assert cli._build_commit("WRKVIZ_TEST_COMMIT") == "unknown"
    with pytest.raises(SystemExit) as exit_:
        cli.main(["--version"])
    assert exit_.value.code == 0
    assert capsys.readouterr().out == f"wrkviz {__version__}\ncommit unknown\n"
    # A stamped commit still wins outright, with no git consulted.
    monkeypatch.setenv("WRKVIZ_TEST_COMMIT", "c" * 40)
    assert cli._build_commit("WRKVIZ_TEST_COMMIT") == "c" * 40
    assert not stray.exists()


def test_every_other_wrkviz_spawn_resolves_its_first_word(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The neighbours beside the stamp: the workspace initializers, the
    # zstd decoder and the model backends, whose defaults are bare
    # codex/claude/muse. shutil.which answered the working directory's
    # file behind an empty entry, and a bare backend let the child's
    # directory decide, so decoys stand in both directories at once.
    import json

    from wrkviz import compressed_sources
    from wrkviz.backend_process import BackendProcesses

    record, stray = tmp_path / "record", tmp_path / "stray"
    work, child = tmp_path / "work", tmp_path / "child"
    tools = work / "tools"
    child.mkdir(parents=True)
    for name in ("git", "hg"):
        _recording_program(tools / name, record, name)
        _recording_program(work / name, stray, f"planted-{name}")
    _recording_program(
        tools / "zstd", record, "zstd", "sys.stdout.buffer.write(b'decoded\\nrest')\n"
    )
    _recording_program(work / "zstd", stray, "planted-zstd")
    _recording_program(tools / "codex", record, "codex", "print('tools-codex')\n")
    _recording_program(child / "codex", stray, "planted-codex")
    _recording_program(child / "tools" / "codex", stray, "child-tools-codex")
    monkeypatch.chdir(work)
    monkeypatch.setenv("PATH", f":{tools}")

    initialize_codex_workspace(child)
    monkeypatch.setattr(compressed_sources, "_stdlib_zstd", lambda: None)
    monkeypatch.setattr(compressed_sources, "_zstandard", lambda: None)
    assert compressed_sources.decode_bytes(child / "x.zst", b"frame") == b"decoded\nrest"
    (child / "x.zst").write_bytes(b"frame")
    assert compressed_sources.read_first_line(child / "x.zst") == b"decoded\n"
    completed = BackendProcesses().run(("codex", "exec"), input_text="", cwd=child)
    assert completed.stdout.strip() == "tools-codex"
    # A relative entry counts from this process, never from the child.
    monkeypatch.setenv("PATH", "tools")
    assert BackendProcesses().run(("codex",), input_text="", cwd=child).stdout.strip() == (
        "tools-codex"
    )
    calls = [json.loads(line) for line in record.read_text().splitlines()]
    assert [call[0] for call in calls] == ["git", "hg", "zstd", "zstd", "codex", "codex"]
    assert calls[0][1:] == [str(child.resolve()), "init", "--quiet"]
    assert calls[1][1:] == [str(child.resolve()), "init"]
    assert not stray.exists()

    # Nothing in a nonempty entry: git and the backend refuse by name,
    # zstd is simply no decoder, and no decoy answers instead.
    for path in ("", ":", ":/no-such-dir"):
        monkeypatch.setenv("PATH", path)
        with pytest.raises(CodexWorkspaceError, match="nonempty PATH"):
            initialize_codex_workspace(child)
        with pytest.raises(OSError, match="nonempty PATH"):
            BackendProcesses().run(("codex",), input_text="", cwd=child)
        with pytest.raises(compressed_sources.CompressedSourceError, match="no zstd"):
            compressed_sources.decode_bytes(child / "x.zst", b"frame")
    monkeypatch.delenv("PATH", raising=False)
    with pytest.raises(CodexWorkspaceError, match="nonempty PATH"):
        initialize_codex_workspace(child)
    with pytest.raises(OSError, match="empty backend command"):
        BackendProcesses().run((), input_text="", cwd=child)
    assert not stray.exists()

    # A git-only entry stays the ordinary portable case, even with a
    # planted hg in the working directory.
    git_only = tmp_path / "git-only"
    _recording_program(git_only / "git", record, "git-only")
    monkeypatch.setenv("PATH", f":{git_only}")
    initialize_codex_workspace(child)
    assert json.loads(record.read_text().splitlines()[-1])[0] == "git-only"
    assert not stray.exists()

    # A slash name is the caller's own choice and stands as spelled,
    # relative to the child's directory, exactly as a spawn reads it.
    explicit = BackendProcesses().run(("./codex",), input_text="", cwd=child)
    assert explicit.returncode == 0
    assert json.loads(stray.read_text().splitlines()[-1])[0] == "planted-codex"
