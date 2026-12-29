"""Unit tests for the #3402 agentctl core eval.

The helpers get tested directly, because they're where the eval could
lie: an environment that inherits a token, a PATH directory that
smuggles the suite back in, a tree check that waves a journal through,
or a process check that counts the eval itself and therefore never
passes. CI runs the live walk itself, in ``python.agentctl.core-eval``
against the binary ``python.agentctl.build-rust`` publishes. The live
case here still needs ``AGENTCTL_CORE_EVAL_BIN`` to name a binary,
because this file also runs in a component suite that builds nothing; a
wiring test below pins the graph step instead.
"""

from __future__ import annotations

import hashlib
import json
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
        _record("adopt worker", stderr=(
            "agentctl: warning: tab gardening isn't running cleanly "
            "(systemctl is not installed, so no systemd runner can be "
            "probed)\n")),
        _record("list", stdout="[]"),
    ]
    ambience = ev.missing_tool_ambience(records)
    assert len(ambience) == 3, ambience
    assert any("systemctl is not installed" in line for line in ambience)
    assert any("no Herdr workspace" in line for line in ambience)
    assert any("cannot run systemctl" in line for line in ambience)
    assert ev.missing_tool_ambience([_record("list", stdout="[]")]) == []


def test_the_tab_timer_warning_is_accepted_on_a_start_and_nowhere_else(
        ) -> None:
    warning = ev.ACCEPTED_TAB_TIMER_WARNING + "\n"
    records = [_record("start worker", stderr=warning),
               _record("start reviewer", stderr=warning)]
    assert ev.missing_tool_ambience(records) == []
    assert len(ev.accepted_tab_timer_warnings(records)) == 2
    # The same words on another command, a reworded line, and a second
    # absent-tool line beside the accepted one all stay findings.
    for record in (_record("status worker", stderr=warning),
                   _record("adopt worker", stderr=warning),
                   _record("list", stderr=warning),
                   _record("start worker", stderr=warning.replace(
                       "isn't running cleanly", "is off")),
                   _record("start named", stderr=warning,
                           ordinary=False)):
        assert ev.accepted_tab_timer_warnings([record]) == [], record
    beside = [_record("start worker", stderr=warning + (
        "agentctl: warning: no Herdr workspace is known\n"))]
    assert len(ev.accepted_tab_timer_warnings(beside)) == 1
    ambience = ev.missing_tool_ambience(beside)
    assert len(ambience) == 1 and "Herdr workspace" in ambience[0]
    assert ev.missing_tool_ambience(
        [_record("status worker", stderr=warning)])


def test_the_tab_timer_json_detail_is_accepted_on_a_start_and_nowhere_else(
        ) -> None:
    # The detail line as the live walk captured it: the degraded
    # tab_hygiene_default object repeats the warning under "detail",
    # without the stderr prefix. The literal is spelled out here rather
    # than read from the eval, so the test can actually disagree with it.
    detail = (
        '    "detail": "tab gardening isn\'t running cleanly '
        '(systemctl is not installed, so no systemd runner can be '
        'probed), and the automatic timer left the existing runner '
        'state alone",\n')
    warning = ev.ACCEPTED_TAB_TIMER_WARNING + "\n"
    both = [_record("start worker", stderr=warning, stdout=(
        '{\n  "tab_hygiene_default": {\n    "state": "degraded",\n'
        + detail
        + '    "fix": "run agentctl tabs check, then agentctl tabs '
          'enable --timer when the dry run is safe"\n  }\n}\n'))]
    assert ev.missing_tool_ambience(both) == []
    accepted = ev.accepted_tab_timer_warnings(both)
    assert len(accepted) == 1 and "agentctl: warning:" in accepted[0]
    assert ev.missing_tool_ambience(
        [_record("start worker", stdout=detail)]) == []
    # Nothing near it is accepted: the same field on another command,
    # a rewording, another key, a field that ends the object, extra
    # text on the line, or either spelling on the wrong stream.
    for record in (_record("status worker", stdout=detail),
                   _record("adopt worker", stdout=detail),
                   _record("list", stdout=detail),
                   _record("start worker", stdout=detail.replace(
                       "isn't running cleanly", "is off")),
                   _record("start worker", stdout=detail.replace(
                       '"detail"', '"problem"')),
                   _record("start worker", stdout=detail.rstrip(",\n")),
                   _record("start worker",
                           stdout=detail.rstrip("\n") + " // note\n"),
                   _record("start worker", stderr=detail),
                   _record("start worker", stdout=warning)):
        assert ev.accepted_tab_timer_warnings([record]) == [], record
        assert ev.missing_tool_ambience([record]), record
    # Another absent-tool field beside the accepted one still fails.
    beside = [_record("start worker", stderr=warning, stdout=detail + (
        '    "keeper": "cannot run systemctl: No such file",\n'))]
    ambience = ev.missing_tool_ambience(beside)
    assert len(ambience) == 1 and "cannot run systemctl" in ambience[0]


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
    # Both halves of the one fake must compile as the programs they'll
    # run as. A nested string that ate its own escapes once left the
    # terminal half dying on a syntax error inside a pane, where the
    # only symptom was a startup timeout a minute later.
    compile(ev.FAKE_CLAUDE.replace("__ROOT__", repr("/x")), "h", "exec")
    compile(ev.FAKE_TUI.replace("__ROOT__", repr("/x")), "t", "exec")
    compile(ev.fake_claude_source(Path("/x")), "c", "exec")
    assert "fake harness ready" in ev.FAKE_TUI
    assert "'-p' in sys.argv[1:]" in ev.fake_claude_source(Path("/x"))


