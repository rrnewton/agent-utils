"""run-agent-prompt fallback tests over fake harness executables only."""

from __future__ import annotations

import argparse
import io
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
from collections.abc import Mapping
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from run_agent_prompt import __version__
from run_agent_prompt import cli
from run_agent_prompt.cli import main

PROMPT = "judge this fact set"


def write_fake(directory: Path, harness: str, mode: str, answer: str = "") -> Path:
    """Write one fake harness executable recording argv/env/prompt beside it."""

    path = directory / f"fake-{harness}"
    body = f'''#!/usr/bin/env python3
import json
import os
import signal
import subprocess
import sys
import time
from pathlib import Path

HARNESS = {harness!r}
MODE = {mode!r}
ANSWER = {answer!r}
here = Path(__file__).resolve().parent
def publish_pid(name, pid):  # atomic: appears only whole (#2447)
    tmp = here / (name + ".tmp")
    tmp.write_text(str(pid), encoding="utf-8")
    os.replace(tmp, here / name)
log = here / f"fake-{{HARNESS}}.log"
prompt_seen = ""
if HARNESS == "muse":
    prompt_seen = Path(sys.argv[sys.argv.index("--prompt-file") + 1]).read_text(encoding="utf-8")
else:
    prompt_seen = sys.stdin.read()
with log.open("a", encoding="utf-8") as handle:
    handle.write(json.dumps({{"argv": sys.argv, "prompt": prompt_seen, "cwd": os.getcwd(), "sigint_ignored": signal.getsignal(signal.SIGINT) == signal.SIG_IGN, "env_keys": sorted(os.environ)}}) + "\\n")
if MODE == "fail":
    print(f"fake failure while handling {{prompt_seen}}", file=sys.stderr)
    raise SystemExit(9)
if MODE == "answer-pipe-hold":
    child = subprocess.Popen([sys.executable, "-c", "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(3600)"])
    publish_pid("answer-holder.pid", child.pid)
elif MODE == "answer-stray":
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(3600)"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    publish_pid("stray.pid", child.pid)
if MODE == "pipe-hold":
    child = subprocess.Popen([sys.executable, "-c", "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(3600)"])
    publish_pid("pipe-holder.pid", child.pid)
    raise SystemExit(0)
if MODE == "timeout":
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(3600)"])
    publish_pid("grandchild.pid", child.pid)
    time.sleep(3600)
    raise SystemExit(0)
if HARNESS == "muse":
    text = "" if MODE == "empty" else ANSWER
    print(json.dumps({{"payload": {{"kind": "run_usage", "models": [{{"model": "fake-muse-model", "input_tokens": 1, "cached_tokens": 0, "output_tokens": 1, "reasoning_tokens": 0}}]}}}}))
    print(json.dumps({{"payload": {{"kind": "run_terminal", "terminal": "completed", "reason": None, "text": text}}}}))
elif HARNESS == "claude":
    print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "result": "" if MODE == "empty" else ANSWER, "model": "fake-claude-model"}}))
else:
    out = Path(sys.argv[sys.argv.index("--output-last-message") + 1])
    if MODE == "binary":
        out.write_bytes(b"\\xff\\xfe not utf-8")
    else:
        out.write_text("" if MODE == "empty" else ANSWER, encoding="utf-8")
    print(json.dumps({{"type": "turn.completed", "model": "fake-codex-model"}}))
'''
    path.write_text(body, encoding="utf-8")
    path.chmod(0o700)
    return path


def run_cli(tmp_path: Path, commands: Mapping[str, Path | str], *extra: str) -> int:
    args = ["--timeout", "5", "--total-timeout", "30"]
    for harness, command in commands.items():
        args += [f"--{harness}-command", str(command)]
    args += list(extra)
    prompt_path = tmp_path / "prompt.txt"
    if not prompt_path.exists():
        prompt_path.write_text(PROMPT, encoding="utf-8")
    return main([*args, "--prompt-file", str(prompt_path)])


def invocations(directory: Path, harness: str) -> list[dict[str, object]]:
    log = directory / f"fake-{harness}.log"
    if not log.exists():
        return []
    return [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines() if line]


def string_list(value: object) -> list[str]:
    assert isinstance(value, list)
    return [str(part) for part in value]


def assert_pid_dead(pid: int) -> None:
    deadline = time.monotonic() + 600  # hang backstop (#2447)
    while time.monotonic() < deadline:
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return
        time.sleep(0.05)
    os.kill(pid, signal.SIGKILL)  # never leak the survivor
    raise AssertionError(f"process {pid} is still running")


def test_embedded_docs_and_version(capsys: pytest.CaptureFixture[str]) -> None:
    package = Path(__file__).resolve().parents[1] / "run_agent_prompt"
    assert main(["--userguide"]) == 0
    captured = capsys.readouterr()
    assert captured.out == (package / "USER_GUIDE.md").read_text(encoding="utf-8")
    assert captured.err == ""

    assert main(["quickstart"]) == 0
    captured = capsys.readouterr()
    assert captured.out == (package / "QUICKSTART.md").read_text(encoding="utf-8")
    assert captured.err == ""

    with pytest.raises(SystemExit) as raised:
        main(["--version"])
    assert raised.value.code == 0
    captured = capsys.readouterr()
    assert __version__ in captured.out
    assert captured.err == ""


