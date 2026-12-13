"""Differential: Rust `agentctl migrate` against the Python operation.

#545 rust-primary-agentctl-chat-readers, its last slice. Both editions
migrate copies of the same fixture. The success case runs each edition's
real source runner and a fake `tmux` that actually spawns the
presentation wrapper it is handed, so the destination runner is the real
one identifying and activating itself -- a fake simulating the migration
markers would hide a missing runner entry in the staging binary. The
fake Herdr logs its calls and answers the JSON envelope both editions
read. Fixture registries and scripted tmux/Herdr only: no live Herdr,
real registry, or host tmux.
"""

from __future__ import annotations

import errno
import json
import os
import shutil
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

import pytest

from tests.test_agentctl_sessions import setup


AU_ROOT = Path(__file__).resolve().parents[2]

from tests.rust_binary import rust_agentctl

FAKE_TMUX = r"""
import json, os, subprocess, sys

args = sys.argv[1:]
with open(os.environ["FAKE_TMUX_LOG"], "a") as stream:
    stream.write(json.dumps(args) + "\n")
if args[:1] == ["-V"]:
    print("tmux 3.4")
elif args[:1] == ["has-session"]:
    raise SystemExit(1)
elif args[:1] == ["new-session"] and os.environ.get("FAKE_TMUX_SPAWN") == "1":
    # A real tmux server hosts the wrapper detached from the caller, so
    # the fake spawns the exact bash -lc command in its own session with
    # no inherited pipe, and records the group for teardown: the leader's
    # pid and its /proc start time, while the leader is still this fake's
    # unwaited child, so teardown can prove the pid still names it.
    child = subprocess.Popen(
        args[-3:], cwd=args[args.index("-c") + 1], stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        start_new_session=True, close_fds=True)
    with open(f"/proc/{child.pid}/stat") as stream:
        started = stream.read().rsplit(")", 1)[1].split()[19]
    with open(os.environ["FAKE_TMUX_GROUP"], "w") as stream:
        stream.write(f"{child.pid} {started}")
"""

FAKE_HERDR = r"""
import json, os, sys

with open(os.environ["FAKE_HERDR_LOG"], "a") as stream:
    stream.write(json.dumps(sys.argv[1:]) + "\n")
print(json.dumps({"result": {}}))
"""


def _start_time(pid: int) -> str:
    text = Path(f"/proc/{pid}/stat").read_text()
    return str(int(text.rsplit(")", 1)[1].split()[19]))


def _fixture(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[Path, Path]:
    sessions, _fake, _calls = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path))
    runtime = tmp_path / "runtime"
    (runtime / "state" / "worker" / "inbox").mkdir(parents=True)
    (runtime / "registry.json").write_text(json.dumps([{
        "name": "worker", "harness": "codex", "backend": "herdr",
        "tmux_target": "wT:t1", "cwd": str(tmp_path), "model": None,
        "session_id": "sess", "status": "idle", "runner_pid": None,
        "runner_started_at": None, "next_seq": 1,
        "created_at": "2026-01-01T00:00:00Z", "last_turn_at": None,
        "mode": "headless", "presentation_pane": None,
        "codex_bypass_permissions": False, "harness_args": [],
    }]))
    record = sessions.get("worker")
    record.adapter = "turn-runner"
    record.mode = "headless"
    record.runtime_home = str(runtime)
    sessions._save(record)
    return Path(sessions.registry), runtime


def _copy_fixture(source: Path, runtime: Path, target: Path) -> tuple[Path, Path]:
    registry = target / "registry"
    shutil.copytree(source, registry)
    new_runtime = target / "runtime"
    shutil.copytree(runtime, new_runtime)
    document = _record(registry)
    document["runtime_home"] = str(new_runtime)
    _write_record(registry, document)
    return registry, new_runtime


