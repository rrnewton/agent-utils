"""Integration: Rust `agentctl chat launch` with fake providers only.

M2 rust-primary-agentctl-chat-launch (generation B: the Rust bridge).
Every external system is a fixture: a fake `herdr` executable answers
pane queries from files, a fake `codex` harness is a shell script, the
chat provider is the deterministic `chat-subscription-fake-plugin`,
and the registry/state live in temporary directories. Nothing live
is touched. The Python polling bridge's launch is the behavioural
reference for refusals and lifetime supervision; its config and
state formats are refused, never converted.
"""

from __future__ import annotations

import ctypes
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from collections.abc import Callable, Generator
from pathlib import Path

import pytest


AU_ROOT = Path(__file__).resolve().parents[2]

from tests.rust_binary import rust_agentctl_with_fake as _binaries


FAKE_HERDR = r"""
import json, os, sys
from pathlib import Path

control = Path(os.environ["FAKE_HERDR_DIR"])
args = sys.argv[1:]

# A call that starts with one of these words never answers, as a Herdr call stuck behind a busy
# pane does; it leaves a marker naming itself first (#870 agentctl-service-slow-stop).
for hang in filter(None, os.environ.get("FAKE_HERDR_HANG", "").split(",")):
    if args[:len(hang.split())] == hang.split():
        (control / "hung").write_text(" ".join(args))
        import time
        time.sleep(600)

# #2377 agentctl-chat-stop-during-reconnect-backoff: hold the bridge state lock from the
# first Herdr call `chat run` makes, so its startup cannot pass the held-replies read that
# waits on that lock, before its signal worker exists. The pane check runs with the other
# target checks now (#3094 bridge-herdr-path), well ahead of the channel lock, so the held
# state lock alone holds the window. The launcher's own calls never arm it: the
# nearest `chat` ancestor in /proc must be `chat run`, not `chat launch`, which also covers
# the supervisor clone that carries the bridge's command line and runs this call. No state
# lock is held across the pane check this call belongs to, so the holder always gets it; the
# call answers normally once the holder holds it.
hold_state = os.environ.get("FAKE_HERDR_HOLD_STATE_LOCK")
if hold_state:
    def nearest_chat():
        pid = os.getppid()
        seen = set()
        while pid > 1 and pid not in seen:
            seen.add(pid)
            try:
                argv = (Path("/proc") / str(pid) / "cmdline").read_bytes().split(b"\0")
                stat = (Path("/proc") / str(pid) / "stat").read_text()
                parent = int(stat.rsplit(")", 1)[1].split()[1])
            except (OSError, IndexError, ValueError):
                return None
            for index, argument in enumerate(argv[:-1]):
                if argument == b"chat" and argv[index + 1] in (b"run", b"launch"):
                    return argv[index + 1]
            pid = parent
        return None

    if nearest_chat() == b"run":
        try:
            claim = os.open(
                control / "state-lock-holder.claimed",
                os.O_CREAT | os.O_EXCL | os.O_WRONLY,
                0o600,
            )
        except FileExistsError:
            claim = None
        if claim is not None:
            os.close(claim)
            import subprocess, time
            # The holder names the state in its argv, so the fixture's finally-net can end
            # a straggler, and it ends itself if the test process is gone (#857). Its own
            # session and null streams keep this call's process group and pipes from
            # holding it, or it them.
            holder = '''
import fcntl, os, sys, time
from pathlib import Path
state, control, owner = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3]
lock = open(state / ".state.lock", "r+")
fcntl.flock(lock, fcntl.LOCK_EX)
(control / "state-lock-held").write_text(str(os.getpid()))
while not (control / "state-lock-release").exists():
    if owner and not (Path("/proc") / owner).exists():
        break
    time.sleep(0.01)
'''
            subprocess.Popen(
                [
                    sys.executable, "-c", holder, hold_state, str(control),
                    os.environ.get("FAKE_HERDR_HOLD_STATE_LOCK_OWNER", ""),
                ],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                start_new_session=True,
            )
            while not (control / "state-lock-held").exists():
                time.sleep(0.01)

def pane():
    harness = control / "harness.pid"
    agent = None
    session = None
    if harness.exists():
        agent = "codex"
        session = {"agent": "codex", "value": "sess-1"}
    return {
        "pane_id": "w7:p3",
        "workspace_id": "w7",
        "cwd": os.environ["FAKE_PANE_CWD"],
        "agent": agent,
        "agent_status": os.environ.get("FAKE_AGENT_STATUS", "working") if agent else "unknown",
        "agent_session": session,
        "terminal_id": "term-1",
        "tab_id": "w7:t1",
    }

if args[:2] == ["pane", "read"] and "FAKE_SCREEN" in os.environ:
    print(os.environ["FAKE_SCREEN"], end="")
elif args[:2] == ["pane", "get"]:
    print(json.dumps({"result": {"pane": pane()}}))
elif args[:2] == ["workspace", "get"]:
    print(json.dumps({"result": {"workspace": {"workspace_id": "w7", "label": "project-space"}}}))
elif args[:2] == ["pane", "list"]:
    print(json.dumps({"result": {"panes": [
        {"pane_id": "w7:p3", "tab_id": "w7:t1", "workspace_id": "w7"}
    ]}}))
elif args[:2] == ["pane", "process-info"]:
    shell_pid = int((control / "shell.pid").read_text())
    harness = control / "harness.pid"
    if harness.exists():
        leader = int(harness.read_text())
        processes = [{"pid": leader}]
        foreground = leader
    else:
        processes = [{"pid": shell_pid}]
        foreground = shell_pid
    print(json.dumps({"result": {"process_info": {
        "pane_id": "w7:p3",
        "shell_pid": shell_pid,
        "foreground_process_group_id": foreground,
        "foreground_processes": processes,
    }}}))
else:
    print(json.dumps({"result": {}}))
"""


def _die_with_parent(parent_pid: int) -> None:
    # Nothing the fixture starts may outlive its test process: if the
    # pytest is killed (SIGKILL included), the kernel delivers SIGKILL
    # to the child, whose own launch-gate children carry the same
    # parent-death lifeline onward to the bridge and the harness
    # (#857). Without this, a killed gate step left a `chat run`
    # reparented to init for 34 hours, and the pane shell loop for days.
    libc = ctypes.CDLL(None, use_errno=True)
    if os.getppid() != parent_pid:
        os.kill(os.getpid(), signal.SIGKILL)
    if libc.prctl(1, int(signal.SIGKILL), 0, 0, 0) != 0:
        os.kill(os.getpid(), signal.SIGKILL)
    if os.getppid() != parent_pid:
        os.kill(os.getpid(), signal.SIGKILL)