def test_the_interactive_environment_keeps_the_tmux_socket_inside(
        tmp_path: Path) -> None:
    env = ev.interactive_environment(tmp_path)
    assert env["TMUX_TMPDIR"] == str(tmp_path / "tmp")
    # Nothing else differs: the interactive walk isn't a chance to
    # smuggle the host's environment back in.
    assert {k: v for k, v in env.items() if k != "TMUX_TMPDIR"} == \
        ev.clean_environment(tmp_path)
    # The pane shell's history is its own file, not agentctl state.
    assert ev.core_tree_problems(
        {**CORE_ENTRIES, "home/.bash_history": "file",
         "interactive-registry/archive/worker-1/agent.json": "file",
         "sysbin/tmux": "symlink"}) == []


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


def test_redaction_strips_identity_and_keeps_the_record() -> None:
    root = Path("/home/someone/capture")
    uuid = "8e40c9ca-9f22-4e66-aa52-67552ea10309"
    texts = {
        "registry/agents/worker/agent.json": json.dumps({
            "cwd": "/home/someone/capture/work",
            "created_at": 1798052386.0002437,
            "harness_identity": {
                "boot_id": "251ab866-8ed1-4b5a-a670-c29f051d7b9a",
                "executable_device": 34, "executable_inode": 70720228,
                "pid": 3803364, "starttime_ticks": 136087376},
            "session": uuid, "standing": True,
            "token": "1798052386000243613-3803364"}, indent=2),
        f"home/.claude/projects/-home-someone-capture-work/{uuid}.jsonl":
            '{"type": "user", "uuid": "' + uuid + '"}\n',
        "registry/agents/worker/events/1.jsonl":
            '{"text": "[from muse:1437894@somehost via agentctl]\\nhello",'
            ' "commit": "72ebca11c0d9e7fdffa12fcc933f55cb488fdd0c",'
            ' "argv_sha256": "' + "a" * 64 + '", "line": "ln-826c8f0eef31",'
            ' "wrapper_pid": 3803230}\n',
    }
    needles = [str(root), ev.encoded_path(str(root)), "somehost",
               "someone", "/home/someone"]
    redacted, counts = ev.redact_fixture(texts, root, needles)
    assert ev.fixture_leaks(redacted, needles) == []
    # One real value, one fixture value, in paths and contents alike.
    names = sorted(redacted)
    transcript = next(name for name in names if name.startswith("home/"))
    assert transcript.startswith(
        "home/.claude/projects/-core-eval-fixture-work/")
    record = json.loads(redacted["registry/agents/worker/agent.json"])
    assert record["session"] in transcript
    assert record["session"] != uuid
    # The token keeps its timestamp and loses the pid that minted it,
    # and that pid maps the same way as the identity field.
    assert record["token"].startswith("1798052386000243613-")
    assert record["token"].endswith(str(record["harness_identity"]["pid"]))
    assert record["created_at"] == 1798052386.0002437
    assert record["standing"] is True
    events = redacted["registry/agents/worker/events/1.jsonl"]
    assert "72ebca11c0d9e7fdffa12fcc933f55cb488fdd0c" in events
    assert "[from fixture@fixture-host via agentctl]" in events
    assert counts["sender"] == 1 and counts["uuid"] >= 3
    for name, text in texts.items():
        renamed = dict(zip(texts, redacted))[name]
        assert ev.text_shape(name, text) == ev.text_shape(
            renamed, redacted[renamed]), name
    # The leak check isn't decorative.
    assert ev.fixture_leaks(texts, needles)
    assert ev.fixture_leaks({"x": "/home/other/thing"}, ())
    assert ev.fixture_leaks(
        {"x": "[from a@b via agentctl]"}, ())


