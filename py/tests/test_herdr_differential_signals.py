"""The end-to-end harness hands every edition the same signal dispositions.

``cross/herdr_differential.py`` compares, for every fake-Herdr call, the ignored
signals the call was handed. Both editions hand on the dispositions they were
started with, so a step spawned while the harness process holds ambient ignored
signals (its own, or the C library's once a thread has started) records a
different set from the same step spawned a moment later, and the comparison
went red on the spawn chain (#815). The harness therefore starts every
end-to-end edition with ``_canonical_signal_dispositions``. This pins that the
preexec really produces the same child whatever the parent is holding, and
that without it the ambient set leaks through, so the check can tell the two
apart.

The fake itself is pinned here too, since it's the other half of what the
end-to-end comparison can prove. These cases install it the way the harness does,
under a scratch account home, and drive it through its own entry point with the
exact lines both clients send. A fake that answers a dropped argument, or runs a
command in a pane that isn't there, turns an edition bug into a green differential.
"""

from __future__ import annotations

import ctypes
import importlib
import importlib.util
import json
import os
import shlex
import shutil
import signal
import stat
import subprocess
import sys
import time
from collections.abc import Iterator
from pathlib import Path
from types import ModuleType

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]

_PROBE = ["/bin/grep", "SigIgn", "/proc/self/status"]
_HANDED = (signal.SIGHUP, signal.SIGUSR1, 33)