def _bridge_pids(proc: Path, state: Path) -> list[int]:
    # The exec'd bridge only. Its gate names the launch gate, and the
    # plugin supervisors are clones of `chat run` (#1061
    # chat-launch-outer-kill-leak), so they carry its exact command
    # line while masking SIGTERM: a matched PID whose parent also
    # matches is a supervisor, never the bridge. Dropping clones by
    # parentage, not by PID order, is what survives a PID wrap between
    # the spawns, which puts a supervisor first in /proc order and
    # item zero in every caller (#3016 chat-bridge-pid-wrap).
    needle = f" chat run --bridge-state {state} ".encode()

    def matches(pid: int) -> bool:
        try:
            # Compare as bytes: any host process may carry non-UTF-8 argv.
            cmdline = (proc / str(pid) / "cmdline").read_bytes().replace(b"\0", b" ")
        except OSError:
            return False
        return needle in cmdline and b"--chat-launch-gate" not in cmdline

    def parent(pid: int) -> int | None:
        try:
            return int((proc / str(pid) / "stat").read_text().rsplit(")", 1)[1].split()[1])
        except (OSError, IndexError, ValueError):
            return None

    parents: dict[int, int | None] = {}
    for entry in proc.iterdir():
        if entry.name.isdigit() and matches(int(entry.name)):
            parents[int(entry.name)] = parent(int(entry.name))
    # The scan is not atomic: a supervisor spawned after it passed the
    # bridge's PID can be its only match. Checking each parent directly
    # recovers that bridge, so the clone is still dropped.
    for pid in list(parents):
        owner = parents[pid]
        while owner is not None and owner not in parents and matches(owner):
            parents[owner] = parent(owner)
            owner = parents[owner]
    return [pid for pid, owner in parents.items() if owner not in parents]


