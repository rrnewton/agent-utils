"""Unit tests for the #3402 agentctl core eval.

The helpers get tested directly, because they're where the eval could
lie: an environment that inherits a token, a PATH directory that
smuggles the suite back in, a tree check that waves a journal through,
or a process check that counts the eval itself and therefore never
passes. The live run against a real ``agentctl`` happens only when
``AGENTCTL_CORE_EVAL_BIN`` names a binary, so CI without one doesn't
break and doesn't pretend it ran the eval either. CI should name the
distributed artifact there.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = REPO_ROOT / "scripts"
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))

import agentctl_core_eval as ev  # noqa: E402

SCRIPT = SCRIPTS / "agentctl_core_eval.py"
CORE_ENTRIES: dict[str, str] = {
    "bin": "dir",
    "bin/claude": "file",
    "dist": "dir",
    "dist/agentctl": "file",
    "fakes": "dir",
    "fakes/inputs.log": "file",
    "home": "dir",
    "home/.claude": "dir",
    "home/.claude/projects/x/session.jsonl": "file",
    "sysbin": "dir",
    "sysbin/python3": "symlink",
    "tmp": "dir",
    "work": "dir",
    "work/.agentctl": "dir",
    "work/.agentctl/archive/worker-1/agent.json": "file",
    "work/.agentctl/archive/worker-1/events/1.jsonl": "file",
    "work/.agentctl/archive/worker-1/queue/processed/1.json": "file",
    "work/.agentctl/locks/worker.lock": "file",
    "xdg-cache": "dir",
    "xdg-config": "dir",
    "xdg-data": "dir",
    "xdg-runtime": "dir",
    "xdg-state": "dir",
}


def _record(label: str, stdout: str = "", stderr: str = "",
            ordinary: bool = True) -> ev.CommandRecord:
    return ev.CommandRecord(label=label, returncode=0, stdout=stdout,
                            stderr=stderr, ordinary=ordinary)


def test_clean_environment_inherits_nothing(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    for name in ("GITHUB_TOKEN", "HTTPS_PROXY", "AGENTCTL_CLAUDE_BIN",
                 "AGENTCTL_WRKSLOTS_BIN", "MB_ASSIGNMENT_LANE",
                 "SOMETHING_NOBODY_LISTED"):
        monkeypatch.setenv(name, "must-not-leak")
    env = ev.clean_environment(tmp_path)
    assert set(env) == {"HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME",
                        "XDG_DATA_HOME", "XDG_STATE_HOME",
                        "XDG_RUNTIME_DIR", "TMPDIR", "PATH", "LANG",
                        "TZ", "TERM"}
    assert "must-not-leak" not in env.values()
    # PATH names only directories the eval built. /usr/bin would put
    # git, gh, tmux and systemctl back within reach.
    parts = env["PATH"].split(os.pathsep)
    assert parts == [str(tmp_path / name)
                     for name in ("dist", "bin", "sysbin")]
    for name in ("HOME", "XDG_CONFIG_HOME", "XDG_RUNTIME_DIR", "TMPDIR"):
        assert Path(env[name]).is_relative_to(tmp_path), name


def test_system_basics_are_linked_one_by_one(tmp_path: Path) -> None:
    ev.prepare_root(tmp_path)
    host = {"sh": "/bin/sh", "env": "/usr/bin/env",
            "python3": "/usr/bin/python3", "git": "/usr/bin/git",
            "systemctl": "/usr/bin/systemctl"}
    missing = ev.install_system_basics(tmp_path, which=host.get)
    assert missing == []
    assert sorted(p.name for p in (tmp_path / "sysbin").iterdir()) == [
        "env", "python3", "sh"]
    assert ev.absent_tool_problems(tmp_path) == []
    # A required basic the host hasn't got is named, not skipped.
    other = tmp_path / "other"
    ev.prepare_root(other)
    assert set(ev.install_system_basics(
        other, which=lambda name: None)) == set(ev.REQUIRED_BASICS)


def test_absent_tools_are_proved_absent(tmp_path: Path) -> None:
    ev.prepare_root(tmp_path)
    (tmp_path / "sysbin/tmux").symlink_to("/usr/bin/tmux")
    (tmp_path / "dist/wrkslots").write_text("x", encoding="utf-8")
    assert ev.absent_tool_problems(tmp_path) == [
        "wrkslots is reachable in dist/",
        "tmux is reachable in sysbin/",
    ]


def test_core_tree_accepts_the_real_core_shape() -> None:
    assert ev.core_tree_problems(CORE_ENTRIES) == []
    with_refusals = {
        **CORE_ENTRIES,
        "refusal-registry/agents/pane-agent/agent.json": "file",
        "default-registry": "dir",
    }
    assert ev.core_tree_problems(with_refusals) == []


@pytest.mark.parametrize(("extra", "kind", "needle"), [
    ("work/.agentctl/assignments/config.json", "file", "forbidden state"),
    ("work/.agentctl/journal/events.jsonl", "file", "forbidden state"),
    ("work/.minibeads/issues/x.md", "file", "forbidden state"),
    ("home/.config/systemd/user/x.service", "file", "forbidden state"),
    ("work/.agentctl/agentctl-headless-worker.service", "file",
     "service state"),
    ("work/.agentctl/watch.timer", "file", "service state"),
    ("work/.agentctl/agents/worker/control.sock", "socket",
     "leftover socket"),
    ("xdg-state/agentctl/coordinators.json", "file",
     "state outside the registries"),
    ("home/.gitconfig", "file", "state outside the registries"),
    ("tmp/herdr-agent-target-locks-1/x.lock", "file",
     "state outside the registries"),
    ("sysbin/git", "file", "state outside the registries"),
])
def test_core_tree_names_hidden_state(extra: str, kind: str,
                                      needle: str) -> None:
    problems = ev.core_tree_problems({**CORE_ENTRIES, extra: kind})
    assert len(problems) == 1, problems
    assert problems[0].startswith(needle)


def test_core_tree_refuses_an_eval_that_did_nothing() -> None:
    problems = ev.core_tree_problems(
        {"bin": "dir", "bin/claude": "file", "dist": "dir",
         "dist/agentctl": "file"})
    assert "the core registry holds no agent state at all" in problems
    assert "no processed queue history was written" in problems
    assert "the fake harness wrote no transcript" in problems


def test_tree_entries_counts_sockets_and_links(tmp_path: Path) -> None:
    (tmp_path / "a").mkdir()
    (tmp_path / "a/file").write_text("x", encoding="utf-8")
    (tmp_path / "link").symlink_to(tmp_path / "a/file")
    assert ev.tree_entries(tmp_path) == {
        "a": "dir", "a/file": "file", "link": "symlink"}
    assert ev.tree_entries(tmp_path / "missing") == {}


def test_missing_tool_ambience_counts_json_and_warnings() -> None:
    records = [
        _record("start worker", stderr=(
            "agentctl: warning: no viewer tab for worker: no Herdr "
            "workspace is known\n"
            "agentctl: warning: no managed_by edge could be proved\n")),
        _record("status worker", stdout=(
            '  "detail": "the keeper unit cannot be probed: cannot '
            'run systemctl: No such file or directory (os error 2)",\n')),
        # Polled status isn't a finding per poll.
        _record("status worker", stdout='"cannot run systemctl"'),
        # Capabilities answers a question about what's installed, and
        # a named refusal is an answer too.
        _record("capabilities", stdout='{"requires": ["herdr"]}',
                ordinary=False),
        _record("start slotted", stderr="needs a wrkslots executable",
                ordinary=False),
        _record("list", stdout="[]"),
    ]
    ambience = ev.missing_tool_ambience(records)
    assert len(ambience) == 2, ambience
    assert any("no Herdr workspace" in line for line in ambience)
    assert any("cannot run systemctl" in line for line in ambience)
    assert ev.missing_tool_ambience([_record("list", stdout="[]")]) == []


def test_leftover_processes_excludes_the_eval_and_its_ancestors(
        tmp_path: Path) -> None:
    proc = tmp_path / "proc"
    root = tmp_path / "eval-root"

    def fake_proc(pid: int, ppid: int, cmdline: str) -> None:
        entry = proc / str(pid)
        entry.mkdir(parents=True)
        (entry / "stat").write_text(
            f"{pid} (py thon) S {ppid} 0 0", encoding="utf-8")
        (entry / "cmdline").write_bytes(
            cmdline.replace(" ", "\0").encode() + b"\0")

    fake_proc(100, 50, f"python3 eval --root {root}")
    fake_proc(50, 1, f"bash -c eval --root {root}")
    fake_proc(200, 1, f"{root}/dist/agentctl run-headless worker")
    fake_proc(201, 200, f"python3 {root}/bin/claude -p")
    fake_proc(300, 1, "/usr/bin/something-else")
    assert ev.ancestor_pids(proc, 100) == {100, 50, 1}
    leftovers = ev.leftover_processes(root, proc=proc, own_pid=100)
    assert len(leftovers) == 2, leftovers
    assert leftovers[0].startswith("pid 200: ")
    assert "run-headless" in leftovers[0]
    assert ev.leftover_processes(root, proc=tmp_path / "nope") == []


def test_strict_core_is_the_gate_and_the_map_still_reports() -> None:
    assert ev.overall_exit([], [], strict=True) == 0
    assert ev.overall_exit(["f"], ["n"], strict=False) == 0
    assert ev.overall_exit(["f"], [], strict=True) == 1
    assert ev.overall_exit([], ["n"], strict=True) == 1


def test_failures_name_their_phase_and_step() -> None:
    with pytest.raises(ev.EvalFailure) as caught:
        ev.require(False, "headless (the small product)", "exactly-once",
                   "delivered twice")
    assert str(caught.value) == ("headless (the small product) step "
                                 "exactly-once: delivered twice")
    ev.require(True, "phase", "step", "unused")
    with pytest.raises(ev.EvalFailure, match="expected JSON"):
        ev.parse_json("not json", "phase", "status")
    with pytest.raises(ev.EvalFailure, match="isn't a JSON object"):
        ev.as_mapping([1], "phase", "status", "status")


def test_the_fake_holds_turns_on_events_not_clocks() -> None:
    # A sleep-based fake flakes on a hot machine, so the held turn
    # waits for a release file and the interrupt for a control request.
    assert "held-turn" in ev.FAKE_CLAUDE
    assert '"release"' in ev.FAKE_CLAUDE
    assert "control_request" in ev.FAKE_CLAUDE
    assert "SAY-DONE" in ev.FAKE_CLAUDE
    assert "sleep(5" not in ev.FAKE_CLAUDE


def test_main_refuses_a_missing_binary_and_a_used_root(
        tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    assert ev.main(["--agentctl", str(tmp_path / "nope")]) == 1
    assert "setup step agentctl-binary" in capsys.readouterr().err
    used = tmp_path / "used"
    used.mkdir()
    (used / "leftover").write_text("x", encoding="utf-8")
    assert ev.main(["--agentctl", SCRIPT.as_posix(),
                    "--root", str(used)]) == 1
    assert "isn't empty" in capsys.readouterr().err


def test_socket_path_limit_is_named_at_setup() -> None:
    long_root = Path("/" + "x" * 90)
    problem = ev.socket_path_problem(long_root)
    assert problem is not None and "108" in problem
    assert ev.socket_path_problem(Path("/short")) is None


def test_live_core_eval_against_a_real_agentctl() -> None:
    binary = os.environ.get("AGENTCTL_CORE_EVAL_BIN")
    if not binary:
        pytest.skip("AGENTCTL_CORE_EVAL_BIN doesn't name an agentctl "
                    "binary; the live eval didn't run")
    # tmp_path can sit deep enough to break the control socket, so
    # the live root goes directly under the temp directory.
    root = Path(tempfile.mkdtemp(prefix="ace-"))
    try:
        proc = subprocess.run(
            [sys.executable, str(SCRIPT), "--agentctl", binary, "--root",
             str(root / "r")],
            capture_output=True, text=True, check=False, timeout=900)
        assert proc.returncode == 0, proc.stdout + proc.stderr
        for needle in ("empty (nothing configured): PASS",
                       "headless (the small product): PASS",
                       "arrived exactly once",
                       "DONE:/BLOCKED: retired nothing",
                       "stop and revive by name: PASS",
                       "every absent optional feature refused by name",
                       "NOT-COVERED interactive-fake-harness:",
                       "NOT-COVERED old-record-fixtures:",
                       "NOT-COVERED enabling-reporting-in-place:",
                       "filesystem diff and processes: PASS",
                       "core map:"):
            assert needle in proc.stdout, needle
        assert list((root / "r" / "dist").iterdir()) == [
            root / "r" / "dist" / "agentctl"]
    finally:
        shutil.rmtree(root, ignore_errors=True)
