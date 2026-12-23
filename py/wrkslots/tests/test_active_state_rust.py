"""Differential: wrkslotsd parse-state against the Python shard loader.

#562 rust-primary-wrkslots slice 3. Fixture projects carry an
ACTIVE.<machine>.json shard; the Python loader's normalized state
(`_active_to_obj` over `_load_active_snapshot(..., require_repository=False)`)
and the Rust command must agree, including refusal messages.
"""

from __future__ import annotations

import json
import subprocess
from collections.abc import Callable
from pathlib import Path
from typing import Protocol, cast

import pytest
from wrkslots import cli as wrkslots_cli

from tests import adapter_cache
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