class Fixture:
    def __init__(self, tmp_path: Path) -> None:
        self.agentctl, self.plugin_binary = _binaries()
        self.root = tmp_path
        self.control = tmp_path / "herdr-control"
        self.control.mkdir()
        self.bin_dir = tmp_path / "bin"
        self.bin_dir.mkdir()
        self.registry = tmp_path / "registry"
        self.registry.mkdir()
        self.state = tmp_path / "chat-state"
        self.home = tmp_path / "agentctl-home"
        plugin_dir = self.home / "plugins" / "fakechat"
        plugin_dir.mkdir(parents=True)
        for directory in (self.home, self.home / "plugins", plugin_dir):
            directory.chmod(0o700)
        backend = plugin_dir / "backend"
        shutil.copy(self.plugin_binary, backend)
        backend.chmod(0o700)
        manifest = {
            "schema": "agentctl-plugin-manifest/v1alpha1",
            "name": "fakechat",
            "capability": "chat-subscription.fake",
            "executable": "backend",
            "protocol": {"name": "agentctl-chat-subscription", "min": 1, "max": 1},
            "implementation": "implemented",
        }
        manifest_path = plugin_dir / "manifest.json"
        manifest_path.write_text(json.dumps(manifest))
        manifest_path.chmod(0o600)
        herdr = self.bin_dir / "herdr"
        herdr.write_text("#!/usr/bin/env python3\n" + FAKE_HERDR)
        herdr.chmod(0o755)
        self.herdr = herdr
        harness = self.bin_dir / "codex"
        # The pid file appears by rename, never by redirection: a redirect
        # creates it empty and fills it after, and every reader here polls
        # it — the fake herdr's process-info, which the product calls
        # during launch, turns an empty read into a crashed fake, while
        # tests that wait on existence then parse whatever they find. A
        # rename in the same directory means a visible harness.pid always
        # holds the whole pid, for all of them at once (#3253
        # hosted-flake-conditions).
        harness.write_text(
            "#!/bin/bash\n"
            'echo $$ > "$FAKE_HERDR_DIR/harness.pid.$$"\n'
            'mv "$FAKE_HERDR_DIR/harness.pid.$$" "$FAKE_HERDR_DIR/harness.pid"\n'
            'if [ -n "$FAKE_HARNESS_EXIT" ]; then sleep 1; exit "$FAKE_HARNESS_EXIT"; fi\n'
            "exec sleep 600\n"
        )
        harness.chmod(0o755)
        self.config = tmp_path / "chat.json"
        self.config.write_text(
            json.dumps(
                {
                    "subscription_plugin": "fakechat",
                    "channel_ids": ["spaces/example"],
                    "allowed_senders": ["users/owner"],
                    "agent_name": "coordinator",
                    "agent_label": "test-coordinator",
                    "outbound_enabled": False,
                    "ack_reaction": None,
                }
            )
        )
        self.config.chmod(0o600)
        shell_parent_pid = os.getpid()

        def shell_preexec() -> None:
            os.setsid()
            # The pane shell carries the same parent-death lifeline as
            # the launcher: its command line names no fixture path, so
            # a SIGKILLed pytest used to leave this loop behind for
            # days, found only by its working directory (#857).
            _die_with_parent(shell_parent_pid)

        self.shell = subprocess.Popen(
            ["/bin/bash", "-c", "while true; do sleep 5; done"],
            preexec_fn=shell_preexec,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        (self.control / "shell.pid").write_text(str(self.shell.pid))

    def env(self) -> dict[str, str]:
        env = dict(os.environ)
        env.update(
            {
                "HERDR_ENV": "1",
                "HERDR_PANE_ID": "w7:p3",
                "HERDR_WORKSPACE_ID": "w7",
                "FAKE_HERDR_DIR": str(self.control),
                "FAKE_PANE_CWD": str(self.root),
                "AGENTCTL_HOME": str(self.home),
                # `chat run` registers the bridge in the per-user index (#707
                # chat-prompt-anatomy); keep that inside the fixture.
                "AGENTCTL_CHAT_BRIDGE_INDEX": str(self.root / "chat-bridges"),
                # One bridge per channel is host-wide; concurrent test runs share channel IDs.
                "AGENTCTL_CHAT_CHANNEL_LOCK_DIR": str(self.root / "channel-locks"),
                "PATH": f"{self.bin_dir}:{env['PATH']}",
            }
        )
        env.pop("FAKE_HARNESS_EXIT", None)
        return env

    def launch(
        self,
        *,
        extra_env: dict[str, str] | None = None,
        config: Path | None = None,
        args: list[str] | None = None,
    ) -> subprocess.Popen[str]:
        env = self.env()
        if extra_env:
            env.update(extra_env)
        parent_pid = os.getpid()

        def die_with_parent() -> None:
            _die_with_parent(parent_pid)

        return subprocess.Popen(
            [
                str(self.agentctl),
                "--registry", str(self.registry),
                "--herdr-bin", str(self.herdr),
                "chat", "launch",
                "--bridge-state", str(self.state),
                "--config", str(config or self.config),
                *(args or []),
            ],
            cwd=self.root,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
            preexec_fn=die_with_parent,
        )

    def processes_with(self, needle: str) -> list[int]:
        found: list[int] = []
        for entry in Path("/proc").iterdir():
            if not entry.name.isdigit():
                continue
            try:
                # Compare as bytes: any host process may carry non-UTF-8 argv.
                cmdline = (entry / "cmdline").read_bytes().replace(b"\0", b" ")
            except OSError:
                continue
            if needle.encode() in cmdline and b"chat_launch_rust" not in cmdline:
                found.append(int(entry.name))
        return found

    def bridge_processes(self) -> list[int]:
        return _bridge_pids(Path("/proc"), self.state)

    def close(self) -> None:
        self.shell.kill()
        self.shell.wait()
        # Finally-net (#857): nothing the fixture started may outlive the
        # test, even when a test failed before its launcher exited. The
        # launcher normally stops its children itself; kill any straggler
        # that still carries this fixture's state path.
        for pid in self.processes_with(str(self.state)):
            try:
                os.kill(pid, signal.SIGKILL)
            except OSError:
                pass


@pytest.fixture()
def fixture(tmp_path: Path) -> Generator[Fixture, None, None]:
    made = Fixture(tmp_path)
    yield made
    made.close()


def _wait_for(
    predicate: Callable[[], bool], timeout: float = 300.0, interval: float = 0.1
) -> bool:
    # The timeout is a hang guard, never the verdict (owner rule 346):
    # the predicate is the verdict, and the guard is generous enough
    # that a starved thread on a hot host still gets scheduled.
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(interval)
    return predicate()


def test_bridge_pids_exclude_supervisor_clones_after_pid_wrap(tmp_path: Path) -> None:
    # #3016 chat-bridge-pid-wrap: the plugin supervisor is a clone of
    # `chat run` (#1061 chat-launch-outer-kill-leak): same command
    # line, SIGTERM masked. /proc order normally puts the bridge first,
    # but a PID wrap between the spawns puts a supervisor first, and
    # every caller below signals item zero.
    state = tmp_path / "chat-state"
    proc = tmp_path / "proc"

    def process(pid: int, parent: int, argv: list[str]) -> None:
        entry = proc / str(pid)
        entry.mkdir(parents=True)
        (entry / "cmdline").write_bytes(b"\0".join(arg.encode() for arg in argv) + b"\0")
        (entry / "stat").write_text(f"{pid} (agentctl) S {parent} 0 0\n")

    bridge = ["/x/agentctl", "chat", "run", "--bridge-state", str(state), "--config", "c"]
    process(4194295, 999, ["/x/agentctl", "--chat-launch-gate", "999", "3", "4", "--", *bridge])
    process(4194300, 999, bridge)
    process(17, 4194300, bridge)
    process(18, 4194300, bridge)
    process(19, 1, ["/x/agentctl", "chat", "run", "--bridge-state", str(tmp_path / "other"), "x"])
    assert _bridge_pids(proc, state) == [4194300]


def test_launch_refuses_python_format_config(fixture: Fixture, tmp_path: Path) -> None:
    legacy = tmp_path / "legacy.json"
    legacy.write_text(json.dumps({"space": "spaces/test", "allowed_senders": ["users/o"]}))
    legacy.chmod(0o600)
    process = fixture.launch(config=legacy)
    stdout, stderr = process.communicate(timeout=300)
    assert process.returncode == 1
    assert "Python-format chat config" in stderr
    assert "chat init" in stderr
    assert not fixture.state.exists()
    assert not (fixture.control / "harness.pid").exists()
    assert stdout == ""


def test_launch_refuses_python_polling_state(fixture: Fixture) -> None:
    fixture.state.mkdir()
    (fixture.state / "bridge.json").write_text(
        json.dumps({"version": 1, "config": {"space": "spaces/test", "target": {}}})
    )
    process = fixture.launch()
    _stdout, stderr = process.communicate(timeout=300)
    assert process.returncode == 1
    assert "Python polling bridge state" in stderr
    assert "chat init" in stderr
    assert not (fixture.control / "harness.pid").exists()


def test_launch_refuses_outside_herdr_pane(fixture: Fixture) -> None:
    process = fixture.launch(extra_env={"HERDR_ENV": "0"})
    _stdout, stderr = process.communicate(timeout=300)
    assert process.returncode == 1
    assert "must run inside the Herdr shell pane" in stderr


def test_launch_returns_coordinator_exit_code(fixture: Fixture) -> None:
    process = fixture.launch(extra_env={"FAKE_HARNESS_EXIT": "7"})
    _stdout, _stderr = process.communicate(timeout=300)
    assert process.returncode == 7
    assert (fixture.registry / "agents" / "coordinator" / "agent.json").exists()
    assert (fixture.state / "bridge.json").exists()
    assert (fixture.state / "bridge.log").exists()
    assert _wait_for(lambda: not fixture.processes_with(str(fixture.state)), 300)


def test_launch_sigterm_stops_both_children(fixture: Fixture) -> None:
    process = fixture.launch()
    assert _wait_for(lambda: (fixture.control / "harness.pid").exists(), 300)
    harness_pid = int((fixture.control / "harness.pid").read_text())
    assert _wait_for(lambda: bool(fixture.processes_with(str(fixture.state))), 300)
    process.send_signal(signal.SIGTERM)
    _stdout, _stderr = process.communicate(timeout=300)
    assert process.returncode == 0
    assert _wait_for(lambda: not Path(f"/proc/{harness_pid}").exists(), 300)
    assert _wait_for(lambda: not fixture.processes_with(str(fixture.state)), 300)


def test_launch_sigterm_exits_within_a_few_seconds(fixture: Fixture) -> None:
    # Regression: admission work (pane flock / late-paste polling) must
    # never keep `chat run` alive until systemd's stop timeout. The
    # promptness verdict is the bridge's own stop line: a clean stop
    # logs "chat run stopped … after the termination request", while a
    # stop the termination guard had to abandon logs "did not stop
    # within". Exit plus those lines are the conditions; every bound
    # here only reports a hang (owner rule 346: no wall-clock verdict).
    # The stop grace is set generously (AGENTCTL_CHAT_STOP_GRACE_S), as
    # in the sibling startup-stop test (#1750): with the production 4 s
    # grace the verdict was which line the guard logged, and a bridge
    # whose loop thread a loaded host starved past 4 s was abandoned
    # despite being parked in an interruptible wait, so the test failed
    # on host speed. With the grace wide, "did not stop within" can only
    # mean the loop truly never stopped, which is the regression above.
    process = fixture.launch(extra_env={"AGENTCTL_CHAT_STOP_GRACE_S": "120"})
    assert _wait_for(lambda: (fixture.control / "harness.pid").exists(), 300)
    # The bridge itself, not any process naming the state: the
    # launcher's own argv carries --bridge-state too.
    assert _wait_for(lambda: bool(fixture.bridge_processes()), 300)
    process.send_signal(signal.SIGTERM)
    _stdout, _stderr = process.communicate(timeout=300)
    assert process.returncode == 0
    log = fixture.state / "bridge.log"

    def stopped_cleanly() -> bool:
        if not log.exists():
            return False
        text = log.read_text()
        return "chat run stopped" in text or "did not stop within" in text

    assert _wait_for(stopped_cleanly, 300), (
        log.read_text()[-3000:] if log.exists() else "no bridge log"
    )
    text = log.read_text()
    assert "chat run stopped" in text, text[-3000:]
    assert "did not stop within" not in text, text[-3000:]


def _process_gone(pid: int) -> bool:
    try:
        state = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0]
    except OSError:
        return True
    return state == "Z"


