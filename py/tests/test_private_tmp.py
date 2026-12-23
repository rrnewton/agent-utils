"""`#2383 private-run-tmpdir`: one private temp root per run, outside the host temp dir.

Covers scripts/private_tmp.py (roots, removal, the mount guard, the stale sweep, activation and
reuse), its use by validate.py and gate.py, and scripts/with-private-tmp. Every wait is on a
condition with a generous hang backstop; no verdict depends on elapsed time.
"""

from __future__ import annotations

import fcntl
import importlib.machinery
import importlib.util
import json
import os
import signal
import stat
import subprocess
import sys
import tempfile
import time
from collections.abc import Iterator, Mapping
from pathlib import Path
from types import ModuleType
from typing import cast

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = REPO_ROOT / "scripts"
WRAPPER = SCRIPTS / "with-private-tmp"
HANG_BACKSTOP_S = 120.0


def _load(name: str, path: Path) -> ModuleType:
    if str(SCRIPTS) not in sys.path:
        sys.path.insert(0, str(SCRIPTS))
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _allow_any_checkout_shape(monkeypatch: pytest.MonkeyPatch, validate: ModuleType) -> None:
    """Judge validation, not where the gate happened to run (#3140 validate-tests-checkout-shape).

    A gate allowed into a slot root that hosts a nested worktree pops its allowance before the
    steps run, so ``validate.main()`` in a test would otherwise get the #2044
    gate-refuses-slot-root-cwd refusal (rc 2) instead of the fake graph these tests set up.
    The production refusal itself stays pinned against a real nested worktree in
    ``test_gate_admission.py``.
    """
    monkeypatch.setattr(validate.slot_root, "slot_root_problem", lambda *_a, **_k: None)


@pytest.fixture
def pt() -> ModuleType:
    return _load("_private_tmp_under_test", SCRIPTS / "private_tmp.py")


