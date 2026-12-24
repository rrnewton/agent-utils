#!/usr/bin/env python3
"""Exercise wrkslots with real Git worktrees, process trees, crashes, and contention."""

from __future__ import annotations

import fcntl
import json
import math
import os
import random
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Sequence


PACKAGE_ROOT = Path(__file__).resolve().parents[1]
PY_ROOT = PACKAGE_ROOT.parent
MOCK_AGENT = Path(__file__).with_name("mock_agent.py")
MACHINE = "e2ehost"


class HarnessFailure(RuntimeError):
    """One end-to-end command or invariant failed."""


def _integer(value: object, label: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise HarnessFailure(f"{label} is not an integer: {value!r}")
    return value


def _publish_json(path: Path, value: object) -> None:
    """Publish one control message only after its JSON is complete."""
    temporary = path.with_name(f".{path.name}.{os.getpid()}.tmp")
    temporary.write_text(json.dumps(value, sort_keys=True) + "\n", encoding="utf-8")
    os.replace(temporary, path)


class Trace:
    """Append enough structured evidence to replay a failed seeded run."""

    def __init__(self, path: Path, seed: int) -> None:
        self.path = path
        self.seed = seed

    def add(self, event: str, **fields: object) -> None:
        value = {"time": time.time(), "seed": self.seed, "event": event, **fields}
        with self.path.open("a", encoding="utf-8") as output:
            output.write(json.dumps(value, sort_keys=True) + "\n")


@dataclass(frozen=True)
class TestProject:
    """Paths and environment for one isolated local-only wrkslots project."""

    root: Path
    repository: Path
    remote: Path
    environment: dict[str, str]


def _environment() -> dict[str, str]:
    result = os.environ.copy()
    previous = result.get("PYTHONPATH")
    result["PYTHONPATH"] = str(PY_ROOT) if not previous else f"{PY_ROOT}{os.pathsep}{previous}"
    result["LC_ALL"] = "C"
    return result


def _run(
    argv: Sequence[str],
    *,
    cwd: Path,
    env: dict[str, str],
    expected: int | Sequence[int] = 0,
    timeout: float = 120,
    trace: Trace | None = None,
) -> subprocess.CompletedProcess[str]:
    completed = subprocess.run(
        list(argv),
        cwd=cwd,
        env=env,
        text=True,
        capture_output=True,
        check=False,
        timeout=timeout,
    )
    allowed = {expected} if isinstance(expected, int) else set(expected)
    if trace is not None:
        trace.add(
            "command",
            argv=list(argv),
            cwd=str(cwd),
            returncode=completed.returncode,
            stdout=completed.stdout,
            stderr=completed.stderr,
        )
    if completed.returncode not in allowed:
        raise HarnessFailure(
            f"command returned {completed.returncode}, expected {sorted(allowed)}: "
            f"{' '.join(argv)}\nstdout:\n{completed.stdout}\nstderr:\n{completed.stderr}"
        )
    return completed


def _git(
    path: Path,
    *args: str,
    env: dict[str, str],
    trace: Trace | None = None,
    expected: int | Sequence[int] = 0,
) -> subprocess.CompletedProcess[str]:
    return _run(
        ["git", "-C", str(path), *args],
        cwd=path,
        env=env,
        expected=expected,
        trace=trace,
    )


_LIVENESS_PROGRAM = '''#!/usr/bin/env python3
import json
import os
import pathlib
import re
import sys

agent = sys.argv[1] if len(sys.argv) == 2 else ""
if not re.fullmatch(r"[A-Za-z0-9._-]+", agent):
    print("invalid agent")
    raise SystemExit(2)
root = pathlib.Path(os.environ["WRKSLOTS_PROJECT_ROOT"])
record = root / "liveness" / f"{agent}.json"
try:
    value = json.loads(record.read_text(encoding="utf-8"))
    pid = int(value["pid"])
    expected = int(value["start_ticks"])
    text = pathlib.Path("/proc", str(pid), "stat").read_text(encoding="ascii")
    close = text.rfind(")")
    actual = int(text[close + 2:].split()[19])
except FileNotFoundError:
    print("recorded process is absent")
    raise SystemExit(0)
except (KeyError, OSError, UnicodeError, ValueError, json.JSONDecodeError) as exc:
    print(f"unverifiable: {exc}")
    raise SystemExit(2)
if actual == expected:
    print(f"pid {pid} generation is alive agent={agent} rc=1")
    raise SystemExit(1)
print(f"pid {pid} generation ended")
raise SystemExit(0)
'''


def _make_project(base: Path, trace: Trace, ttl_seconds: int = 2) -> TestProject:
    root = base / "project"
    repository = root / "product"
    remote = base / "product.git"
    environment = _environment()
    root.mkdir(parents=True)
    (root / "liveness").mkdir()
    liveness = root / "liveness.py"
    liveness.write_text(_LIVENESS_PROGRAM, encoding="utf-8")
    liveness.chmod(0o755)
    _run(
        ["git", "init", "--bare", "--initial-branch=main", str(remote)],
        cwd=base,
        env=environment,
        trace=trace,
    )
    _run(["git", "clone", str(remote), str(repository)], cwd=base, env=environment, trace=trace)
    _git(repository, "config", "user.name", "Wrkslots E2E", env=environment, trace=trace)
    _git(
        repository,
        "config",
        "user.email",
        "wrkslots-e2e@example.invalid",
        env=environment,
        trace=trace,
    )
    (repository / "seed.txt").write_text("seed\n", encoding="utf-8")
    _git(repository, "add", "seed.txt", env=environment, trace=trace)
    _git(repository, "commit", "-m", "seed", env=environment, trace=trace)
    _git(repository, "push", "-u", "origin", "main", env=environment, trace=trace)
    _run(
        [
            sys.executable,
            "-m",
            "wrkslots",
            "--machine",
            MACHINE,
            "init",
            str(root),
            "--heartbeat-ttl-seconds",
            str(ttl_seconds),
            "--liveness-command",
            "liveness.py",
            "--salvage-push-remote",
            str(remote),
        ],
        cwd=root,
        env=environment,
        trace=trace,
    )
    return TestProject(root=root, repository=repository, remote=remote, environment=environment)


def _cli(
    project: TestProject,
    *args: str,
    expected: int | Sequence[int] = 0,
    trace: Trace | None = None,
    wait_lock: float = 10,
) -> subprocess.CompletedProcess[str]:
    return _run(
        [
            sys.executable,
            "-m",
            "wrkslots",
            "--project-root",
            str(project.root),
            "--machine",
            MACHINE,
            "--wait-lock",
            str(wait_lock),
            *args,
        ],
        cwd=project.root,
        env=project.environment,
        expected=expected,
        trace=trace,
    )


class AgentTree:
    """A launcher -> engine -> command tree controlled through durable request files."""

    def __init__(
        self,
        project: TestProject,
        slot: str,
        agent: str,
        trace: Trace,
    ) -> None:
        self.project = project
        self.slot = slot
        self.agent = agent
        self.trace = trace
        self.checkout = project.root / "worktrees" / "slots" / slot / "product"
        self.control = project.root / "controls" / agent
        self.control.mkdir(parents=True)
        self.ready = self.control / "ready.json"
        self.launcher = subprocess.Popen(
            [
                sys.executable,
                str(MOCK_AGENT),
                "launcher",
                "--cwd",
                str(self.checkout),
                "--control-dir",
                str(self.control),
                "--ready-file",
                str(self.ready),
            ],
            cwd=project.root,
            env=project.environment,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        self.info = self._wait_json(self.ready, timeout=10)
        record = project.root / "liveness" / f"{agent}.json"
        record.write_text(
            json.dumps(
                {
                    "pid": self.info["engine_pid"],
                    "start_ticks": self.info["engine_start_ticks"],
                },
                sort_keys=True,
            )
            + "\n",
            encoding="utf-8",
        )
        trace.add("agent-started", agent=agent, slot=slot, **self.info)
        self.sequence = 0

    @staticmethod
    def _wait_json(path: Path, timeout: float) -> dict[str, object]:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                value = json.loads(path.read_text(encoding="utf-8"))
            except (FileNotFoundError, json.JSONDecodeError):
                time.sleep(0.02)
                continue
            if not isinstance(value, dict) or not all(
                isinstance(key, str) for key in value
            ):
                raise HarnessFailure(f"expected JSON object in {path}")
            return {str(key): item for key, item in value.items()}
        raise HarnessFailure(f"timed out waiting for {path}")

    def request(
        self,
        payload: dict[str, object],
        *,
        expected: int | Sequence[int] = 0,
        timeout: float = 30,
    ) -> dict[str, object]:
        self.sequence += 1
        identifier = f"{self.sequence:06d}"
        request = self.control / f"request-{identifier}.json"
        response = self.control / f"response-{identifier}.json"
        _publish_json(request, payload)
        result = self._wait_json(response, timeout=timeout)
        response.unlink()
        allowed = {expected} if isinstance(expected, int) else set(expected)
        returncode = _integer(result.get("returncode"), "agent response returncode")
        self.trace.add(
            "agent-request",
            agent=self.agent,
            slot=self.slot,
            payload=payload,
            result=result,
        )
        if returncode not in allowed:
            raise HarnessFailure(
                f"agent request returned {returncode}, expected {sorted(allowed)}: {payload}\n"
                f"stdout:\n{result.get('stdout', '')}\nstderr:\n{result.get('stderr', '')}"
            )
        return result

    def run(
        self,
        *argv: str,
        expected: int | Sequence[int] = 0,
        timeout: float = 30,
    ) -> dict[str, object]:
        return self.request(
            {"action": "exec", "argv": list(argv)},
            expected=expected,
            timeout=timeout,
        )

    def write(self, relative: str, content: str) -> None:
        self.request({"action": "write", "path": relative, "content": content})

    def wrkslots(self, *args: str, expected: int | Sequence[int] = 0) -> dict[str, object]:
        # Eight workers deliberately serialize append-only mutations through one
        # project lock. The test is about safe convergence under contention, not
        # a ten-second acquisition SLA; the dedicated lock tests retain the
        # bounded-refusal assertion. Keep the request timeout above this wait so
        # the mock agent can return the command's own diagnostic.
        return self.run(
            sys.executable,
            "-m",
            "wrkslots",
            "--project-root",
            str(self.project.root),
            "--machine",
            MACHINE,
            "--wait-lock",
            "30",
            *args,
            expected=expected,
            timeout=45,
        )

    def stop(self) -> None:
        if self.launcher.poll() is not None:
            return
        self.request({"action": "stop"})
        try:
            self.launcher.wait(timeout=10)
        except subprocess.TimeoutExpired as exc:
            raise HarnessFailure(f"launcher {self.launcher.pid} did not stop") from exc
        self.trace.add("agent-stopped", agent=self.agent, slot=self.slot)

    def kill_engine(self) -> None:
        os.kill(_integer(self.info.get("engine_pid"), "engine PID"), signal.SIGKILL)
        self.trace.add(
            "engine-killed",
            agent=self.agent,
            slot=self.slot,
            pid=self.info["engine_pid"],
        )

    def terminate_tree(self) -> None:
        command_pid = _integer(self.info.get("command_pid"), "command PID")
        try:
            os.kill(command_pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        if self.launcher.poll() is None:
            self.launcher.terminate()
            try:
                self.launcher.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.launcher.kill()
                self.launcher.wait(timeout=10)
        def command_is_running() -> bool:
            try:
                text = Path("/proc", str(command_pid), "stat").read_text(
                    encoding="ascii"
                )
            except FileNotFoundError:
                return False
            close = text.rfind(")")
            return text[close + 2 : close + 3] not in {"Z", "X"}

        deadline = time.monotonic() + 10
        while command_is_running() and time.monotonic() < deadline:
            time.sleep(0.02)
        if command_is_running():
            try:
                os.kill(command_pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            deadline = time.monotonic() + 10
            while command_is_running() and time.monotonic() < deadline:
                time.sleep(0.02)
        if command_is_running():
            raise HarnessFailure(f"command process {command_pid} did not stop")
        self.trace.add("agent-tree-terminated", agent=self.agent, slot=self.slot)


def _create_unbound(project: TestProject, slot: str, agent: str, trace: Trace) -> None:
    _cli(
        project,
        "create",
        slot,
        "--slot-type",
        "agent",
        "--coordinator-authorized",
        "--agent",
        agent,
        "--task",
        f"task-{slot}",
        "--purpose",
        f"e2e scenario {slot}",
        "--coordinator-pid",
        str(os.getpid()),
        "--repo",
        "product=product",
        "--branch",
        f"product=e2e/{slot}",
        trace=trace,
    )


def _adopt(tree: AgentTree) -> None:
    tree.wrkslots(
        "adopt",
        tree.slot,
        "--agent",
        tree.agent,
        "--owner-pid",
        str(tree.info["engine_pid"]),
        "--expected-generation",
        "1",
    )


def _do_and_land_work(project: TestProject, tree: AgentTree, trace: Trace) -> None:
    branch = f"e2e/{tree.slot}"
    tree.run("git", "config", "user.name", "Wrkslots Mock Agent")
    tree.run("git", "config", "user.email", "mock-agent@example.invalid")
    tree.write(f"{tree.slot}.txt", f"work for {tree.slot}\n")
    tree.run("git", "add", f"{tree.slot}.txt")
    tree.run("git", "commit", "-m", f"work {tree.slot}")
    tree.run("git", "push", "-u", "origin", branch)
    _git(project.repository, "fetch", "origin", branch, env=project.environment, trace=trace)
    _git(
        project.repository,
        "merge",
        "--no-ff",
        f"origin/{branch}",
        "-m",
        f"land {tree.slot}",
        env=project.environment,
        trace=trace,
    )
    _git(project.repository, "push", "origin", "main", env=project.environment, trace=trace)
    tree.run("git", "fetch", "origin", "main")


def _finish(tree: AgentTree) -> None:
    tree.wrkslots(
        "finish",
        tree.slot,
        "--agent",
        tree.agent,
        "--owner-pid",
        str(tree.info["engine_pid"]),
        "--expected-generation",
        "1",
        "--validation",
        "wrkslots e2e: pass",
    )


def _remove(project: TestProject, slot: str, trace: Trace, expected: int | Sequence[int] = 0) -> subprocess.CompletedProcess[str]:
    return _cli(
        project,
        "remove",
        slot,
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        expected=expected,
        trace=trace,
    )


def _state(project: TestProject) -> dict[str, object]:
    path = project.root / "worktrees" / f"ACTIVE.{MACHINE}.json"
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise HarnessFailure(f"active state is not an object: {path}")
    return value


def _record_owner_cgroup_ended(project: TestProject, slot: str) -> None:
    program = """
import dataclasses
import sys
from wrkslots import cli

root, machine, slot = sys.argv[1:]
config = cli._load_config(root, machine)
state = cli._load_active(config)
record = cli._find_record(state, slot)
if record.owner is None:
    raise SystemExit(f"slot {slot} has no recorded owner")
owner = dataclasses.replace(
    record.owner,
    cgroup_path=f"/wrkslots-e2e-ended/{slot}",
)
updated = dataclasses.replace(record, owner=owner)
cli._write_active_state(
    config,
    cli._replace_record(state, updated),
    action="test-owner-cgroup-ended",
    slot=slot,
)
"""
    _run(
        [sys.executable, "-c", program, str(project.root), MACHINE, slot],
        cwd=project.root,
        env=project.environment,
    )


def _assert_present(project: TestProject, slot: str) -> None:
    slots = _state(project).get("slots")
    if not isinstance(slots, list) or slot not in {item.get("slot") for item in slots if isinstance(item, dict)}:
        raise HarnessFailure(f"slot {slot} is absent from active state")
    if not (project.root / "worktrees" / "slots" / slot / "product").is_dir():
        raise HarnessFailure(f"slot {slot} lost its checkout path")


def _assert_removed(project: TestProject, slot: str) -> None:
    slots = _state(project).get("slots")
    if not isinstance(slots, list) or slot in {item.get("slot") for item in slots if isinstance(item, dict)}:
        raise HarnessFailure(f"slot {slot} remains active after removal")
    if (project.root / "worktrees" / "slots" / slot).exists():
        raise HarnessFailure(f"slot {slot} path remains after removal")
    registered = _git(
        project.repository,
        "worktree",
        "list",
        "--porcelain",
        env=project.environment,
    ).stdout
    if f"/worktrees/slots/{slot}/" in registered:
        raise HarnessFailure(f"slot {slot} remains registered with Git")


def _happy_path(base: Path, trace: Trace) -> None:
    project = _make_project(base, trace)
    _create_unbound(project, "happy", "codex-happy", trace)
    tree = AgentTree(project, "happy", "codex-happy", trace)
    try:
        _adopt(tree)
        _do_and_land_work(project, tree, trace)
        _finish(tree)
        tree.stop()
        time.sleep(2.1)
        removal = _remove(project, "happy", trace, expected=(0, 3))
        if removal.returncode == 3:
            if "remains in recorded owner cgroup" not in removal.stderr:
                raise HarnessFailure(
                    f"happy-path removal refused for an unexpected reason: {removal.stderr}"
                )
            _assert_present(project, "happy")
            _record_owner_cgroup_ended(project, "happy")
            _remove(project, "happy", trace)
        _assert_removed(project, "happy")
    finally:
        tree.terminate_tree()


def _forgotten_clean(base: Path, trace: Trace) -> None:
    project = _make_project(base, trace, ttl_seconds=1)
    _create_unbound(project, "forgotten", "codex-forgotten", trace)
    tree = AgentTree(project, "forgotten", "codex-forgotten", trace)
    try:
        _adopt(tree)
        _do_and_land_work(project, tree, trace)
        _finish(tree)
        tree.stop()
        time.sleep(1.1)
        status = _cli(project, "status", "--format", "json", trace=trace)
        value = json.loads(status.stdout)
        rows = value.get("active") if isinstance(value, dict) else None
        if not isinstance(rows, list) or not rows or rows[0].get("heartbeat_expired") is not True:
            raise HarnessFailure("forgotten clean slot was not diagnosed as heartbeat-expired")
        _assert_present(project, "forgotten")
    finally:
        tree.terminate_tree()


def _abandoned_work(base: Path, trace: Trace, *, unpublished_commit: bool) -> None:
    project = _make_project(base, trace, ttl_seconds=1)
    slot = "unpublished" if unpublished_commit else "dirty"
    agent = f"codex-{slot}"
    _create_unbound(project, slot, agent, trace)
    tree = AgentTree(project, slot, agent, trace)
    try:
        _adopt(tree)
        tree.run("git", "config", "user.name", "Wrkslots Mock Agent")
        tree.run("git", "config", "user.email", "mock-agent@example.invalid")
        tree.write("unfinished.txt", "unfinished\n")
        if unpublished_commit:
            tree.run("git", "add", "unfinished.txt")
            tree.run("git", "commit", "-m", "unpublished work")
            tree.wrkslots(
                "finish",
                slot,
                "--agent",
                agent,
                "--owner-pid",
                str(tree.info["engine_pid"]),
                "--expected-generation",
                "1",
                "--validation",
                "expected refusal",
                expected=3,
            )
        tree.kill_engine()
        time.sleep(0.1)
        tree.terminate_tree()
        time.sleep(1.1)
        _record_owner_cgroup_ended(project, slot)
        _remove(project, slot, trace)
        _assert_removed(project, slot)
        refs = _git(
            project.remote,
            "for-each-ref",
            "--format=%(refname)",
            f"refs/salvage/{MACHINE}/{slot}",
            f"refs/heads/salvage/{MACHINE}/{slot}",
            env=project.environment,
            trace=trace,
        ).stdout
        if not refs.strip():
            raise HarnessFailure(f"abandoned {slot} work was removed without remote salvage")
    finally:
        tree.terminate_tree()


def _crashed_descendant(base: Path, trace: Trace) -> None:
    project = _make_project(base, trace)
    _create_unbound(project, "descendant", "codex-descendant", trace)
    tree = AgentTree(project, "descendant", "codex-descendant", trace)
    try:
        _adopt(tree)
        _do_and_land_work(project, tree, trace)
        _finish(tree)
        tree.kill_engine()
        time.sleep(0.1)
        refused = _remove(project, "descendant", trace, expected=3)
        if "process" not in refused.stderr.lower() and "use" not in refused.stderr.lower():
            raise HarnessFailure("live descendant refusal did not report process use")
        _assert_present(project, "descendant")
        tree.terminate_tree()
    finally:
        tree.terminate_tree()


def _worker_result(result: Path, document: dict[str, object], code: int) -> int:
    """The worker's one answer, or one line naming why it couldn't write it."""
    try:
        result.write_text(json.dumps(document) + "\n", encoding="utf-8")
    except OSError as error:
        _write(2, f"wrkslots-e2e: cannot write the worker result {result}: {error}\n")
        return 1
    return code


def _worker(project_root: Path, slot: str, agent: str, seconds: float, result: Path) -> int:
    environment = _environment()
    project = TestProject(
        root=project_root,
        repository=project_root / "product",
        remote=project_root.parent / "product.git",
        environment=environment,
    )
    go = project_root / "worker-go"
    tree: AgentTree | None = None
    try:
        # The trace goes inside too, since a result with no file
        # name raises ValueError here rather than tracing back
        # past the handler that writes the worker's answer.
        trace = Trace(result.with_suffix(".trace.jsonl"), seed=0)
        # The barrier is inside the try on purpose: a worker that
        # never got the go used to trace back before it could write
        # a result, so its parent reported a missing file instead
        # of the reason.
        deadline = time.monotonic() + 30
        while not go.exists():
            if time.monotonic() >= deadline:
                raise HarnessFailure("worker start barrier timed out")
            time.sleep(0.01)
        _create_unbound(project, slot, agent, trace)
        tree = AgentTree(project, slot, agent, trace)
        _adopt(tree)
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            tree.wrkslots(
                "heartbeat",
                slot,
                "--agent",
                agent,
                "--owner-pid",
                str(tree.info["engine_pid"]),
                "--expected-generation",
                "1",
            )
            _cli(project, "status", "--slot", slot, "--format", "json", trace=trace)
            time.sleep(0.03)
        tree.write(f"{slot}-unfinished.txt", "unfinished\n")
        tree.kill_engine()
        time.sleep(0.05)
        tree.terminate_tree()
        return _worker_result(result, {"slot": slot, "ok": True}, 0)
    except KeyboardInterrupt:
        _worker_result(result, {"slot": slot, "ok": False, "error": "interrupted"}, 130)
        raise
    except Exception as exc:  # noqa: BLE001 - worker must serialize every failure for its parent
        return _worker_result(result, {"slot": slot, "ok": False, "error": repr(exc)}, 1)
    finally:
        if tree is not None:
            tree.terminate_tree()


def _concurrent_stress(base: Path, trace: Trace, seed: int, workers: int, seconds: float) -> None:
    project = _make_project(base, trace, ttl_seconds=max(1, int(seconds) + 1))
    randomizer = random.Random(seed)
    identifiers = list(range(workers))
    randomizer.shuffle(identifiers)
    processes: list[tuple[subprocess.Popen[str], Path]] = []
    for index in identifiers:
        result = base / f"worker-{index}.json"
        process = subprocess.Popen(
            [
                sys.executable,
                str(Path(__file__).resolve()),
                "--worker-project",
                str(project.root),
                "--worker-slot",
                f"stress{index:02d}",
                "--worker-agent",
                f"codex-stress{index:02d}",
                "--worker-result",
                str(result),
                "--seconds",
                str(seconds),
            ],
            cwd=project.root,
            env=project.environment,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        processes.append((process, result))
    (project.root / "worker-go").write_text("go\n", encoding="utf-8")
    failures: list[str] = []
    for process, result in processes:
        try:
            stdout, stderr = process.communicate(timeout=max(60, seconds * 5 + 30))
        except subprocess.TimeoutExpired:
            process.kill()
            stdout, stderr = process.communicate(timeout=10)
            failures.append(f"worker {process.pid} timed out: {stdout} {stderr}")
            continue
        trace.add(
            "worker-exit",
            pid=process.pid,
            returncode=process.returncode,
            stdout=stdout,
            stderr=stderr,
        )
        try:
            value = json.loads(result.read_text(encoding="utf-8"))
        except (FileNotFoundError, json.JSONDecodeError) as exc:
            failures.append(f"worker {process.pid} has no result: {exc}; {stdout} {stderr}")
            continue
        if process.returncode != 0 or value.get("ok") is not True:
            failures.append(f"worker {process.pid} failed: {value}; {stdout} {stderr}")
    if failures:
        raise HarnessFailure("\n".join(failures))
    slots = _state(project).get("slots")
    if not isinstance(slots, list) or len(slots) != workers:
        raise HarnessFailure(f"stress run recorded {len(slots) if isinstance(slots, list) else 'invalid'} slots, expected {workers}")
    names = [item.get("slot") for item in slots if isinstance(item, dict)]
    if len(names) != len(set(names)):
        raise HarnessFailure(f"stress run recorded duplicate slots: {names}")
    for name in names:
        if not isinstance(name, str):
            raise HarnessFailure("stress run recorded a non-string slot name")
        _assert_present(project, name)
    _cli(project, "status", "--all-machines", "--format", "json", trace=trace)


DEFAULT_SEED = 1
DEFAULT_WORKERS = 4
DEFAULT_SECONDS = 20.0
# Bounds the harness owns, not the product's. A worker is a real
# coordinator with an imaged slot, and the active time is compressed
# on purpose, so 256 and a day sit well past any soak somebody runs
# by hand while keeping a mistyped line from asking the host for a
# hundred thousand slots or a worker that never ends. The seed goes
# into a directory name beside the trace, which is why it stops at
# the signed 64-bit range instead of Python's digit limit.
MAX_WORKERS = 256
MAX_SECONDS = 86400.0
_SEED_RANGE = (-(2**63), 2**63 - 1)
_VALUE_OPTIONS = (
    "--seed", "--workers", "--seconds",
    "--worker-project", "--worker-slot", "--worker-agent", "--worker-result",
)
_WORKER_OPTIONS = ("--worker-project", "--worker-slot", "--worker-agent", "--worker-result")
_SECONDS = r"[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?"

_HELP = """usage: e2e_stress.py [--seed N] [--workers N] [--seconds S] [--keep] [--json]
       e2e_stress.py --help

Exercise wrkslots with real Git worktrees, process trees, crashes,
and contention, in a temporary project that the harness makes and,
on a clean pass, removes. The gated case in test_e2e_stress.py runs
seed 7 with two workers; running it by hand is the soak.

  --seed N     the deterministic stress ordering, in the signed
               64-bit range (default 1)
  --workers N  concurrent coordinators, from 1 to 256 (default 4)
  --seconds S  compressed active time per stress worker, from 0 to
               86400 (default 20). Plain decimal, with an exponent
               allowed because the parent hands each worker
               str(seconds) and that spelling has to come back
  --keep       retain the temporary project after success
  --json       answer with one wrkslots-e2e/v1 document instead of
               the text line

The whole line is judged before anything is made. That matters most
for the internal worker line (--worker-project, --worker-slot,
--worker-agent and --worker-result, beside --seconds), which only
the harness itself spells: half of it used to run the whole suite,
because only --worker-project switched the mode, and a worker took
negative or NaN seconds and suite options nobody judged it on.
NaN and infinite seconds refuse on both lines, where the one
comparison main() made let them through.

Scenarios whose act is killing an engine pid read from a record
with no identity proof stay skipped until they're reworked
(#2918 agent-utils-tests-signal-only-proven-spawn), the concurrent
stress among them, so --workers and --seconds shape the trace today
and the workers again once those scenarios return. The document
names what passed, what was skipped, what an interrupt left unrun
and every failure, however the run ended, because a pass that
doesn't say what it didn't run isn't much evidence. An interrupt
in one detach doesn't stop teardown at that project, since the
remaining projects still get their attempt and the mount check
judges what was left. A loop device that's still detaching gets
the remaining attempts even over a clean mount table, since
slotimage waits for it only outside a coordinator box. An unmount
that failed, a device or server that's still holding an image at
the end, or mounts left under the root retain it and name the
trouble.

Exit codes: 0 when every scenario that ran passed and the root was
kept or removed cleanly, 1 for a scenario, teardown or host
failure, 2 for a command line this harness doesn't take or an
answer it couldn't write, and 130 for an interrupt.

Examples:
  python3 py/wrkslots/tests/e2e_stress.py --seed 1 --workers 8 --seconds 20
  python3 py/wrkslots/tests/e2e_stress.py --seed 7 --keep --json
"""


class _UsageError(ValueError):
    pass


@dataclass(frozen=True)
class _Options:
    seed: int
    workers: int
    seconds: float
    keep: bool
    as_json: bool
    worker: tuple[Path, str, str, Path] | None


def _displayed(word: str) -> str:
    text = repr(word)
    return text if len(text) <= 120 else text[:117] + "..."


def _wants_json(words: Sequence[str]) -> bool:
    """Whether an exact --json stands as a flag, not as somebody's value."""
    index = 0
    while index < len(words):
        word = words[index]
        if word == "--json":
            return True
        name = word.partition("=")[0]
        index += 2 if name in _VALUE_OPTIONS and "=" not in word else 1
    return False


def _seed(raw: str) -> int:
    if re.fullmatch(r"-?[0-9]+", raw) is None:
        raise _UsageError(f"--seed must be plain decimal digits, not {_displayed(raw)}")
    # Leading zeros aren't digits of the value, so a long run of
    # them is still the small number it spells.
    digits = raw.lstrip("-").lstrip("0") or "0"
    if len(digits) > 19:
        raise _UsageError("--seed is outside the signed 64-bit range")
    value = int(("-" if raw.startswith("-") else "") + digits)
    if not _SEED_RANGE[0] <= value <= _SEED_RANGE[1]:
        raise _UsageError("--seed is outside the signed 64-bit range")
    return value


def _workers(raw: str) -> int:
    if re.fullmatch(r"-[0-9]+", raw):
        raise _UsageError("--workers must be positive")
    if re.fullmatch(r"[0-9]+", raw) is None:
        raise _UsageError(f"--workers must be plain decimal digits, not {_displayed(raw)}")
    digits = raw.lstrip("0") or "0"
    if len(digits) > 3 or int(digits) > MAX_WORKERS:
        raise _UsageError(f"--workers may be at most {MAX_WORKERS}")
    if int(digits) < 1:
        raise _UsageError("--workers must be positive")
    return int(digits)


def _seconds(raw: str) -> float:
    if re.fullmatch("-" + _SECONDS, raw):
        raise _UsageError("--seconds may not be negative")
    if re.fullmatch(_SECONDS, raw) is None:
        raise _UsageError(f"--seconds must be a plain decimal, not {_displayed(raw)}")
    value = float(raw)
    if not math.isfinite(value) or value > MAX_SECONDS:
        raise _UsageError(f"--seconds may be at most {MAX_SECONDS:g}")
    return value


def _parse(words: Sequence[str]) -> _Options:
    """The whole line, suite or worker, judged before anything is made."""
    values: dict[str, str] = {}
    flags: set[str] = set()
    index = 0
    while index < len(words):
        word = words[index]
        if word in ("-h", "--help"):
            raise _UsageError("help takes no other arguments")
        if word in ("--keep", "--json"):
            if word in flags:
                raise _UsageError(f"{word} was given more than once")
            flags.add(word)
            index += 1
            continue
        name, separator, value = word.partition("=")
        if name in ("--keep", "--json"):
            raise _UsageError(f"{name} takes no value")
        if name not in _VALUE_OPTIONS:
            raise _UsageError(f"this harness doesn't take {_displayed(word)}")
        if name in values:
            raise _UsageError(f"{name} was given more than once")
        if separator:
            index += 1
        elif index + 1 < len(words):
            value = words[index + 1]
            index += 2
        else:
            raise _UsageError(f"{name} needs a value")
        values[name] = value
    seconds = _seconds(values.get("--seconds", str(DEFAULT_SECONDS)))
    if any(name in values for name in _WORKER_OPTIONS):
        missing = [name for name in _WORKER_OPTIONS if name not in values]
        if missing:
            raise _UsageError(
                f"the worker line needs {' and '.join(missing)}; "
                "half of it isn't a suite"
            )
        for name in ("--seed", "--workers", "--keep", "--json"):
            if name in values or name in flags:
                raise _UsageError(f"{name} isn't part of the worker line")
        for name in _WORKER_OPTIONS:
            if not values[name] or "\0" in values[name]:
                raise _UsageError(f"{name} needs a value that isn't empty")
        if not Path(values["--worker-result"]).name:
            # "/" and "." have no name to build the trace path
            # from, and neither is a file a result can go in.
            raise _UsageError("--worker-result needs a file name")
        return _Options(
            seed=DEFAULT_SEED, workers=DEFAULT_WORKERS, seconds=seconds,
            keep=False, as_json=False,
            worker=(
                Path(values["--worker-project"]), values["--worker-slot"],
                values["--worker-agent"], Path(values["--worker-result"]),
            ),
        )
    return _Options(
        seed=_seed(values.get("--seed", str(DEFAULT_SEED))),
        workers=_workers(values.get("--workers", str(DEFAULT_WORKERS))),
        seconds=seconds,
        keep="--keep" in flags,
        as_json="--json" in flags,
        worker=None,
    )


def _shown(value: object) -> object:
    """Strings with each lone surrogate spelled out, recursively.

    A path that isn't UTF-8 arrives surrogateescaped, which no strict
    JSON caller can read back. Valid text is unchanged.
    """
    if isinstance(value, str):
        return "".join(
            f"\\u{ord(c):04x}" if 0xD800 <= ord(c) <= 0xDFFF else c for c in value
        )
    if isinstance(value, dict):
        return {key: _shown(item) for key, item in value.items()}
    if isinstance(value, list):
        return [_shown(item) for item in value]
    return value


def _write(fd: int, text: str) -> OSError | None:
    data = text.encode("utf-8", "backslashreplace")
    while data:
        try:
            written = os.write(fd, data)
        except OSError as error:
            return error
        if written <= 0:
            return OSError("the write made no progress")
        data = data[written:]
    return None


def _stdout(text: str, what: str) -> bool:
    """The answer, checked: output that can't be written doesn't keep its exit."""
    failure = _write(1, text)
    if failure is None:
        return True
    _write(2, f"wrkslots-e2e: cannot write {what} to stdout: {failure}\n")
    return False


def _emit(document: dict[str, object], what: str) -> bool:
    return _stdout(json.dumps(_shown(document), sort_keys=True, allow_nan=False) + "\n", what)


def _fail(message: str, code: int, as_json: bool) -> int:
    if as_json and not _emit(
        {"schema": "wrkslots-e2e-error/v1", "message": message, "exit_code": code},
        "the error document",
    ):
        _write(2, f"wrkslots-e2e: {message}\n")
        return 130 if code == 130 else 2
    _write(2, f"wrkslots-e2e: {message}\n")
    return code


def _stdout_problem() -> OSError | None:
    """Why stdout couldn't take the answer, asked before the suite runs.

    A suite that mounts images shouldn't spend minutes for a line
    nobody can read. The question is whether the descriptor's access
    mode is one of the two writable ones, since an O_PATH descriptor
    reads back as read-only while access mode 3 doesn't.
    """
    try:
        flags = fcntl.fcntl(1, fcntl.F_GETFL)
    except OSError as error:
        return error
    if flags & os.O_ACCMODE not in (os.O_WRONLY, os.O_RDWR):
        return OSError(9, "Bad file descriptor")
    return None


def _temporary_root(seed: int) -> Path:
    return Path(tempfile.mkdtemp(prefix=f"wrkslots-e2e-{seed}-"))


def _detach_verdict(done: subprocess.CompletedProcess[str]) -> tuple[list[str], list[str]]:
    """The snippet's failed unmounts and residual devices, as it reported them.

    The snippet answers with one JSON document, since an exception's
    text may hold newlines of its own. A verdict this can't read — an import
    that died, an empty answer at any exit code — is a failed detach
    with whatever the snippet said, never a clean one, and so is a
    non-zero exit whose document claims nothing went wrong.
    """
    try:
        value = json.loads(done.stdout)
    except ValueError:
        value = None
    if (
        isinstance(value, dict)
        and set(value) == {"failed", "residuals"}
        and all(
            isinstance(value[key], list)
            and all(isinstance(item, str) for item in value[key])
            for key in value
        )
    ):
        failed = list(value["failed"])
        residuals = list(value["residuals"])
        if done.returncode == 0 or failed or residuals:
            return failed, residuals
    detail = " ".join(
        part for part in (done.stdout.strip(), done.stderr.strip()) if part
    )
    if not detail:
        detail = f"no verdict, exit {done.returncode}"
    return [f"detach snippet: {detail}"], []


def _detach_project_images(project_root: Path, trace: Trace) -> list[str]:
    """Unmount every slot image of one project through wrkslots (#2048).

    Hand umounts and deleting mounted image files strand loop
    devices; `wrkslots image unmount` proves the slot unused,
    releases copies in other namespaces, and is idempotent.
    Returns one problem string per thing that still stood at the
    end: an unmount that failed, a loop device or a fuse2fs server
    that provably still holds an image, or mounts left under the
    project. A bound loop device nobody can identify stays
    invisible to `still_attached`, so silence here isn't quite a
    proof that every device let go.

    The snippet's verdict is primary and this process's mount
    table gets only a second opinion. A table can look clean while
    the snippet failed — a copy or the device outlived the mount
    here, the image was never visible here, or the table itself
    couldn't be read, which `_mount_points_under` answers as no
    mounts for callers that rely on it — and none of those makes
    the image safe to delete.
    """
    images = project_root / "worktrees" / "slot-images"
    slots: list[tuple[str, str]] = []
    if images.is_dir():
        slots = [
            (type_dir.name, slot_dir.name)
            for type_dir in sorted(images.iterdir()) if type_dir.is_dir()
            for slot_dir in sorted(type_dir.iterdir()) if slot_dir.is_dir()
        ]
    if not slots:
        # No images to detach isn't proof nothing's mounted here.
        mounted = _mount_points_under(project_root)
        if mounted:
            return ["mounts remain under the project: " + ", ".join(mounted)]
        return []
    # One snippet process for every slot: each wrkslots CLI call
    # remounts the other slots on startup, so per-slot commands
    # can never leave all slots unmounted at once. The library
    # unmount in a single process has no such side effect.
    program = """
import json
import sys
from pathlib import Path
from wrkslots import slotimage
root = Path(sys.argv[1])
failed = []
residuals = []
for slot_type, slot in [tuple(x.split(":", 1)) for x in sys.argv[2:]]:
    img_dir = root / "worktrees" / "slot-images" / slot_type / slot
    for image, mount in (
        (img_dir / "slot.img", root / "worktrees" / "slots" / slot),
        (img_dir / "state.img", img_dir / "state"),
    ):
        try:
            # unmount answers [] for an image that isn't mounted
            # there, so its residual list alone can't see a device
            # or a fuse2fs server an earlier detach left holding
            # the file. Ask what's held now, every attempt, since
            # a later attempt then can't hide an earlier residual
            # and one that really cleared doesn't stay reported.
            held = sorted(
                set(slotimage.unmount(image, mount))
                | {item.label for item in slotimage.still_attached(image)}
            )
            servers = slotimage.fuse_servers(image)
        except Exception as exc:
            failed.append(f"{slot_type}/{slot}: {image.name}: {exc}")
        else:
            if held:
                residuals.append(
                    f"{slot_type}/{slot}: {image.name}: "
                    f"loop devices still hold it: {', '.join(held)}"
                )
            if servers:
                residuals.append(
                    f"{slot_type}/{slot}: {image.name}: fuse2fs processes "
                    f"still serve it: {', '.join(map(str, servers))}"
                )
print(json.dumps({"failed": failed, "residuals": residuals}))
raise SystemExit(1 if failed or residuals else 0)
"""
    # A just-exited worker's grandchildren can hold a slot for
    # a few seconds, so mounts that remain earn another attempt,
    # and so does a residual with no failed unmount beside it.
    # Slotimage waits for a released device to clear only outside
    # a coordinator box, and its relocate gives the same question
    # five seconds because the detach is asynchronous, so an
    # immediate residual isn't a verdict yet. Retrying one is
    # cheap, since the next attempt finds the image absent and asks
    # the two questions again. A failed unmount over a clean table
    # still ends the attempts with the snippet's answer standing,
    # because some of those failures arrive only after unmount has
    # already waited two minutes for a server.
    residuals: list[str] = []
    failed: list[str] = []
    remaining: list[str] = []
    for attempt in range(6):
        done = _run(
            [sys.executable, "-c", program, str(project_root),
             *[f"{t}:{s}" for t, s in slots]],
            cwd=project_root, env=_environment(),
            expected=(0, 1), trace=trace, timeout=600,
        )
        # The last attempt judges both kinds, because the retries
        # are what clear a transient holder and the snippet asks
        # what still holds each image every time it runs.
        failed, residuals = _detach_verdict(done)
        remaining = _mount_points_under(project_root)
        if not remaining and not (residuals and not failed):
            break
        if attempt < 5:
            time.sleep(2)
    problems = failed + residuals
    if remaining:
        problems.append("mounts remain under the project: " + ", ".join(remaining))
    return problems


def _mount_points_under(root: Path) -> list[str]:
    """Mount points at or under ``root`` per this process's mount table."""
    points: list[str] = []
    try:
        lines = Path("/proc/self/mountinfo").read_text(
            encoding="utf-8").splitlines()
    except OSError:
        return points
    prefix = str(root) + "/"
    for line in lines:
        fields = line.split(" - ", 1)[0].split()
        if len(fields) >= 5:
            point = fields[4].replace("\\040", " ")
            if point == str(root) or point.startswith(prefix):
                points.append(point)
    return sorted(points)


def _teardown(root: Path, trace: Trace) -> tuple[list[str], bool]:
    """Detach every scenario's images, whatever else happened (#2048).

    Returns one problem per thing teardown couldn't prove and whether
    an interrupt landed here. Nothing raises: an unmount census that
    times out is a failure the report names, not a traceback that
    loses the scenarios' own verdicts, and the mount check still
    runs afterwards because it's what keeps the root from being
    deleted under a live mount.

    Each step answers for itself, which is also what a second
    interrupt meets. A Ctrl-C during one detach records that project
    and moves on to the remaining ones, without retrying the unmount
    the operator just escaped, and a Ctrl-C in the listing or in the
    mount check is recorded the same way rather than raising past
    the suite's document. An operator who interrupts every step
    still walks teardown to its end, with every step named.
    """
    failures: list[str] = []
    interrupted = False
    scenario_dirs: list[Path] = []
    try:
        scenario_dirs = sorted(root.iterdir())
    except KeyboardInterrupt:
        interrupted = True
        failures.append(f"teardown: interrupted listing {root}")
    except Exception as error:  # noqa: BLE001 - teardown reports, never raises
        failures.append(f"teardown: cannot list {root}: {error}")
    for scenario_dir in scenario_dirs:
        try:
            project_dir = scenario_dir / "project"
            if not project_dir.is_dir():
                continue
            problems = _detach_project_images(project_dir, trace)
        except KeyboardInterrupt:
            # The mount check below judges what this project left.
            interrupted = True
            failures.append(f"teardown {scenario_dir.name}: interrupted")
            continue
        except Exception as error:  # noqa: BLE001 - teardown reports, never raises
            failures.append(f"teardown {scenario_dir.name}: {error}")
            continue
        failures.extend(f"teardown {scenario_dir.name}: {problem}" for problem in problems)
    try:
        remaining = _mount_points_under(root)
    except KeyboardInterrupt:
        interrupted = True
        failures.append("teardown: mount check interrupted")
    except Exception as error:  # noqa: BLE001 - teardown reports, never raises
        # A mount table that isn't UTF-8 reaches this, beside any
        # interrupted read: unproven isn't clean, so the root stays.
        failures.append(f"teardown: cannot check mounts under {root}: {error}")
    else:
        if remaining:
            failures.append(
                "teardown: mounts remain under scratch root: " + ", ".join(remaining)
            )
    return failures, interrupted


def _suite(options: _Options) -> int:
    try:
        root = _temporary_root(options.seed)
    except OSError as error:
        return _fail(f"cannot make the temporary project: {error}", 1, options.as_json)
    trace = Trace(root / "trace.jsonl", options.seed)
    passed: list[str] = []
    failures: list[str] = []
    interrupted = False

    def note(event: str, **fields: object) -> None:
        try:
            trace.add(event, **fields)
        except OSError as error:
            if not any(failure.startswith("trace:") for failure in failures):
                failures.append(f"trace: cannot write {root / 'trace.jsonl'}: {error}")

    scenarios: tuple[tuple[str, Callable[[], None]], ...] = (
        ("happy", lambda: _happy_path(root / "happy", trace)),
        ("forgotten-clean", lambda: _forgotten_clean(root / "forgotten", trace)),
        (
            "dirty-death",
            lambda: _abandoned_work(root / "dirty", trace, unpublished_commit=False),
        ),
        (
            "unpublished-death",
            lambda: _abandoned_work(root / "unpublished", trace, unpublished_commit=True),
        ),
        ("crashed-descendant", lambda: _crashed_descendant(root / "descendant", trace)),
        (
            "concurrent-stress",
            lambda: _concurrent_stress(
                root / "stress", trace, options.seed, options.workers, options.seconds
            ),
        ),
    )
    # Scenarios whose act is killing an engine pid read from a
    # record with no identity proof: skipped until reworked
    # to proven-spawn signaling (#2918).
    skipped_scenarios = {
        "dirty-death",
        "unpublished-death",
        "crashed-descendant",
        "concurrent-stress",
    }
    # The roster is known before anything runs. `skipped` is the
    # policy above, so it's the same four names however the run ends,
    # and `not_run` starts as every runnable scenario and loses one
    # as the suite starts it. A scenario that started appears in
    # neither: it passed, or a failure line names it, an interrupt
    # inside it included.
    skipped = [name for name, _ in scenarios if name in skipped_scenarios]
    not_run = [name for name, _ in scenarios if name not in skipped_scenarios]
    try:
        note(
            "suite-start", root=str(root),
            workers=options.workers, seconds=options.seconds,
        )
        for name, scenario in scenarios:
            if name in skipped_scenarios:
                note(
                    "scenario-skip",
                    name=name,
                    reason="agent-utils-2918: signals a bare pid (temporary until reworked)",
                )
                continue
            not_run.remove(name)
            try:
                note("scenario-start", name=name)
                scenario()
            except KeyboardInterrupt:
                # Teardown below still detaches what this scenario
                # mounted; an interrupt used to leave it all mounted.
                interrupted = True
                failures.append(f"{name}: interrupted")
                note("scenario-fail", name=name, error="interrupted")
                break
            except Exception as exc:  # noqa: BLE001 - continue to collect independent findings
                failures.append(f"{name}: {exc}")
                note("scenario-fail", name=name, error=repr(exc))
            else:
                passed.append(name)
                note("scenario-pass", name=name)
    except KeyboardInterrupt:
        # A trace note is where this lands, before, between or after
        # the scenarios. It used to raise straight to main(), which
        # skipped teardown and answered with a bare error document.
        interrupted = True
        failures.append("suite: interrupted")
    teardown_failures, teardown_interrupted = _teardown(root, trace)
    failures.extend(teardown_failures)
    interrupted = interrupted or teardown_interrupted
    try:
        if failures:
            note("suite-fail", failures=failures)
        else:
            note("suite-pass")
            # That note may be the first write a full disk refuses,
            # and a failure its own root doesn't survive isn't one.
            if not failures and not options.keep:
                try:
                    shutil.rmtree(root)
                except KeyboardInterrupt:
                    interrupted = True
                    failures.append(f"teardown: interrupted while removing {root}")
                except OSError as error:
                    failures.append(f"teardown: cannot remove {root}: {error}")
                    note("suite-fail", failures=failures)
    except KeyboardInterrupt:
        interrupted = True
        failures.append("suite: interrupted")
    code = 130 if interrupted else 1 if failures else 0
    # The text spelling doesn't move: the gated case greps the pass
    # line, and a failure has always named the retained root and one
    # failure per line on stderr.
    text = ""
    if failures:
        text = (
            f"wrkslots e2e FAILED; seed={options.seed} retained={root}:\n- "
            + "\n- ".join(failures) + "\n"
        )
    elif options.keep:
        text = f"wrkslots e2e passed; seed={options.seed} retained={root}\n"
    else:
        text = f"wrkslots e2e passed; seed={options.seed}\n"
    if options.as_json:
        if failures:
            _write(2, text)
        document: dict[str, object] = {
            "schema": "wrkslots-e2e/v1",
            "ok": code == 0,
            "exit_code": code,
            "seed": options.seed,
            "workers": options.workers,
            "seconds": options.seconds,
            "passed": passed,
            "skipped": skipped,
            "not_run": not_run,
            "failures": failures,
            "root": str(root),
            "retained": root.exists(),
        }
        if not _emit(document, "the suite result"):
            if root.exists():
                _write(2, f"wrkslots-e2e: retained={root}\n")
            return 130 if interrupted else 2
        return code
    if failures:
        _write(2, text)
        return code
    if _stdout(text, "the suite result"):
        return 0
    if root.exists():
        _write(2, f"wrkslots-e2e: retained={root}\n")
    return 2


def main(argv: Sequence[str] | None = None) -> int:
    words = list(sys.argv[1:] if argv is None else argv)
    try:
        if words in (["-h"], ["--help"]):
            return 0 if _stdout(_HELP, "the help") else 2
        try:
            options = _parse(words)
        except _UsageError as error:
            code = _fail(str(error), 2, _wants_json(words))
            _write(
                2,
                "usage: e2e_stress.py [--seed N] [--workers N] [--seconds S] "
                "[--keep] [--json] | --help\n",
            )
            return code
        if options.worker is not None:
            project, slot, agent, result = options.worker
            return _worker(project, slot, agent, options.seconds, result)
        problem = _stdout_problem()
        if problem is not None:
            _write(2, f"wrkslots-e2e: cannot write the answer to stdout: {problem}\n")
            return 2
        return _suite(options)
    except KeyboardInterrupt:
        # 130 wherever it arrived, the prologue included, and even
        # when the document itself can't be written. A worker has
        # already written its own result by the time it gets here.
        _fail("the harness was interrupted", 130, _wants_json(words))
        return 130

if __name__ == "__main__":
    raise SystemExit(main())