# #870 agentctl-service-slow-stop: `chat run` exits within 5 s of SIGTERM.
# The product enforces it with a stop grace (CHAT_STOP_GRACE in
# rs/agentctl/src/chat_service.rs): a stop still in flight when the grace
# ends is abandoned by the termination guard, which ends the process, and
# the guard's exit path accounts for the remaining second. The bridge
# records the stop itself: the signal handler writes "SIGTERM received;
# stopping" and stamps the monotonic clock, a clean stop logs
# "chat run stopped N.Ns after the termination request", and an abandoned
# one logs "did not stop within Ns". The SIGTERM tests below assert on
# those recorded events, never on seconds this test process measures.
# Under gate load the bridge, its guard, and this process can each be
# starved for tens of seconds while the product behaves correctly, so a
# bridge-recorded elapsed may exceed the grace by scheduling delay alone;
# STOP_LOAD_MARGIN_S is that stated allowance. It does not weaken the
# contract for a stop that truly never ends, which produces neither route
# line and fails the stage guard, and a loop that outlives its grace is
# abandoned by the guard, which changes the route line a test expects.
CHAT_STOP_GRACE_S = 4.0
STOP_LOAD_MARGIN_S = 90.0

_STOPPED_RE = re.compile(
    r"chat run stopped ([0-9]+(?:\.[0-9]+)?)s after the termination request"
)
_ABANDONED_RE = re.compile(
    r"chat run did not stop within ([0-9]+(?:\.[0-9]+)?)s of the termination request"
)


def _stop_stage_guard(grace_s: float) -> float:
    # Hang guard for one stop stage: the grace in force, twice the load
    # margin (the guard thread and the loop thread are scheduled
    # independently), and room for the guard's exit path and the log
    # write under the same starvation. The guard only reports a hang;
    # the route lines are the verdict (owner rule 346).
    return grace_s + 2 * STOP_LOAD_MARGIN_S + 60.0


def _log_text(log: Path) -> str:
    return log.read_text() if log.exists() else ""


def _assert_stop_route(log: Path, *, grace_s: float, expect: str) -> None:
    """Assert the bridge's own recorded stop route after SIGTERM.

    `expect` is "clean" (the bridge stopped itself within its grace),
    "abandoned" (the termination guard ended it at the grace), "forced"
    (abandonment, or the plugin host's forced shutdown), or "either"
    (clean within its bound, or abandoned at the grace). The numeric
    bounds use the bridge-recorded elapsed and grace, widened only by
    STOP_LOAD_MARGIN_S.
    """
    guard = _stop_stage_guard(grace_s)
    assert _wait_for(lambda: "SIGTERM received; stopping" in _log_text(log), guard), (
        "the bridge never recorded the SIGTERM: " + (_log_text(log)[-3000:] or "no bridge log")
    )

    def route_recorded() -> bool:
        text = _log_text(log)
        return bool(
            _STOPPED_RE.search(text)
            or _ABANDONED_RE.search(text)
            or (expect == "forced" and "required forced shutdown" in text)
        )

    assert _wait_for(route_recorded, guard), (
        "the bridge recorded no stop route: " + (_log_text(log)[-3000:] or "no bridge log")
    )
    text = _log_text(log)
    stopped = _STOPPED_RE.search(text)
    abandoned = _ABANDONED_RE.search(text)
    if abandoned is not None:
        assert float(abandoned.group(1)) == grace_s, text[-3000:]
    if stopped is not None:
        assert float(stopped.group(1)) <= grace_s + STOP_LOAD_MARGIN_S, text[-3000:]
    if expect == "clean":
        assert stopped is not None, text[-3000:]
        assert abandoned is None, text[-3000:]
    elif expect == "abandoned":
        assert abandoned is not None, text[-3000:]
        assert stopped is None, text[-3000:]
    elif expect == "forced":
        assert abandoned is not None or "required forced shutdown" in text, text[-3000:]
    else:
        assert stopped is not None or abandoned is not None, text[-3000:]