def _herdr_differential() -> ModuleType:
    # herdr_differential.py imports its sibling modules by bare name, as the harness runs it by path.
    cross = str(REPO_ROOT / "cross")
    if cross not in sys.path:
        sys.path.insert(0, cross)
    spec = importlib.util.spec_from_file_location(
        "_cross_herdr_differential_under_test", REPO_ROOT / "cross" / "herdr_differential.py"
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _own_mask() -> int:
    for line in Path("/proc/self/status").read_text().splitlines():
        if line.startswith("SigIgn:"):
            return int(line.split(":", 1)[1], 16)
    raise AssertionError("no SigIgn line in /proc/self/status")


def _set_ignored(hd: ModuleType, numbers: tuple[int, ...], *, ignored: bool) -> None:
    """Set signals ignored (or back to default) in this process, 32/33 included."""
    number = hd._RT_SIGACTION.get(os.uname().machine)
    if number is not None:
        libc = ctypes.CDLL(None, use_errno=True)
        action = (ctypes.c_uint64 * 4)(1 if ignored else 0, 0, 0, 0)
        for signal_number in numbers:
            libc.syscall(number, signal_number, action, None, 8)
        return
    for signal_number in numbers:
        signal.signal(signal_number, signal.SIG_IGN if ignored else signal.SIG_DFL)


def _child_mask(hd: ModuleType, *, canonical: bool) -> int:
    outcome = hd._run_captured(
        _PROBE,
        REPO_ROOT,
        dict(os.environ),
        # A no-op preexec keeps the ambient dispositions: the harness default
        # (preexec=None) is the canonical set, so leaking needs it explicit.
        preexec=hd._canonical_signal_dispositions if canonical else (lambda: None),
    )
    assert outcome.returncode == 0, outcome.stderr
    return int(outcome.stdout.split(":", 1)[1], 16)


def _bit(number: int) -> int:
    return 1 << (number - 1)


def test_captured_children_get_canonical_dispositions_by_default() -> None:
    # _run_captured is the funnel every harness spawn of an edition passes
    # through; with no preexec named, the child must still start canonical.
    hd = _herdr_differential()
    before = _own_mask()
    try:
        _set_ignored(hd, _HANDED, ignored=True)
        outcome = hd._run_captured(_PROBE, REPO_ROOT, dict(os.environ))
        assert outcome.returncode == 0, outcome.stderr
        assert int(outcome.stdout.split(":", 1)[1], 16) == 0
    finally:
        _set_ignored(hd, _HANDED, ignored=False)
        _set_ignored(hd, tuple(n for n in _HANDED if before & _bit(n)), ignored=True)


def test_readiness_poll_collapse_keeps_distinct_calls_exact() -> None:
    # How many identical readiness readings fit before a wall deadline is scheduling, so the
    # end-to-end herdr-calls comparison collapses them; every distinct call must survive exact
    # and in order, or a real protocol divergence would collapse away with the polls.
    hd = _herdr_differential()
    info = ["pane", "process-info", "--pane", "w1:p1"]
    read = ["pane", "read", "w1:p1", "--source", "recent-unwrapped", "--lines", "4"]
    other_info = ["pane", "process-info", "--pane", "w1:p2"]
    listing = ["workspace", "list"]
    run = ["pane", "run", "w1:p1", "printf x"]

    def collapsed(*argvs: list[str]) -> list[object]:
        calls = [{"argv": argv} for argv in argvs]
        return [call["argv"] for call in hd._collapse_readiness_polls(calls)]

    # A repeated reading (process-info then read) counts once, and so does a repeated single
    # poll, however many times load let an edition repeat it.
    assert collapsed(info, read, info, read, info, read) == [info, read]
    assert collapsed(info, info, info) == [info]
    # Distinct calls are not polls to collapse: another pane's poll, a repeated
    # non-readiness call, and a reading separated by a distinct call all stay, in order.
    assert collapsed(info, read, other_info) == [info, read, other_info]
    assert collapsed(listing, listing) == [listing, listing]
    assert collapsed(info, read, run, info, read) == [info, read, run, info, read]
    assert collapsed() == []


def test_canonical_dispositions_do_not_depend_on_what_the_parent_holds() -> None:
    hd = _herdr_differential()
    before = _own_mask()
    try:
        _set_ignored(hd, _HANDED, ignored=True)
        # The ambient set really is in this process now, and without the
        # canonical preexec it reaches the child: the check can tell.
        assert _child_mask(hd, canonical=False) & _bit(signal.SIGHUP)
        assert _child_mask(hd, canonical=True) == 0
    finally:
        _set_ignored(hd, _HANDED, ignored=False)
        _set_ignored(
            hd,
            tuple(n for n in _HANDED if before & _bit(n)),
            ignored=True,
        )


class _Fake:
    """The fake Herdr installed under one scratch account home, as the harness installs it."""

    def __init__(self, home: Path) -> None:
        self.home = home
        self.state_directory = home / "herdr-state"
        self.state_directory.mkdir(parents=True)
        bin_directory = home / ".local" / "bin"
        bin_directory.mkdir(parents=True)
        self.program = bin_directory / "fake_herdr.py"
        shutil.copyfile(REPO_ROOT / "cross" / "herdr_e2e" / "fake_herdr.py", self.program)

    def call(
        self, *args: str, env: dict[str, str] | None = None
    ) -> subprocess.CompletedProcess[bytes]:
        environment = dict(os.environ)
        environment.pop("HERDR_E2E_HANDED_ENVIRON", None)
        environment.pop("HERDR_E2E_HANDED_SIGNALS", None)
        environment.update(env or {})
        return subprocess.run(
            [sys.executable, "-I", str(self.program), *args],
            capture_output=True,
            check=False,
            env=environment,
            timeout=30,
        )

    def result(self, *args: str) -> dict[str, object]:
        outcome = self.call(*args)
        assert outcome.returncode == 0, outcome.stderr
        assert outcome.stderr == b""
        document = json.loads(outcome.stdout)
        assert isinstance(document, dict) and isinstance(document["result"], dict)
        return {str(key): value for key, value in document["result"].items()}

    def behave(self, behaviour: object) -> None:
        text = behaviour if isinstance(behaviour, str) else json.dumps(behaviour)
        (self.state_directory / "behaviour.json").write_text(text, encoding="utf-8")

    def state(self) -> dict[str, object]:
        loaded = json.loads((self.state_directory / "state.json").read_text(encoding="utf-8"))
        assert isinstance(loaded, dict)
        return {str(key): value for key, value in loaded.items()}

    def close(self) -> None:
        # End only what the fake recorded, and only while it's still that process.
        try:
            processes = self.state().get("processes", [])
        except (OSError, ValueError, AssertionError, RecursionError):
            return
        assert isinstance(processes, list)
        for entry in processes:
            if not isinstance(entry, list) or len(entry) != 2:
                continue
            pid, ticks = entry
            try:
                fields = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[-1].split()
            except OSError:
                continue
            if ticks is not None and int(fields[19]) == ticks:
                try:
                    os.kill(int(pid), signal.SIGKILL)
                except OSError:
                    pass


@pytest.fixture
def fake(tmp_path: Path) -> Iterator[_Fake]:
    installed = _Fake(tmp_path / "account")
    yield installed
    installed.close()


def _workspace(fake: _Fake, label: str = "e2e-cmds") -> tuple[str, str, str]:
    created = fake.result("workspace", "create", "--label", label, "--cwd", "/work", "--no-focus")
    parts = [created[key] for key in ("workspace", "tab", "root_pane")]
    assert all(isinstance(part, dict) for part in parts)
    workspace, tab, pane = (part for part in parts if isinstance(part, dict))
    return str(workspace["workspace_id"]), str(tab["tab_id"]), str(pane["pane_id"])


def test_fake_answers_the_lines_both_clients_send(fake: _Fake) -> None:
    status = fake.call("status", "--json")
    assert (status.returncode, status.stdout) == (0, b'{"server": {"running": true}}\n')
    assert fake.result("workspace", "list") == {"workspaces": []}
    workspace, tab, pane = _workspace(fake)
    assert (workspace, tab, pane) == ("w1", "w1:t1", "w1:p1")
    assert fake.result("workspace", "list") == {
        "workspaces": [{"workspace_id": "w1", "label": "e2e-cmds"}]
    }
    assert fake.result("tab", "list", "--workspace", "w1") == {
        "tabs": [{"tab_id": "w1:t1", "label": "1"}]
    }
    assert fake.result("tab", "rename", "w1:t1", "alice") == {}
    created = fake.result(
        "tab", "create", "--workspace", "w1", "--label", "bob", "--cwd", "/work", "--no-focus"
    )
    assert created == {"tab": {"tab_id": "w1:t2"}}
    listed = fake.result("pane", "list", "--workspace", "w1")
    assert listed == fake.result("pane", "list")
    assert isinstance(listed["panes"], list) and len(listed["panes"]) == 2
    assert fake.result("pane", "get", pane) == {"pane": {"pane_id": pane}}
    info = fake.result("pane", "process-info", "--pane", pane)
    assert isinstance(info["process_info"], dict)
    assert info["process_info"]["pane_id"] == pane
    read = fake.call("pane", "read", pane, "--source", "recent-unwrapped", "--lines", "4")
    assert (read.returncode, read.stdout, read.stderr) == (0, b"user@host:~$ \n", b"")
    marker = fake.home / "ran"
    assert fake.call("pane", "run", pane, f"printf ran > {marker}").returncode == 0
    deadline = time.monotonic() + 30
    while not marker.exists() and time.monotonic() < deadline:
        time.sleep(0.02)
    assert marker.read_text(encoding="utf-8") == "ran"
    assert fake.call("tab", "close", "w1:t2").returncode == 0
    assert fake.result("tab", "list", "--workspace", "w1") == {
        "tabs": [{"tab_id": "w1:t1", "label": "alice"}]
    }
    calls = (fake.state_directory / "calls.jsonl").read_text(encoding="utf-8").splitlines()
    assert json.loads(calls[0])["argv"] == ["status", "--json"]
    assert len(calls) == 15


def test_fake_keeps_option_order_and_dashed_values_free(fake: _Fake) -> None:
    # A real command line takes any option order and --name=value, and the differential
    # already compares the argv itself, so the fake shouldn't invent a stricter grammar.
    created = fake.result(
        "workspace", "create", "--no-focus", "--cwd=/work", "--label=--not-an-option"
    )
    assert created["workspace"] == {"workspace_id": "w1"}
    assert fake.result("workspace", "list") == {
        "workspaces": [{"workspace_id": "w1", "label": "--not-an-option"}]
    }
    assert fake.result("tab", "rename", "w1:t1", "--also-a-label") == {}
    # Two workspaces may carry one label; the raw ambiguous-label case depends on that
    # being a session a server could really hold.
    _workspace(fake, "--not-an-option")
    listed = fake.result("workspace", "list")
    assert isinstance(listed["workspaces"], list) and len(listed["workspaces"]) == 2


def test_fake_wont_run_or_read_a_pane_that_isnt_there(fake: _Fake) -> None:
    # The old fake ran this command and wrote the marker, which is the whole defect: an
    # edition that lost its pane still got its work done and the differential stayed green.
    _workspace(fake)
    marker = fake.home / "ran-dead"
    outcome = fake.call("pane", "run", "w9:p9", f"printf ran > {marker}")
    assert (outcome.returncode, outcome.stdout) == (1, b"")
    assert outcome.stderr == b"no such pane: w9:p9\n"
    assert not marker.exists()
    for args in (
        ("pane", "read", "w9:p9", "--source", "recent-unwrapped", "--lines", "4"),
        ("pane", "get", "w9:p9"),
        ("pane", "process-info", "--pane", "w9:p9"),
    ):
        refused = fake.call(*args)
        assert (refused.returncode, refused.stderr) == (1, b"no such pane: w9:p9\n")
    # A closed pane is gone in the same way, however the edition still names it.
    assert fake.call("tab", "close", "w1:t1").returncode == 0
    assert fake.call("pane", "run", "w1:p1", f"printf ran > {marker}").returncode == 1
    assert not marker.exists()


@pytest.mark.parametrize(
    "args,said",
    [
        (("tab", "list", "--workspace", "w9"), b"no such workspace: w9\n"),
        (
            ("tab", "create", "--workspace", "w9", "--label", "l", "--cwd", "/w", "--no-focus"),
            b"no such workspace: w9\n",
        ),
        (("tab", "rename", "w9:t9", "x"), b"no such tab: w9:t9\n"),
        (("tab", "close", "w9:t9"), b"no such tab: w9:t9\n"),
    ],
)
def test_fake_wont_invent_a_workspace_or_tab(
    fake: _Fake, args: tuple[str, ...], said: bytes
) -> None:
    _workspace(fake)
    before = (fake.state_directory / "state.json").read_bytes()
    outcome = fake.call(*args)
    assert (outcome.returncode, outcome.stdout, outcome.stderr) == (1, b"", said)
    # Nothing was created on the way to refusing, orphan tab and stand-in shell included.
    assert (fake.state_directory / "state.json").read_bytes() == before


def test_fake_lists_no_panes_for_an_unknown_workspace(fake: _Fake) -> None:
    _workspace(fake)
    assert fake.result("pane", "list", "--workspace", "w9") == {"panes": []}


_MALFORMED = [
    (),
    ("--help",),
    ("pane",),
    ("pane", "runs", "w1:p1", "true"),
    ("status",),
    ("status", "--json", "--bogus"),
    ("status", "extra"),
    ("status", "--json", "--json"),
    ("status", "--json=true"),
    ("workspace", "list", "extra"),
    ("workspace", "create"),
    ("workspace", "create", "--label", "l", "--cwd", "/w"),
    ("workspace", "create", "--label", "l", "--no-focus"),
    ("workspace", "create", "--label", "--cwd", "/w", "--no-focus"),
    ("workspace", "create", "--label", "l", "--label", "m", "--cwd", "/w", "--no-focus"),
    ("workspace", "create", "--label=", "--cwd", "/w", "--no-focus"),
    ("workspace", "create", "--label", "l", "--cwd", "/w", "--no-focus", "--focus"),
    ("tab", "list"),
    ("tab", "list", "--workspace"),
    ("tab", "rename", "w1:t1"),
    ("tab", "rename", "w1:t1", "x", "dropped"),
    ("tab", "close"),
    ("pane", "list", "--bogus", "x"),
    ("pane", "list", "w1"),
    ("pane", "get"),
    ("pane", "get", ""),
    ("pane", "process-info", "--pane"),
    ("pane", "process-info", "w1:p1"),
    ("pane", "read"),
    ("pane", "read", "w1:p1"),
    ("pane", "read", "w1:p1", "--source", "s", "--lines", "0"),
    ("pane", "read", "w1:p1", "--source", "s", "--lines", "-4"),
    ("pane", "read", "w1:p1", "--source", "s", "--lines", "4.0"),
    ("pane", "read", "w1:p1", "--source", "s", "--lines", "x" * 2),
    ("pane", "read", "w1:p1", "--source", "s", "--lines", "0" * 5000 + "1"),
    ("pane", "read", "w1:p1", "--source", "s", "--raw"),
    ("pane", "run", "w1:p1"),
    ("pane", "run", "w1:p1", "true", "dropped"),
    ("pane", "run", "w1:p1", ""),
]


@pytest.mark.parametrize("args", _MALFORMED)
def test_fake_refuses_a_line_no_client_sends(fake: _Fake, args: tuple[str, ...]) -> None:
    _workspace(fake)
    before = (fake.state_directory / "state.json").read_bytes()
    outcome = fake.call(*args)
    assert outcome.returncode == 2, (args, outcome.stdout, outcome.stderr)
    assert outcome.stdout == b""
    assert outcome.stderr.startswith(b"fake herdr: ")
    assert b"Traceback" not in outcome.stderr
    assert (fake.state_directory / "state.json").read_bytes() == before
    # The call is still evidence, so the comparison sees the line that was refused.
    calls = (fake.state_directory / "calls.jsonl").read_text(encoding="utf-8").splitlines()
    assert json.loads(calls[-1])["argv"] == list(args)


def test_fake_misbehaviour_wins_over_the_session_but_not_the_line(fake: _Fake) -> None:
    _workspace(fake)
    hostile = "boom \x1b[31m red \u202e \u2028 done"
    fake.behave({"fail": {"pane run": hostile}})
    outcome = fake.call("pane", "run", "w9:p9", "true")
    assert outcome.returncode == 3
    assert outcome.stderr == f"{hostile}\n".encode()
    # A dropped argument stays a dropped argument, failing server or not.
    assert fake.call("pane", "run", "w9:p9").returncode == 2
    fake.behave({"raw": {"workspace list": "\udcff\udcfe{}"}})
    raw = fake.call("workspace", "list")
    assert (raw.returncode, raw.stdout) == (0, b"\xff\xfe{}")
    fake.behave({"busy": True, "pane_text": "", "fg_name": "python3"})
    info = fake.result("pane", "process-info", "--pane", "w1:p1")
    assert isinstance(info["process_info"], dict)
    shell = info["process_info"]["shell_pid"]
    assert isinstance(shell, int)
    assert info["process_info"]["foreground_process_group_id"] == shell + 2_000_000_000
    assert fake.call("pane", "read", "w1:p1", "--source", "s").stdout == b""
    fake.behave({"busy": ["w1:p9"], "fg_name": "python3"})
    info = fake.result("pane", "process-info", "--pane", "w1:p1")
    assert isinstance(info["process_info"], dict)
    assert info["process_info"]["foreground_processes"] == [
        {"pid": shell, "name": "python3", "cmdline": "python3"}
    ]


@pytest.mark.parametrize(
    "behaviour",
    [
        {"buzy": True},
        {"busy": "yes"},
        {"busy": 1},
        {"busy": [1]},
        {"busy": ["w1:p1", "w1:p1"]},
        {"fail": {"pane runs": "x"}},
        {"fail": {"status": 5}},
        {"fail": []},
        {"raw": {"status": None}},
        {"fail": {"status": "x"}, "raw": {"status": "y"}},
        {"pane_text": 5},
        {"fg_name": None},
        {"fg_name": ""},
        {"pane_path": 5},
        {"pane_path": ""},
        "{not json",
        "[]",
        '{"busy": true, "busy": false}',
        '{"busy": NaN}',
        # Well inside the size bound, and the parser's own stack is what gives up on it.
        pytest.param('{"busy":' + "[" * 50000 + "]" * 50000 + "}", id="too-deep"),
    ],
)
def test_fake_refuses_a_behaviour_no_case_meant(fake: _Fake, behaviour: object) -> None:
    _workspace(fake)
    fake.behave(behaviour)
    outcome = fake.call("status", "--json")
    assert outcome.returncode == 2, (behaviour, outcome.stdout, outcome.stderr)
    assert outcome.stdout == b""
    assert b"behaviour.json" in outcome.stderr
    assert b"Traceback" not in outcome.stderr


@pytest.mark.parametrize(
    "state",
    [
        "{not json",
        "[]",
        {"mystery": []},
        {"workspaces": {}},
        {"workspaces": [{"id": "w1"}]},
        {"workspaces": [{"id": "w1", "label": None}]},
        {"workspaces": [{"id": "w1", "label": "a"}, {"id": "w1", "label": "b"}]},
        {"tabs": [{"id": "w9:t1", "workspace": "w9", "label": "1"}]},
        {"counters": {"pane": -1}},
        {"counters": {"pane": True}},
        {"counters": {"windows": 1}},
        {"processes": [[1]]},
        {"processes": [["1", 2]]},
        {"shells": {"w1:p1": 0}},
        pytest.param('{"workspaces":' + "[" * 50000 + "]" * 50000 + "}", id="too-deep"),
        # The relationships, which the field shapes alone don't prove: a tab holds the one
        # pane it was created with, and shell records agree with recorded processes.
        {"workspaces": [{"id": "w1", "label": "l"}]},
        {
            "workspaces": [{"id": "w1", "label": "l"}],
            "tabs": [{"id": "w1:t1", "workspace": "w1", "label": "1"}],
            "shells": {"w1:p1": 424242},
            "processes": [[424242, 1]],
        },
        {
            "workspaces": [{"id": "w1", "label": "l"}],
            "tabs": [{"id": "w1:t1", "workspace": "w1", "label": "1"}],
            "panes": [
                {"id": "w1:p1", "tab": "w1:t1", "workspace": "w1", "shell": 424242, "shell_start": 1},
                {"id": "w1:p2", "tab": "w1:t1", "workspace": "w1", "shell": 424243, "shell_start": 1},
            ],
            "shells": {"w1:p1": 424242, "w1:p2": 424243},
            "processes": [[424242, 1], [424243, 1]],
        },
        {
            "workspaces": [{"id": "w1", "label": "l"}],
            "tabs": [{"id": "w1:t1", "workspace": "w1", "label": "1"}],
            "panes": [
                {"id": "w1:p1", "tab": "w1:t1", "workspace": "w1", "shell": 424242, "shell_start": 1}
            ],
        },
        {
            "workspaces": [{"id": "w1", "label": "l"}],
            "tabs": [{"id": "w1:t1", "workspace": "w1", "label": "1"}],
            "panes": [
                {"id": "w1:p1", "tab": "w1:t1", "workspace": "w1", "shell": 424242, "shell_start": 1}
            ],
            "shells": {"w1:p1": 111},
            "processes": [[424242, 1], [111, 1]],
        },
        {
            "workspaces": [{"id": "w1", "label": "l"}],
            "tabs": [{"id": "w1:t1", "workspace": "w1", "label": "1"}],
            "panes": [
                {"id": "w1:p1", "tab": "w1:t1", "workspace": "w1", "shell": 424242, "shell_start": 1}
            ],
            "shells": {"w1:p1": 424242},
            "processes": [[424242, 2]],
        },
        {
            "workspaces": [{"id": "x", "label": "l"}],
            "tabs": [{"id": "x", "workspace": "x", "label": "1"}],
            "panes": [{"id": "x", "tab": "x", "workspace": "x", "shell": 424242, "shell_start": None}],
            "shells": {"x": 424242},
            "processes": [[424242, None]],
        },
        {"processes": [[424242, 1]]},
    ],
)
def test_fake_refuses_state_it_couldnt_have_written(fake: _Fake, state: object) -> None:
    text = state if isinstance(state, str) else json.dumps(state)
    (fake.state_directory / "state.json").write_text(text, encoding="utf-8")
    outcome = fake.call("status", "--json")
    assert outcome.returncode == 2, (state, outcome.stdout, outcome.stderr)
    assert b"state.json" in outcome.stderr
    assert b"Traceback" not in outcome.stderr


def test_fake_refuses_a_state_file_that_isnt_a_file(fake: _Fake) -> None:
    (fake.state_directory / "state.json").mkdir()
    outcome = fake.call("status", "--json")
    assert (outcome.returncode, outcome.stdout) == (2, b"")
    assert b"isn't a regular file" in outcome.stderr


def test_fake_never_reuses_an_id_a_counter_fell_behind(fake: _Fake) -> None:
    _workspace(fake)
    assert fake.call("tab", "close", "w1:t1").returncode == 0
    state = fake.state()
    state["counters"] = {"workspace": 0, "tab": 0, "pane": 0}
    (fake.state_directory / "state.json").write_text(json.dumps(state), encoding="utf-8")
    created = fake.result(
        "tab", "create", "--workspace", "w1", "--label", "bob", "--cwd", "/w", "--no-focus"
    )
    assert isinstance(created["tab"], dict)
    panes = fake.result("pane", "list")
    assert isinstance(panes["panes"], list) and isinstance(panes["panes"][0], dict)
    # The closed w1:p1 keeps its shell record, so the new pane can't take its name.
    assert panes["panes"][0]["pane_id"] == "w1:p2"
    shells = fake.state()["shells"]
    assert isinstance(shells, dict) and set(shells) == {"w1:p1", "w1:p2"}


def test_fake_records_what_the_launcher_handed_it(fake: _Fake) -> None:
    environ = b"PATH=/usr/bin:/bin\0ODD=\xff\xfe\0EMPTY=\0"
    outcome = fake.call(
        "status",
        "--json",
        env={
            "HERDR_E2E_HANDED_ENVIRON": environ.hex(),
            "HERDR_E2E_HANDED_SIGNALS": "\t0000000000001001",
        },
    )
    assert outcome.returncode == 0, outcome.stderr
    calls = (fake.state_directory / "calls.jsonl").read_text(encoding="utf-8").splitlines()
    recorded = json.loads(calls[-1])
    assert recorded["environ"] == ["PATH=/usr/bin:/bin", "ODD=\udcff\udcfe", "EMPTY="]
    assert recorded["ignored_signals"] == [1, 13]


@pytest.mark.parametrize(
    "env",
    [
        {"HERDR_E2E_HANDED_ENVIRON": ""},
        {"HERDR_E2E_HANDED_ENVIRON": "zz"},
        {"HERDR_E2E_HANDED_ENVIRON": "410"},
        {"HERDR_E2E_HANDED_ENVIRON": b"A=1".hex()},
        {"HERDR_E2E_HANDED_ENVIRON": b"A\0".hex()},
        {"HERDR_E2E_HANDED_ENVIRON": b"=1\0".hex()},
        {"HERDR_E2E_HANDED_ENVIRON": b"A=1\0\0".hex()},
        {"HERDR_E2E_HANDED_SIGNALS": ""},
        {"HERDR_E2E_HANDED_SIGNALS": "  "},
        {"HERDR_E2E_HANDED_SIGNALS": "-1"},
        {"HERDR_E2E_HANDED_SIGNALS": "zz"},
        {"HERDR_E2E_HANDED_SIGNALS": "1" + "0" * 16},
    ],
)
def test_fake_wont_record_evidence_nobody_measured(fake: _Fake, env: dict[str, str]) -> None:
    # The other half stays valid, since the launcher exports both and one-sided evidence
    # refuses for its own reason below.
    handed = {
        "HERDR_E2E_HANDED_ENVIRON": b"A=1\0".hex(),
        "HERDR_E2E_HANDED_SIGNALS": "0",
        **env,
    }
    outcome = fake.call("status", "--json", env=handed)
    assert (outcome.returncode, outcome.stdout) == (2, b"")
    assert outcome.stderr.startswith(b"fake herdr: HERDR_E2E_HANDED_")
    assert not (fake.state_directory / "calls.jsonl").exists()


@pytest.mark.parametrize(
    "env",
    [
        {"HERDR_E2E_HANDED_SIGNALS": "1001"},
        {"HERDR_E2E_HANDED_ENVIRON": b"HOME=/x\0".hex()},
    ],
)
def test_fake_wont_record_half_the_launcher_evidence(fake: _Fake, env: dict[str, str]) -> None:
    # The launcher exports both on every call, so one alone isn't a direct run: filling the
    # missing half with an empty measurement is the bogus comparison the retries exist to avoid.
    outcome = fake.call("status", "--json", env=env)
    assert (outcome.returncode, outcome.stdout) == (2, b"")
    assert b"arrive together or not at all" in outcome.stderr
    assert not (fake.state_directory / "calls.jsonl").exists()


def test_fake_establishes_the_save_before_a_mutating_call_acts(fake: _Fake) -> None:
    # A temporary path that's a directory is the deterministic proxy for a full disk. The old
    # fake discovered it only after pane run had run its command and tab close had killed the
    # shell, leaking the one and still listing the other.
    _workspace(fake)
    before = (fake.state_directory / "state.json").read_bytes()
    (fake.state_directory / "state.json.tmp").mkdir()
    marker = fake.home / "ran-blocked"
    outcome = fake.call("pane", "run", "w1:p1", f"printf ran > {marker}; sleep 3")
    assert outcome.returncode == 2 and b"the state can't be kept" in outcome.stderr
    assert not marker.exists()
    panes = fake.state()["panes"]
    assert isinstance(panes, list) and isinstance(panes[0], dict)
    shell = panes[0]["shell"]
    for args in (
        ("tab", "close", "w1:t1"),
        ("tab", "rename", "w1:t1", "x"),
        ("tab", "create", "--workspace", "w1", "--label", "b", "--cwd", "/w", "--no-focus"),
        ("workspace", "create", "--label", "b", "--cwd", "/w", "--no-focus"),
    ):
        assert fake.call(*args).returncode == 2, args
    assert Path(f"/proc/{shell}").exists()
    assert (fake.state_directory / "state.json").read_bytes() == before
    # The session judges first, so a missing pane is still a missing pane, and a call that
    # doesn't change the session -- read-only, failing or lying -- needs no save channel.
    assert fake.call("pane", "run", "w9:p9", "true").returncode == 1
    assert fake.call("status", "--json").returncode == 0
    assert fake.call("pane", "read", "w1:p1", "--source", "s").returncode == 0
    fake.behave({"raw": {"pane run": "lied"}})
    assert fake.call("pane", "run", "w1:p1", "true").returncode == 0
    fake.behave({"fail": {"pane run": "boom"}})
    assert fake.call("pane", "run", "w1:p1", "true").returncode == 3
    assert (fake.state_directory / "state.json").read_bytes() == before
    (fake.state_directory / "behaviour.json").unlink()
    shutil.rmtree(fake.state_directory / "state.json.tmp")
    # A leftover regular temporary file from a crashed call is this call's to reuse, and a
    # success leaves none behind for the tree comparison to find.
    (fake.state_directory / "state.json.tmp").write_text('{"half"', encoding="utf-8")
    assert fake.call("tab", "rename", "w1:t1", "x").returncode == 0
    assert not (fake.state_directory / "state.json.tmp").exists()


@pytest.mark.parametrize(
    "behaviour,args,want",
    [
        (None, ("workspace", "list"), 0),
        ({"raw": {"workspace create": "lied"}},
         ("workspace", "create", "--label", "l", "--cwd", "/w", "--no-focus"), 0),
        ({"fail": {"workspace create": "boom"}},
         ("workspace", "create", "--label", "l", "--cwd", "/w", "--no-focus"), 3),
    ],
)
def test_fake_conjures_no_state_for_a_call_that_didnt_change_it(
    fake: _Fake, behaviour: object, args: tuple[str, ...], want: int
) -> None:
    if behaviour is not None:
        fake.behave(behaviour)
    assert fake.call(*args).returncode == want
    assert not (fake.state_directory / "state.json").exists()
    assert not (fake.state_directory / "state.json.tmp").exists()


def test_fake_never_follows_a_symlink_at_its_own_files(fake: _Fake) -> None:
    victim = fake.home / "victim.txt"
    victim.write_text("precious\n", encoding="utf-8")
    os.symlink(victim, fake.state_directory / "state.json.tmp")
    # A read-only call doesn't touch it, and a mutating one refuses rather than replacing
    # state.json with the link or writing the session into whatever it points at.
    assert fake.call("status", "--json").returncode == 0
    outcome = fake.call("workspace", "create", "--label", "l", "--cwd", "/w", "--no-focus")
    assert outcome.returncode == 2
    assert victim.read_text(encoding="utf-8") == "precious\n"
    assert (fake.state_directory / "state.json.tmp").is_symlink()
    assert not (fake.state_directory / "state.json").exists()


# The FIFO cases hang against the fake that only refused symlinks, so the fixture's timeout
# is what a regression meets rather than an assertion.
@pytest.mark.parametrize("with_reader", [False, True])
def test_fake_refuses_a_fifo_at_the_save_channel(fake: _Fake, with_reader: bool) -> None:
    _workspace(fake)
    before = (fake.state_directory / "state.json").read_bytes()
    temporary = fake.state_directory / "state.json.tmp"
    os.mkfifo(temporary)
    reader = os.open(temporary, os.O_RDONLY | os.O_NONBLOCK) if with_reader else None
    try:
        # A read-only call doesn't touch it. A mutating one used to block until a reader
        # arrived, and with one attached it succeeded and renamed the FIFO itself over
        # state.json, which is why both shapes are here.
        assert fake.call("status", "--json").returncode == 0
        outcome = fake.call("tab", "rename", "w1:t1", "x")
        assert (outcome.returncode, outcome.stdout) == (2, b"")
        assert b"state.json.tmp isn't a regular file" in outcome.stderr
        assert reader is None or os.read(reader, 65536) == b""
    finally:
        if reader is not None:
            os.close(reader)
    assert (fake.state_directory / "state.json").read_bytes() == before
    assert stat.S_ISFIFO(temporary.lstat().st_mode)


@pytest.mark.parametrize("with_reader", [False, True])
def test_fake_refuses_a_fifo_at_the_call_log(fake: _Fake, with_reader: bool) -> None:
    # The call is recorded first, so this one took a read-only status down with it: the client
    # got a timeout far from the cause instead of a refusal it could judge.
    calls = fake.state_directory / "calls.jsonl"
    os.mkfifo(calls)
    reader = os.open(calls, os.O_RDONLY | os.O_NONBLOCK) if with_reader else None
    try:
        outcome = fake.call("status", "--json")
        assert (outcome.returncode, outcome.stdout) == (2, b"")
        assert b"calls.jsonl isn't a regular file" in outcome.stderr
        assert reader is None or os.read(reader, 65536) == b""
    finally:
        if reader is not None:
            os.close(reader)
    assert not (fake.state_directory / "state.json").exists()
    assert stat.S_ISFIFO(calls.lstat().st_mode)


def test_fake_refuses_a_fifo_at_the_lock(fake: _Fake) -> None:
    # O_RDWR doesn't block on a FIFO, so this one happened to work. The lock is the same kind
    # of file as the other two, and keeping a special case nobody chose isn't worth it.
    os.mkfifo(fake.state_directory / "state.json.lock")
    outcome = fake.call("status", "--json")
    assert (outcome.returncode, outcome.stdout) == (2, b"")
    assert b"state.json.lock isn't a regular file" in outcome.stderr
    assert not (fake.state_directory / "calls.jsonl").exists()
    assert not (fake.state_directory / "state.json").exists()


def test_fake_ends_what_it_started_when_the_write_fails_part_way(
    fake: _Fake, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Establishing the channel can't promise the write itself, since a disk can fill between
    # them. Only the write is failed here: main and the spawn are the real ones, and the wrapper
    # records the PID the real spawn returned so the case can ask about exactly that process.
    # The command keeps a real child in its group, because bash execs a lone sleep and a case
    # built on that can't tell a group signal from a single PID.
    _workspace(fake)
    before = (fake.state_directory / "state.json").read_bytes()
    spec = importlib.util.spec_from_file_location("_fake_herdr_midwrite", fake.program)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    spawned: list[tuple[int, int | None]] = []
    real_spawn = module._spawn
    child_note = fake.home / "child"

    def recording(state: object, argv: object, environment: object) -> object:
        pid, ticks = real_spawn(state, argv, environment)
        spawned.append((int(pid), ticks if isinstance(ticks, int) else None))
        return pid, ticks

    def full(*args: object, **kwargs: object) -> None:
        # The disk fills only once the child really exists, or the call could end the leader
        # before bash forks it and the case would pin nothing on a hot machine.
        deadline = time.monotonic() + 30
        while not child_note.exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        raise OSError(28, "No space left on device")

    def fields(pid: int) -> list[str] | None:
        try:
            return Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[-1].split()
        except OSError:
            return None

    def ended(pid: int, ticks: int | None) -> bool:
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            current = fields(pid)
            if current is None or current[0] == "Z" or int(current[19]) != ticks:
                return True
            time.sleep(0.02)
        return False

    note = shlex.quote(str(child_note))
    # Far longer than the waits above, so a child only a group signal can end can't pass by
    # finishing on its own; the cleanup below ends it exactly whatever happens.
    command = (
        "sleep 300 & child=$!; "
        f"printf '%s %s' \"$child\" \"$(cut -d' ' -f22 /proc/$child/stat)\" > {note}.part; "
        f"mv {note}.part {note}; wait"
    )
    monkeypatch.setattr(module, "_spawn", recording)
    monkeypatch.setattr(json, "dump", full)
    monkeypatch.setattr(sys, "argv", ["herdr", "pane", "run", "w1:p1", command])
    monkeypatch.delenv("HERDR_E2E_HANDED_ENVIRON", raising=False)
    monkeypatch.delenv("HERDR_E2E_HANDED_SIGNALS", raising=False)
    started: list[tuple[int, int | None]] = []
    try:
        assert module.main() == 2
        child_pid, child_ticks = (int(part) for part in child_note.read_text().split())
        started = [*spawned, (child_pid, child_ticks)]
        assert child_pid != spawned[0][0]
        for pid, ticks in started:
            assert ticks is not None and ended(pid, ticks), f"still running: {pid}"
    finally:
        # A regression leaves real sleeps behind, so end exactly these processes while their
        # start ticks still match, whatever the assertions said.
        for pid, ticks in started or spawned:
            current = fields(pid)
            if current is not None and current[0] != "Z" and int(current[19]) == ticks:
                try:
                    os.kill(pid, signal.SIGKILL)
                except OSError:
                    pass
        if spawned:
            try:
                os.waitpid(spawned[0][0], os.WNOHANG)
            except OSError:
                pass
    assert (fake.state_directory / "state.json").read_bytes() == before
    assert not (fake.state_directory / "state.json.tmp").exists()