@pytest.fixture
def base(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Iterator[Path]:
    """A private base for roots; no inherited root, the mechanism switched on."""
    where = tmp_path / "base"
    monkeypatch.setenv("AGENT_UTILS_TMP_BASE", str(where))
    # Host-temp roots too: no test touches the real /tmp/aut-<uid>.
    (tmp_path / "host").mkdir(mode=0o700)  # an ancestor of a base, so the writer's mode
    monkeypatch.setenv("AGENT_UTILS_HOST_TMP_BASE", str(tmp_path / "host" / "aut-test"))
    monkeypatch.delenv("AGENT_UTILS_RUN_TMP", raising=False)
    monkeypatch.delenv("AGENT_UTILS_PRIVATE_TMP", raising=False)
    yield where


def _wait_for(condition_path: Path) -> None:
    deadline = time.monotonic() + HANG_BACKSTOP_S
    while not condition_path.exists():
        assert time.monotonic() < deadline, f"hang backstop: {condition_path} never appeared"
        time.sleep(0.05)


def test_roots_are_distinct_private_and_short_named(pt: ModuleType, base: Path) -> None:
    first = pt.make_root(base)
    second = pt.make_root(base)
    assert first != second and first.parent == base and second.parent == base
    assert first.name == str(os.getpid()) and second.name == f"{os.getpid()}a"
    for root in (first, second):
        assert stat.S_IMODE(root.stat().st_mode) == 0o700
    assert stat.S_IMODE(base.stat().st_mode) == 0o700


def test_activate_points_this_process_and_children_at_the_root_then_removes_it(
    pt: ModuleType, base: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("TMPDIR", "/before")
    monkeypatch.delenv("TMP", raising=False)
    cached = tempfile.tempdir
    with pt.activate() as run:
        root = run.root
        assert root is not None and run.owned and root.parent == base
        for name in ("TMPDIR", "TMP", "TEMP", "AGENT_UTILS_RUN_TMP"):
            assert os.environ[name] == str(root)
        assert tempfile.gettempdir() == str(root)
        child = subprocess.run(
            [sys.executable, "-c", "import os, tempfile; print(os.environ['TMPDIR'], tempfile.gettempdir())"],
            capture_output=True, text=True, check=True,
        )
        assert child.stdout.split() == [str(root), str(root)]
        (root / "made-by-a-test").write_text("x")
        run.failed = False
    assert not root.exists()
    assert os.environ["TMPDIR"] == "/before" and "TMP" not in os.environ
    assert "AGENT_UTILS_RUN_TMP" not in os.environ
    assert tempfile.tempdir == cached


def test_activate_removes_after_an_exception_and_keeps_a_failed_run_only_when_asked(
    pt: ModuleType, base: Path
) -> None:
    with pytest.raises(RuntimeError), pt.activate() as run:
        raised_root = run.root
        raise RuntimeError("a failing run")
    assert raised_root is not None and not raised_root.exists()

    with pt.activate(keep_on_failure=True) as run:
        kept = run.root  # failed stays True: a failed verdict
    assert kept is not None and kept.exists()

    with pt.activate(keep_on_failure=True) as run:
        passed = run.root
        run.failed = False
    assert passed is not None and not passed.exists()


def test_an_inherited_root_is_reused_and_left_for_its_maker(
    pt: ModuleType, base: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    outer = tmp_path / "outer"
    outer.mkdir()
    monkeypatch.setenv("AGENT_UTILS_RUN_TMP", str(outer))
    with pt.activate() as run:
        assert run.root == outer and not run.owned
        assert os.environ["TMPDIR"] == str(outer)
        run.failed = False
    assert outer.exists()
    assert not base.exists() or not any(base.iterdir())


def test_a_marker_that_is_not_a_directory_is_ignored(
    pt: ModuleType, base: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("AGENT_UTILS_RUN_TMP", str(tmp_path / "gone"))
    with pt.activate() as run:
        assert run.owned and run.root is not None and run.root.parent == base
        run.failed = False


def test_the_switch_opts_a_run_out(pt: ModuleType, base: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("AGENT_UTILS_PRIVATE_TMP", "0")
    monkeypatch.setenv("TMPDIR", "/unchanged")
    with pt.activate() as run:
        assert run.root is None
        assert os.environ["TMPDIR"] == "/unchanged"
    assert not base.exists()


def test_removal_restores_access_to_read_only_parts(pt: ModuleType, base: Path, tmp_path: Path) -> None:
    root = pt.make_root(base)
    locked = root / "locked"
    (locked / "inner").mkdir(parents=True)
    (locked / "inner" / "file").write_text("x")
    (locked / "inner").chmod(0o500)
    locked.chmod(0o500)
    pt.remove_root(root, _mountinfo(tmp_path / "mountinfo"))
    assert not root.exists()


def _mountinfo(path: Path, *points: str) -> Path:
    lines = [f"{100 + i} 1 0:{50 + i} / {point} rw,relatime - tmpfs tmpfs rw" for i, point in enumerate(points)]
    path.write_text("\n".join(["22 1 0:21 / / rw - ext4 /dev/root rw", *lines]) + "\n")
    return path


def test_the_mount_guard_refuses_to_remove_through_a_mount(pt: ModuleType, base: Path, tmp_path: Path) -> None:
    root = pt.make_root(base)
    (root / "bound").mkdir()
    (root / "bound" / "source-data").write_text("must survive")
    (root / "other").write_text("x")
    fake = _mountinfo(tmp_path / "mountinfo", str(root / "bound"))
    with pytest.raises(pt.MountUnderRoot) as refused:
        pt.remove_root(root, fake)
    assert refused.value.mounts == [root / "bound"]
    assert (root / "bound" / "source-data").read_text() == "must survive"
    assert (root / "other").exists()


def test_the_mount_guard_reads_escaped_paths_and_ignores_lookalike_siblings(
    pt: ModuleType, base: Path, tmp_path: Path
) -> None:
    root = pt.make_root(base)
    spaced = root / "with space"
    escaped = str(spaced).replace(" ", "\\040")
    fake = _mountinfo(tmp_path / "mountinfo", escaped, str(root) + "x", str(base))
    assert pt.mounts_under(root, fake) == [spaced]
    assert pt.mounts_under(root, _mountinfo(tmp_path / "at-root", str(root))) == [root]


def _age(path: Path, seconds: float) -> None:
    then = time.time() - seconds
    os.utime(path, (then, then))


def _dead_pid() -> int:
    while True:
        child = subprocess.Popen([sys.executable, "-c", "pass"])
        child.wait()
        if not Path("/proc", str(child.pid)).exists():
            return child.pid


def _namespace() -> str:
    return os.readlink("/proc/self/ns/pid")


def _record(root_pid: int, **overrides: object) -> str:
    """An owner record in the writer's real shape, for the root named for `root_pid`.

    The fixtures used to write a root `101` with an unrelated dead pid
    and an empty namespace, which meant most cases never exercised
    the pid verdict at all -- an empty namespace read as another one,
    judged by the lock alone.
    """
    owner: dict[str, object] = {"pid": root_pid, "start": 1, "pid_namespace": _namespace()}
    owner.update(overrides)
    return json.dumps(owner)


def _write_record(path: Path, text: str) -> None:
    """An owner record as the writer leaves it, mode 0600 included.

    `write_text` under a group-writable umask made every fixture
    record 0664, which the parser quite correctly refuses as
    writable by other users -- the same catch as the record's
    fields, in its mode. The descriptor is chmodded too, so a
    record that already stands can't keep an earlier mode.
    """
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        os.fchmod(descriptor, 0o600)
        os.write(descriptor, text.encode())
    finally:
        os.close(descriptor)


def test_the_sweep_removes_only_stale_roots_of_dead_runs(pt: ModuleType, base: Path, tmp_path: Path) -> None:
    base.mkdir(mode=0o700)
    dead = _dead_pid()
    stale = base / f"{dead}"
    (stale / "left").mkdir(parents=True)
    live = base / f"{os.getpid()}b"
    live.mkdir()
    fresh = base / f"{dead}c"
    fresh.mkdir()
    mounted = base / f"{dead}d"
    (mounted / "m").mkdir(parents=True)
    unrelated = base / "not-a-root"
    unrelated.mkdir()
    for path in (stale, live, mounted, unrelated):
        _age(path, 2 * pt.STALE_SECONDS)
    fake = _mountinfo(tmp_path / "mountinfo", str(mounted / "m"))
    removed = pt.sweep_stale(base, mountinfo=fake)
    assert removed == [stale]
    assert live.exists() and fresh.exists() and mounted.exists() and unrelated.exists()


def test_validate_runs_its_graph_inside_one_root_used_for_pytest_too(
    base: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    validate = _load("_validate_private_tmp_under_test", SCRIPTS / "validate.py")
    _allow_any_checkout_shape(monkeypatch, validate)
    seen: dict[str, str] = {}

    def fake_run(*_args: object, **kwargs: object) -> int:
        seen["TMPDIR"] = os.environ["TMPDIR"]
        seen["marker"] = os.environ["AGENT_UTILS_RUN_TMP"]
        seen["pytest_root"] = str(kwargs["pytest_root"])
        seen["gettempdir"] = tempfile.gettempdir()
        return 3

    monkeypatch.setattr(validate, "run", fake_run)
    monkeypatch.setattr(validate, "selected_cross_nodes", lambda *_a, **_k: [])
    monkeypatch.setattr(validate, "selected_timing_gates", lambda *_a, **_k: [])
    monkeypatch.setattr(validate, "host_env", lambda _environ: {})
    monkeypatch.delenv("AGENT_UTILS_KEEP_TEST_TMP", raising=False)
    assert validate.main(["--all"]) == 3
    root = Path(seen["TMPDIR"])
    assert root.parent == base
    assert seen["marker"] == seen["pytest_root"] == seen["gettempdir"] == str(root)
    assert not root.exists()


def test_validate_reuses_a_root_its_gate_made(
    base: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    validate = _load("_validate_private_tmp_reuse_under_test", SCRIPTS / "validate.py")
    _allow_any_checkout_shape(monkeypatch, validate)
    outer = tmp_path / "gate-root"
    outer.mkdir()
    monkeypatch.setenv("AGENT_UTILS_RUN_TMP", str(outer))
    seen: list[str] = []

    def fake_run(*_args: object, **_kwargs: object) -> int:
        seen.append(os.environ["TMPDIR"])
        return 3

    monkeypatch.setattr(validate, "run", fake_run)
    monkeypatch.setattr(validate, "selected_cross_nodes", lambda *_a, **_k: [])
    monkeypatch.setattr(validate, "selected_timing_gates", lambda *_a, **_k: [])
    monkeypatch.setattr(validate, "host_env", lambda _environ: {})
    assert validate.main(["--all"]) == 3
    assert seen == [str(outer)] and outer.exists()


def test_gate_children_and_scratch_live_in_the_gate_root_which_goes_at_the_end(
    base: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    gate = _load("_gate_private_tmp_under_test", SCRIPTS / "gate.py")
    monkeypatch.delenv("AGENTCTL_REGISTRY", raising=False)
    monkeypatch.delenv("AGENT_UTILS_KEEP_TEST_TMP", raising=False)
    env = gate._child_environment()
    root = Path(env["TMPDIR"])
    assert root.parent == base
    assert env["TMP"] == env["TEMP"] == env["AGENT_UTILS_RUN_TMP"] == str(root)
    assert Path(env["AGENTCTL_REGISTRY"]).parent.parent == root
    assert gate._child_environment()["TMPDIR"] == str(root)  # one root per gate
    monkeypatch.setattr(gate, "_CHILD_REGISTRIES_FAILED", False)
    gate._cleanup_child_registries()
    assert not root.exists()


def test_gate_leaves_an_inherited_root_alone(
    base: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    gate = _load("_gate_private_tmp_reuse_under_test", SCRIPTS / "gate.py")
    outer = tmp_path / "outer-root"
    outer.mkdir()
    monkeypatch.setenv("AGENT_UTILS_RUN_TMP", str(outer))
    monkeypatch.delenv("AGENTCTL_REGISTRY", raising=False)
    env = gate._child_environment()
    assert env["TMPDIR"] == str(outer)
    monkeypatch.setattr(gate, "_CHILD_REGISTRIES_FAILED", False)
    gate._cleanup_child_registries()
    assert outer.exists()


def test_a_gate_whose_base_cannot_be_named_falls_back_instead_of_crashing(
    base: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    # base_dir() sat outside the handler that guards make_root, so the
    # OSError a user with no home earns still tracebacked the one caller
    # the overlap work was mostly about. A gate shouldn't fall over its
    # scratch location.
    gate = _load("_gate_private_tmp_unnameable_under_test", SCRIPTS / "gate.py")
    monkeypatch.setenv("AGENT_UTILS_TMP_BASE", "~no-such-user-3403/x")
    monkeypatch.setenv("AGENT_UTILS_HOST_TMP_BASE", "~no-such-user-3403/y")
    assert gate._gate_tmp_root() is None
    gate._sweep_host_temp_roots()  # best effort there too, never a crash
    err = capsys.readouterr().err
    assert "no private temp root" in err and "inherited TMPDIR" in err
    assert "host-temp sweep skipped" in err
    assert "Traceback" not in err and not base.exists()


def test_the_wrapper_runs_a_command_in_a_root_keeps_its_status_and_removes_the_root(
    base: Path, tmp_path: Path
) -> None:
    report = tmp_path / "report"
    done = subprocess.run(
        [str(WRAPPER), sys.executable, "-c",
         f"import os, sys; open({str(report)!r}, 'w').write(os.environ['TMPDIR']); sys.exit(7)"],
        capture_output=True, text=True, check=False,
    )
    assert done.returncode == 7, done.stderr
    root = Path(report.read_text())
    assert root.parent == base and not root.exists()


def test_the_wrapper_forwards_sigterm_and_still_removes_the_root(base: Path, tmp_path: Path) -> None:
    report = tmp_path / "report"
    child_code = (
        "import os, time; "
        f"p = {str(report)!r}; open(p + '.tmp', 'w').write(os.environ['TMPDIR']); os.rename(p + '.tmp', p); "
        "time.sleep(3600)"
    )
    wrapper = subprocess.Popen([str(WRAPPER), sys.executable, "-c", child_code])
    try:
        _wait_for(report)
        wrapper.send_signal(signal.SIGTERM)
        code = wrapper.wait(timeout=HANG_BACKSTOP_S)
    finally:
        if wrapper.poll() is None:
            wrapper.kill()
            wrapper.wait()
    assert code == 128 + signal.SIGTERM
    root = Path(report.read_text())
    assert root.parent == base and not root.exists()


def test_the_wrapper_without_a_command_prints_usage() -> None:
    done = subprocess.run([str(WRAPPER)], capture_output=True, text=True, check=False)
    assert done.returncode == 2 and "with-private-tmp COMMAND" in done.stdout


# ---- the scoped host-temp exception (wrkslots steps only, until #2415; liaison 1081) ----------


def _host_base(tmp_path: Path) -> Path:
    return tmp_path / "host" / "aut-test"


def _owner_locked(record: Path) -> bool:
    descriptor = os.open(record, os.O_RDONLY)
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        return True
    finally:
        os.close(descriptor)
    return False


def test_a_host_temp_run_gets_a_fresh_locked_root_even_inside_an_outer_run(
    pt: ModuleType, base: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    outer = tmp_path / "outer"
    outer.mkdir()
    monkeypatch.setenv("AGENT_UTILS_RUN_TMP", str(outer))
    host = _host_base(tmp_path)
    with pt.activate(host_temp=True) as run:
        root = run.root
        assert root is not None and root.parent == host and run.owned
        assert stat.S_IMODE(host.stat().st_mode) == 0o700 and stat.S_IMODE(root.stat().st_mode) == 0o700
        assert os.environ["TMPDIR"] == os.environ["AGENT_UTILS_RUN_TMP"] == str(root)
        record = host / f"{root.name}.owner"
        owner = json.loads(record.read_text())
        assert owner["pid"] == os.getpid() and owner["start"] == pt.process_start(os.getpid())
        assert _owner_locked(record), "a live run holds its owner record locked"
        assert pt.sweep_host_temp(host) == [] and root.exists(), "a live root is never swept"
        run.failed = False
    assert not root.exists() and not record.exists()
    assert os.environ["AGENT_UTILS_RUN_TMP"] == str(outer)


def test_the_host_temp_sweep_removes_only_finished_runs_and_logs_bytes(
    pt: ModuleType, base: Path, tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)

    def root_with_record(name: str, owner: str) -> Path:
        root = host / name
        (root / "deep").mkdir(parents=True)
        (root / "deep" / "data").write_bytes(b"x" * 65536)
        _write_record(host / f"{name}.owner", owner)
        return root

    gone, live = _dead_pid(), os.getpid()
    start = pt.process_start(live)
    assert isinstance(start, int)
    dead = root_with_record(str(gone), _record(gone))
    reused = root_with_record(
        str(live), _record(live, start=start + 1)
    )  # the pid lives, but its start time says it is another process
    alive = root_with_record(
        f"{live}a", _record(live, start=start)
    )  # unlocked, but the recorded process is this one: kept
    unreadable = root_with_record(f"{gone}a", json.dumps({"pid": "x"}))
    no_record = host / f"{gone}b"
    no_record.mkdir()
    held = root_with_record(f"{gone}c", _record(gone, pid_namespace="pid:[999999]"))
    lock = os.open(host / f"{gone}c.owner", os.O_RDONLY)
    fcntl.flock(lock, fcntl.LOCK_EX)
    try:
        swept = pt.sweep_host_temp(host)
    finally:
        os.close(lock)
    assert sorted(path.name for path, _ in swept) == sorted([str(gone), str(live)])
    assert all(size >= 65536 for _, size in swept)
    assert not dead.exists() and not reused.exists()
    assert not (host / f"{gone}.owner").exists() and not (host / f"{live}.owner").exists()
    assert alive.exists() and unreadable.exists() and no_record.exists() and held.exists()
    err = capfd.readouterr().err
    assert "swept 2 root(s)" in err and "bytes" in err
    assert f"{gone}b has no owner record; kept" in err and "unreadable owner record" in err
    # Once its holder lets go, a record from another PID namespace is judged by its lock.
    assert [path.name for path, _ in pt.sweep_host_temp(host)] == [f"{gone}c"]


def test_a_host_temp_base_that_is_not_a_private_directory_is_refused(
    pt: ModuleType, base: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    trap = tmp_path / "host" / "trap"
    trap.symlink_to(elsewhere)
    monkeypatch.setenv("AGENT_UTILS_HOST_TMP_BASE", str(trap))
    with pytest.raises(pt.HostTempUnavailable, match="not a real directory"):
        with pt.activate(host_temp=True):
            pass
    assert list(elsewhere.iterdir()) == []
    done = subprocess.run(
        [str(WRAPPER), "--host-temp", sys.executable, "-c", "raise SystemExit(0)"],
        capture_output=True, text=True, check=False, env={**os.environ},
    )
    assert done.returncode == pt.OVER_LIMIT_EXIT and "REFUSED: no host-temp root" in done.stderr


def test_the_wrapper_runs_a_host_temp_command_and_removes_its_root(base: Path, tmp_path: Path) -> None:
    report = tmp_path / "report"
    done = subprocess.run(
        [str(WRAPPER), "--host-temp", sys.executable, "-c",
         f"import os; open({str(report)!r}, 'w').write(os.environ['TMPDIR'])"],
        capture_output=True, text=True, check=False,
    )
    assert done.returncode == 0, done.stderr
    root = Path(report.read_text())
    assert root.parent == _host_base(tmp_path) and not root.exists()
    assert list(_host_base(tmp_path).iterdir()) == []


def _wrapper_module() -> ModuleType:
    loader = importlib.machinery.SourceFileLoader("_with_private_tmp_under_test", str(WRAPPER))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    assert spec is not None
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


def test_a_host_temp_root_past_its_bound_stops_the_command_with_a_named_refusal(
    base: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    wrapper = _wrapper_module()
    monkeypatch.setattr(wrapper.private_tmp, "HOST_TEMP_LIMIT_BYTES", 1_000_000)
    monkeypatch.setattr(wrapper.private_tmp, "HOST_TEMP_POLL_SECONDS", 0.05)
    report = tmp_path / "report"
    # The child reports its root BEFORE it passes the bound (#2493): the wrapper may stop it on
    # the first poll that sees the big file, so a report written after it might never exist.
    child_code = (
        "import os, time; root = os.environ['TMPDIR']; "
        f"report = open({str(report)!r}, 'w'); report.write(root); report.close(); "
        "open(os.path.join(root, 'big'), 'wb').write(os.urandom(4_000_000)); "
        f"time.sleep({HANG_BACKSTOP_S})"
    )
    code = wrapper.main(["--host-temp", sys.executable, "-c", child_code])
    assert code == wrapper.private_tmp.OVER_LIMIT_EXIT == 73
    err = capsys.readouterr().err
    assert "with-private-tmp: REFUSED: host-temp root" in err and "past its bound of 1000000" in err
    root = Path(report.read_text())
    assert not root.exists() and list(_host_base(tmp_path).iterdir()) == []


def test_the_sweep_command_reports_both_bases(base: Path, tmp_path: Path) -> None:
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    gone = _dead_pid()
    (host / str(gone)).mkdir()
    (host / str(gone) / "f").write_bytes(b"y" * 8192)
    _write_record(host / f"{gone}.owner", _record(gone))
    done = subprocess.run(
        [sys.executable, str(SCRIPTS / "private_tmp.py"), "sweep"],
        capture_output=True, text=True, check=False,
    )
    assert done.returncode == 0, done.stderr
    assert f"swept {host / str(gone)}" in done.stdout
    assert "private tmp sweep: 1 host-temp root(s)" in done.stdout
    assert not (host / str(gone)).exists()


def test_gate_start_sweeps_finished_host_temp_roots(
    base: Path, tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    import inspect

    gate = _load("_gate_host_temp_sweep_under_test", SCRIPTS / "gate.py")
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    gone = _dead_pid()
    (host / str(gone)).mkdir()
    (host / str(gone) / "f").write_bytes(b"z" * 8192)
    _write_record(host / f"{gone}.owner", _record(gone))
    gate._sweep_host_temp_roots()
    assert not (host / str(gone)).exists() and not (host / f"{gone}.owner").exists()
    assert "swept 1 root(s)" in capfd.readouterr().err
    assert "_sweep_host_temp_roots()" in inspect.getsource(gate.run_admitted), "every admitted gate sweeps first"


def _program_dir(tmp_path: Path, name: str, target: str | None) -> Path:
    """A PATH directory whose `python3` is a link to `target`, or a small script when None."""
    directory = tmp_path / name
    directory.mkdir()
    program = directory / "python3"
    if target is None:
        program.write_text("#!/bin/sh\nexec /bin/true\n")
        program.chmod(0o755)
    else:
        program.symlink_to(target)
    return directory


def test_direct_python_is_a_no_op_where_python3_is_the_interpreter(
    pt: ModuleType, tmp_path: Path
) -> None:
    """#2494: where `python3` on PATH already is this interpreter, nothing changes."""
    root = tmp_path / "root"
    root.mkdir(mode=0o700)
    same = _program_dir(tmp_path, "same", os.path.realpath(sys.executable))
    environ = {"PATH": f"{same}:/usr/bin", "AGENT_UTILS_RUN_TMP": str(root), "KEEP": "as-is"}
    assert pt.direct_python_environment(environ) == environ
    assert not (root / pt.DIRECT_PYTHON_DIR).exists()


def test_direct_python_needs_an_active_private_root(pt: ModuleType, tmp_path: Path) -> None:
    other = _program_dir(tmp_path, "other", None)
    environ = {"PATH": f"{other}:/usr/bin"}
    assert pt.direct_python_environment(environ) == environ


def test_direct_python_puts_this_interpreter_first_and_keeps_everything_else(
    pt: ModuleType, tmp_path: Path
) -> None:
    """#2494: where `python3` is another program, this run's link to the interpreter comes first.

    Every other variable is kept as it is, the link lives in the run's private root, and a
    second call (an inner run under an outer one) finds the link and adds nothing.
    """
    root = tmp_path / "root"
    root.mkdir(mode=0o700)
    other = _program_dir(tmp_path, "other", None)
    environ = {"PATH": f"{other}:/usr/bin", "AGENT_UTILS_RUN_TMP": str(root), "KEEP": "as-is"}
    env = pt.direct_python_environment(environ)
    link = root / pt.DIRECT_PYTHON_DIR / "python3"
    assert env["PATH"] == f"{link.parent}:{other}:/usr/bin"
    assert {key: value for key, value in env.items() if key != "PATH"} == {
        key: value for key, value in environ.items() if key != "PATH"
    }
    assert os.readlink(link) == os.path.realpath(sys.executable)
    assert pt.direct_python_environment(env) == env


def _without_direct_python(pt: ModuleType, environ: Mapping[str, str]) -> dict[str, str]:
    """`environ` as the host gives it: no private root, and no run's direct-python link on PATH."""
    path = [
        entry for entry in environ.get("PATH", os.defpath).split(os.pathsep)
        if Path(entry).name != pt.DIRECT_PYTHON_DIR
    ]
    env = {key: value for key, value in environ.items() if key != "AGENT_UTILS_RUN_TMP"}
    env["PATH"] = os.pathsep.join(path)
    return env


def _launcher_ancestors() -> list[int]:
    """This process's ancestors, up to the gate process, that run their child's own command line
    with a different executable: a launcher holding the interpreter as its child (#2494)."""

    def cmdline(pid: int) -> list[bytes]:
        return Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")

    def parent_of(pid: int) -> int:
        status = Path(f"/proc/{pid}/stat").read_text()
        return int(status[status.rfind(")") + 2:].split()[1])

    found: list[int] = []
    pid = os.getpid()
    while True:
        try:
            parent = parent_of(pid)
            if parent <= 1:
                break
            parent_args = cmdline(parent)
            if any(part.endswith(b"gate.py") for part in parent_args):
                break  # the operator's own launch of the gate stays outside this run (#2494)
            child_args = cmdline(pid)
            if parent_args[1:] == child_args[1:] and child_args[1:] and (
                os.readlink(f"/proc/{parent}/exe") != os.readlink(f"/proc/{pid}/exe")
            ):
                found.append(parent)
        except OSError:
            break
        pid = parent
    return found


def _pid_and_parent(argv: list[str], env: dict[str, str]) -> tuple[int, int, int]:
    """(the pid we started, the pid of the process that ran the code, that process's parent)."""
    probe = subprocess.Popen(
        [*argv, "-c", "import os; print(os.getpid(), os.getppid())"],
        env=env, stdout=subprocess.PIPE, text=True,
    )
    out, _ = probe.communicate(timeout=HANG_BACKSTOP_S)
    pid, parent = (int(value) for value in out.split())
    return probe.pid, pid, parent


def test_a_child_python3_has_no_launcher_parent_under_the_direct_environment(
    pt: ModuleType, tmp_path: Path
) -> None:
    """#2494: under the direct environment, `python3` IS the process the caller started.

    Where this host's `python3` runs the interpreter as a child of another process (a launcher),
    the plain probe shows that process in between; under `direct_python_environment` the code
    runs in the very process the caller started, so no such parent can hold a step. Where
    `python3` is the interpreter itself there is nothing to remove, and the case says so.
    """
    environ = _without_direct_python(pt, os.environ)
    started, ran, _parent = _pid_and_parent(["python3"], environ)
    if ran == started:
        pytest.skip(
            "python3 on this host is the interpreter itself: there is no launcher parent to remove"
        )
    root = tmp_path / "root"
    root.mkdir(mode=0o700)
    env = pt.direct_python_environment({**environ, "AGENT_UTILS_RUN_TMP": str(root)})
    started, ran, parent = _pid_and_parent(["python3"], env)
    assert ran == started, "python3 still ran the code in a child of the process we started"
    assert parent == os.getpid()


def test_a_gate_step_has_no_launcher_parent(pt: ModuleType) -> None:
    """#2494: inside a gate, no process between the gate and this test is a launcher parent.

    Checked only in a gate (GATE_ADMISSION_RUN_ID set), and only where this host's `python3` is a
    launcher at all; the gate process itself is where the walk stops, since the operator's own
    launch of the gate is outside the run.
    """
    if not os.environ.get("GATE_ADMISSION_RUN_ID"):
        pytest.skip("only a gate step's process tree is checked; outside a gate the caller chose how python3 starts")
    started, ran, _parent = _pid_and_parent(["python3"], _without_direct_python(pt, os.environ))
    if ran == started:
        pytest.skip(
            "python3 on this host is the interpreter itself: there is no launcher parent to remove"
        )
    assert _launcher_ancestors() == []


# ---- the sweep command's dry run, JSON and proofs (#3403 private-tmp-cli) ---------------------


def _sweep_cli(*args: str, env: Mapping[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    environ = dict(os.environ)
    environ.update(env or {})
    return subprocess.run(
        [sys.executable, str(SCRIPTS / "private_tmp.py"), *args],
        capture_output=True, text=True, check=False, env=environ,
        timeout=HANG_BACKSTOP_S,
    )


def _document(text: str) -> dict[str, object]:
    def refuse(value: str) -> object:
        raise AssertionError(f"not strict JSON: {value}")

    text.encode("utf-8")  # a lone surrogate can't
    return cast("dict[str, object]", json.loads(text, parse_constant=refuse))


def _base_report(document: Mapping[str, object], kind: str) -> dict[str, object]:
    bases = cast("list[dict[str, object]]", document["bases"])
    return next(report for report in bases if report["kind"] == kind)


def _roots(document: Mapping[str, object], kind: str) -> list[dict[str, object]]:
    return cast("list[dict[str, object]]", _base_report(document, kind)["roots"])


def _dead_host_root(host: Path, pid: int, suffix: str = "") -> Path:
    root = host / f"{pid}{suffix}"
    root.mkdir()
    (root / "data").write_bytes(b"x" * 8192)
    _write_record(host / f"{pid}{suffix}.owner", _record(pid))
    return root


def _stale_root(base: Path, name: str) -> Path:
    root = base / name
    root.mkdir()
    (root / "data").write_bytes(b"x" * 8192)
    _age(root, 2 * 24 * 3600)
    return root


def test_a_dry_run_shows_both_bases_and_removes_nothing(base: Path, tmp_path: Path) -> None:
    absent = _sweep_cli("sweep", "--dry-run", "--json")
    assert absent.returncode == 0 and not base.exists() and not _host_base(tmp_path).exists()
    assert all(_base_report(_document(absent.stdout), kind)["absent"] is True
               for kind in ("host-temp", "private"))
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    base.mkdir(mode=0o700)
    dead = _dead_pid()
    host_root = _dead_host_root(host, dead)
    live = _dead_host_root(host, dead, "a")
    lock = os.open(host / f"{dead}a.owner", os.O_RDONLY)
    fcntl.flock(lock, fcntl.LOCK_EX)
    stale = _stale_root(base, str(dead))
    fresh = base / f"{dead}c"
    fresh.mkdir()
    try:
        done = _sweep_cli("sweep", "--dry-run", "--json")
        text = _sweep_cli("sweep", "--dry-run")
    finally:
        os.close(lock)
    assert done.returncode == 0, done.stderr
    document = _document(done.stdout)
    assert document["schema"] == "private-tmp-sweep/v1"
    assert document["dry_run"] is True and document["ok"] is True
    assert [(root["path"], root["outcome"]) for root in _roots(document, "host-temp")] == [
        (str(host_root), "would_sweep"), (str(live), "kept")]
    assert [(root["path"], root["outcome"]) for root in _roots(document, "private")] == [
        (str(stale), "would_sweep"), (str(fresh), "kept")]
    assert all(cast(int, root["bytes"]) > 0 for kind in ("host-temp", "private")
               for root in _roots(document, kind) if root["outcome"] == "would_sweep")
    assert text.returncode == 0 and f"would sweep {host_root}" in text.stdout
    assert "dry run" in text.stdout
    assert all(path.exists() for path in (host_root, live, stale, fresh, host / f"{dead}.owner"))


def test_json_apply_removes_only_the_proved_roots(base: Path, tmp_path: Path) -> None:
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    base.mkdir(mode=0o700)
    dead = _dead_pid()
    host_root = _dead_host_root(host, dead)
    stale = _stale_root(base, str(dead))
    # An abbreviation the parser finished with keeps its document.
    done = _sweep_cli("sweep", "--apply", "--jso")
    assert done.returncode == 0, done.stderr
    document = _document(done.stdout)
    assert document["dry_run"] is False and document["ok"] is True
    assert [root["outcome"] for kind in ("host-temp", "private")
            for root in _roots(document, kind)] == ["swept", "swept"]
    assert not host_root.exists() and not stale.exists() and not (host / f"{dead}.owner").exists()
    assert "swept 1 root(s)" in done.stderr, "the log stays on stderr, stdout is the document"


def test_help_and_usage_errors_name_the_contract(base: Path) -> None:
    top = _sweep_cli("--help")
    assert top.returncode == 0 and "sweep" in top.stdout
    help_done = _sweep_cli("sweep", "--help")
    assert help_done.returncode == 0
    for words in ("--dry-run", "--apply", "--json", "24 hours", "AGENT_UTILS_TMP_BASE",
                  "AGENT_UTILS_HOST_TMP_BASE", "exit 0", "exit 1", "exit 2", "daily tick"):
        assert words in help_done.stdout, words
    conflict = _sweep_cli("sweep", "--dry-run", "--apply", "--json")
    assert conflict.returncode == 2
    assert _document(conflict.stdout)["schema"] == "private-tmp-error/v1"
    assert _sweep_cli("sweep", "--nope", "--json").returncode == 2
    after = _sweep_cli("sweep", "--", "--json")
    assert after.returncode == 2 and after.stdout == "", "a word after -- isn't a flag"
    assert _sweep_cli().returncode == 2 and _sweep_cli("sweep", "--json=1").returncode == 2
    assert not base.exists(), "a bad line creates no base"



def test_a_base_that_cannot_be_trusted_or_read_is_a_failure(base: Path, tmp_path: Path) -> None:
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    dead = _dead_pid()
    host_root = _dead_host_root(host, dead)
    victim = tmp_path / "victim"
    victim.mkdir()
    kept = _stale_root(victim, str(dead))
    base.symlink_to(victim)
    done = _sweep_cli("sweep", "--json")
    assert done.returncode == 1
    document = _document(done.stdout)
    assert document["ok"] is False and _base_report(document, "private")["problem"]
    assert kept.exists(), "a symlinked private base doesn't name a place to delete from"
    assert not host_root.exists(), "the independent base still sweeps"
    base.unlink()
    base.mkdir(mode=0o700)
    (base / "x").write_text("x")
    base.chmod(0)
    try:
        if os.geteuid() != 0:
            unreadable = _sweep_cli("sweep", "--dry-run", "--json")
            assert unreadable.returncode == 1, "an unreadable base isn't a clean host"
            assert _base_report(_document(unreadable.stdout), "private")["problem"]
    finally:
        base.chmod(0o700)
    host.rmdir()
    host.write_text("not a directory")
    assert _sweep_cli("sweep", "--json").returncode == 1


def test_a_base_the_sweep_would_not_trust_makes_no_root(
    pt: ModuleType, base: Path, tmp_path: Path
) -> None:
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    base.symlink_to(elsewhere)
    with pytest.raises(OSError, match="not this user's directory"):
        pt.make_root(base)
    assert list(elsewhere.iterdir()) == []


def test_overlapping_bases_refuse_before_anything_is_touched(
    base: Path, tmp_path: Path
) -> None:
    # One base judged both ways is how a locked host-temp root, old and
    # named for a pid this namespace can't see, died by the 24-hour rule.
    base.mkdir(mode=0o700)
    root = _stale_root(base, "999999")
    _write_record(base / "999999.owner",
        _record(999999, pid_namespace="pid:[999999]"))
    lock = os.open(base / "999999.owner", os.O_RDONLY)
    fcntl.flock(lock, fcntl.LOCK_EX)
    try:
        for host_base in (base, base / "nested", base.parent):
            done = _sweep_cli(
                "sweep", "--json",
                env={"AGENT_UTILS_HOST_TMP_BASE": str(host_base)})
            assert done.returncode == 2, host_base
            assert _document(done.stdout)["schema"] == "private-tmp-error/v1"
            assert root.exists() and (base / "999999.owner").exists()
    finally:
        os.close(lock)


def test_an_unproved_owner_record_keeps_its_root(
    pt: ModuleType, base: Path, tmp_path: Path
) -> None:
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    live, gone = os.getpid(), _dead_pid()
    start = pt.process_start(live)
    assert isinstance(start, int)

    def without(key: str, pid: int) -> str:
        owner = json.loads(_record(pid, start=start))
        del owner[key]
        return json.dumps(owner)

    # The live roots are the point: each of these records used to prove
    # this very process's root over, at exit 0, while the correct
    # record beside them keeps it as a control.
    records: dict[str, str] = {
        str(live): _record(gone),  # names a dead pid, not its own root's
        f"{live}a": _record(live, pid=10**40),
        f"{live}b": without("pid_namespace", live),
        f"{live}c": _record(live, start=start, pid_namespace=""),
        f"{live}d": _record(live, start=-1),
        f"{live}e": _record(live, start=0),
        f"{live}f": _record(live, start=None),
        f"{live}g": _record(live, start=start, pid_namespace="elsewhere"),
        f"{live}h": without("start", live),
        f"{gone}": _record(gone, pid=True),
        f"{gone}a": _record(gone, pid=str(gone), start="1", pid_namespace=[]),
        f"{gone}b": _record(gone, pid=-1),
        f"{gone}c": '{"pid": %d, "pid": %d, "start": 1, "pid_namespace": "%s"}'
                    % (gone, gone, _namespace()),
        f"{gone}d": _record(gone, start=True),
    }
    for name, text in records.items():
        (host / name).mkdir()
        _write_record(host / f"{name}.owner", text)
    (host / f"{gone}e").mkdir()
    elsewhere = tmp_path / "record"
    _write_record(elsewhere, _record(gone))
    (host / f"{gone}e.owner").symlink_to(elsewhere)
    control = host / f"{live}z"  # the correct record: kept, and no problem
    control.mkdir()
    _write_record(host / f"{live}z.owner", _record(live, start=start))
    done = _sweep_cli("sweep", "--json")
    assert done.returncode == 1, done.stderr
    roots = {Path(cast(str, root["path"])).name: root
             for root in _roots(_document(done.stdout), "host-temp")}
    assert set(roots) == {*records, f"{gone}e", f"{live}z"}
    assert all(root["outcome"] == "kept" for root in roots.values())
    assert all(root["problem"] is True for name, root in roots.items() if name != f"{live}z")
    assert roots[f"{live}z"]["problem"] is False
    assert all((host / name).exists() for name in roots)


def test_a_namespace_this_process_cannot_prove_keeps_every_root(
    pt: ModuleType, base: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Empty on our side isn't another namespace either: /proc not
    # answering for this process can't turn every record into a
    # foreign one judged by its lock alone.
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    root = _dead_host_root(host, _dead_pid())
    monkeypatch.setattr(pt, "_pid_namespace", lambda: "")
    assert pt.sweep_host_temp(host) == [] and root.exists()


def test_root_shapes_that_are_not_roots_stay_and_an_orphan_record_goes(
    base: Path, tmp_path: Path
) -> None:
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    base.mkdir(mode=0o700)
    dead = _dead_pid()
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "data").write_text("must survive")
    (host / str(dead)).symlink_to(outside)
    (host / f"{dead}a").write_text("a file")
    for name in (str(dead), f"{dead}a", f"{dead}b"):
        _write_record(host / f"{name}.owner", _record(dead))
    (host / f"{dead}c").mkdir()  # no owner record
    # A root named with another script's digits names no root a run
    # made, however old it is: the writer spells a pid in ASCII.
    arabic = "\u0660\u0661\u0662\u0663\u0664\u0665\u0666\u0667\u0668\u0669"
    lookalike = _stale_root(
        base, str(dead)[0] + "".join(arabic[int(digit)] for digit in str(dead)[1:]))
    done = _sweep_cli("sweep", "--json")
    assert done.returncode == 1, done.stderr
    document = _document(done.stdout)
    roots = {Path(cast(str, root["path"])).name: root
             for root in _roots(document, "host-temp")}
    assert roots[f"{dead}b"]["record_only"] is True and roots[f"{dead}b"]["outcome"] == "swept"
    assert not (host / f"{dead}b.owner").exists()
    assert (outside / "data").read_text() == "must survive"
    assert (host / str(dead)).is_symlink() and (host / f"{dead}a").is_file()
    assert (host / f"{dead}c").is_dir()
    assert _roots(document, "private") == [] and lookalike.exists()


def test_a_fifo_where_a_record_should_be_refuses_instead_of_hanging(
    pt: ModuleType, base: Path, tmp_path: Path
) -> None:
    # Opening a FIFO for reading blocks until a writer appears, so
    # the record-shape check never ran: one stray FIFO wedged the
    # sweep, the gate and host-temp activation rather than refusing
    # them. The command line carries the hang backstop that would
    # have timed this out.
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    dead = _dead_pid()
    root = host / str(dead)
    root.mkdir()
    os.mkfifo(host / f"{dead}.owner")
    directory = host / f"{dead}a"
    directory.mkdir()
    (host / f"{dead}a.owner").mkdir()
    done = _sweep_cli("sweep", "--json")
    assert done.returncode == 1, done.stderr
    roots = _roots(_document(done.stdout), "host-temp")
    assert [entry["outcome"] for entry in roots] == ["kept", "kept"]
    assert all(entry["problem"] is True for entry in roots)
    assert root.exists() and directory.exists()
    # The library paths a gate and an activation take, too.
    assert pt.sweep_host_temp(host) == []
    with pt.activate(host_temp=True) as run:
        assert run.root is not None and run.root.parent == host
        run.failed = False
    assert root.exists()

def test_an_unreadable_mount_table_keeps_every_root(
    pt: ModuleType, base: Path, tmp_path: Path
) -> None:
    # The guard's whole point is not deleting through a mount, so a
    # table it can't read proves nothing and nothing goes.
    base.mkdir(mode=0o700)
    stale = _stale_root(base, str(_dead_pid()))
    # Five fields used to be the entire test, so an empty table, a
    # blank one, five words of garbage and a relative mount point
    # all answered "no mounts" and swept the root under them.
    shapes = [
        b"", b"\n\n", b"garbage\n", b"a b c d e\n",
        b"1 2 0:1 / relative rw - x y rw\n",
        b"22 1 0:21 / / rw ext4 /dev/root rw extra\n",  # no separator
        b"22 1 0:21 / / rw - ext4\n",  # nothing after the separator
        b"x 1 0:21 / / rw - ext4 /dev/root rw\n",
        b"22 1 root / / rw - ext4 /dev/root rw\n",
        b"22 1 0:21 relative / rw - ext4 /dev/root rw\n",
        b"22 1 0:21 / / rw - ext4 /dev/root rw\n\n",
        b"22  1 0:21 / / rw - ext4 /dev/root rw\n",
    ]
    tables = [tmp_path / "missing"]
    for number, shape in enumerate(shapes):
        malformed = tmp_path / f"malformed{number}"
        malformed.write_bytes(shape)
        tables.append(malformed)
    for table in tables:
        assert pt.sweep_stale(base, mountinfo=table) == [] and stale.exists()
        with pytest.raises(OSError):
            pt.remove_root(stale, table)
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    host_root = _dead_host_root(host, _dead_pid())
    assert pt.sweep_host_temp(host, mountinfo=tmp_path / "missing") == []
    assert host_root.exists() and (host / f"{host_root.name}.owner").exists()
    # A mount point whose name isn't UTF-8 comes back as itself.
    raw = tmp_path / "raw-mountinfo"
    point = os.fsencode(stale) + b"/bound-\\377"
    raw.write_bytes(b"22 1 0:21 / / rw - ext4 /dev/root rw\n100 1 0:50 / "
                    + point + b" rw,relatime - tmpfs tmpfs rw\n")
    assert pt.mounts_under(stale, raw) == [
        Path(os.fsdecode(os.fsencode(stale) + b"/bound-\xff"))]
    # And a table in the kernel's shape, optional fields included,
    # still answers: this shape check mustn't refuse a real host.
    real = tmp_path / "real-mountinfo"
    real.write_text(
        "22 1 0:21 / / rw,relatime shared:1 - ext4 /dev/root rw\n"
        f"100 22 0:50 / {stale}/bound rw,relatime shared:2 master:1 - tmpfs tmpfs rw\n")
    assert pt.mounts_under(stale, real) == [stale / "bound"]
    # A carriage return in a mount point is the kernel's to leave
    # raw, so the table splits on the newline alone.
    real.write_bytes(b"22 1 0:21 / / rw - ext4 /dev/root rw\n100 22 0:50 / "
                     + os.fsencode(stale) + b"/bound-\rx rw - tmpfs tmpfs rw\n")
    assert pt.mounts_under(stale, real) == [Path(f"{stale}/bound-\rx")]
    # The table this process really runs under judges, too.
    assert isinstance(pt.mounts_under(tmp_path / "nowhere-at-all"), list)


def test_a_root_swapped_while_it_is_measured_is_kept(
    pt: ModuleType, base: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    base.mkdir(mode=0o700)
    stale = _stale_root(base, str(_dead_pid()))
    real = pt.tree_bytes

    def swap(root: Path) -> int:
        root.rename(base / "moved-away")
        root.mkdir()
        (root / "new-run").write_text("not the root that was judged")
        return int(real(base / "moved-away"))

    monkeypatch.setattr(pt, "tree_bytes", swap)
    assert pt.sweep_stale(base, mountinfo=_mountinfo(tmp_path / "mountinfo")) == []
    assert (stale / "new-run").exists() and (base / "moved-away").exists()


def test_output_that_cannot_be_written_is_exit_two_not_a_traceback(
    base: Path, tmp_path: Path
) -> None:
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    _dead_host_root(host, _dead_pid())
    for args in (["sweep", "--help"], ["sweep", "--dry-run", "--json"], ["sweep"]):
        read_end, write_end = os.pipe()
        os.close(read_end)
        try:
            done = subprocess.run(
                [sys.executable, str(SCRIPTS / "private_tmp.py"), *args],
                stdout=write_end, stderr=subprocess.PIPE, text=True, check=False)
        finally:
            os.close(write_end)
        assert done.returncode == 2, args
        assert "Traceback" not in done.stderr and "cannot write" in done.stderr


def test_a_base_whose_name_is_not_utf8_stays_strict_json(
    base: Path, tmp_path: Path
) -> None:
    raw = os.fsencode(tmp_path) + b"/base-\xff"
    os.mkdir(raw, 0o700)
    done = _sweep_cli(
        "sweep", "--dry-run", "--json",
        env={"AGENT_UTILS_TMP_BASE": os.fsdecode(raw)})
    assert done.returncode == 0, done.stderr
    report = _base_report(_document(done.stdout), "private")
    assert "\\udcff" in cast(str, report["base"])


def test_a_record_that_cannot_be_removed_is_reported(
    pt: ModuleType, base: Path, tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    root = _dead_host_root(host, _dead_pid())
    real_unlink = os.unlink

    def refuse(path: str, *args: object, **kwargs: object) -> None:
        if str(path).endswith(".owner"):
            raise PermissionError("the record stays")
        real_unlink(path, *args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(os, "unlink", refuse)
    assert pt.main(["sweep", "--json"]) == 1
    document = _document(capfd.readouterr().out)
    roots = _roots(document, "host-temp")
    assert roots[0]["outcome"] == "swept" and roots[0]["problem"] is True
    assert not root.exists() and (host / f"{root.name}.owner").exists()


def test_an_interrupt_exits_130_with_a_document(
    pt: ModuleType, base: Path, monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    def interrupt(*args: object, **kwargs: object) -> object:
        raise KeyboardInterrupt

    real_sweep = pt._sweep_host_temp
    monkeypatch.setattr(pt, "_sweep_host_temp", interrupt)
    assert pt.main(["sweep", "--json"]) == 130
    document = _document(capfd.readouterr().out)
    assert document["schema"] == "private-tmp-error/v1" and document["exit_code"] == 130
    # The logging phase is the same output phase: an interrupt there
    # used to escape main with no document, after the deleting.
    monkeypatch.setattr(pt, "_sweep_host_temp", real_sweep)
    real_log = pt._log_host_temp
    monkeypatch.setattr(pt, "_log_host_temp", interrupt)
    assert pt.main(["sweep", "--json"]) == 130
    document = _document(capfd.readouterr().out)
    assert document["schema"] == "private-tmp-error/v1" and document["exit_code"] == 130
    # And the write itself: stdout may already hold part of the
    # report, so no second document follows it.
    monkeypatch.setattr(pt, "_log_host_temp", real_log)
    monkeypatch.setattr(pt, "_stdout", interrupt)
    assert pt.main(["sweep", "--json"]) == 130
    assert capfd.readouterr().out == ""


def test_the_library_sweeps_refuse_overlapping_bases_too(
    pt: ModuleType, base: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Gate and validate don't sweep through the command line, so a
    # refusal that lived there alone left the production callers out:
    # a gate-style sweep_stale of the shared base removed a locked
    # host-temp root by the 24-hour rule.
    base.mkdir(mode=0o700)
    dead = _dead_pid()
    root = _stale_root(base, str(dead))
    _write_record(base / f"{dead}.owner", _record(dead, pid_namespace="pid:[999999]"))
    lock = os.open(base / f"{dead}.owner", os.O_RDONLY)
    fcntl.flock(lock, fcntl.LOCK_EX)
    try:
        for host_base in (base, base / "nested", base.parent):
            monkeypatch.setenv("AGENT_UTILS_HOST_TMP_BASE", str(host_base))
            assert pt.sweep_stale(base) == [], host_base
            assert pt.sweep_host_temp() == [], host_base
            assert root.exists() and (base / f"{dead}.owner").exists()
        # Creation refuses the same configuration, so runs don't keep
        # making roots in a place nothing will ever clean. A private
        # activation falls back loudly; a host-temp one refuses,
        # because those steps can't run elsewhere.
        monkeypatch.setenv("AGENT_UTILS_HOST_TMP_BASE", str(base))
        with pytest.raises(OSError, match="overlap"):
            pt.make_root(base)
        with pytest.raises(OSError, match="overlap"):
            pt.make_host_temp_root(base)
        with pt.activate() as run:
            assert run.root is None
        with pytest.raises(pt.HostTempUnavailable, match="overlap"), pt.activate(host_temp=True):
            pass
        assert root.exists()
        # A symlinked parent and a `..` spelling name the same base.
        link = tmp_path / "link"
        link.symlink_to(base)
        for spelling in (link, base / ".." / base.name):
            monkeypatch.setenv("AGENT_UTILS_HOST_TMP_BASE", str(spelling))
            assert pt.sweep_stale(base) == [] and root.exists()
        # A base that can't even be named is a problem, never a pass.
        monkeypatch.setenv("AGENT_UTILS_HOST_TMP_BASE", "~no-such-user-3403/x")
        assert pt.sweep_stale(base) == [] and root.exists()
    finally:
        os.close(lock)


def test_a_base_other_users_can_rename_away_is_not_a_boundary(
    pt: ModuleType, base: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The base's own mode isn't the whole boundary: under a directory
    # other users can write in, the base can be renamed out from
    # under its check, where the defaults can't.
    shared = tmp_path / "shared"
    shared.mkdir(mode=0o700)
    (shared / "sub").mkdir(mode=0o700)
    custom = shared / "sub" / "aut"
    custom.mkdir(mode=0o700)
    stale = _stale_root(custom, str(_dead_pid()))
    monkeypatch.setenv("AGENT_UTILS_TMP_BASE", str(custom))
    shared.chmod(0o777)  # a grandparent is a boundary too
    try:
        assert pt.sweep_stale(custom) == [] and stale.exists()
        with pytest.raises(OSError, match="sticky bit"):
            pt.make_root(custom)
        shared.chmod(0o1777)  # sticky, as /tmp is: nobody else renames ours
        assert pt.sweep_stale(custom) == [stale]
    finally:
        shared.chmod(0o700)
    # The directories a run creates for itself are 0700 whatever the
    # umask says, or the check above would refuse its own parents.
    deep = tmp_path / "deep" / "deeper" / "aut"
    monkeypatch.setenv("AGENT_UTILS_TMP_BASE", str(deep))
    previous = os.umask(0)
    try:
        root = pt.make_root(deep)
    finally:
        os.umask(previous)
    assert root.parent == deep
    assert all(stat.S_IMODE(path.stat().st_mode) == 0o700
               for path in (tmp_path / "deep", tmp_path / "deep" / "deeper", deep))


def test_the_identity_proof_lasts_through_the_removal(
    pt: ModuleType, base: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The proof used to end before remove_root re-read the mount
    # table, so a root swapped during that second read deleted the
    # replacement and reported it as the judged root swept.
    base.mkdir(mode=0o700)
    dead = _dead_pid()
    stale = _stale_root(base, str(dead))
    real_mounts = pt.mounts_under
    reads: list[int] = []

    def swap_on_the_second_read(root: Path, mountinfo: Path = pt.MOUNTINFO) -> list[Path]:
        reads.append(1)
        if len(reads) == 2:  # inside remove_root, after the first identity check
            stale.rename(base / "moved-away")
            stale.mkdir()
            (stale / "new-run").write_text("not the root that was judged")
        return cast("list[Path]", real_mounts(root, mountinfo))

    monkeypatch.setattr(pt, "mounts_under", swap_on_the_second_read)
    table = _mountinfo(tmp_path / "mountinfo")
    assert pt.sweep_stale(base, mountinfo=table) == [] and len(reads) == 2
    assert (stale / "new-run").exists() and (base / "moved-away").exists()
    monkeypatch.setattr(pt, "mounts_under", real_mounts)

    # The change time rides along, so an inode that was freed and
    # reused can't pass as the same directory. Pinned on the
    # identity itself rather than on a chmod, because a filesystem's
    # change-time granularity isn't this test's to depend on.
    touched = _stale_root(base, f"{dead}a")
    device, inode, changed = pt._identity(touched.lstat())
    assert pt._same_root(touched, (device, inode, changed))
    assert not pt._same_root(touched, (device, inode, changed + 1))
    assert pt._same_root(touched, (device, inode, changed + 1), exact=False)
    with pytest.raises(OSError, match="changed while it was being judged"):
        pt.remove_root(touched, table, identity=(device, inode, changed + 1))
    assert touched.exists()

    # And the access-restoring retry walks by path, so it checks
    # again on both sides: our own partial removal moves the change
    # time, which is why those two checks use the device and inode.
    victim = base / "victim"
    victim.mkdir()
    (victim / "data").write_text("x")
    import shutil as shutil_module

    real_rmtree = shutil_module.rmtree

    def swap_and_fail(path: Path) -> None:
        victim.rename(base / "victim-moved")
        victim.mkdir()
        (victim / "replacement").write_text("not judged")
        raise PermissionError("read-only, supposedly")

    monkeypatch.setattr(pt.shutil, "rmtree", swap_and_fail)
    with pytest.raises(OSError, match="changed while it was being judged"):
        pt.remove_root(victim, table)
    assert (victim / "replacement").exists() and (base / "victim-moved").exists()
    monkeypatch.setattr(pt.shutil, "rmtree", real_rmtree)
    # A read-only tree of ours still goes, change time and all.
    locked = base / "locked"
    (locked / "inner").mkdir(parents=True)
    (locked / "inner" / "file").write_text("x")
    (locked / "file").write_text("x")
    (locked / "inner").chmod(0o500)
    locked.chmod(0o500)
    pt.remove_root(locked, table)
    assert not locked.exists()


def test_a_dry_run_lets_the_owner_lock_go_before_measuring(
    pt: ModuleType, base: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Checking the lock needs a moment under it; scanning a large
    # tree under it made a concurrent real sweep see a live run
    # where there wasn't one. An apply still holds it throughout.
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    dead = _dead_pid()
    root = _dead_host_root(host, dead)
    real_bytes = pt.tree_bytes
    seen: list[str] = []

    def probe_bytes(path: Path) -> int:
        descriptor = os.open(host / f"{dead}.owner", os.O_RDONLY)
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            seen.append("free")
        except BlockingIOError:
            seen.append("locked")
        finally:
            os.close(descriptor)
        return int(real_bytes(path))

    monkeypatch.setattr(pt, "tree_bytes", probe_bytes)
    table = _mountinfo(tmp_path / "mountinfo")
    report = pt._sweep_host_temp(host, dry_run=True, mountinfo=table)
    assert [entry.outcome for entry in report.entries] == ["would_sweep"]
    assert seen == ["free"] and root.exists()
    assert pt.sweep_host_temp(host, mountinfo=table)
    assert seen == ["free", "locked"] and not root.exists()


def _allocated(root: Path) -> int:
    """The allocated bytes under a fixture root, measured without the module under test."""
    return sum(path.lstat().st_blocks * 512 for path in (root, *root.rglob("*")))


def test_an_ordinary_bare_sweep_keeps_its_exact_lines(
    pt: ModuleType, base: Path, tmp_path: Path
) -> None:
    # The daily tick's form doesn't move, and until now nothing
    # committed would have caught it moving: the closest case
    # asserted a substring. This is the whole stdout, stderr and
    # exit of an ordinary sweep -- two finished host-temp roots, a
    # locked live one, and a stale, a fresh and an old-but-live
    # private root -- with only the allocated bytes measured from
    # the fixture, because those are the filesystem's to choose.
    absent = _sweep_cli("sweep")
    assert (absent.returncode, absent.stdout, absent.stderr) == (
        0, f"private tmp sweep: 0 host-temp root(s), 0 bytes, under {_host_base(tmp_path)}; "
           f"0 stale root(s) under {base}\n", "")
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    base.mkdir(mode=0o700)
    dead, live = _dead_pid(), os.getpid()
    first = _dead_host_root(host, dead)
    second = _dead_host_root(host, dead, "a")
    held = host / str(live)
    held.mkdir()
    _write_record(host / f"{live}.owner", _record(live, start=pt.process_start(live)))
    lock = os.open(host / f"{live}.owner", os.O_RDONLY)
    fcntl.flock(lock, fcntl.LOCK_EX)
    stale = _stale_root(base, str(dead))
    (base / f"{dead}c").mkdir()
    old_live = base / str(live)
    old_live.mkdir()
    _age(old_live, 2 * 24 * 3600)
    sizes = [_allocated(first), _allocated(second)]
    try:
        done = _sweep_cli("sweep")
    finally:
        os.close(lock)
    assert done.returncode == 0
    assert done.stdout == (
        f"swept {first} ({sizes[0]} bytes)\n"
        f"swept {second} ({sizes[1]} bytes)\n"
        f"swept {stale}\n"
        f"private tmp sweep: 2 host-temp root(s), {sum(sizes)} bytes, under {host}; "
        f"1 stale root(s) under {base}\n")
    assert done.stderr == (
        f"private tmp: swept {first} ({sizes[0]} bytes; its run, pid {dead}, is over)\n"
        f"private tmp: swept {second} ({sizes[1]} bytes; its run, pid {dead}, is over)\n"
        f"private tmp: swept 2 root(s) under {host}, {sum(sizes)} bytes\n")
    assert held.exists() and old_live.exists() and (base / f"{dead}c").exists()


def test_a_closed_stderr_keeps_the_report_and_the_exit(base: Path, tmp_path: Path) -> None:
    # The logs used a bare print, and main logged before it wrote
    # stdout: with stderr a closed pipe, both forms deleted the
    # root, died with BrokenPipeError, printed nothing and exited 1.
    host = _host_base(tmp_path)
    host.mkdir(mode=0o700)
    base.mkdir(mode=0o700)
    dead = _dead_pid()
    for args, suffix in ((["sweep"], ""), (["sweep", "--json"], "a")):
        root = _dead_host_root(host, dead, suffix)
        read_end, write_end = os.pipe()
        os.close(read_end)
        try:
            done = subprocess.run(
                [sys.executable, str(SCRIPTS / "private_tmp.py"), *args],
                stdout=subprocess.PIPE, stderr=write_end, text=True, check=False,
                timeout=HANG_BACKSTOP_S)
        finally:
            os.close(write_end)
        assert done.returncode == 0, args
        assert not root.exists()
        if "--json" in args:
            assert _roots(_document(done.stdout), "host-temp")[0]["outcome"] == "swept"
        else:
            assert done.stdout.startswith(f"swept {root} (")