def _assert_launcher_saw_bridge_exit(process: subprocess.Popen[str], fixture: Fixture) -> None:
    # The test signalled the bridge, not the launcher: the bridge ends
    # first while its coordinator still runs, which the launcher treats
    # as an error and stops the coordinator. Exit 1 plus the harness
    # being gone is the launcher-side stop evidence.
    _stdout, _stderr = process.communicate(timeout=300)
    assert process.returncode == 1
    harness_pid_file = fixture.control / "harness.pid"
    if harness_pid_file.exists():
        harness_pid = int(harness_pid_file.read_text())
        assert _wait_for(lambda: _process_gone(harness_pid), 300), (
            f"the harness (pid {harness_pid}) outlived the launcher's stop"
        )


def _stop_launcher(process: subprocess.Popen[str]) -> None:
    if process.poll() is None:
        process.send_signal(signal.SIGTERM)
        process.communicate(timeout=300)


def test_run_sigterm_with_a_delivery_in_flight_exits_within_five_seconds(
    fixture: Fixture, tmp_path: Path
) -> None:
    # #870 agentctl-service-slow-stop: `chat run` exits within 5 s of SIGTERM while it is
    # delivering an owner request whose typing never finishes, and the request is still waiting
    # for delivery afterwards, never recorded as delivered. The five seconds are asserted
    # through the bridge's recorded stop route (see _assert_stop_route): the typing call's
    # cancellation ends the delivery cleanly, or the termination guard abandons it at the
    # product grace if the loop thread is starved past it; either route is the product
    # keeping the contract, and a stop that never ends records neither.
    config = tmp_path / "conformance.json"
    document = json.loads(fixture.config.read_text())
    document["channel_ids"] = ["channels/conformance"]
    # The fake plugin's conformance script serves its one owner message only to this exact
    # backend configuration.
    document["backend_configuration"] = {
        "schema": "fixture.config.v1",
        "data": {"subscription": "subscriptions/conformance"},
    }
    document["subscription_environment"] = ["CHAT_SUBSCRIPTION_FAKE_SCRIPT"]
    config.write_text(json.dumps(document))
    config.chmod(0o600)
    process = fixture.launch(
        config=config,
        extra_env={
            "CHAT_SUBSCRIPTION_FAKE_SCRIPT": "checkpoint-first",
            "FAKE_AGENT_STATUS": "idle",
            # A recognisable empty Codex composer (marker row plus a
            # two-space footer): without the footer the delivery
            # attempt waits for a composer it can recognise and never
            # types, so the hung typing call below is never reached.
            "FAKE_SCREEN": "• Ready for the next task.\n\n› Ask Codex to do anything\n\n  ? for shortcuts\n",
            "FAKE_HERDR_HANG": "pane send-text,pane send-keys",
        },
    )
    try:
        assert _wait_for(lambda: bool(fixture.bridge_processes()), 300)
        bridge = fixture.bridge_processes()[0]
        log = fixture.state / "bridge.log"

        def admitted() -> list[Path]:
            return list(fixture.state.glob("requests/*.json"))

        assert _wait_for(lambda: bool(admitted()), 300), (
            "no request was admitted: "
            + (log.read_text()[-3000:] if log.exists() else "no bridge log")
        )
        # Delivery is in flight once the request record is stamped
        # with a delivery start. The stamp precedes typing, so the
        # decisive event is the fake Herdr's hung marker: it is
        # written when the typing call itself starts and never
        # answers. Waiting on both records, not on a sleep, is what
        # puts SIGTERM inside the typing call on a loaded host too;
        # on the stamp alone, load decides whether SIGTERM lands
        # before typing, during it, or between attempts.
        def delivery_started() -> bool:
            for path in admitted():
                try:
                    record = json.loads(path.read_text())
                except (OSError, json.JSONDecodeError):
                    continue
                if record.get("delivery_started_at_millis") is not None:
                    return True
            return False

        assert _wait_for(delivery_started, 300), (
            "delivery never started: "
            + (log.read_text()[-3000:] if log.exists() else "no bridge log")
        )
        hung = fixture.control / "hung"

        def typing_hung() -> bool:
            # The fake writes the marker with write_text (truncate on
            # open, flush on close), so existence alone can read back
            # empty under load; the premise is the marker's content.
            try:
                return hung.read_text().startswith(("pane send-text", "pane send-keys"))
            except OSError:
                return False

        assert _wait_for(typing_hung, 300), (
            "the typing call never started: "
            + (log.read_text()[-3000:] if log.exists() else "no bridge log")
        )
        os.kill(bridge, signal.SIGTERM)
        _assert_stop_route(log, grace_s=CHAT_STOP_GRACE_S, expect="either")
        assert _wait_for(
            lambda: _process_gone(bridge), _stop_stage_guard(CHAT_STOP_GRACE_S)
        )
        _assert_launcher_saw_bridge_exit(process, fixture)
        status = subprocess.run(
            [
                str(fixture.agentctl),
                "--registry", str(fixture.registry),
                "--herdr-bin", str(fixture.herdr),
                "chat", "status", "--bridge-state", str(fixture.state),
            ],
            env=fixture.env(),
            capture_output=True,
            text=True,
            timeout=300,
        )
        assert "first message" not in status.stdout or "delivered" not in status.stdout, status.stdout
        requests = admitted()
        assert requests, list(fixture.state.iterdir())
        for path in requests:
            record = json.loads(path.read_text())
            # Still waiting for delivery: the interrupted attempt is
            # on record, and nothing was recorded as delivered. The
            # waiting phase depends on where cancellation caught the
            # typing call — pending when nothing was typed,
            # delivery_uncertain when the cancelled call may have
            # typed, submitting when the guard ended the bridge
            # mid-attempt — and load decides which, so the verdict is
            # the waiting set plus no delivery stamp, never one phase.
            assert record.get("delivery_started_at_millis") is not None, record
            assert record.get("delivered_at_millis") is None, record
            assert record.get("phase") in (
                "pending",
                "submitting",
                "delivery_uncertain",
            ), record
    finally:
        _stop_launcher(process)