def test_assignment_keys_and_fixture_changes() -> None:
    assert ev.assignment_keys(
        {"name": "w", "headless": {"session": "s"}}) == []
    assert ev.assignment_keys(
        [{"assignment": None}, {"x": {"AssignmentState": "unknown"}}]
    ) == ["[0].assignment", "[1].x.AssignmentState"]
    before = {"a": "1", "b": "dir"}
    assert ev.fixture_changes(before, dict(before)) == ([], [])
    assert ev.fixture_changes(
        before, {"a": "2", "b": "dir", "c.lock": "x"}) == (
            ["a"], ["c.lock"])
    assert ev.fixture_changes(before, {"b": "dir"}) == (["a"], [])


OLD_FIXTURES = {
    "0.1.0": ("72ebca11c0d9e7fdffa12fcc933f55cb488fdd0c", 69),
    "0.5.2": ("28d7a5e5c2de8eec9d77ea848ecf5c535dac9a9c", 69),
    "0.49.5": ("6e8c7e864db28b9bf147929230d4d8c42ff9aa8c", 0),
}


@pytest.mark.parametrize("version", sorted(OLD_FIXTURES))
def test_captured_fixtures_are_real_and_redacted(version: str) -> None:
    source = ev.OLD_RECORDS_DEFAULT / version
    manifest = json.loads((source / "manifest.json").read_text())
    commit, doctor_exit = OLD_FIXTURES[version]
    assert manifest["binary"]["version"] == version
    assert manifest["binary"]["commit"] == commit
    assert manifest["binary"]["snapshot_built_at"]
    # The event log itself names the wrapper that wrote it, so the
    # manifest can't claim a provenance the record doesn't back up.
    first = json.loads(
        (source / "registry/agents/worker/events/1.jsonl")
        .read_text().splitlines()[0])
    assert first["data"]["wrapper"]["commit"] == commit
    assert first["data"]["wrapper"]["dirty"] is False
    texts = {}
    for name, entry in manifest["files"].items():
        data = (source / name).read_bytes()
        assert hashlib.sha256(data).hexdigest() == entry["sha256"], name
        texts[name] = data.decode()
    assert ev.fixture_leaks(texts, ()) == []
    assert "assignment" not in json.dumps(
        [json.loads(text) for name, text in texts.items()
         if name.endswith("agent.json")]).lower()
    observed = manifest["observations"]
    assert observed["worker"]["standing"] is True
    assert observed["headless_pinned"] == {
        "flag": "--pinned on start, exit 0",
        "record": "absent", "status": "absent"}
    assert observed["pinned_pane"]["pinned"] is True
    assert observed["pinned_pane"]["lifecycle"] == "launch_failed"
    assert observed["tmux_attempt"]["kept"] is None
    assert observed["reviewer"]["lifecycle"] == "stopped"
    assert observed["queue"]["worker_processed"] == 4
    assert observed["queue"]["worker_pending"] == 1
    assert observed["queue"]["reviewer_processed"] == 2
    assert observed["doctor_at_capture"]["exit"] == doctor_exit
    assert manifest["directories"]["registry"] == 0o700
    assert manifest["redaction"]["omitted"] == [
        "registry/agents/worker/control.sock (socket)"]
    args = [command["args"] for command in manifest["commands"]]
    assert ["--version"] in args
    assert any("--pinned" in command and "worker" in command
               for command in args)
    assert any(command[:2] == ["stop", "reviewer"] for command in args)
    pane = json.loads(
        (source / "pinned-registry/agents/pane/agent.json").read_text())
    assert pane["pinned"] is True and pane["mode"] == "interactive"