def _copies(
    tmp_path: Path, registry: Path, runtime: Path, label: str,
) -> tuple[tuple[Path, Path], tuple[Path, Path]]:
    return (
        _copy_fixture(registry, runtime, tmp_path / f"{label}-py"),
        _copy_fixture(registry, runtime, tmp_path / f"{label}-rs"),
    )


def _record(registry: Path) -> dict[str, object]:
    document: dict[str, object] = json.loads(
        (registry / "agents" / "worker" / "agent.json").read_text())
    return document


def _write_record(registry: Path, document: dict[str, object]) -> None:
    (registry / "agents" / "worker" / "agent.json").write_text(json.dumps(document))


def _row(runtime: Path) -> dict[str, object]:
    rows: list[dict[str, object]] = json.loads((runtime / "registry.json").read_text())
    return rows[0]


def _write_row(runtime: Path, row: dict[str, object]) -> None:
    (runtime / "registry.json").write_text(json.dumps([row]))


def _sleeper_row(runtime: Path, runner: subprocess.Popen[str]) -> None:
    row = _row(runtime)
    row["runner_pid"] = runner.pid
    row["runner_started_at"] = _start_time(runner.pid)
    _write_row(runtime, row)


def _fake_bin(tmp_path: Path) -> Path:
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    for name, body in (("tmux", FAKE_TMUX), ("herdr", FAKE_HERDR)):
        script = fake_bin / name
        script.write_text(f"#!{sys.executable}\n{body}")
        script.chmod(0o755)
    return fake_bin


def _env(fake_bin: Path, root: Path, *, spawn: bool = False, ready: str = "10") -> dict[str, str]:
    root.mkdir(parents=True, exist_ok=True)
    env = {
        key: value for key, value in os.environ.items()
        if not key.startswith(("AGENTCTL_", "HERDR_", "SUBAGENTS_", "SUBAGENT_", "AGENT_UTILS_"))
        and key not in ("CODEX_BIN", "AGY_BIN", "MUSE_BIN", "CODEX_HOME")
    }
    env["PATH"] = f"{fake_bin}:{env.get('PATH', '')}"
    env["HERDR_BIN"] = str(fake_bin / "herdr")
    env["FAKE_TMUX_LOG"] = str(root / "tmux.log")
    env["FAKE_TMUX_GROUP"] = str(root / "tmux-group")
    env["FAKE_TMUX_SPAWN"] = "1" if spawn else "0"
    env["FAKE_HERDR_LOG"] = str(root / "herdr.log")
    env["SUBAGENTS_MIGRATION_READY_TIMEOUT"] = ready
    # The fakes answer at once; this is only a loaded-host backstop.
    env["SUBAGENTS_HERDR_TIMEOUT"] = "30"
    return env


def _run(
    launcher: Path, registry: Path, env: dict[str, str], *arguments: str,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(launcher), "--registry", str(registry), *arguments],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env,
    )


def _calls(root: Path, name: str) -> list[list[str]]:
    path = root / name
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text().splitlines()]


def _kill_wrapper_group(root: Path) -> None:
    """Kill only the group the fake tmux recorded, sleep infinity included.

    The file carries the wrapper leader's pid and the /proc start time
    the fake read at spawn. The group is signalled only while that exact
    process still lives -- the leader is held through a pidfd while it is
    checked, as in cross/herdr_differential.py's ``_kill_if_same``, so the
    process checked is the process whose group is signalled. A pid since
    given to another process, or a leader already gone, gets nothing.
    The wrapper ends in ``exec sleep infinity``, so its leader outlives
    the runner and is there to be checked in every ordinary outcome.
    """
    path = root / "tmux-group"
    if not path.exists():
        return
    fields = path.read_text().split()
    if len(fields) != 2:
        return
    pid, recorded_start = int(fields[0]), fields[1]
    handle: int | None
    try:
        handle = os.pidfd_open(pid)
    except OSError as error:
        if error.errno != errno.ENOSYS:
            return
        handle = None
    try:
        if _start_time(pid) != recorded_start:
            return
        os.killpg(pid, signal.SIGKILL)
    except OSError:
        pass
    finally:
        if handle is not None:
            os.close(handle)