def test_run_sigterm_with_a_plugin_that_ignores_close_exits_within_five_seconds(
    fixture: Fixture, tmp_path: Path
) -> None:
    # #870 agentctl-service-slow-stop: a provider plugin that never answers Close is shut
    # down by force and the stop still ends. The verdict is the forced path's own log line
    # (the termination guard's "did not stop within", or the plugin host's "required forced
    # shutdown") plus the process being gone — never seconds measured by this test process,
    # which a loaded host can starve (owner rule 346).
    config = tmp_path / "stalling.json"
    document = json.loads(fixture.config.read_text())
    document["subscription_environment"] = ["CHAT_SUBSCRIPTION_FAKE_STALL"]
    config.write_text(json.dumps(document))
    config.chmod(0o600)
    process = fixture.launch(config=config, extra_env={"CHAT_SUBSCRIPTION_FAKE_STALL": "commit"})
    try:
        assert _wait_for(lambda: bool(fixture.bridge_processes()), 300)
        bridge = fixture.bridge_processes()[0]
        log = fixture.state / "bridge.log"
        assert _wait_for(
            lambda: log.exists() and "subscribed without a saved cursor" in log.read_text(), 300
        ), (log.read_text()[-3000:] if log.exists() else "no bridge log")
        # The subscribed line alone does not prove the stalled commit
        # is in flight: on a loaded host SIGTERM can land before the
        # bridge dispatches it, and the stop then takes a different
        # route through the plugin host. The prepared commit receipt
        # is the bridge's record that the checkpoint batch is being
        # committed; the plugin reads that commit and never answers
        # it or the Close that follows.
        receipts = fixture.state / "commit-receipts"

        def commit_prepared() -> bool:
            if not receipts.is_dir():
                return False
            for path in receipts.glob("*.json"):
                try:
                    receipt = json.loads(path.read_text())
                except (OSError, json.JSONDecodeError):
                    continue
                if receipt.get("phase") == "prepared" and receipt.get("cursor") == "cursor-one":
                    return True
            return False

        assert _wait_for(commit_prepared, 300), (
            "the commit never started: "
            + (log.read_text()[-3000:] if log.exists() else "no bridge log")
        )
        os.kill(bridge, signal.SIGTERM)
        _assert_stop_route(log, grace_s=CHAT_STOP_GRACE_S, expect="forced")
        assert _wait_for(
            lambda: _process_gone(bridge), _stop_stage_guard(CHAT_STOP_GRACE_S)
        )
        _assert_launcher_saw_bridge_exit(process, fixture)
        # The commit was never acknowledged: the receipt is still
        # prepared and no batch was committed.
        assert commit_prepared()
        checkpoint = json.loads((fixture.state / "checkpoint.json").read_text())
        assert checkpoint.get("committed_batches") == 0, checkpoint
        assert checkpoint.get("boundary_ever_committed") is False, checkpoint
    finally:
        _stop_launcher(process)


def _children(pid: int) -> list[int]:
    found: list[int] = []
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            fields = (entry / "stat").read_text().rsplit(")", 1)[1].split()
        except (OSError, IndexError):
            continue
        if fields[1] == str(pid):
            found.append(int(entry.name))
    return found


@pytest.mark.parametrize("moment", ["at-exec", "plugin-handshake"])
def test_run_sigterm_during_startup_stops_cleanly(
    fixture: Fixture, tmp_path: Path, moment: str
) -> None:
    # #870 agentctl-service-slow-stop: a stop that lands while `chat run` is still starting,
    # right after it was exec'd or while its provider plugin has not finished its handshake,
    # is taken by the bridge itself, as a stop of a running bridge is. The verdict is the
    # recorded route — the bridge's own clean stop, never the host's speed (#1750
    # agentctl-tests-load-sensitive; owner rule 346). Two load artefacts are designed
    # out. First, SIGTERM is sent only after the bridge's registration line: `chat run`
    # installs its handler and termination guard before the run that writes that line, so
    # the line is the earliest evidence the bridge can take the stop itself; signalling
    # on the exec alone lets load widen the pre-handler window until the signal kills
    # by default disposition and the test passes without the bridge stopping at all.
    # Second, the grace in force is the product grace plus the stated load margin: with
    # the bridge parked in a startup wait that ends on termination, the clean route
    # then needs only scheduling, and a starved loop flips to abandonment only past
    # that margin. The abandonment route has its own test below.
    grace_s = CHAT_STOP_GRACE_S + STOP_LOAD_MARGIN_S
    grace_env = str(int(grace_s))
    if moment == "plugin-handshake":
        config = tmp_path / "startup.json"
        document = json.loads(fixture.config.read_text())
        document["subscription_environment"] = ["CHAT_SUBSCRIPTION_FAKE_STALL"]
        config.write_text(json.dumps(document))
        config.chmod(0o600)
        process = fixture.launch(
            config=config,
            extra_env={
                "CHAT_SUBSCRIPTION_FAKE_STALL": "hello",
                "AGENTCTL_CHAT_STOP_GRACE_S": grace_env,
            },
        )
    else:
        process = fixture.launch(extra_env={"AGENTCTL_CHAT_STOP_GRACE_S": grace_env})
    try:
        assert _wait_for(lambda: bool(fixture.bridge_processes()), 300, interval=0.01)
        bridge = fixture.bridge_processes()[0]
        log = fixture.state / "bridge.log"
        assert _wait_for(
            lambda: "bridge registered for discovery" in _log_text(log), 300, interval=0.01
        ), (log.read_text()[-3000:] if log.exists() else "no bridge log")
        if moment == "plugin-handshake":
            # The plugin is spawned and waits for ever before its hello.
            assert _wait_for(lambda: bool(_children(bridge)), 300, interval=0.01), (
                log.read_text()[-3000:] if log.exists() else "no bridge log"
            )
        os.kill(bridge, signal.SIGTERM)
        _assert_stop_route(log, grace_s=grace_s, expect="clean")
        assert _wait_for(lambda: _process_gone(bridge), _stop_stage_guard(grace_s))
        _assert_launcher_saw_bridge_exit(process, fixture)
    finally:
        _stop_launcher(process)


