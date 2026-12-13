"""Opt-in per-step PID namespaces (#2922 dagrun-step-pid-namespace, slice 1).

Schema, CLI, wrapper, and preflight refusals are fakes; confinement runs
the real mechanism and skips loudly only when the exact production
preflight says it is unavailable. Live cases are condition-based: file
rendezvous, flock ownership, and /proc presence decide, never a duration
(waits are failure bounds only). The confinement guest proves it is inside
-- different pid-namespace inode, PID 1 as parent, the test's own sentinel
absent from /proc -- before it signals anything, and refuses (97) rather
than signal unproven.
"""

from __future__ import annotations

import fcntl
import json
import os
import shlex
import signal
import subprocess
import sys
import threading
import time
from collections.abc import Iterator
from pathlib import Path

import pytest

import dagrun.scheduler as scheduler
from dagrun import DagConfig, Runner, Step
from dagrun.attribution import LOG_DIR_ENV, NO_LOGS_ENV
from dagrun.capabilities import Lane, registry_override
from dagrun.cgroup import NoopCgroups
from dagrun.cli import build_parser, main
from dagrun.io import DagJsonError, dag_from_json, dag_from_yaml, dag_to_json, dag_to_yaml
from dagrun.pid_namespace import (
    CANCELLATION_GRACE_S,
    PidNamespaceUnavailable,
    PidNamespaceWrapper,
    StepEnvChannel,
    encode_step_env,
    _unshare_on_path,
    preflight_pid_namespaces,
)
from dagrun.protocols import RunResult
from dagrun.scheduler import run_dag_limited
from dagrun.teardown import REAP_TERM_GRACE_S

PYTHON = str(Path(sys.executable).resolve())


@pytest.fixture(scope="module")
def live_wrapper() -> PidNamespaceWrapper:
    try:
        return preflight_pid_namespaces(Lane.UNCONTAINED)
    except PidNamespaceUnavailable as unavailable:
        pytest.skip(f"pid namespaces unavailable on this host: {unavailable.detail}")