def _wait_runner_up(source: subprocess.Popen[bytes], runtime: Path, root: Path) -> None:
    transcript = runtime / "state" / "worker" / "transcript.log"
    deadline = time.monotonic() + 300  # hang backstop, never the verdict
    while time.monotonic() < deadline and source.poll() is None:
        if transcript.exists() and "===RUNNER UP worker" in transcript.read_text():
            return
        time.sleep(0.05)
    stderr = root / "source.stderr"
    raise AssertionError(
        f"source runner never came up (rc={source.poll()}): "
        f"{stderr.read_text() if stderr.exists() else ''}")


def _acknowledge_pause_when_seen(
    state: Path, pid: int, started_at: str,
) -> tuple[threading.Event, threading.Thread, list[tuple[object, object]]]:
    """Acknowledge once, in response to a pause naming this exact process.

    A pre-written acknowledgement is the stale state a migration must
    discard, so the sleeper's acknowledgement can only be written after
    the pause is seen. One shot rather than the real runner's repeated
    polls, so no acknowledgement is in flight when a rollback clears
    the markers. A pause naming anyone else is recorded and left
    unacknowledged.
    """
    stop = threading.Event()
    seen: list[tuple[object, object]] = []

    def watch() -> None:
        while not stop.is_set():
            try:
                pause = json.loads((state / "MIGRATION_PAUSE").read_text())
            except (OSError, json.JSONDecodeError):
                stop.wait(0.01)
                continue
            identity = (
                pause.get("pid") if isinstance(pause, dict) else None,
                pause.get("started_at") if isinstance(pause, dict) else None,
            )
            seen.append(identity)
            if identity == (pid, started_at):
                temporary = state / "MIGRATION_PAUSE_ACK.tmp"
                temporary.write_text(json.dumps({
                    "pid": pid, "started_at": started_at,
                    "acknowledged_at": "2026-01-01T00:00:00+00:00",
                }) + "\n")
                os.replace(temporary, state / "MIGRATION_PAUSE_ACK")
            return

    thread = threading.Thread(target=watch, daemon=True)
    thread.start()
    return stop, thread, seen