def test_muse_wins_and_others_never_run(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    commands = {
        harness: write_fake(tmp_path, harness, "ok", f"{harness} answer")
        for harness in ("muse", "claude", "codex")
    }
    assert run_cli(tmp_path, commands) == 0
    captured = capsys.readouterr()
    assert captured.out == "muse answer\n"
    assert "harness=muse status=answered" in captured.err
    assert "model=fake-muse-model" in captured.err
    assert invocations(tmp_path, "muse")[0]["sigint_ignored"] is False
    assert invocations(tmp_path, "claude") == []
    assert invocations(tmp_path, "codex") == []


def test_only_selects_exactly_one_harness(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    commands = {
        harness: write_fake(tmp_path, harness, "ok", f"{harness} answer")
        for harness in ("muse", "claude", "codex")
    }
    assert run_cli(tmp_path, commands, "--only", "claude") == 0
    captured = capsys.readouterr()
    assert captured.out == "claude answer\n"
    assert "harness=claude status=answered" in captured.err
    assert invocations(tmp_path, "muse") == []
    assert invocations(tmp_path, "codex") == []


def test_fallback_reaches_codex_last_message_file(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    commands = {
        "muse": write_fake(tmp_path, "muse", "fail"),
        "claude": write_fake(tmp_path, "claude", "empty"),
        "codex": write_fake(tmp_path, "codex", "ok", "codex answer"),
    }
    cwd = tmp_path / "caller-cwd"
    cwd.mkdir()
    assert run_cli(tmp_path, commands, "--cwd", str(cwd)) == 0
    assert not (cwd / "codex-last-message.txt").exists()
    captured = capsys.readouterr()
    assert captured.out == "codex answer\n"
    assert "harness=muse status=failed" in captured.err
    assert "fake failure" not in captured.err
    assert "detail=" not in captured.err
    assert PROMPT not in captured.err
    assert "harness=claude status=empty" in captured.err
    assert "harness=codex status=answered" in captured.err


def test_all_fail_is_69_with_empty_stdout(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    commands: dict[str, Path | str] = {
        "muse": write_fake(tmp_path, "muse", "fail"),
        "claude": write_fake(tmp_path, "claude", "fail"),
        "codex": "/nonexistent/codex",
    }
    assert run_cli(tmp_path, commands) == 69
    captured = capsys.readouterr()
    assert captured.out == ""
    assert "harness=codex status=spawn-error" in captured.err
    assert "detail=" not in captured.err
    assert "every harness failed" in captured.err


def test_timeout_kills_the_whole_group_and_next_harness_wins(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    commands = {
        "muse": write_fake(tmp_path, "muse", "timeout"),
        "claude": write_fake(tmp_path, "claude", "ok", "after timeout"),
        "codex": write_fake(tmp_path, "codex", "ok", "unused"),
    }
    assert run_cli(tmp_path, commands, "--timeout", "10") == 0
    assert capsys.readouterr().out == "after timeout\n"
    grandchild = int((tmp_path / "grandchild.pid").read_text(encoding="utf-8"))
    assert_pid_dead(grandchild)


def test_pipe_holding_child_after_leader_exit_is_killed(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    commands = {
        "muse": write_fake(tmp_path, "muse", "pipe-hold"),
        "claude": write_fake(tmp_path, "claude", "ok", "after pipe holder"),
        "codex": write_fake(tmp_path, "codex", "ok", "unused"),
    }
    assert run_cli(tmp_path, commands, "--timeout", "3") == 0
    captured = capsys.readouterr()
    assert captured.out == "after pipe holder\n"
    assert "harness=muse status=empty" in captured.err
    holder = int((tmp_path / "pipe-holder.pid").read_text(encoding="utf-8"))
    assert_pid_dead(holder)


def test_leader_answer_survives_pipe_holding_child(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    commands = {
        "muse": write_fake(tmp_path, "muse", "answer-pipe-hold", "leader answer"),
        "claude": write_fake(tmp_path, "claude", "ok", "unused"),
        "codex": write_fake(tmp_path, "codex", "ok", "unused"),
    }
    assert run_cli(tmp_path, commands, "--timeout", "3") == 0
    captured = capsys.readouterr()
    assert captured.out == "leader answer\n"
    assert "harness=muse status=answered" in captured.err
    assert invocations(tmp_path, "claude") == []
    holder = int((tmp_path / "answer-holder.pid").read_text(encoding="utf-8"))
    assert_pid_dead(holder)


def test_successful_attempt_kills_stray_child(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    commands = {
        "muse": write_fake(tmp_path, "muse", "answer-stray", "clean answer"),
        "claude": write_fake(tmp_path, "claude", "ok", "unused"),
        "codex": write_fake(tmp_path, "codex", "ok", "unused"),
    }
    assert run_cli(tmp_path, commands, "--timeout", "3") == 0
    assert capsys.readouterr().out == "clean answer\n"
    stray = int((tmp_path / "stray.pid").read_text(encoding="utf-8"))
    assert_pid_dead(stray)


def test_exhausted_total_timeout_skips_remaining_harnesses(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    commands = {
        "muse": write_fake(tmp_path, "muse", "timeout"),
        "claude": write_fake(tmp_path, "claude", "ok", "unused"),
        "codex": write_fake(tmp_path, "codex", "ok", "unused"),
    }
    assert run_cli(tmp_path, commands, "--timeout", "3", "--total-timeout", "2") == 69
    captured = capsys.readouterr()
    assert captured.out == ""
    assert "harness=muse status=timeout" in captured.err
    assert "harness=claude status=total-timeout" in captured.err
    assert "harness=codex status=total-timeout" in captured.err
    assert invocations(tmp_path, "claude") == []
    assert invocations(tmp_path, "codex") == []


@pytest.mark.parametrize(
    ("signum", "expected"),
    [(signal.SIGINT, 130), (signal.SIGTERM, 143), (signal.SIGHUP, 129)],
)
def test_signal_stops_harness_and_cleans_temp(
    tmp_path: Path, signum: int, expected: int
) -> None:
    fake_muse = write_fake(tmp_path, "muse", "timeout")
    prompt_path = tmp_path / "prompt.txt"
    prompt_path.write_text(PROMPT, encoding="utf-8")
    child_tmp = tmp_path / "child-tmp"
    child_tmp.mkdir()
    py_root = Path(__file__).resolve().parents[1]
    env = dict(os.environ)
    env["TMPDIR"] = str(child_tmp)
    env["PYTHONPATH"] = str(py_root)
    process = subprocess.Popen(
        [
            sys.executable,
            "-m",
            "run_agent_prompt",
            "--only",
            "muse",
            "--muse-command",
            str(fake_muse),
            "--timeout",
            "3600",
            "--total-timeout",
            "3600",
            "--prompt-file",
            str(prompt_path),
        ],
        cwd=py_root.parent,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        pid_file = tmp_path / "grandchild.pid"
        deadline = time.monotonic() + 600  # hang backstop
        while not pid_file.exists():
            if process.poll() is not None:
                stdout, stderr = process.communicate(timeout=5)
                raise AssertionError(
                    f"wrapper exited early with {process.returncode}: {stdout!r} {stderr!r}"
                )
            if time.monotonic() >= deadline:
                raise AssertionError("fake harness did not start")
            time.sleep(0.05)
        grandchild = int(pid_file.read_text(encoding="utf-8"))
        process.send_signal(signum)
        stdout, _stderr = process.communicate(timeout=600)
    finally:
        if process.poll() is None:
            process.kill()
            process.communicate(timeout=5)
    assert process.returncode == expected
    assert stdout == ""
    assert list(child_tmp.glob("run-agent-prompt-*")) == []
    assert_pid_dead(grandchild)


def test_prompt_and_environment_never_leak(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("SECRET_SHOULD_NOT_LEAK", "x")
    monkeypatch.setenv("CLAUDE_CODE_SSE_PORT", "12345")
    monkeypatch.setenv("CLAUDE_UNLISTED_SECRET", "x")
    monkeypatch.setenv("OPENAI_API_KEY", "test-key")
    commands = {
        harness: write_fake(tmp_path, harness, "ok", "safe answer")
        for harness in ("muse", "claude", "codex")
    }
    log_file = tmp_path / "attempts.jsonl"
    assert run_cli(tmp_path, commands, "--log-file", str(log_file)) == 0
    captured = capsys.readouterr()
    seen = invocations(tmp_path, "muse")[0]
    assert seen["prompt"] == PROMPT
    assert PROMPT not in " ".join(string_list(seen["argv"]))
    env_keys = string_list(seen["env_keys"])
    assert "SECRET_SHOULD_NOT_LEAK" not in env_keys
    assert "CLAUDE_CODE_SSE_PORT" not in env_keys
    assert "CLAUDE_UNLISTED_SECRET" not in env_keys
    assert "OPENAI_API_KEY" in env_keys
    assert PROMPT not in captured.err
    records = [
        json.loads(line) for line in log_file.read_text(encoding="utf-8").splitlines()
    ]
    assert records[0]["harness"] == "muse"
    assert "detail" not in records[0]
    assert PROMPT not in log_file.read_text(encoding="utf-8")


def test_model_and_effort_translation_per_harness(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    commands: dict[str, Path | str] = {
        "muse": write_fake(tmp_path, "muse", "fail"),
        "claude": write_fake(tmp_path, "claude", "fail"),
        "codex": write_fake(tmp_path, "codex", "fail"),
    }
    config = tmp_path / "config.toml"
    config.write_text(
        'effort = "high"\n[claude]\nmodel = "cfg-claude"\n[codex]\nmodel = "cfg-codex"\n',
        encoding="utf-8",
    )
    assert (
        run_cli(
            tmp_path,
            commands,
            "--config",
            str(config),
            "--muse-model",
            "flag-muse",
            "--muse-effort",
            "ultra",
        )
        == 69
    )
    capsys.readouterr()
    muse_argv = string_list(invocations(tmp_path, "muse")[0]["argv"])
    assert muse_argv[muse_argv.index("--model") + 1] == "flag-muse"
    assert muse_argv[muse_argv.index("--reasoning-effort") + 1] == "ultra"
    claude_argv = string_list(invocations(tmp_path, "claude")[0]["argv"])
    assert claude_argv[claude_argv.index("--model") + 1] == "cfg-claude"
    assert claude_argv[claude_argv.index("--effort") + 1] == "high"
    codex_argv = string_list(invocations(tmp_path, "codex")[0]["argv"])
    assert codex_argv[codex_argv.index("--model") + 1] == "cfg-codex"
    assert 'model_reasoning_effort="high"' in codex_argv
    assert "--restricted" in claude_argv
    assert "--strict-mcp-config" in claude_argv
    assert "--disable-slash-commands" in claude_argv
    assert claude_argv[claude_argv.index("--permission-prompts") + 1] == "none"
    assert "--ignore-user-config" in codex_argv
    assert "--ignore-rules" in codex_argv
    assert codex_argv[codex_argv.index("--disable") + 1] == "shell_tool"
    assert "mcp_servers={}" in codex_argv
    assert "mcp_servers.meta_core.enabled=false" in codex_argv
    cwds = {
        harness: str(invocations(tmp_path, harness)[0]["cwd"])
        for harness in ("muse", "claude", "codex")
    }
    assert len(set(cwds.values())) == 3
    for harness, cwd in cwds.items():
        assert Path(cwd).parent.name == harness
        assert Path(cwd).name == "workspace"


def write_profiles(tmp_path: Path, body: str) -> Path:
    path = tmp_path / "recovery-profiles.toml"
    path.write_text(body, encoding="utf-8")
    return path


def test_profile_file_order_is_authoritative(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    claude = write_fake(tmp_path, "claude", "fail")
    codex = write_fake(tmp_path, "codex", "ok", "codex profile answer")
    profiles = write_profiles(
        tmp_path,
        'schema = "agentctl-recovery-profiles/v1"\n'
        f'[[profile]]\nname = "first"\nharness = "claude"\ncommand = "{claude}"\n'
        f'[[profile]]\nname = "second"\nharness = "codex"\ncommand = "{codex}"\n',
    )
    (tmp_path / "prompt.txt").write_text(PROMPT, encoding="utf-8")
    assert main(["--timeout", "5", "--profile-file", str(profiles),
                 "--prompt-file", str(tmp_path / "prompt.txt")]) == 0
    captured = capsys.readouterr()
    assert captured.out == "codex profile answer\n"
    assert "profile=first harness=claude" in captured.err
    assert "profile=second harness=codex status=answered" in captured.err
    # No built-in first harness ran: the file order is the whole order.
    assert invocations(tmp_path, "muse") == []


def test_profile_selection_and_validation(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    claude = write_fake(tmp_path, "claude", "ok", "claude answer")
    profiles = write_profiles(
        tmp_path,
        'schema = "agentctl-recovery-profiles/v1"\n'
        f'[[profile]]\nname = "only-me"\nharness = "claude"\ncommand = "{claude}"\n',
    )
    (tmp_path / "prompt.txt").write_text(PROMPT, encoding="utf-8")
    assert main(["--profile-file", str(profiles), "--profile", "only-me",
                 "--prompt-file", str(tmp_path / "prompt.txt")]) == 0
    assert capsys.readouterr().out == "claude answer\n"
    with pytest.raises(SystemExit) as raised:
        main(["--profile-file", str(profiles), "--profile", "nope",
              "--prompt-file", str(tmp_path / "prompt.txt")])
    assert raised.value.code == 2
    bad = write_profiles(
        tmp_path,
        'schema = "agentctl-recovery-profiles/v1"\n'
        '[[profile]]\nname = "x"\nharness = "claude"\ncommand = "relative/path"\n',
    )
    with pytest.raises(SystemExit) as raised:
        main(["--profile-file", str(bad), "--prompt-file", str(tmp_path / "prompt.txt")])
    assert raised.value.code == 2


def test_fake_pid_handshakes_are_atomic(tmp_path: Path) -> None:
    """#2447: every pid file appears only by rename, never empty."""
    body = write_fake(tmp_path, "muse", "timeout").read_text()
    assert "os.replace(tmp, here / name)" in body
    assert body.count("publish_pid(") == 5  # definition plus four files
    assert '.pid").write_text' not in body


# --- #3378 run-agent-prompt-cli: --json, and the line judged first ---
#
# These drive main() over the same fake harnesses and parse stdout once,
# whole, so one stray line fails them. No harness here spends anything:
# every command is a fake, and the refusals assert the fake never ran.


def empty_config(tmp_path: Path) -> Path:
    path = tmp_path / "empty.toml"
    if not path.exists():
        path.write_text("", encoding="utf-8")
    return path


def json_args(tmp_path: Path, *extra: str) -> list[str]:
    prompt_path = tmp_path / "prompt.txt"
    if not prompt_path.exists():
        prompt_path.write_text(PROMPT, encoding="utf-8")
    return [
        "--json",
        "--timeout",
        "5",
        "--total-timeout",
        "30",
        "--config",
        str(empty_config(tmp_path)),
        "--prompt-file",
        str(prompt_path),
        *extra,
    ]


def answer_document(out: str) -> dict[str, object]:
    document: dict[str, object] = json.loads(out)
    assert set(document) == {"schema", "answer", "attempts"}
    assert document["schema"] == "run-agent-prompt-answer/v1"
    assert PROMPT not in out
    return document


def attempts_of(document: dict[str, object]) -> list[dict[str, object]]:
    attempts = document["attempts"]
    assert isinstance(attempts, list)
    for attempt in attempts:
        assert set(attempt) == {
            "harness", "status", "exit", "duration_s", "model", "effort", "profile"
        }
    return attempts


def _short_cluster_words() -> str:
    """What this Python's argparse says to "-hx": the wording changed between versions (#700)."""

    said: list[str] = []
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("-h", "--help", action="store_true")
    parser.error = said.append  # type: ignore[assignment,method-assign]
    parser.parse_args(["-hx"])
    assert "x" in said[0]
    return said[0]


def refused(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    args: list[str],
    needle: str,
    command: str | None = None,
) -> None:
    """One --json refusal at 2: the document whole, the words on stderr."""

    with pytest.raises(SystemExit) as raised:
        main(args)
    assert raised.value.code == 2
    captured = capsys.readouterr()
    document = json.loads(captured.out)
    assert set(document) == {"schema", "command", "error", "exit_code"}
    assert document["schema"] == "run-agent-prompt-error/v1"
    assert document["command"] == command
    assert document["exit_code"] == 2
    assert needle in str(document["error"])
    assert needle in captured.err


def test_json_carries_the_answer_verbatim_beside_every_attempt(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    muse = write_fake(tmp_path, "muse", "fail")
    claude = write_fake(tmp_path, "claude", "ok", "first line\nsecond, no newline")
    log_file = tmp_path / "attempts.jsonl"
    assert main(json_args(
        tmp_path, "--muse-command", str(muse), "--claude-command", str(claude),
        "--log-file", str(log_file),
    )) == 0
    captured = capsys.readouterr()
    document = answer_document(captured.out)
    # Verbatim: text mode would have added the trailing newline.
    assert document["answer"] == "first line\nsecond, no newline"
    attempts = attempts_of(document)
    assert [(a["harness"], a["status"], a["exit"], a["profile"]) for a in attempts] == [
        ("muse", "failed", 9, None),
        ("claude", "answered", 0, None),
    ]
    assert attempts[1]["model"] == "fake-claude-model"
    assert attempts[1]["effort"] == "low"
    # The stderr lines a recovery caller scrapes didn't move at all, and
    # the JSONL records are these attempts with their event key.
    assert "run-agent-prompt: harness=muse status=failed exit=9 " in captured.err
    assert "run-agent-prompt: harness=claude status=answered exit=0 " in captured.err
    records = [json.loads(x) for x in log_file.read_text(encoding="utf-8").splitlines()]
    assert records == [{"event": "attempt", **a} for a in attempts]


def test_json_all_failed_keeps_the_attempts_at_69(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    muse = write_fake(tmp_path, "muse", "fail")
    assert main(json_args(
        tmp_path, "--muse-command", str(muse),
        "--claude-command", "/nonexistent/claude", "--effort", "ultra",
        "--codex-command", str(write_fake(tmp_path, "codex", "empty")),
    )) == 69
    captured = capsys.readouterr()
    document = answer_document(captured.out)
    assert document["answer"] is None
    # ultra is muse's and codex's level but not claude's, so the chain
    # still falls through an invalid effort instead of refusing the line.
    assert [(a["harness"], a["status"]) for a in attempts_of(document)] == [
        ("muse", "failed"), ("claude", "invalid-effort"), ("codex", "empty")
    ]
    assert "every harness failed" in captured.err


def test_json_profiles_name_the_judge_and_get_fresh_scratch(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    for name in ("a", "b"):
        (tmp_path / name).mkdir()
    first = write_fake(tmp_path / "a", "claude", "fail")
    second = write_fake(tmp_path / "b", "claude", "ok", "second profile")
    profiles = write_profiles(
        tmp_path,
        'schema = "agentctl-recovery-profiles/v1"\n'
        f'[[profile]]\nname = "first"\nharness = "claude"\ncommand = "{first}"\n'
        f'[[profile]]\nname = "second"\nharness = "claude"\ncommand = "{second}"\n',
    )
    assert main(json_args(tmp_path, "--profile-file", str(profiles))) == 0
    document = answer_document(capsys.readouterr().out)
    assert document["answer"] == "second profile"
    assert [(a["profile"], a["status"]) for a in attempts_of(document)] == [
        ("first", "failed"), ("second", "answered")
    ]
    # One harness twice is two attempts, so two workspaces.
    cwds = [
        str(invocations(tmp_path / name, "claude")[0]["cwd"]) for name in ("a", "b")
    ]
    assert cwds[0] != cwds[1]
    assert [Path(cwd).parent.name for cwd in cwds] == ["claude", "claude-2"]


def test_a_command_flag_fills_a_profile_that_names_none(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    Muse = write_fake(tmp_path, "claude", "ok", "flag command")
    profiles = write_profiles(
        tmp_path,
        'schema = "agentctl-recovery-profiles/v1"\n'
        '[[profile]]\nname = "only"\nharness = "claude"\n',
    )
    assert main(json_args(
        tmp_path, "--profile-file", str(profiles), "--claude-command", str(Muse)
    )) == 0
    assert answer_document(capsys.readouterr().out)["answer"] == "flag command"


@pytest.mark.parametrize(
    ("extra", "needle"),
    [
        (["--bogus"], "unrecognized arguments: --bogus"),
        (["--only"], "expected one argument"),
        (["--only", "nobody"], "invalid choice"),
        (["--timeout", "nan"], "--timeout must be finite and positive"),
        (["--timeout", "inf"], "--timeout must be finite and positive"),
        (["--timeout", "0"], "--timeout must be finite and positive"),
        (["--total-timeout", "nan"], "--total-timeout must be finite and positive"),
        (["--total-timeout", "-1"], "--total-timeout must be finite and positive"),
        (["--profile", "nope"], "--profile needs --profile-file"),
        (["--muse-model", ""], "a value must not be empty"),
        (["--muse-command", "  "], "a value must not be empty"),
        (["--effort", ""], "a value must not be empty"),
        (["--log-file", ""], "a path must not be empty"),
        (["--muse-command", "'unclosed"], "isn't a command line"),
        # Quoted, these aren't empty values, but shlex makes each one
        # blank word -- a spawn-error attempt at 69 before the fix.
        (["--muse-command", "''"], "--muse-command must not be empty"),
        (["--codex-command", "' '"], "--codex-command must not be empty"),
        (["--codex-command", "'unclosed", "--only", "muse"], "isn't a command line"),
    ],
)
def test_a_bad_line_refuses_with_the_document_and_runs_nothing(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    extra: list[str],
    needle: str,
) -> None:
    muse = write_fake(tmp_path, "muse", "ok", "unused")
    args = json_args(tmp_path, "--muse-command", str(muse))
    # The timeout cases repeat a flag json_args already spells; argparse
    # keeps the last value, which is the one under test.
    refused(tmp_path, capsys, [*args, *extra], needle)
    assert invocations(tmp_path, "muse") == []


def test_files_that_refuse_do_so_before_any_harness(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    muse = write_fake(tmp_path, "muse", "ok", "unused")
    base = json_args(tmp_path, "--only", "muse", "--muse-command", str(muse))
    profiles = write_profiles(
        tmp_path,
        'schema = "agentctl-recovery-profiles/v1"\n'
        f'[[profile]]\nname = "a"\nharness = "muse"\ncommand = "{muse}"\n',
    )
    refused(tmp_path, capsys, [*base, "--profile-file", str(profiles)],
            "--only and --profile-file contradict")
    refused(tmp_path, capsys, [*base, "--cwd", str(tmp_path / "prompt.txt")],
            "--cwd is not a directory")
    for body, needle in (
        ('effor = "high"\n', "unknown top-level keys ['effor']"),
        ('[mus]\nmodel = "x"\n', "unknown top-level keys ['mus']"),
        ('[muse]\nmodle = "x"\n', "unknown [muse] keys ['modle']"),
        ('[muse]\nmodel = "  "\n', "must be a non-empty string"),
    ):
        config = tmp_path / "config.toml"
        config.write_text(body, encoding="utf-8")
        refused(tmp_path, capsys, [*base, "--config", str(config)], needle)
    binary = tmp_path / "binary.txt"
    binary.write_bytes(b"\xff\xfe")
    refused(tmp_path, capsys, [*base, "--prompt-file", str(binary)],
            "could not read prompt file")
    blank = tmp_path / "blank.txt"
    blank.write_text("  \n", encoding="utf-8")
    refused(tmp_path, capsys, [*base, "--prompt-file", str(blank)], "prompt is empty")
    # The one that used to lose a paid answer: a directory as the log.
    log_dir = tmp_path / "logdir"
    log_dir.mkdir()
    refused(tmp_path, capsys, [*base, "--log-file", str(log_dir)],
            "could not open log file")
    assert invocations(tmp_path, "muse") == []


def test_a_refused_line_doesnt_consume_stdin(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stdin = io.StringIO("a prompt nobody should read yet")
    monkeypatch.setattr(sys, "stdin", stdin)
    refused(
        tmp_path, capsys,
        ["--json", "--config", str(empty_config(tmp_path)),
         "--cwd", str(tmp_path / "missing")],
        "--cwd is not a directory",
    )
    assert stdin.read() == "a prompt nobody should read yet"
    # The log is judged there too. It used to open after the prompt, so
    # a directory as the log emptied a stdin nobody could reread
    # before refusing -- the one refused file this test didn't cover.
    log_dir = tmp_path / "logdir"
    log_dir.mkdir()
    stdin = io.StringIO("a prompt nobody should read yet")
    monkeypatch.setattr(sys, "stdin", stdin)
    refused(
        tmp_path, capsys,
        ["--json", "--config", str(empty_config(tmp_path)),
         "--log-file", str(log_dir)],
        "could not open log file",
    )
    assert stdin.read() == "a prompt nobody should read yet"
    # A prompt file is repeatable, so it stays first: a missing one
    # doesn't create a log, or its parents, on the way out.
    log_file = tmp_path / "made" / "attempts.jsonl"
    refused(
        tmp_path, capsys,
        ["--json", "--config", str(empty_config(tmp_path)),
         "--prompt-file", str(tmp_path / "missing.txt"),
         "--log-file", str(log_file)],
        "could not read prompt file",
    )
    assert not log_file.parent.exists()


def test_guides_help_and_version_stand_alone(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    muse = write_fake(tmp_path, "muse", "ok", "unused")
    base = json_args(tmp_path, "--only", "muse", "--muse-command", str(muse))
    refused(tmp_path, capsys, ["--json", "quickstart"],
            "quickstart takes no arguments", command="quickstart")
    refused(tmp_path, capsys, ["userguide", "--json"],
            "userguide takes no arguments", command="userguide")
    refused(tmp_path, capsys, [*base, "--userguide"],
            "--userguide takes no other arguments", command="userguide")
    # The flag and an abbreviated help name themselves too, the way
    # the bare words and the exact spellings always did.
    refused(tmp_path, capsys, ["--json", "--userguide", "--timeout", "5"],
            "--userguide takes no other arguments", command="userguide")
    refused(tmp_path, capsys, ["--json", "--hel", "--timeout", "5"],
            "--help takes no other arguments", command="help")
    refused(tmp_path, capsys, ["--json", "--help", "--timeout", "5"],
            "--help takes no other arguments", command="help")
    refused(tmp_path, capsys, ["--json", "--version", "--timeout", "5"],
            "--version takes no other arguments", command="version")
    # The half-lines argparse used to succeed on, in text too.
    for args in (["--help", "--bogus"], ["--version", "--bogus"], ["quickstart", "x"]):
        with pytest.raises(SystemExit) as raised:
            main(args)
        assert raised.value.code == 2
        assert capsys.readouterr().out == ""
    assert invocations(tmp_path, "muse") == []
    with pytest.raises(SystemExit) as raised:
        main(["--help"])
    assert raised.value.code == 0
    help_text = capsys.readouterr().out
    for needle in ("no adv tier", "no discovery", "no dry run", "--json",
                   "69 every harness failed", "129 SIGHUP"):
        assert needle in help_text


def test_only_the_exact_flag_earns_a_document(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    muse = write_fake(tmp_path, "muse", "ok", "unused")
    base = json_args(tmp_path, "--only", "muse", "--muse-command", str(muse))
    text = [word for word in base if word != "--json"]
    for args in (
        [*text, "--bogus"],
        [*text, "--json=true"],
        [*text, "--", "--json"],
        ["--muse-model", "--json", *text],
        # An abbreviated value flag skips its value like the exact one,
        # so this earns no document its twin doesn't.
        ["--muse-mod", "--json", *text],
    ):
        with pytest.raises(SystemExit) as raised:
            main(args)
        assert raised.value.code == 2
        assert capsys.readouterr().out == ""
    # A model spelled like a guide is a model, and an abbreviation that
    # parses still answers the document.
    assert main([*text, "--muse-model", "quickstart", "--jso"]) == 0
    assert answer_document(capsys.readouterr().out)["answer"] == "unused"
    # The same behind an abbreviation, separate or attached: a model
    # spelled like a guide isn't a guide beside arguments.
    for spelling in (["--muse-mod", "quickstart"], ["--muse-mod=quickstart"]):
        assert main([*base, *spelling]) == 0
        assert answer_document(capsys.readouterr().out)["answer"] == "unused"
        assert "quickstart" in string_list(invocations(tmp_path, "muse")[-1]["argv"])


def test_a_log_write_that_fails_mid_chain_keeps_the_record(
    capsys: pytest.CaptureFixture[str],
) -> None:
    class Full(io.StringIO):
        def write(self, text: str) -> int:
            raise OSError("No space left on device")

    from run_agent_prompt.attempts import AttemptResult

    record = cli._log_attempt(
        AttemptResult("muse", "answered", 0, 1.25, answer="a", model="m"),
        "low", Full(), None,
    )
    assert record["status"] == "answered"
    assert "could not write the log file" in capsys.readouterr().err


def test_the_prescan_knows_every_value_flag() -> None:
    parser = cli.build_parser()
    valued = {
        option
        for action in parser._actions
        if action.nargs is None
        for option in action.option_strings
    }
    assert cli._VALUE_FLAGS == valued
    # An abbreviation has to be unique among every long option, so the
    # scan knows the value-free flags too.
    long_options = {
        option
        for action in parser._actions
        for option in action.option_strings
        if option.startswith("--")
    }
    assert cli._VALUE_FLAGS | cli._BARE_FLAGS == long_options


def test_a_skipped_attempt_records_its_profile_model_and_effort(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    slow = write_fake(tmp_path, "muse", "timeout")
    profiles = write_profiles(
        tmp_path,
        'schema = "agentctl-recovery-profiles/v1"\n'
        f'[[profile]]\nname = "slow"\nharness = "muse"\ncommand = "{slow}"\n'
        'model = "slow-model"\neffort = "high"\n'
        '[[profile]]\nname = "skipped"\nharness = "claude"\n'
        'model = "skipped-model"\neffort = "medium"\n',
    )
    assert main(json_args(
        tmp_path, "--profile-file", str(profiles),
        "--timeout", "3", "--total-timeout", "2",
    )) == 69
    attempts = attempts_of(answer_document(capsys.readouterr().out))
    assert attempts[1]["status"] == "total-timeout"
    assert attempts[1]["model"] == "skipped-model"
    assert attempts[1]["effort"] == "medium"


@pytest.mark.parametrize(("mode", "expected"), [("ok", 0), ("fail", 69)])
def test_a_log_that_fails_mid_chain_keeps_both_endings(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
    mode: str,
    expected: int,
) -> None:
    """main() whole, over a log whose flush and close both raise.

    The unit case above mocks the write, which is how the blocker
    hid: a buffered writer keeps what a failed flush couldn't write,
    so the cleanup's bare close() raised the same OSError again. A
    printed answer went behind a traceback, and the 69 document,
    which prints after the cleanup, never printed at all.
    """

    class Full(io.StringIO):
        close_tried = False

        def flush(self) -> None:
            raise OSError("No space left on device")

        def close(self) -> None:
            Full.close_tried = True
            raise OSError("No space left on device")

    handle = Full()
    real_open = Path.open

    def failing_open(
        self: Path,
        mode: str = "r",
        buffering: int = -1,
        encoding: str | None = None,
        errors: str | None = None,
        newline: str | None = None,
    ) -> object:
        if self.name == "attempts.jsonl":
            return handle
        return real_open(self, mode, buffering, encoding, errors, newline)

    monkeypatch.setattr(Path, "open", failing_open)
    # A workspace cleanup that raises shouldn't skip the close, or
    # replace the ending itself.
    real_cleanup = tempfile.TemporaryDirectory.cleanup

    def failing_cleanup(self: "tempfile.TemporaryDirectory[str]") -> None:
        real_cleanup(self)
        raise OSError("workspace is busy")

    monkeypatch.setattr(tempfile.TemporaryDirectory, "cleanup", failing_cleanup)
    muse = write_fake(tmp_path, "muse", mode, "WINNER")
    assert main(json_args(
        tmp_path, "--only", "muse", "--muse-command", str(muse),
        "--log-file", str(tmp_path / "attempts.jsonl"),
    )) == expected
    captured = capsys.readouterr()
    document = answer_document(captured.out)
    assert document["answer"] == ("WINNER" if expected == 0 else None)
    assert [a["harness"] for a in attempts_of(document)] == ["muse"]
    assert "could not write the log file" in captured.err
    assert "could not close the log file" in captured.err
    assert "could not remove the temporary workspace" in captured.err
    assert Full.close_tried


def test_a_dangling_default_config_refuses(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # exists() is False for it, so it used to read as missing and the
    # chain ran the harness default -- the silently ignored pin the
    # closed keys argue from.
    config_home = tmp_path / "xdg"
    (config_home / "agent-utils").mkdir(parents=True)
    (config_home / "agent-utils" / "run-agent-prompt.toml").symlink_to(
        tmp_path / "gone.toml"
    )
    monkeypatch.setenv("XDG_CONFIG_HOME", str(config_home))
    muse = write_fake(tmp_path, "muse", "ok", "unused")
    args = json_args(tmp_path, "--only", "muse", "--muse-command", str(muse))
    index = args.index("--config")
    refused(tmp_path, capsys, args[:index] + args[index + 2:], "could not read config")
    assert invocations(tmp_path, "muse") == []


def test_a_codex_answer_that_isnt_utf8_is_a_failed_attempt(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    codex = write_fake(tmp_path, "codex", "binary")
    assert main(json_args(
        tmp_path, "--only", "codex", "--codex-command", str(codex)
    )) == 69
    document = answer_document(capsys.readouterr().out)
    assert document["answer"] is None
    assert [(a["harness"], a["status"]) for a in attempts_of(document)] == [
        ("codex", "empty")
    ]


def test_an_inaccessible_default_config_refuses(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # A parent the process can't search makes exists() and
    # is_symlink() both answer False, so asking them first read a
    # pinned model as no config at all and the chain ran the harness
    # default. Only the open's own FileNotFoundError is missing now,
    # which the control at the top pins from the other side.
    if os.geteuid() == 0:
        pytest.skip("root searches the directory anyway")
    config_home = tmp_path / "xdg"
    monkeypatch.setenv("XDG_CONFIG_HOME", str(config_home))
    muse = write_fake(tmp_path, "muse", "ok", "unused")
    args = json_args(tmp_path, "--only", "muse", "--muse-command", str(muse))
    index = args.index("--config")
    defaulted = args[:index] + args[index + 2:]
    assert main(defaulted) == 0
    assert answer_document(capsys.readouterr().out)["answer"] == "unused"
    hidden = config_home / "agent-utils"
    hidden.mkdir(parents=True)
    (hidden / "run-agent-prompt.toml").write_text(
        '[muse]\nmodel = "pinned"\n', encoding="utf-8"
    )
    hidden.chmod(0o000)
    try:
        refused(tmp_path, capsys, defaulted, "could not read config")
        # Named by flag it said "does not exist" before, which sent
        # the reader looking for a file that was sitting right there.
        refused(tmp_path, capsys,
                [*defaulted, "--config", str(hidden / "run-agent-prompt.toml")],
                "could not read config")
    finally:
        hidden.chmod(0o755)
    assert len(invocations(tmp_path, "muse")) == 1


def test_the_delta_residuals(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # An executable that exists but won't exec records the pinned
    # model a missing one always did.
    noexec = tmp_path / "noexec"
    noexec.write_text("#!/bin/sh\n", encoding="utf-8")
    noexec.chmod(0o644)
    assert main(json_args(
        tmp_path, "--only", "muse", "--muse-model", "pinned-model",
        "--muse-command", str(noexec),
    )) == 69
    attempt = attempts_of(answer_document(capsys.readouterr().out))[0]
    assert (attempt["status"], attempt["model"]) == ("spawn-error", "pinned-model")
    # A guide behind a broken option may have been its value, so the
    # parser names the option; a known line still blames the guide,
    # and a short cluster names the help argparse parsed out of it.
    for args, needle, command in (
        (["--bogus", "quickstart", "--json"],
         "unrecognized arguments: --bogus quickstart", None),
        (["--prof", "quickstart", "--json"], "ambiguous option: --prof", None),
        (["--muse", "quickstart", "--json"], "ambiguous option: --muse", None),
        (["x", "quickstart", "--json"], "unrecognized arguments: x quickstart", None),
        (["--timeout", "5", "quickstart", "--json"],
         "quickstart takes no arguments", "quickstart"),
        (["-hx", "--json"], _short_cluster_words(), "help"),
        (["-h=x", "--json"], "ignored explicit argument", "help"),
    ):
        refused(tmp_path, capsys, args, needle, command=command)
    # Whitespace isn't a profile value, any more than a config one: a
    # model spelled " " used to ride into the harness argv.
    muse = write_fake(tmp_path, "muse", "ok", "unused")
    for body in (
        'name = " "\nharness = "muse"\n',
        'name = "a"\nharness = "muse"\nmodel = " "\n',
        'name = "a"\nharness = "muse"\neffort = " "\n',
    ):
        profiles = write_profiles(
            tmp_path,
            'schema = "agentctl-recovery-profiles/v1"\n[[profile]]\n'
            + body + f'command = "{muse}"\n',
        )
        refused(tmp_path, capsys,
                json_args(tmp_path, "--profile-file", str(profiles)),
                "must be a non-empty string")
    assert invocations(tmp_path, "muse") == []
    # A log whose last record a crash left partial gets its newline
    # back, so this run's first record parses on its own line.
    log_file = tmp_path / "attempts.jsonl"
    log_file.write_text('{"event":"attempt","partial":', encoding="utf-8")
    assert main(json_args(
        tmp_path, "--only", "muse", "--muse-command", "/nonexistent/muse",
        "--log-file", str(log_file),
    )) == 69
    capsys.readouterr()
    lines = log_file.read_text(encoding="utf-8").splitlines()
    assert lines[0] == '{"event":"attempt","partial":'
    assert json.loads(lines[1])["status"] == "spawn-error"
    # The log still opens before stdin, but an empty prompt doesn't
    # leave the empty file it created; one already there stays.
    fresh = tmp_path / "made" / "attempts.jsonl"
    monkeypatch.setattr(sys, "stdin", io.StringIO("  \n"))
    refused(tmp_path, capsys,
            ["--json", "--config", str(empty_config(tmp_path)),
             "--log-file", str(fresh)],
            "prompt is empty")
    assert not fresh.exists()
    monkeypatch.setattr(sys, "stdin", io.StringIO("  \n"))
    refused(tmp_path, capsys,
            ["--json", "--config", str(empty_config(tmp_path)),
             "--log-file", str(log_file)],
            "prompt is empty")
    assert log_file.read_text(encoding="utf-8").splitlines() == lines