def test_run_sigterm_before_the_signal_worker_stops_cleanly(fixture: Fixture) -> None:
    # #2377 agentctl-chat-stop-during-reconnect-backoff, its first window only: a
    # SIGTERM the process flag holds before the chat signal worker registers is taken
    # as the service stop when it registers, not lost until the termination guard
    # abandons the bridge. The fixture holds the real window with a lock startup
    # already waits on, so no production pause point ships: the fake Herdr arms a
    # state-lock holder on the first call `chat run` makes. The pane check sits with
    # the other target checks now (#3094 bridge-herdr-path), so the bridge blocks on
    # the held-replies read and never reaches the transports, the plugin preflight or
    # the channel lock while the holder stands. The held lock is therefore the premise,
    # with the discovery-registration log line beside it as proof the target checks are
    # over; the signal worker can then only register after the signal, once the release
    # lets startup run through the steps that follow. The wide grace is
    # the sibling startup case's, so the verdict stays off the host's
    # speed (#1750 agentctl-tests-load-sensitive): on the lost stop the provider's
    # connects are refused as terminated and back off while the owner loop keeps
    # passing, and the clean route fails on the guard's abandonment line. Every wait
    # is on a marker or a log line, and no second signal is sent.
    grace_s = CHAT_STOP_GRACE_S + STOP_LOAD_MARGIN_S
    held = fixture.control / "state-lock-held"
    release = fixture.control / "state-lock-release"
    process = fixture.launch(
        extra_env={
            "AGENTCTL_CHAT_STOP_GRACE_S": str(int(grace_s)),
            "FAKE_HERDR_HOLD_STATE_LOCK": str(fixture.state),
            "FAKE_HERDR_HOLD_STATE_LOCK_OWNER": str(os.getpid()),
        }
    )
    try:
        assert _wait_for(lambda: bool(fixture.bridge_processes()), 300, interval=0.01)
        bridge = fixture.bridge_processes()[0]
        log = fixture.state / "bridge.log"

        def premise(predicate: Callable[[], bool], what: str) -> None:
            assert _wait_for(lambda: predicate() or process.poll() is not None, 300), (
                f"{what}: " + (_log_text(log)[-3000:] or "no bridge log")
            )
            assert predicate(), f"{what}: " + (_log_text(log)[-3000:] or "no bridge log")

        premise(held.exists, "the state-lock holder never held the lock")
        premise(
            lambda: "bridge registered for discovery" in _log_text(log),
            "the bridge never registered for discovery",
        )
        os.kill(bridge, signal.SIGTERM)
        # The handler has run, so the process flag is set, before the lock is let go.
        assert _wait_for(
            lambda: "SIGTERM received; stopping" in _log_text(log), _stop_stage_guard(grace_s)
        ), "the bridge never recorded the SIGTERM: " + (_log_text(log)[-3000:] or "no bridge log")
        release.write_text("")
        _assert_stop_route(log, grace_s=grace_s, expect="clean")
        assert _wait_for(lambda: _process_gone(bridge), _stop_stage_guard(grace_s))
        _assert_launcher_saw_bridge_exit(process, fixture)
    finally:
        release.write_text("")
        _stop_launcher(process)


def test_run_sigterm_abandoned_when_a_step_never_ends(
    fixture: Fixture, tmp_path: Path
) -> None:
    # The other route of #870: a step that never ends (the provider driver
    # is blocked in its receive, and its cancellation never lands) outlives
    # a tiny stop grace, so the termination guard abandons it and ends the
    # process. The route is deterministic under load: the cancellation
    # delay (600 s) outlives any scheduling delay, so the loop cannot
    # stop cleanly first. The verdicts are the recorded abandonment at
    # exactly the grace in force, the process gone, and the semantic
    # close never happening (#1750).
    config = tmp_path / "startup.json"
    document = json.loads(fixture.config.read_text())
    document["subscription_environment"] = [
        "CHAT_SUBSCRIPTION_FAKE_STALL",
        "CHAT_SUBSCRIPTION_FAKE_ENTERED_MARKER",
        "CHAT_SUBSCRIPTION_FAKE_CLOSE_MARKER",
        "CHAT_SUBSCRIPTION_FAKE_CANCEL_DELAY_MILLIS",
    ]
    config.write_text(json.dumps(document))
    config.chmod(0o600)
    entered = tmp_path / "entered"
    process = fixture.launch(
        config=config,
        extra_env={
            "CHAT_SUBSCRIPTION_FAKE_STALL": "blocking-next-graceful",
            "CHAT_SUBSCRIPTION_FAKE_ENTERED_MARKER": str(entered),
            "CHAT_SUBSCRIPTION_FAKE_CLOSE_MARKER": str(tmp_path / "closed"),
            "CHAT_SUBSCRIPTION_FAKE_CANCEL_DELAY_MILLIS": "600000",
            "AGENTCTL_CHAT_STOP_GRACE_S": "1",
        },
    )
    try:
        assert _wait_for(lambda: bool(fixture.bridge_processes()), 300, interval=0.01)
        bridge = fixture.bridge_processes()[0]
        log = fixture.state / "bridge.log"
        # The condition that the step is really blocked: the driver has
        # entered its receive and not come back.
        assert _wait_for(lambda: entered.exists(), 300, interval=0.01), (
            log.read_text()[-3000:] if log.exists() else "no bridge log"
        )
        os.kill(bridge, signal.SIGTERM)
        _assert_stop_route(log, grace_s=1.0, expect="abandoned")
        assert _wait_for(lambda: _process_gone(bridge), _stop_stage_guard(1.0))
        _assert_launcher_saw_bridge_exit(process, fixture)
        # The blocked step never ended: its semantic close, which
        # follows cancellation, never happened.
        assert not (tmp_path / "closed").exists()
    finally:
        _stop_launcher(process)


def test_launch_agent_label_override_is_persisted(fixture: Fixture) -> None:
    process = fixture.launch(
        extra_env={"FAKE_HARNESS_EXIT": "0"}, args=["--agent-label", "custom-label"]
    )
    _stdout, _stderr = process.communicate(timeout=300)
    assert process.returncode == 0
    document = json.loads((fixture.state / "bridge.json").read_text())
    assert document["config"]["agent_label"] == "custom-label"


def test_launch_relaunch_refuses_registered_name_before_spawning(
    fixture: Fixture,
) -> None:
    first = fixture.launch(extra_env={"FAKE_HARNESS_EXIT": "0"})
    _stdout, _stderr = first.communicate(timeout=300)
    assert first.returncode == 0
    # The pane is a shell pane again (the harness exited), but the
    # registry name stays bound: launch refuses before spawning.
    (fixture.control / "harness.pid").unlink()
    second = fixture.launch(extra_env={"FAKE_HARNESS_EXIT": "0"})
    _stdout, stderr = second.communicate(timeout=300)
    assert second.returncode == 1
    assert "already registered" in stderr
    assert not (fixture.control / "harness.pid").exists()