def test_rust_migrate_matches_python_with_real_runners(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    registry, runtime = _fixture(tmp_path, monkeypatch)
    fake_bin = _fake_bin(tmp_path)
    python_copy, rust_copy = _copies(tmp_path, registry, runtime, "success")
    editions = [
        ("py", AU_ROOT / "py" / "bin" / "agentctl", python_copy,
         [sys.executable, str(AU_ROOT / "py" / "agentctl" / "foreign" / "agent_runner.py"),
          "worker"]),
        ("rs", rust_agentctl(), rust_copy, [str(rust_agentctl()), "__runner", "worker"]),
    ]
    roots = [tmp_path / f"success-{label}-logs" for label, _l, _c, _s in editions]
    sources: list[subprocess.Popen[bytes]] = []
    try:
        outcomes = []
        for (label, launcher, (copy_registry, copy_runtime), command), root in zip(
                editions, roots):
            # A generous ready timeout is the hang backstop, never the
            # verdict: the real runners answer in well under it.
            env = _env(fake_bin, root, spawn=True, ready="120")
            source_env = dict(env, HERDR_SUBAGENTS_HOME=str(copy_runtime))
            with (root / "source.stderr").open("w") as stream:
                source = subprocess.Popen(
                    command, cwd=AU_ROOT, env=source_env, stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL, stderr=stream)
            sources.append(source)
            _wait_runner_up(source, copy_runtime, root)
            result = _run(launcher, copy_registry, env,
                          "migrate", "worker", "--backend", "tmux")
            outcomes.append((label, result, copy_registry, copy_runtime, root, source))

        documents, canonical, rows = [], [], []
        for label, result, copy_registry, copy_runtime, root, source in outcomes:
            assert result.returncode == 0, f"{label}: {result.stderr}"
            source.wait(timeout=30)  # the migration stopped its source
            document = json.loads(result.stdout)
            assert document["record"]["runner_boot_id"], label
            normalized = json.loads(
                json.dumps(document, sort_keys=True).replace(str(copy_runtime), "<runtime>"))
            normalized["record"]["runner_pid"] = None
            normalized["record"]["runner_started_at"] = None
            documents.append(normalized)
            record = _record(copy_registry)
            canonical.append({
                key: record.get(key)
                for key in ("mode", "backend", "session_value", "native_session", "pane_id")
            })
            row = _row(copy_runtime)
            assert "runner_boot_id" not in row, label  # sidecar-only in the row
            destination = row["runner_pid"]
            assert isinstance(destination, int) and destination != source.pid, label
            # The destination the wrapper staged is live, as recorded.
            destination_started = _start_time(destination)
            assert destination_started == row["runner_started_at"], label
            row["runner_pid"] = None
            row["runner_started_at"] = None
            rows.append(row)
            # No marker survives: the destination never acknowledges a
            # pause naming its source, and the source was stopped before
            # the migration cleared them, so no late writer remains.
            assert sorted(path.name for path in
                          (copy_runtime / "state" / "worker").glob("MIGRATION_*")) == [], label
            events = [json.loads(line) for line in
                      (copy_runtime / "state" / "events.jsonl").read_text().splitlines()]
            assert [event["type"] for event in events
                    if event["type"] == "agent_migrated"] == ["agent_migrated"], label
            assert [call for call in _calls(root, "herdr.log")
                    if call[:2] == ["tab", "close"]] == [["tab", "close", "wT:t1"]], label
        # Only the runtime path and the destination identity were
        # normalized; the boot identity above is non-null and, in the
        # documents, equal.
        assert documents[1] == documents[0]
        assert documents[0]["result"]["tmux_target"] == "subagents:worker"
        assert canonical[1] == canonical[0]
        assert canonical[0]["backend"] == "tmux" and canonical[0]["pane_id"] is None
        assert canonical[0]["session_value"] == "sess"
        assert rows[1] == rows[0]
    finally:
        for root in roots:
            _kill_wrapper_group(root)
        for source in sources:
            if source.poll() is None:
                source.terminate()
            source.wait(timeout=30)


def test_rust_migrate_rollback_matches_python(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    registry, runtime = _fixture(tmp_path, monkeypatch)
    fake_bin = _fake_bin(tmp_path)
    launchers = (AU_ROOT / "py" / "bin" / "agentctl", rust_agentctl())
    sleeper = subprocess.Popen(["sleep", "300"], text=True)
    try:
        outcomes = []
        for label, launcher, (copy_registry, copy_runtime) in zip(
                ("py", "rs"), launchers, _copies(tmp_path, registry, runtime, "rollback")):
            _sleeper_row(copy_runtime, sleeper)
            before = (_row(copy_runtime), _record(copy_registry))
            root = tmp_path / f"rollback-{label}-logs"
            # The sleeper acknowledges only in response to the pause, so
            # the destination's failure is the only thing under test. The
            # fake tmux creates nothing; the ready timeout bounds both
            # that response on a loaded host and the staged wait it ends.
            stop, watcher, seen = _acknowledge_pause_when_seen(
                copy_runtime / "state" / "worker",
                sleeper.pid, _start_time(sleeper.pid))
            try:
                result = _run(launcher, copy_registry, _env(fake_bin, root, ready="5"),
                              "migrate", "worker", "--backend", "tmux")
            finally:
                stop.set()
                watcher.join(timeout=30)
            assert seen == [(sleeper.pid, _start_time(sleeper.pid))], label
            outcomes.append((result, copy_registry, copy_runtime, root,
                             _row(copy_runtime), _record(copy_registry)))
            # The source row and canonical record are as they were, the
            # markers are cleared, and the destination window was killed.
            assert (_row(copy_runtime), _record(copy_registry)) == before
            assert sorted(path.name for path in
                          (copy_runtime / "state" / "worker").glob("MIGRATION_*")) == []
            assert [call for call in _calls(root, "tmux.log")
                    if call[:1] == ["kill-window"]] == [
                        ["kill-window", "-t", "=subagents:=worker"]]
        (python, *rest), (rust, *rust_rest) = outcomes
        assert python.returncode != 0
        assert rust.returncode == python.returncode
        # One shared sleeper, so the failed-before-commit message --
        # message alone, its structured code discarded -- is identical,
        # pid included.
        assert "no live staged runner identity was recorded within 5s" in python.stderr
        assert f"source herdr runner pid {sleeper.pid} is alive" in python.stderr
        assert rust.stderr == python.stderr
        assert rest[3] == rust_rest[3]  # the restored source rows
        assert sleeper.poll() is None
    finally:
        sleeper.terminate()
        sleeper.wait(timeout=30)


def test_rust_migrate_stale_pause_ack_matches_python(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    registry, runtime = _fixture(tmp_path, monkeypatch)
    fake_bin = _fake_bin(tmp_path)
    launchers = (AU_ROOT / "py" / "bin" / "agentctl", rust_agentctl())
    sleeper = subprocess.Popen(["sleep", "300"], text=True)
    try:
        outcomes = []
        for label, launcher, (copy_registry, copy_runtime) in zip(
                ("py", "rs"), launchers, _copies(tmp_path, registry, runtime, "stale-ack")):
            _sleeper_row(copy_runtime, sleeper)
            # The exact acknowledgement an earlier migration could have
            # left, and a source that never sees this pause: the stale
            # acknowledgement alone must not confirm it.
            (copy_runtime / "state" / "worker" / "MIGRATION_PAUSE_ACK").write_text(json.dumps({
                "pid": sleeper.pid, "started_at": _start_time(sleeper.pid),
                "acknowledged_at": "2026-01-01T00:00:00+00:00",
            }))
            before = (_row(copy_runtime), _record(copy_registry))
            root = tmp_path / f"stale-ack-{label}-logs"
            result = _run(launcher, copy_registry, _env(fake_bin, root, ready="1"),
                          "migrate", "worker", "--backend", "tmux")
            outcomes.append(result)
            assert (_row(copy_runtime), _record(copy_registry)) == before, label
            assert sorted(path.name for path in
                          (copy_runtime / "state" / "worker").glob("MIGRATION_*")) == [], label
            assert [call for call in _calls(root, "tmux.log")
                    if call[:1] == ["new-session"]] == [], label
        assert outcomes[0].returncode != 0
        assert outcomes[1].returncode == outcomes[0].returncode
        assert (f"could not confirm that source herdr runner pid {sleeper.pid} "
                "paused intake; no destination was started") in outcomes[0].stderr
        assert outcomes[1].stderr == outcomes[0].stderr
        assert sleeper.poll() is None
    finally:
        sleeper.terminate()
        sleeper.wait(timeout=30)


def test_rust_migrate_refusals_match_python(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    registry, runtime = _fixture(tmp_path, monkeypatch)
    fake_bin = _fake_bin(tmp_path)
    launchers = (AU_ROOT / "py" / "bin" / "agentctl", rust_agentctl())
    sleeper = subprocess.Popen(["sleep", "300"], text=True)
    try:
        cases: list[tuple[str, tuple[str, ...], dict[str, object], dict[str, object], str]] = [
            ("already", ("--backend", "herdr"), {}, {},
             "agent 'worker' already uses the herdr backend"),
            ("busy", ("--backend", "tmux"), {"status": "busy"}, {},
             "is busy or has queued work; migrate only at an idle boundary"),
            ("tui-tmux", ("--backend", "tmux", "--mode", "interactive"), {}, {},
             "--mode tui requires --to herdr"),
            ("paused", ("--backend", "tmux"), {}, {"paused": True},
             "agent 'worker' is paused for human input"),
            ("non-turn", ("--backend", "tmux"), {},
             {"adapter": "herdr", "mode": "interactive"},
             "migrate requires a persistent turn-runner session"),
        ]
        for label, arguments, row_changes, record_changes, expected in cases:
            results = []
            for edition, launcher, (copy_registry, copy_runtime) in zip(
                    ("py", "rs"), launchers, _copies(tmp_path, registry, runtime, label)):
                _sleeper_row(copy_runtime, sleeper)
                row = _row(copy_runtime)
                row.update(row_changes)
                _write_row(copy_runtime, row)
                record = _record(copy_registry)
                record.update(record_changes)
                _write_record(copy_registry, record)
                results.append(_run(
                    launcher, copy_registry,
                    _env(fake_bin, tmp_path / f"{label}-{edition}-logs"),
                    "migrate", "worker", *arguments))
            assert results[0].returncode != 0, label
            assert results[1].returncode == results[0].returncode, label
            assert expected in results[0].stderr, label
            assert results[1].stderr == results[0].stderr, label

        # A rename alias reaches the record's own name in the runtime,
        # never an unknown agent under the caller's old name.
        now = time.time()
        alias_copies = _copies(tmp_path, registry, runtime, "alias")
        results = []
        for edition, launcher, (copy_registry, copy_runtime) in zip(
                ("py", "rs"), launchers, alias_copies):
            _sleeper_row(copy_runtime, sleeper)
            aliases = copy_registry / "aliases"
            aliases.mkdir(mode=0o700, exist_ok=True)
            alias = aliases / "old-worker.json"
            alias.write_text(json.dumps({
                "schema": "agentctl-alias/v1", "old": "old-worker", "new": "worker",
                "token": _record(copy_registry)["token"],
                "created": now - 60, "expires": now + 86400,
            }))
            alias.chmod(0o600)
            results.append(_run(
                launcher, copy_registry, _env(fake_bin, tmp_path / f"alias-{edition}-logs"),
                "migrate", "old-worker", "--backend", "herdr"))
        assert results[1].returncode == results[0].returncode != 0
        assert "already uses the herdr backend" in results[0].stderr
        assert "unknown agent" not in results[1].stderr
        assert results[1].stderr == results[0].stderr

        # An invalid backend is each parser's own usage error, exit 2.
        for launcher, (copy_registry, _runtime) in zip(launchers, alias_copies):
            invalid = _run(launcher, copy_registry,
                           _env(fake_bin, tmp_path / "invalid-logs"),
                           "migrate", "worker", "--backend", "bogus")
            assert invalid.returncode == 2, invalid.stderr

        # The existing Rust MCP tool reaches the command, not a second
        # implementation: the same refusal, as an error result.
        mcp_registry, mcp_runtime = _copies(tmp_path, registry, runtime, "mcp")[1]
        _sleeper_row(mcp_runtime, sleeper)
        requests = [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize",
             "params": {"protocolVersion": "2024-11-05"}},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/call",
             "params": {"name": "agent_migrate",
                        "arguments": {"name": "worker", "backend": "herdr"}}},
        ]
        served = subprocess.run(
            [str(rust_agentctl()), "--registry", str(mcp_registry), "mcp"],
            input="".join(json.dumps(item) + "\n" for item in requests),
            cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
            env=_env(fake_bin, tmp_path / "mcp-logs"))
        assert served.returncode == 0, served.stderr
        reply = json.loads(served.stdout.splitlines()[-1])["result"]
        assert reply["isError"] is True
        assert reply["content"][0]["text"] == (
            "agentctl: agent 'worker' already uses the herdr backend\n")
    finally:
        sleeper.terminate()
        sleeper.wait(timeout=30)