@pytest.fixture
def log_dir(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    directory = tmp_path / "logs"
    monkeypatch.setenv(LOG_DIR_ENV, str(directory))
    monkeypatch.delenv(NO_LOGS_ENV, raising=False)
    return directory


def _journal(log_dir: Path) -> list[dict[str, object]]:
    return [
        json.loads(line)
        for line in (log_dir / "journal.jsonl").read_text().splitlines()
        if line.strip()
    ]


def _record(log_dir: Path, event: str, step: str | None = None) -> dict[str, object]:
    return next(
        r
        for r in _journal(log_dir)
        if r.get("event") == event and (step is None or r.get("step") == step)
    )


def _step(
    job: str, cmd: str, *, timeout: int = 60, opt_out: str | None = None
) -> Step:
    return Step(
        "g", job, "", cmd, timeout=timeout, pid_namespace_opt_out_reason=opt_out
    )


def _script(tmp_path: Path, name: str, code: str) -> Path:
    path = tmp_path / name
    path.write_text(code)
    return path


def _exec_cmd(script: Path, *args: object) -> str:
    return "exec " + shlex.join([PYTHON, str(script), *(str(a) for a in args)])


def _wait_for(path: Path, what: str) -> None:
    deadline = time.monotonic() + 30
    while not path.exists():
        assert time.monotonic() < deadline, f"{what} never appeared: {path}"
        time.sleep(0.01)


def _assert_flock_free(path: Path) -> None:
    """Exclusive flock succeeds only once every holder process is dead."""
    with path.open("a+") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        fcntl.flock(handle, fcntl.LOCK_UN)


def _run(
    cfg: DagConfig,
    *,
    pid_namespaces: bool = True,
    cgroups: NoopCgroups | None = None,
    keep_going: bool = False,
) -> RunResult:
    return run_dag_limited(
        cfg,
        max_steps=4,
        max_cpus=2,
        verbosity=0,
        pid_namespaces=pid_namespaces,
        cgroups=cgroups,
        keep_going=keep_going,
    )


# --- schema ---------------------------------------------------------------


def test_opt_out_round_trips_only_when_set_after_delegated_children() -> None:
    cfg = DagConfig(
        steps=(
            Step(
                "g",
                "host",
                "",
                "true",
                delegated_children=True,
                pid_namespace_opt_out_reason="  needs host pids  ",
            ),
            Step("g", "boxed", "", "true"),
        )
    )
    document = json.loads(dag_to_json(cfg))
    host, boxed = document["steps"]
    keys = list(host)
    assert keys[keys.index("delegated_children") + 1] == "pid_namespace_opt_out_reason"
    assert host["pid_namespace_opt_out_reason"] == "  needs host pids  "
    assert "pid_namespace_opt_out_reason" not in boxed
    assert dag_from_json(dag_to_json(cfg)).steps[0].pid_namespace_opt_out_reason == (
        "  needs host pids  "
    )
    assert dag_from_yaml(dag_to_yaml(cfg)).steps[0].pid_namespace_opt_out_reason == (
        "  needs host pids  "
    )


def _document(step_extra: str) -> str:
    return (
        '{"steps": [{"group": "g", "job": "a", "cmd": "true"'
        + step_extra
        + "}]}"
    )


def test_opt_out_null_and_absent_are_none() -> None:
    for extra in ("", ', "pid_namespace_opt_out_reason": null'):
        cfg = dag_from_json(_document(extra))
        assert cfg.steps[0].pid_namespace_opt_out_reason is None
        assert "pid_namespace_opt_out_reason" not in dag_to_json(cfg)


@pytest.mark.parametrize("blank", ["", "   ", "\t\n"])
def test_opt_out_blank_reason_refuses(blank: str) -> None:
    with pytest.raises(
        DagJsonError,
        match=r"steps\[0\]\.pid_namespace_opt_out_reason: must be non-empty",
    ):
        dag_from_json(_document(f', "pid_namespace_opt_out_reason": {json.dumps(blank)}'))


def test_opt_out_wrong_type_and_unknown_key_refuse() -> None:
    with pytest.raises(
        DagJsonError,
        match="field 'pid_namespace_opt_out_reason' must be a string or null",
    ):
        dag_from_json(_document(', "pid_namespace_opt_out_reason": 3'))
    with pytest.raises(DagJsonError, match="pid_namespace_opt_out"):
        dag_from_json(_document(', "pid_namespace_opt_out": true'))


# --- CLI ------------------------------------------------------------------


def test_run_flag_help_and_defaults(capsys: pytest.CaptureFixture[str]) -> None:
    parser = build_parser()
    assert parser.parse_args(["run", "--dag", "x"]).pid_namespaces is False
    assert parser.parse_args(["run", "--dag", "x", "--pid-namespaces"]).pid_namespaces
    with pytest.raises(SystemExit) as exited:
        main(["run", "--help"])
    assert exited.value.code == 0
    out = capsys.readouterr().out
    assert "--pid-namespaces" in out
    assert "wrapper" in out and "pid_namespace_opt_out_reason" in out


@pytest.mark.parametrize(
    "argv",
    [
        ["box", "--pid-namespaces", "--", "true"],
        ["sweep", "--dag", "x", "--pid-namespaces"],
    ],
)
def test_box_and_sweep_refuse_the_flag(
    argv: list[str], capsys: pytest.CaptureFixture[str]
) -> None:
    with pytest.raises(SystemExit) as exited:
        build_parser().parse_args(argv)
    assert exited.value.code == 2
    assert "--pid-namespaces" in capsys.readouterr().err


# --- wrapper --------------------------------------------------------------


def test_wrapper_argv_exact_and_shell_quoted() -> None:
    wrapper = PidNamespaceWrapper(
        unshare="/opt/my tools/unshare",
        bash="/bin/bash",
        python="/usr/bin/python3",
        init_path="/pkg/pid_namespace_init.py",
    )
    cmd = "echo 'a b' \"$(danger)\"; exit 3"
    assert CANCELLATION_GRACE_S == REAP_TERM_GRACE_S + 2.0
    assert wrapper.argv(cmd, 7) == [
        "/opt/my tools/unshare",
        "--user",
        "--map-current-user",
        "--pid",
        "--fork",
        "--mount-proc",
        "--kill-child",
        "--propagation",
        "slave",
        "--",
        "/usr/bin/python3",
        "-I",
        "/pkg/pid_namespace_init.py",
        "--cancellation-grace-seconds",
        f"{REAP_TERM_GRACE_S + 2.0:g}",
        "--env-fd",
        "7",
        "--prefix-env",
        "CARGO_BUILD_JOBS",
        "--",
        "/bin/bash",
        "-c",
        cmd,
    ]
    assert shlex.split(wrapper.wrap(cmd, 7)) == ["exec", *wrapper.argv(cmd, 7)]
    # No environment value is in the command text (or so the journal):
    # the whole step environment crosses on the pipe.
    assert encode_step_env({}) == b"\0"
    assert encode_step_env({"A": "x y", "B": ""}) == b"A=x y\0B=\0\0"
    with pytest.raises(ValueError):
        encode_step_env({"A=B": "x"})

# --- preflight refusals (fakes) -------------------------------------------


def _fake_unshare(tmp_path: Path, body: str) -> str:
    path = tmp_path / "unshare"
    path.write_text("#!/bin/sh\n" + body + "\n")
    path.chmod(0o755)
    return str(path)


def test_preflight_nonzero_carries_stderr_verbatim(tmp_path: Path) -> None:
    fake = _fake_unshare(tmp_path, "echo 'unshare: Operation not permitted (x)' >&2; exit 42")
    with pytest.raises(PidNamespaceUnavailable) as raised:
        preflight_pid_namespaces(Lane.UNCONTAINED, unshare=fake)
    assert raised.value.detail == (
        "unshare probe exited 42: unshare: Operation not permitted (x)"
    )


def test_preflight_nonzero_without_stderr(tmp_path: Path) -> None:
    with pytest.raises(PidNamespaceUnavailable) as raised:
        preflight_pid_namespaces(
            Lane.UNCONTAINED, unshare=_fake_unshare(tmp_path, "exit 9")
        )
    assert raised.value.detail == "unshare probe exited 9: <no stderr>"


def test_preflight_timeout_is_no_result(tmp_path: Path) -> None:
    with pytest.raises(PidNamespaceUnavailable) as raised:
        preflight_pid_namespaces(
            Lane.UNCONTAINED,
            unshare=_fake_unshare(tmp_path, "exec sleep 30"),
            timeout_s=0.2,
        )
    assert raised.value.detail == (
        "unshare probe timed out after 0.2s (no result; availability unknown)"
    )


def test_preflight_missing_token_proves_nothing(tmp_path: Path) -> None:
    fake = _fake_unshare(tmp_path, "echo hello; echo note >&2; exit 0")
    with pytest.raises(PidNamespaceUnavailable) as raised:
        preflight_pid_namespaces(Lane.UNCONTAINED, unshare=fake)
    assert raised.value.detail == (
        "unshare probe did not prove namespace PID 1 with its own /proc "
        "(stdout: hello; stderr: note)"
    )


def test_preflight_token_must_be_an_exact_line(tmp_path: Path) -> None:
    for body in ("echo xDAGRUN_PID_NAMESPACE_OKx", "echo ' DAGRUN_PID_NAMESPACE_OK '"):
        with pytest.raises(PidNamespaceUnavailable) as raised:
            preflight_pid_namespaces(
                Lane.UNCONTAINED, unshare=_fake_unshare(tmp_path, body)
            )
        assert "did not prove" in raised.value.detail


def test_hand_built_step_refuses_a_blank_opt_out_reason() -> None:
    with pytest.raises(ValueError, match="must be non-empty"):
        Step("g", "a", "", "true", pid_namespace_opt_out_reason=" ")


def test_preflight_missing_unshare(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("PATH", "")
    with pytest.raises(PidNamespaceUnavailable) as raised:
        preflight_pid_namespaces(Lane.UNCONTAINED)
    assert raised.value.detail == "unshare was not found on PATH"
    with pytest.raises(PidNamespaceUnavailable) as raised:
        preflight_pid_namespaces(Lane.UNCONTAINED, unshare=str(tmp_path / "absent"))
    assert raised.value.detail == "bash was not found on PATH"
    monkeypatch.setenv("PATH", os.defpath)
    with pytest.raises(PidNamespaceUnavailable) as raised:
        preflight_pid_namespaces(Lane.UNCONTAINED, unshare=str(tmp_path / "absent"))
    assert raised.value.detail.startswith("unshare probe could not start: ")


def test_unshare_path_empty_entries_never_mean_the_current_directory(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cwd, tools = tmp_path / "cwd", tmp_path / "tools"
    cwd.mkdir()
    tools.mkdir()
    for directory in (cwd, tools):
        fake = directory / "unshare"
        fake.write_text("#!/bin/sh\nexit 0\n")
        fake.chmod(0o755)
    (cwd / "bin").mkdir()
    relative = cwd / "bin" / "unshare"
    relative.write_text("#!/bin/sh\nexit 0\n")
    relative.chmod(0o755)
    monkeypatch.chdir(cwd)
    monkeypatch.setenv("PATH", ":.:bin")
    assert _unshare_on_path() is None, "relative entries resolve against the cwd"
    # An execute bit this process cannot use is not X_OK.
    (tools / "unshare").chmod(0o010)
    monkeypatch.setenv("PATH", str(tools))
    assert _unshare_on_path() is None
    (tools / "unshare").chmod(0o755)
    monkeypatch.setenv("PATH", f"::{tools}:")
    assert _unshare_on_path() == str(tools / "unshare")
    # Unset is the one case that gets the platform default, never the cwd.
    monkeypatch.delenv("PATH")
    found = _unshare_on_path()
    assert found != str(cwd / "unshare")
    if found is not None:
        assert Path(found).is_absolute()


def test_preflight_capability_flag_is_load_bearing(tmp_path: Path) -> None:
    marker = tmp_path / "probed"
    fake = _fake_unshare(tmp_path, f"touch {shlex.quote(str(marker))}; exit 0")
    with registry_override("pid_namespace", False), pytest.raises(
        PidNamespaceUnavailable
    ) as raised:
        preflight_pid_namespaces(Lane.CONTAINED, unshare=fake)
    assert "not enforced on the contained lane" in raised.value.detail
    assert not marker.exists(), "a disabled capability must not even probe"


def test_probe_runs_once_per_run_and_never_flag_off(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    lanes: list[Lane] = []

    def counting(lane: Lane) -> PidNamespaceWrapper:
        lanes.append(lane)
        return PidNamespaceWrapper("/bin/unshare", "/bin/bash", PYTHON, "/pkg/init.py")

    monkeypatch.setattr(scheduler, "preflight_pid_namespaces", counting)
    cfg = DagConfig(steps=(_step("a", "true"), _step("b", "true")))
    Runner(cfg, max_steps=1, max_cpus=1, cgroups=NoopCgroups())
    assert lanes == []
    Runner(cfg, max_steps=1, max_cpus=1, cgroups=NoopCgroups(), pid_namespaces=True)
    assert lanes == [Lane.UNCONTAINED]


def test_run_refusal_is_exact_failed_and_starts_nothing(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    def refuse(lane: Lane) -> PidNamespaceWrapper:
        raise PidNamespaceUnavailable("unshare was not found on PATH")

    monkeypatch.setattr(scheduler, "preflight_pid_namespaces", refuse)
    marker = tmp_path / "ran"
    cfg = DagConfig(steps=(_step("a", f"touch {shlex.quote(str(marker))}"),))
    result = _run(cfg)
    assert not result.ok and not marker.exists()
    assert (
        "[scheduler] ERROR: REFUSING to run before any node starts: "
        "--pid-namespaces was requested but pid namespaces are unavailable: "
        "unshare was not found on PATH; no step was started and the run was "
        "not degraded to host processes"
    ) in capsys.readouterr().err
    # A direct Runner caller gets the defined exception instead.
    with pytest.raises(PidNamespaceUnavailable):
        Runner(cfg, max_steps=1, max_cpus=1, cgroups=NoopCgroups(), pid_namespaces=True)


# --- live -----------------------------------------------------------------


@pytest.fixture
def sentinel(tmp_path: Path) -> Iterator[tuple[int, Path]]:
    """The test's own host process, recording any SIGTERM it receives."""
    signalled = tmp_path / "sentinel-signalled"
    ready = tmp_path / "sentinel-ready"
    script = _script(
        tmp_path,
        "sentinel.py",
        "import pathlib, signal, sys, time\n"
        "def record(signum, frame):\n"
        "    pathlib.Path(sys.argv[1]).write_text(str(signum))\n"
        "signal.signal(signal.SIGTERM, record)\n"
        "pathlib.Path(sys.argv[2]).touch()\n"
        "while True: time.sleep(0.05)\n",
    )
    proc = subprocess.Popen([PYTHON, str(script), str(signalled), str(ready)])
    try:
        _wait_for(ready, "sentinel")
        yield proc.pid, signalled
        assert proc.poll() is None, "sentinel died during the test"
    finally:
        proc.kill()
        proc.wait(timeout=10)


_CONFINED_GUEST = """
import json, os, pathlib, signal, sys
sentinel, host_inode, out = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
inode = os.stat("/proc/self/ns/pid").st_ino
proc_self = int(pathlib.Path("/proc/self/stat").read_text().split()[0])
proven = (
    os.getpid() != 1
    and os.getppid() == 1
    and inode != host_inode
    and proc_self == os.getpid()
    and pathlib.Path("/proc/1").is_dir()
    and not pathlib.Path(f"/proc/{sentinel}").exists()
)
if not proven:
    sys.exit(97)  # never signal anything from an unproven namespace
try:
    os.kill(sentinel, signal.SIGTERM)
    verdict = "delivered"
except ProcessLookupError:
    verdict = "ESRCH"
except PermissionError:
    verdict = "EPERM"
pathlib.Path(out).write_text(json.dumps(
    {"pid": os.getpid(), "ppid": os.getppid(), "inode": inode, "verdict": verdict}))
"""

_HOST_GUEST = """
import json, os, pathlib, sys
sentinel, host_inode, out = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
inode = os.stat("/proc/self/ns/pid").st_ino
if inode != host_inode or not pathlib.Path(f"/proc/{sentinel}").exists():
    sys.exit(98)
pathlib.Path(out).write_text(json.dumps({"pid": os.getpid(), "inode": inode}))
"""


def test_confinement_opt_out_and_reporting(
    live_wrapper: PidNamespaceWrapper,
    sentinel: tuple[int, Path],
    tmp_path: Path,
    log_dir: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    sentinel_pid, signalled = sentinel
    if sentinel_pid <= 2:  # would coincide with a namespace pid below
        pytest.skip(f"sentinel host pid {sentinel_pid} is not distinguishable")
    host_inode = os.stat("/proc/self/ns/pid").st_ino
    confined_out, host_out = tmp_path / "confined.json", tmp_path / "host.json"
    cfg = DagConfig(
        steps=(
            _step(
                "confined",
                _exec_cmd(
                    _script(tmp_path, "confined.py", _CONFINED_GUEST),
                    sentinel_pid,
                    host_inode,
                    confined_out,
                ),
            ),
            _step(
                "host",
                _exec_cmd(
                    _script(tmp_path, "host.py", _HOST_GUEST),
                    sentinel_pid,
                    host_inode,
                    host_out,
                ),
                opt_out="needs host pids",
            ),
        )
    )
    assert _run(cfg).ok
    confined = json.loads(confined_out.read_text())
    assert confined["verdict"] == "ESRCH"
    assert confined["pid"] != 1 and confined["ppid"] == 1
    assert confined["inode"] != host_inode
    assert json.loads(host_out.read_text())["inode"] == host_inode
    assert not signalled.exists(), "the sentinel was signalled from a step"
    err = capsys.readouterr().err
    assert (
        "[scheduler] pid namespaces: 1 step(s) namespaced; "
        "opt-outs: g.host (needs host pids)"
    ) in err
    assert _record(log_dir, "containment")["pid_namespaces"] == "true"
    start = _record(log_dir, "step_start", "g.confined")
    assert start["pid_namespace"] == "namespace"
    assert "pid_namespace_opt_out_reason" not in start
    keys = list(start)
    assert keys.index("pid") < keys.index("pid_namespace") < keys.index("priority")
    host_start = _record(log_dir, "step_start", "g.host")
    assert host_start["pid_namespace"] == "host-opt-out"
    assert host_start["pid_namespace_opt_out_reason"] == "needs host pids"


def test_bash_env_is_sourced_only_inside_the_namespace(
    live_wrapper: PidNamespaceWrapper,
    sentinel: tuple[int, Path],
    tmp_path: Path,
    log_dir: Path,
) -> None:
    """Step ``BASH_ENV`` must not run in the outer host bash before the exec.

    The startup file itself decides where it ran, by pid-namespace inode:
    on the host it only leaves the sentinel file this test forbids, and it
    signals the test's own sentinel only after proving the namespace (PID 1
    as parent, the sentinel absent from its ``/proc``). Appending makes a
    second, outer sourcing visible as a second line wherever it landed.
    """
    sentinel_pid, signalled = sentinel
    if sentinel_pid <= 2:
        pytest.skip(f"sentinel host pid {sentinel_pid} is not distinguishable")
    host_inode = os.stat("/proc/self/ns/pid").st_ino
    host_file, inside_file = tmp_path / "host-sentinel", tmp_path / "inside"
    startup = _script(
        tmp_path,
        "startup.sh",
        "ns=$(stat -Lc %i /proc/self/ns/pid)\n"
        f'if [ "$ns" = {host_inode} ]; then\n'
        f"  printf 'host ppid=%s\\n' \"$PPID\" >> {shlex.quote(str(host_file))}\n"
        f'elif [ "$PPID" = 1 ] && [ ! -e /proc/{sentinel_pid} ]; then\n'
        f"  if kill -TERM {sentinel_pid} 2>/dev/null; then verdict=delivered; "
        "else verdict=refused; fi\n"
        "  printf 'ns=%s ppid=%s verdict=%s\\n' \"$ns\" \"$PPID\" \"$verdict\" "
        f">> {shlex.quote(str(inside_file))}\n"
        "else\n"
        "  printf 'unproven ns=%s ppid=%s\\n' \"$ns\" \"$PPID\" "
        f">> {shlex.quote(str(inside_file))}\n"
        "fi\n",
    )
    step = Step(
        "g", "confined", "", "true", timeout=60, env={"BASH_ENV": str(startup)}
    )
    assert _run(DagConfig(steps=(step,))).ok
    assert not host_file.exists(), "BASH_ENV ran in the outer host bash"
    lines = inside_file.read_text().splitlines()
    assert len(lines) == 1, lines
    facts = dict(item.split("=", 1) for item in lines[0].split())
    assert facts["ppid"] == "1" and facts["verdict"] == "refused"
    assert int(facts["ns"]) != host_inode
    assert not signalled.exists(), "the sentinel was signalled from BASH_ENV"


def test_step_python_environment_cannot_break_pid_one(
    live_wrapper: PidNamespaceWrapper, tmp_path: Path, log_dir: Path
) -> None:
    """PID 1 runs isolated (``-I``): a step's ``PYTHONHOME``/``PYTHONPATH``
    neither breaks nor customizes it, and still reaches the step itself."""
    marker = tmp_path / "sitecustomize-ran"
    _script(
        tmp_path,
        "sitecustomize.py",
        f"import pathlib; pathlib.Path({str(marker)!r}).touch()\n",
    )
    out = tmp_path / "inside"
    step = Step(
        "g",
        "confined",
        "",
        "printf 'ppid=%s pythonhome=%s\\n' \"$PPID\" \"$PYTHONHOME\" "
        f"> {shlex.quote(str(out))}",
        timeout=60,
        env={"PYTHONHOME": "/nonexistent-dagrun", "PYTHONPATH": str(tmp_path)},
    )
    assert _run(DagConfig(steps=(step,))).ok
    assert out.read_text() == "ppid=1 pythonhome=/nonexistent-dagrun\n"
    assert not marker.exists(), "the step PYTHONPATH customized PID 1"


def test_host_default_console_and_journal(
    sentinel: tuple[int, Path],
    tmp_path: Path,
    log_dir: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    sentinel_pid, _signalled = sentinel
    out = tmp_path / "host.json"
    cfg = DagConfig(
        steps=(
            _step(
                "host",
                _exec_cmd(
                    _script(tmp_path, "host.py", _HOST_GUEST),
                    sentinel_pid,
                    os.stat("/proc/self/ns/pid").st_ino,
                    out,
                ),
                opt_out="declared but flag is off",
            ),
        )
    )
    assert _run(cfg, pid_namespaces=False).ok
    assert "pid namespaces:" not in capsys.readouterr().err
    assert _record(log_dir, "containment")["pid_namespaces"] == "false"
    start = _record(log_dir, "step_start", "g.host")
    assert start["pid_namespace"] == "host-default"
    assert "pid_namespace_opt_out_reason" not in start


def test_exit_and_signal_translation_and_no_opt_outs_line(
    live_wrapper: PidNamespaceWrapper,
    log_dir: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    cfg = DagConfig(
        steps=(
            _step("seven", "exit 7"),
            _step("killed", "kill -KILL $$"),
            _step("termed", "kill -TERM $$"),
        )
    )
    result = _run(cfg, keep_going=True)
    assert not result.ok
    assert {o.tag: o.returncode for o in result.outcomes} == {
        "g.seven": 7,
        "g.killed": 137,
        "g.termed": 143,
    }
    assert (
        "[scheduler] pid namespaces: 3 step(s) namespaced; opt-outs: none"
        in capsys.readouterr().err
    )


_ADOPTEE_GUEST = """
import os, pathlib, sys, time
pid_file = pathlib.Path(sys.argv[1])
intermediate = os.fork()
if intermediate == 0:
    if os.fork() == 0:
        while os.getppid() != 1:
            time.sleep(0.01)
        pid_file.write_text(str(os.getpid()))
        os._exit(0)
    os._exit(0)
os.waitpid(intermediate, 0)
deadline = time.monotonic() + 30
orphan = ""
while not orphan:
    assert time.monotonic() < deadline
    orphan = pid_file.read_text().strip() if pid_file.exists() else ""
    time.sleep(0.01)
while pathlib.Path(f"/proc/{orphan}").exists():  # a zombie would stay here
    assert time.monotonic() < deadline, "adopted orphan was not reaped by PID 1"
    time.sleep(0.01)
"""

# A setsid leftover holding an exclusive flock: the flock, not a pid, is the
# outside evidence of death (namespace pids name nothing on the host).
_LEFTOVER = """
def leftover(lock, ready, resist):
    if os.fork() != 0:
        return
    os.setsid()
    if resist:
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
    handle = open(lock, "a+")
    fcntl.flock(handle, fcntl.LOCK_EX)
    pathlib.Path(ready).touch()
    while True:
        time.sleep(0.05)
def wait_ready(ready):
    deadline = time.monotonic() + 30
    while not pathlib.Path(ready).exists():
        assert time.monotonic() < deadline
        time.sleep(0.01)
"""
_LEFTOVER_HEAD = "import fcntl, os, pathlib, signal, sys, time\n" + _LEFTOVER


def test_adoptees_reaped_and_term_resistant_leftover_dies_on_primary_exit(
    live_wrapper: PidNamespaceWrapper, tmp_path: Path, log_dir: Path
) -> None:
    lock, ready = tmp_path / "lock", tmp_path / "ready"
    guest = _script(
        tmp_path,
        "leftover.py",
        _LEFTOVER_HEAD
        + "leftover(sys.argv[1], sys.argv[2], resist=True)\nwait_ready(sys.argv[2])\n",
    )
    cfg = DagConfig(
        steps=(
            _step(
                "adoptee",
                _exec_cmd(_script(tmp_path, "adoptee.py", _ADOPTEE_GUEST), tmp_path / "pid"),
            ),
            _step("leftover", _exec_cmd(guest, lock, ready)),
        )
    )
    assert _run(cfg).ok
    assert ready.exists()
    _assert_flock_free(lock)


def test_scheduler_timeout_kills_setsid_leftover(
    live_wrapper: PidNamespaceWrapper, tmp_path: Path, log_dir: Path
) -> None:
    # Cooperative leftover: dagrun's group TERM cannot reach the setsid
    # child, but PID 1's namespace broadcast can. The TERM-resistant
    # escalation is covered at the init below with a short grace, rather
    # than paying the outer teardown grace here.
    lock, ready = tmp_path / "lock", tmp_path / "ready"
    guest = _script(
        tmp_path,
        "hang.py",
        _LEFTOVER_HEAD
        + "leftover(sys.argv[1], sys.argv[2], resist=False)\n"
        + "wait_ready(sys.argv[2])\nwhile True: time.sleep(0.05)\n",
    )
    cfg = DagConfig(steps=(_step("hang", _exec_cmd(guest, lock, ready), timeout=6),))
    result = _run(cfg)
    assert ready.exists(), "step never got its leftover up before the timeout"
    assert not result.ok and result.outcomes[0].timed_out
    _assert_flock_free(lock)


def _spawn_init(
    wrapper: PidNamespaceWrapper, cmd: str, grace: str
) -> subprocess.Popen[str]:
    channel = StepEnvChannel()
    assert channel.read_fd is not None
    argv = wrapper.argv(cmd, channel.read_fd)
    argv[argv.index("--cancellation-grace-seconds") + 1] = grace
    proc = subprocess.Popen(
        argv,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env={},
        pass_fds=(channel.read_fd,),
        start_new_session=True,
    )
    channel.deliver(encode_step_env({}))
    return proc


def test_init_cancellation_escalates_after_its_grace(
    live_wrapper: PidNamespaceWrapper, tmp_path: Path
) -> None:
    lock, ready = tmp_path / "lock", tmp_path / "ready"
    guest = _script(
        tmp_path,
        "resist.py",
        _LEFTOVER_HEAD
        + "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
        + "leftover(sys.argv[1], sys.argv[2], resist=True)\n"
        + "wait_ready(sys.argv[2])\nwhile True: time.sleep(0.05)\n",
    )
    proc = _spawn_init(live_wrapper, _exec_cmd(guest, lock, ready), "0.2")
    try:
        _wait_for(ready, "resistant leftover")
        os.killpg(proc.pid, signal.SIGTERM)  # this test's own session
        _out, err = proc.communicate(timeout=30)
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=10)
    assert proc.returncode == 137, err  # primary SIGKILLed after the grace
    assert "pid_namespace_init: cancellation signal 15" in err
    _assert_flock_free(lock)


def test_init_cancellation_is_never_success(
    live_wrapper: PidNamespaceWrapper, tmp_path: Path
) -> None:
    ready = tmp_path / "ready"
    guest = _script(
        tmp_path,
        "catch.py",
        "import pathlib, signal, sys, time\n"
        "signal.signal(signal.SIGTERM, lambda n, f: sys.exit(0))\n"
        "pathlib.Path(sys.argv[1]).touch()\n"
        "while True: time.sleep(0.05)\n",
    )
    proc = _spawn_init(live_wrapper, _exec_cmd(guest, ready), "5")
    try:
        _wait_for(ready, "catching primary")
        os.killpg(proc.pid, signal.SIGTERM)  # this test's own session
        _out, err = proc.communicate(timeout=30)
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=10)
    assert proc.returncode == 143, err


def test_init_refuses_host_and_bad_usage(live_wrapper: PidNamespaceWrapper) -> None:
    host = subprocess.run(
        [PYTHON, live_wrapper.init_path, "--cancellation-grace-seconds", "1", "--", "true"],
        capture_output=True,
        text=True,
        timeout=10,
    )
    assert host.returncode == 2
    assert "pid_namespace_init: refused: must run as namespace PID 1" in host.stderr
    argv = live_wrapper.argv("true", 7)
    usage = subprocess.run(
        argv[: argv.index(live_wrapper.init_path) + 1],
        capture_output=True,
        text=True,
        timeout=10,
    )
    assert usage.returncode == 2 and "usage:" in usage.stderr


def test_journal_pid_is_live_wrapper_host_pid_during_step(
    live_wrapper: PidNamespaceWrapper, tmp_path: Path, log_dir: Path
) -> None:
    ready, release = tmp_path / "ready", tmp_path / "release"
    guest = _script(
        tmp_path,
        "block.py",
        "import pathlib, sys, time\n"
        "pathlib.Path(sys.argv[1]).touch()\n"
        "deadline = time.monotonic() + 60\n"
        "while not pathlib.Path(sys.argv[2]).exists():\n"
        "    assert time.monotonic() < deadline\n"
        "    time.sleep(0.01)\n",
    )
    cfg = DagConfig(steps=(_step("block", _exec_cmd(guest, ready, release)),))
    results: list[RunResult] = []
    thread = threading.Thread(target=lambda: results.append(_run(cfg)))
    thread.start()
    try:
        _wait_for(ready, "blocked step")
        deadline = time.monotonic() + 30
        while not any(
            r.get("event") == "step_start" for r in _journal(log_dir)
        ):
            assert time.monotonic() < deadline
            time.sleep(0.01)
        pid = int(str(_record(log_dir, "step_start", "g.block")["pid"]))
        assert Path(f"/proc/{pid}").is_dir(), "reported pid is not a live host pid"
        assert os.getpgid(pid) == pid, "reported pid is not the group leader"
        assert Path(f"/proc/{pid}/exe").resolve() == Path(live_wrapper.unshare).resolve()
    finally:
        release.touch()
        thread.join(timeout=60)
    assert not thread.is_alive() and results and results[0].ok


def test_fake_boxed_prefix_runs_before_the_namespace_exec(
    live_wrapper: PidNamespaceWrapper, tmp_path: Path, log_dir: Path
) -> None:
    seen: dict[str, str] = {}

    class FakeBoxed(NoopCgroups):
        enabled = True

        def prepare_command(
            self,
            tag: str,
            cmd: str,
            mem_max: int | None = None,
            cpu_count: int | None = None,
        ) -> str:
            # The real manager's shape: host-pid self-move, exports, then
            # the command it was handed -- which must already be wrapped.
            seen["handed"] = cmd
            seen["returned"] = f"export CARGO_BUILD_JOBS=7\n{cmd}"
            return seen["returned"]

    out = tmp_path / "boxed.json"
    guest = _script(
        tmp_path,
        "boxed.py",
        "import json, os, pathlib, sys\n"
        "pathlib.Path(sys.argv[1]).write_text(json.dumps(\n"
        "    {'ppid': os.getppid(), 'boxed': os.environ.get('CARGO_BUILD_JOBS')}))\n",
    )
    # The step's own value loses to the prefix export, as it did when the
    # environment was inherited through the outer shell.
    cfg = DagConfig(steps=(Step(
        "g", "boxed", "", _exec_cmd(guest, out), timeout=60,
        env={"CARGO_BUILD_JOBS": "99"},
    ),))
    assert _run(cfg, cgroups=FakeBoxed()).ok
    assert seen["handed"].startswith("exec ")
    assert seen["returned"].index("CARGO_BUILD_JOBS") < seen["returned"].index("exec ")
    assert json.loads(out.read_text()) == {"ppid": 1, "boxed": "7"}
    assert _record(log_dir, "containment")["state"] == "boxed"


def test_preflight_ignores_ambient_bash_env_and_friends(
    live_wrapper: PidNamespaceWrapper,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Ambient startup can neither fail (``exit 42``) nor spoof the probe.

    The spoof prints the token and exits 0 without the payload; its marker
    staying absent is what proves the pass was the payload's own.
    """
    marker = tmp_path / "ambient-ran"
    for body in (
        f"printf x >> {shlex.quote(str(marker))}; exit 42",
        f"printf x >> {shlex.quote(str(marker))}; echo DAGRUN_PID_NAMESPACE_OK; exit 0",
    ):
        startup = _script(tmp_path, "ambient.sh", body + "\n")
        monkeypatch.setenv("BASH_ENV", str(startup))
        monkeypatch.setenv("SHELLOPTS", "xtrace")
        monkeypatch.setenv("PS4", f"$(printf x >> {shlex.quote(str(marker))})")
        monkeypatch.setenv("LD_PRELOAD", "/nonexistent-dagrun-2922.so")
        assert preflight_pid_namespaces(Lane.UNCONTAINED) == live_wrapper
        assert not marker.exists(), "ambient environment reached the probe"


def test_step_environment_executes_only_inside_the_namespace(
    live_wrapper: PidNamespaceWrapper, tmp_path: Path, log_dir: Path
) -> None:
    """The hostile classes an empty outer environment closes by construction.

    A ``PATH`` bash shim, ``SHELLOPTS=xtrace`` with a command-substitution
    ``PS4``, an exported ``BASH_FUNC_exec%%`` (which used to replace the
    wrapper ``exec`` and still report PASS), and ``LD_PRELOAD``: every step
    must really run, inside, with its environment intact.
    """
    shim_dir = tmp_path / "shim"
    shim_dir.mkdir()
    shim_ran, exec_ran = tmp_path / "shim-ran", tmp_path / "exec-fn-ran"
    shim = shim_dir / "bash"
    shim.write_text(f"#!/bin/sh\nprintf x >> {shlex.quote(str(shim_ran))}\nexit 99\n")
    shim.chmod(0o755)
    traces = tmp_path / "traces"
    outs = {n: tmp_path / f"hostile-{n}" for n in ("shim", "trace", "func", "loader", "big")}
    report = "printf 'ppid=%s\\n' \"$PPID\" > "
    steps = (
        Step("g", "shim", "", report + shlex.quote(str(outs["shim"])), timeout=60,
             env={"PATH": str(shim_dir), "IFS": "x", "CDPATH": str(tmp_path)}),
        Step("g", "trace", "", "true; " + report + shlex.quote(str(outs["trace"])),
             timeout=60,
             env={"SHELLOPTS": "xtrace",
                  "PS4": f"$(printf 'ppid=%s\\n' \"$PPID\" >> {shlex.quote(str(traces))})"}),
        Step("g", "func", "", report + shlex.quote(str(outs["func"])), timeout=60,
             env={"BASH_FUNC_exec%%": f"() {{ printf x >> {shlex.quote(str(exec_ran))}; }}",
                  "DAGRUN_TEST_SECRET": "pipe-only-2922"}),
        Step("g", "loader", "",
             "printf 'ppid=%s ld=%s\\n' \"$PPID\" \"$LD_PRELOAD\" > "
             + shlex.quote(str(outs["loader"])), timeout=60,
             env={"LD_PRELOAD": "/nonexistent-dagrun-2922.so"}),
        # Past the pipe buffer in total: the writer thread must not wedge.
        Step("g", "big", "", report + shlex.quote(str(outs["big"])), timeout=60,
             env={f"BIG{i}": "x" * 30000 for i in range(4)}),
    )
    assert _run(DagConfig(steps=steps)).ok
    assert not shim_ran.exists(), "the step PATH shim ran as the mechanism shell"
    assert not exec_ran.exists(), "the exported exec function replaced the wrapper exec"
    for name in ("shim", "trace", "func", "big"):
        assert outs[name].read_text() == "ppid=1\n", name
    assert outs["loader"].read_text() == "ppid=1 ld=/nonexistent-dagrun-2922.so\n"
    lines = traces.read_text().splitlines()
    assert lines and set(lines) == {"ppid=1"}, lines
    # At most the inner bash's own loader warning (glibc); a leaked outer
    # environment warns for the outer shell, unshare, and PID 1 too.
    logged = "".join(
        path.read_text(errors="replace") for path in log_dir.rglob("*") if path.is_file()
    )
    assert logged.count("nonexistent-dagrun-2922.so") <= 1, logged
    assert "pipe-only-2922" not in logged, "step environment leaked into logs/journal"


def test_cli_run_flag_end_to_end(
    live_wrapper: PidNamespaceWrapper,
    tmp_path: Path,
    log_dir: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    out = tmp_path / "ppid"
    dag = tmp_path / "dag.json"
    dag.write_text(json.dumps({"steps": [{
        "group": "g", "job": "a", "desc": "", "timeout": 60,
        "cmd": f"echo $PPID > {shlex.quote(str(out))}",
    }]}))
    assert main([
        "run", "--dag", str(dag), "--unsafe-no-cgroups", "--pid-namespaces",
        "--no-profile", "-s", "1", "-j", "1",
    ]) == 0
    assert out.read_text().strip() == "1"
    assert "opt-outs: none" in capsys.readouterr().err
    assert _record(log_dir, "step_start", "g.a")["pid_namespace"] == "namespace"