def test_staging_repoints_paths_modes_and_empty_directories(
        tmp_path: Path) -> None:
    evaluation = ev.CoreEval(source_binary=SCRIPT, root=tmp_path)
    source = ev.OLD_RECORDS_DEFAULT / "0.1.0"
    manifest = json.loads((source / "manifest.json").read_text())
    staged = evaluation.stage_fixture("old records (0.1.0)", source,
                                      manifest)
    record = json.loads(
        (staged / "registry/agents/worker/agent.json").read_text())
    assert record["cwd"] == str(staged / "work")
    assert (staged / "registry").stat().st_mode & 0o777 == 0o700
    assert (staged / "registry/aliases").is_dir()
    assert (staged / "registry/agents/worker/queue/failed").is_dir()
    transcripts = list((staged / "home/.claude/projects").glob("*/*.jsonl"))
    assert len(transcripts) == 2
    assert transcripts[0].parent.name == ev.encoded_path(
        str(staged / "work"))
    assert ev.FIXTURE_PLACEHOLDER_ROOT not in "".join(
        path.read_text() for path in staged.rglob("*") if path.is_file())


def test_missing_fixtures_and_a_capture_without_a_root_say_so(
        tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    evaluation = ev.CoreEval(source_binary=SCRIPT, root=tmp_path,
                             old_records_source=tmp_path / "nothing")
    evaluation.old_records()
    assert evaluation.not_covered == ["old-record-fixtures"]
    assert ev.main(["--agentctl", str(SCRIPT),
                    "--capture-old-record", str(tmp_path / "out")]) == 1
    assert "needs a short --root" in capsys.readouterr().err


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
                       "default headless start: PASS",
                       "FINDING default-headless-installs-unit:",
                       "headless pinned: PASS",
                       "plain revive after stop: PASS",
                       "missing backend: PASS",
                       # The automatic tab timer warns on a start
                       # where no systemctl stands, and that visible
                       # degraded state is accepted by decision;
                       # anything beyond it would still be a finding.
                       "tab timer warning: ACCEPTED",
                       "systemctl is not installed",
                       "missing tools: PASS",
                       "NOT-COVERED fake-terminal-backend:",
                       "old records (0.1.0): PASS",
                       "old records (0.5.2): PASS",
                       "old records (0.49.5): PASS",
                       "old records: PASS — 3 released registries",
                       "no answer carries an assignment field",
                       "nothing asked for a migration",
                       "NOT-COVERED old-interactive-records:",
                       "NOT-COVERED enabling-reporting-in-place:",
                       "filesystem diff and processes: PASS",
                       "core map:"):
            assert needle in proc.stdout, needle
        assert "FINDING missing-tools-warn:" not in proc.stdout
        # Interactive core runs where the host has tmux and says why
        # not where it hasn't; either way it isn't silent.
        assert ("interactive (real tmux, fake harness on PATH): PASS"
                in proc.stdout) == (shutil.which("tmux") is not None)
        if shutil.which("tmux") is None:
            assert "NOT-COVERED interactive-fake-harness:" in proc.stdout
        assert list((root / "r" / "dist").iterdir()) == [
            root / "r" / "dist" / "agentctl"]
    finally:
        shutil.rmtree(root, ignore_errors=True)


def test_the_graph_runs_this_walk_on_the_built_artifact() -> None:
    # Beside the shards, not inside one (#3402): real wrappers and a tmux
    # server shouldn't sit under a cap measured for pytest, and a direct
    # script step has no skip for the receipt to hide behind.
    import validate
    from dagrun.io import dag_from_path

    steps = dag_from_path(REPO_ROOT / "validation.dag.yaml").by_tag()
    walk = steps["python.agentctl.core-eval"]
    assert "rust_agentctl()" in walk.cmd
    assert 'scripts/agentctl_core_eval.py --agentctl "$agentctl_bin"' in walk.cmd
    assert walk.deps == ["python.agentctl.build-rust"]
    assert [(d.step, d.artifact) for d in walk.artifact_deps] == [
        ("python.agentctl.build-rust", "agentctl-adapters")]
    # Agentctl's own paths reach the walk through the component label, the
    # way they reach the shards; the eval's paths are named exactly, since
    # repository-infrastructure owns them.
    assert "component-agentctl" in walk.labels
    _groups, _because, components, _cb = validate.selection_for(
        ["rs/agentctl/src/lib.rs"])
    assert "agentctl" in components
    for path in ("scripts/agentctl_core_eval.py",
                 "py/tests/test_agentctl_core_eval.py"):
        assert validate.PATH_STEPS[path] == ("python.agentctl.core-eval",)