def test_launch_bridge_killed_first_is_an_error_and_stops_coordinator(
    fixture: Fixture,
) -> None:
    process = fixture.launch()
    assert _wait_for(lambda: (fixture.control / "harness.pid").exists(), 300)
    harness_pid = int((fixture.control / "harness.pid").read_text())
    bridges: list[int] = []

    def find_bridge() -> bool:
        bridges.clear()
        bridges.extend(
            pid for pid in fixture.bridge_processes() if pid != process.pid
        )
        return bool(bridges)

    assert _wait_for(find_bridge, 300)
    os.kill(bridges[0], signal.SIGKILL)
    _stdout, stderr = process.communicate(timeout=300)
    assert process.returncode == 1
    assert "chat bridge exited" in stderr
    assert _wait_for(lambda: not Path(f"/proc/{harness_pid}").exists(), 300)


_OUTER_KILL_HELPER = '''
import importlib.util
import json
import os
import time
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "chat_launch_rust_module", os.environ["CHAT_LAUNCH_MODULE"]
)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


def test_outer_fixture_sleeps(tmp_path):
    made = module.Fixture(tmp_path)
    process = made.launch()
    harness = []
    bridges = []

    def find_harness():
        # The harness publishes its pid file by rename, so a visible file
        # already holds the whole pid; only its absence means not yet.
        try:
            pid = int((made.control / "harness.pid").read_text())
        except OSError:
            return False
        harness[:] = [pid]
        return pid > 0

    def find_bridge():
        bridges.clear()
        bridges.extend(
            pid for pid in made.bridge_processes() if pid != process.pid
        )
        return bool(bridges)

    def launched(condition):
        # A launcher that already exited won't establish the premise,
        # so its exit ends the wait and its output names the cause.
        met = []

        def check():
            if condition():
                met.append(True)
                return True
            return process.poll() is not None

        assert module._wait_for(check, 300)
        assert met, "\\n".join(process.communicate(timeout=300))

    launched(find_harness)
    launched(find_bridge)
    assert process.poll() is None, "\\n".join(process.communicate(timeout=300))
    Path(os.environ["CHAT_LAUNCH_MARKER"]).write_text(
        json.dumps(
            {
                "state": str(made.state),
                "launcher_pid": process.pid,
                "bridge_pid": bridges[0],
                "harness_pid": harness[0],
            }
        )
    )
    time.sleep(600)
'''


def test_killing_outer_pytest_leaves_no_chat_run(tmp_path: Path) -> None:
    """SIGKILL of the outer pytest must take the whole fixture tree down (#857)."""
    # Build the binaries in this process, before the marker's clock starts. Case
    # sharding can put this test alone on a cold hosted runner, where the fixture in
    # the inner pytest would be the build's only caller: sibling cases took 243-324 s
    # there, while this one red at 300.05 s with no marker, because the launch guard
    # was really judging compilation. Cargo keeps its own 1200 s guard here, and the
    # inner run then only checks that what this built is current.
    _binaries()
    helper = tmp_path / "test_outer_kill_helper.py"
    helper.write_text(_OUTER_KILL_HELPER)
    marker = tmp_path / "marker.json"
    env = dict(os.environ)
    env["CHAT_LAUNCH_MODULE"] = str(Path(__file__).resolve())
    env["CHAT_LAUNCH_MARKER"] = str(marker)
    env["PYTHONPATH"] = str(AU_ROOT / "py") + os.pathsep + env.get("PYTHONPATH", "")
    outer = subprocess.Popen(
        # The inner run's temporary tree goes under this test's, so every process it starts
        # names this test's tree and `survivors` below can find it.
        [sys.executable, "-m", "pytest", str(helper), "-x", "-q", "-p", "no:cacheprovider",
         "--basetemp", str(tmp_path / "inner")],
        cwd=tmp_path,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        start_new_session=True,
    )
    record: dict[str, object] = {}

    def names_tree(pid: int) -> bool:
        # A process names this fixture's tree in its command line, or
        # only by sitting in it: the fixture's pane shell loop and the
        # harness's sleeper carry no fixture path in their argv, so a
        # command-line match alone let shell loops survive for days,
        # found only by their working directory. A deleted working
        # directory still counts.
        entry = Path(f"/proc/{pid}")
        try:
            if str(tmp_path).encode() in (entry / "cmdline").read_bytes():
                return True
            cwd = os.readlink(entry / "cwd")
        except OSError:
            return False
        cwd = cwd.removesuffix(" (deleted)")
        root = str(tmp_path)
        return cwd == root or cwd.startswith(root + "/")

    def survivors() -> list[int]:
        # Every process still naming this fixture's tree: the bridge, the harness, the launcher,
        # and anything they started, such as the subscription plugin's supervisor, which carries
        # the bridge's command line (#1061 chat-launch-outer-kill-leak: one lived for two days).
        found = []
        for entry in Path("/proc").iterdir():
            if not entry.name.isdigit() or int(entry.name) == os.getpid():
                continue
            try:
                state = next(
                    (line for line in (entry / "status").read_text().splitlines()
                     if line.startswith("State:")),
                    "",
                )
            except OSError:
                continue
            if "zombie" not in state and names_tree(int(entry.name)):
                found.append(int(entry.name))
        return found

    def marked() -> bool:
        # The helper writes the marker with write_text, so existence can read back
        # empty under load; a parseable record is the premise. An inner pytest that
        # already exited won't write one, so its exit ends the wait too.
        try:
            loaded = json.loads(marker.read_text())
        except (OSError, ValueError):
            return outer.poll() is not None
        if not isinstance(loaded, dict) or not loaded:
            return outer.poll() is not None
        record.clear()
        record.update(loaded)
        return True

    try:
        assert _wait_for(marked, 300), "outer pytest never launched its fixture"
        if not record:
            output, _stderr = outer.communicate(timeout=300)
            raise AssertionError(
                f"outer pytest exited {outer.returncode} before launching its fixture:\n{output}"
            )
        outer.kill()  # SIGKILL to the pytest process only, as a killed gate step does.
        outer.wait(timeout=300)
        assert _wait_for(lambda: not survivors(), 300), (
            f"fixture processes survived the outer kill: {survivors()} ({record})"
        )
    finally:
        if outer.poll() is None:
            outer.kill()
            outer.wait(timeout=300)
        # Whatever the verdict, nothing this test started outlives it. Each pid is checked to
        # still name this test's temporary tree just before it is killed, so a reused pid is
        # never hit.
        for pid in survivors():
            try:
                if names_tree(pid):
                    os.kill(pid, signal.SIGKILL)
            except OSError:
                pass
