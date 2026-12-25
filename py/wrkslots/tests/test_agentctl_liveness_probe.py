"""The agentctl-backed running check reports dead only after agentctl retired the agent."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from collections.abc import Callable, Iterator
from pathlib import Path
from types import ModuleType

import pytest

PROBE = Path(__file__).resolve().parents[1] / "examples" / "agentctl_liveness_probe.py"


def boot_id() -> str:
    return Path("/proc/sys/kernel/random/boot_id").read_text(encoding="ascii").strip()


def identity(pid: int) -> dict[str, object]:
    stat = Path(f"/proc/{pid}/stat").read_text(encoding="ascii")
    ticks = int(stat[stat.rindex(")") + 2 :].split()[19])
    return {"pid": pid, "starttime_ticks": ticks, "boot_id": boot_id(), "version": 1}


def write_record(path: Path, name: str, **fields: object) -> None:
    path.mkdir(parents=True)
    (path / "agent.json").write_text(json.dumps({"name": name, **fields}), encoding="utf-8")


def run(project: Path, agent: str) -> tuple[int, str]:
    env = {key: value for key, value in os.environ.items() if key != "AGENTCTL_REGISTRY"}
    env["WRKSLOTS_PROJECT_ROOT"] = str(project)
    done = subprocess.run(
        [sys.executable, str(PROBE), agent], env=env, capture_output=True, text=True, check=False
    )
    return done.returncode, done.stdout


@pytest.fixture
def exited_identity() -> dict[str, object]:
    child = subprocess.Popen([sys.executable, "-c", "pass"])
    recorded = identity(child.pid)
    child.wait()
    return recorded


@pytest.fixture
def pane_holder() -> Iterator[str]:
    pane = f"wTEST:p{os.getpid()}"
    env = dict(os.environ, HERDR_PANE_ID=pane)
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(3600)"], env=env)
    try:
        yield pane
    finally:
        child.kill()
        child.wait()


def test_archived_record_with_exited_process_is_dead(
    tmp_path: Path, exited_identity: dict[str, object]
) -> None:
    write_record(
        tmp_path / ".agentctl/archive/w1-abc",
        "w1",
        custom_process_identity=exited_identity,
        pane_id="wTEST:p-gone",
    )
    code, out = run(tmp_path, "w1")
    assert (code, out.split()[:3]) == (0, ["dead", "agent=w1", "rc=0"])


def test_active_record_with_live_process_is_alive(tmp_path: Path) -> None:
    write_record(tmp_path / ".agentctl/w1", "w1", custom_process_identity=identity(os.getpid()))
    code, out = run(tmp_path, "w1")
    assert (code, out.split()[:3]) == (1, ["alive", "agent=w1", "rc=1"])
    assert len(out.splitlines()) == 1


def test_active_record_without_live_process_is_unverifiable(
    tmp_path: Path, exited_identity: dict[str, object]
) -> None:
    write_record(tmp_path / ".agentctl/w1", "w1", custom_process_identity=exited_identity)
    assert run(tmp_path, "w1")[0] == 2


def test_archived_record_whose_process_lives_is_alive(tmp_path: Path) -> None:
    write_record(
        tmp_path / ".agentctl/archive/w1-abc", "w1", custom_process_identity=identity(os.getpid())
    )
    assert run(tmp_path, "w1")[0] == 1


def test_archived_record_whose_pane_is_still_occupied_is_unverifiable(
    tmp_path: Path, exited_identity: dict[str, object], pane_holder: str
) -> None:
    write_record(
        tmp_path / ".agentctl/archive/w1-abc",
        "w1",
        custom_process_identity=exited_identity,
        pane_id=pane_holder,
    )
    assert run(tmp_path, "w1")[0] == 2


def test_unknown_agent_and_prefix_collisions_are_unverifiable(tmp_path: Path) -> None:
    write_record(tmp_path / ".agentctl/archive/w1-extra-abc", "w1-extra")
    assert run(tmp_path, "w1")[0] == 2
    assert run(tmp_path, "nobody")[0] == 2


def test_identity_without_boot_id_is_unverifiable(
    tmp_path: Path, exited_identity: dict[str, object]
) -> None:
    broken = {key: value for key, value in exited_identity.items() if key != "boot_id"}
    write_record(tmp_path / ".agentctl/archive/w1-abc", "w1", custom_process_identity=broken)
    assert run(tmp_path, "w1")[0] == 2


def test_malformed_name_and_record_are_unverifiable(tmp_path: Path) -> None:
    assert run(tmp_path, "Bad Name")[0] == 2
    (tmp_path / ".agentctl/archive/w1-abc").mkdir(parents=True)
    (tmp_path / ".agentctl/archive/w1-abc/agent.json").write_text("{", encoding="utf-8")
    assert run(tmp_path, "w1")[0] == 2


def history(*names: str) -> list[dict[str, object]]:
    return [{"name": name, "renamed_at": 1.0, "journal_id": f"{index:032x}"}
            for index, name in enumerate(names)]


def test_renamed_live_agent_is_alive_under_its_old_name(tmp_path: Path) -> None:
    registry = tmp_path / ".agentctl"
    write_record(registry / "new", "new", name_history=history("old"),
                 harness_identity=identity(os.getpid()))
    assert run(tmp_path, "old") == (1, "alive agent=old rc=1 reason=active-record-process-alive\n")


def test_earlier_stopped_archive_does_not_make_a_renamed_live_agent_dead(
    tmp_path: Path, exited_identity: dict[str, object],
) -> None:
    # The false-dead case: OLD was stopped once, a later OLD was renamed NEW and still runs.
    registry = tmp_path / ".agentctl"
    write_record(registry / "archive" / "old-aaaa", "old", custom_process_identity=exited_identity)
    write_record(registry / "new", "new", name_history=history("old"),
                 harness_identity=identity(os.getpid()))
    assert run(tmp_path, "old")[0] == 1


def test_rename_chain_is_followed(tmp_path: Path) -> None:
    registry = tmp_path / ".agentctl"
    write_record(registry / "third", "third", name_history=history("first", "second"),
                 harness_identity=identity(os.getpid()))
    assert run(tmp_path, "first")[0] == 1
    assert run(tmp_path, "second")[0] == 1


def test_renamed_then_stopped_agent_is_dead_under_its_old_name(
    tmp_path: Path, exited_identity: dict[str, object],
) -> None:
    registry = tmp_path / ".agentctl"
    write_record(registry / "archive" / "new-bbbb", "new", name_history=history("old"),
                 harness_identity=exited_identity)
    code, out = run(tmp_path, "old")
    assert code == 0
    assert out.startswith(
        f"dead agent=old rc=0 reason=stopped-by-agentctl archived={registry / 'archive' / 'new-bbbb'} "
    )


def test_incomplete_rename_is_unverifiable(tmp_path: Path) -> None:
    registry = tmp_path / ".agentctl"
    (registry / ".renames").mkdir(parents=True)
    (registry / ".renames" / "tok.json").write_text(
        json.dumps({"old": "old", "new": "new"}), encoding="utf-8")
    assert run(tmp_path, "old") == (2, "unverifiable agent=old rc=2 reason=rename-incomplete\n")
    assert run(tmp_path, "new")[0] == 2


def test_adopted_archive_keeps_blocking_while_its_runtime_lives(tmp_path: Path) -> None:
    # Stopping an adopted agent unregisters it without ending its runtime.
    registry = tmp_path / ".agentctl"
    write_record(registry / "archive" / "renamed-cccc", "renamed", adapter="herdr-foreign",
                 name_history=history("adopted"), foreign_shell_identity=identity(os.getpid()))
    assert run(tmp_path, "adopted")[0] == 1


def test_unreadable_record_makes_any_name_unverifiable(tmp_path: Path) -> None:
    registry = tmp_path / ".agentctl"
    (registry / "archive" / "broken-dddd").mkdir(parents=True)
    (registry / "archive" / "broken-dddd" / "agent.json").write_text("{", encoding="utf-8")
    code, line = run(tmp_path, "other")
    assert code == 2 and "reason=error:" in line


def test_a_corrupt_active_record_is_unverifiable_not_dead(
    tmp_path: Path, exited_identity: dict[str, object],
) -> None:
    registry = tmp_path / ".agentctl"
    (registry / "old").mkdir(parents=True)
    (registry / "old" / "agent.json").write_text("{}", encoding="utf-8")
    write_record(registry / "archive" / "old-eeee", "old", custom_process_identity=exited_identity)
    code, line = run(tmp_path, "old")
    assert code == 2 and "has_no_name" in line


def test_a_former_name_beyond_the_history_cap_still_finds_the_live_lifetime(
    tmp_path: Path, exited_identity: dict[str, object],
) -> None:
    registry = tmp_path / ".agentctl"
    write_record(registry / "archive" / "old-ffff", "old", custom_process_identity=exited_identity)
    write_record(registry / "new", "new", name_history=history("recent"), former_names=["old"],
                 harness_identity=identity(os.getpid()))
    assert run(tmp_path, "old")[0] == 1


def test_a_name_no_record_carries_is_the_one_bound_no_record_line(tmp_path: Path) -> None:
    """A readable registry with no record of the name says exactly that, on one line.

    `wrkslots remove --attest-agent-stopped` accepts a coordinator's attestation
    only for this answer, so its shape is part of the protocol.
    """

    (tmp_path / ".agentctl").mkdir()
    assert run(tmp_path, "hold-x") == (
        2, "unverifiable agent=hold-x rc=2 reason=no-agentctl-record\n"
    )
    write_record(tmp_path / ".agentctl/archive/other-abc", "other")
    assert run(tmp_path, "hold-x") == (
        2, "unverifiable agent=hold-x rc=2 reason=no-agentctl-record\n"
    )


def test_a_missing_registry_is_not_a_no_record_answer(tmp_path: Path) -> None:
    """A registry that is not there says nothing about the agent.

    A misconfigured registry location must not make every agent look
    unregistered, or a coordinator's attestation would be accepted for an agent
    whose real registry still records it.
    """

    assert run(tmp_path, "hold-x") == (
        2, "unverifiable agent=hold-x rc=2 reason=no-agentctl-registry\n"
    )
    (tmp_path / ".agentctl").write_text("not a directory\n", encoding="utf-8")
    assert run(tmp_path, "hold-x") == (
        2, "unverifiable agent=hold-x rc=2 reason=no-agentctl-registry\n"
    )


TRIPWIRE_TEXT = (
    "agentctl registry layout 2: each agent lives in agents/<name>/ and its locks in locks/. "
    "This file is not an agent; it makes agentctl builds older than layout 2 refuse this "
    "registry instead of misreading it. Upgrade agentctl."
)


def layout_two(project: Path) -> Path:
    """An agentctl registry in layout 2 (#593 registry-agents-subdir), with its tripwire."""
    agents = project / ".agentctl/agents"
    agents.mkdir(parents=True)
    (project / ".agentctl/locks").mkdir()
    (agents / "agent.json").write_text(json.dumps(TRIPWIRE_TEXT) + "\n", encoding="utf-8")
    return agents


def test_a_layout_two_live_agent_is_alive_and_a_stopped_one_is_dead(
    tmp_path: Path, exited_identity: dict[str, object]
) -> None:
    agents = layout_two(tmp_path)
    write_record(agents / "w1", "w1", custom_process_identity=identity(os.getpid()))
    write_record(
        tmp_path / ".agentctl/archive/w2-abc", "w2",
        custom_process_identity=exited_identity, pane_id="wTEST:p-gone",
    )
    assert run(tmp_path, "w1")[0] == 1
    assert run(tmp_path, "w2")[0] == 0
    # The tripwire and the layout's own directories are not agents.
    code, out = run(tmp_path, "agents")
    assert (code, out.split()[3]) == (2, "reason=no-agentctl-record")


def test_a_live_agent_moved_to_layout_two_never_looks_dead(
    tmp_path: Path, exited_identity: dict[str, object]
) -> None:
    # An earlier agent of the same name was stopped; the live one now lives in agents/.
    write_record(
        tmp_path / ".agentctl/archive/w1-old", "w1",
        custom_process_identity=exited_identity, pane_id="wTEST:p-gone",
    )
    agents = layout_two(tmp_path)
    write_record(agents / "w1", "w1", custom_process_identity=identity(os.getpid()))
    code, out = run(tmp_path, "w1")
    assert (code, out.split()[:3]) == (1, ["alive", "agent=w1", "rc=1"])


def test_both_layouts_are_read_while_a_registry_is_mixed(tmp_path: Path) -> None:
    agents = layout_two(tmp_path)
    write_record(tmp_path / ".agentctl/w1", "w1", custom_process_identity=identity(os.getpid()))
    write_record(agents / "w2", "w2", custom_process_identity=identity(os.getpid()))
    assert run(tmp_path, "w1")[0] == 1
    assert run(tmp_path, "w2")[0] == 1


def test_a_probe_older_than_layout_two_fails_closed_on_the_tripwire(
    tmp_path: Path, exited_identity: dict[str, object]
) -> None:
    """The pre-layout-2 probe read only REGISTRY/*/agent.json, so it would miss a moved live agent
    and, with a stopped namesake archived, call it dead. The tripwire makes it refuse instead."""
    old_probe = PROBE.read_text(encoding="utf-8")
    start = old_probe.index("    # The top level first, then agents/")
    end = old_probe.index("    active = matching(active_paths, agent, skip_foreign=True)")
    legacy = old_probe[:start] + (
        "    active_paths = sorted(\n"
        "        path / \"agent.json\" for path in registry.iterdir()\n"
        "        if NAME.fullmatch(path.name) and path.name != \"archive\" and (path / \"agent.json\").exists()\n"
        "    )\n"
    ) + old_probe[end:]
    legacy = legacy.replace(
        "matching(active_paths, agent, skip_foreign=True)", "matching(active_paths, agent)"
    )
    legacy_probe = tmp_path / "legacy_probe.py"
    legacy_probe.write_text(legacy, encoding="utf-8")
    project = tmp_path / "project"
    write_record(
        project / ".agentctl/archive/w1-old", "w1",
        custom_process_identity=exited_identity, pane_id="wTEST:p-gone",
    )
    agents = layout_two(project)
    write_record(agents / "w1", "w1", custom_process_identity=identity(os.getpid()))
    env = {key: value for key, value in os.environ.items() if key != "AGENTCTL_REGISTRY"}
    env["WRKSLOTS_PROJECT_ROOT"] = str(project)
    done = subprocess.run(
        [sys.executable, str(legacy_probe), "w1"], env=env, capture_output=True, text=True,
        check=False,
    )
    assert done.returncode == 2, done.stdout
    assert done.stdout.startswith("unverifiable agent=w1 rc=2"), done.stdout


def test_a_foreign_nonobject_active_record_is_skipped_not_fatal(
    tmp_path: Path, exited_identity: dict[str, object]
) -> None:
    """One foreign agent's malformed record must not block every verdict (#295)."""
    registry = tmp_path / ".agentctl"
    write_record(registry / "archive/w1-abc", "w1", custom_process_identity=exited_identity)
    foreign = registry / "agents" / "foreign"
    foreign.mkdir(parents=True)
    (foreign / "agent.json").write_text('"not a record"\n', encoding="utf-8")
    code, out = run(tmp_path, "w1")
    assert code == 0, out


def test_the_queried_agents_nonobject_record_stays_fatal(tmp_path: Path) -> None:
    registry = tmp_path / ".agentctl"
    own = registry / "agents" / "w1"
    own.mkdir(parents=True)
    (own / "agent.json").write_text('"not a record"\n', encoding="utf-8")
    code, out = run(tmp_path, "w1")
    assert code == 2 and "reason=error:" in out


def test_a_dead_verdict_names_the_newest_archived_record_and_its_time(
    tmp_path: Path, exited_identity: dict[str, object],
) -> None:
    """#994: the archive the verdict rests on, and when it was written, are its evidence."""

    archive = tmp_path / ".agentctl" / "archive"
    write_record(archive / "w1-old", "w1", custom_process_identity=exited_identity)
    write_record(archive / "w1-new", "w1", custom_process_identity=exited_identity)
    os.utime(archive / "w1-old" / "agent.json", (1_700_000_000, 1_700_000_000))
    os.utime(archive / "w1-new" / "agent.json", (1_800_000_000, 1_800_000_000))
    assert run(tmp_path, "w1") == (
        0,
        f"dead agent=w1 rc=0 reason=stopped-by-agentctl archived={archive / 'w1-new'} "
        "archived_at=2027-01-15T08:00:00+00:00\n",
    )



# --- #3434 liveness-probes-cli: one bound line, whatever the evidence looks like ---

FIXTURE = Path(__file__).resolve().parents[1] / "examples" / "liveness_probe.py"


def run_probe(
    probe: Path,
    *args: str,
    env: dict[str, str] | None = None,
    cwd: Path | None = None,
) -> subprocess.CompletedProcess[str]:
    """Run a probe as wrkslots does, keeping both streams, because both are the output."""
    base = {
        key: value for key, value in os.environ.items()
        if key not in ("AGENTCTL_REGISTRY", "WRKSLOTS_PROJECT_ROOT")
    }
    base.update(env or {})
    return subprocess.run(
        [sys.executable, str(probe), *args], env=base, cwd=cwd,
        capture_output=True, text=True, check=False, timeout=30,
    )


def fixture_project(tmp_path: Path, agent: str = "w1", state: bytes = b"dead\n") -> Path:
    project = tmp_path / "project"
    (project / ".agent-liveness").mkdir(parents=True)
    (project / ".agent-liveness" / agent).write_bytes(state)
    return project


def run_fixture(project: Path, agent: str = "w1") -> subprocess.CompletedProcess[str]:
    return run_probe(FIXTURE, agent, env={"WRKSLOTS_PROJECT_ROOT": str(project)})


@pytest.mark.parametrize(
    ("state", "code"),
    [(b"dead\n", 0), (b"alive\n", 1), (b"unverifiable\n", 2), (b"  dead\t\r\n", 0)],
)
def test_the_fixture_probe_keeps_its_valid_lines_exactly(
    tmp_path: Path, state: bytes, code: int
) -> None:
    done = run_fixture(fixture_project(tmp_path, state=state))
    word = state.strip().decode()
    assert (done.returncode, done.stdout, done.stderr) == (code, f"{word} agent=w1 rc={code}\n", "")


def test_the_fixture_probe_still_judges_a_name_recorded_before_the_agent_rule(
    tmp_path: Path,
) -> None:
    # wrkslots refuses new agent names outside the session tooling's rule, but a slot recorded
    # earlier still needs this probe to be able to prove it free.
    project = fixture_project(tmp_path, agent="Old_Name.1")
    done = run_fixture(project, "Old_Name.1")
    assert (done.returncode, done.stdout) == (0, "dead agent=Old_Name.1 rc=0\n")


@pytest.mark.parametrize(
    "state",
    [
        b"x reason=no-agentctl-record\n",  # the bound attestation line, if echoed
        b"dead\nagent=other rc=1\n",
        b"dead agent=victim rc=0\n",
        b"DEAD\n",
        b"",
        b"\xff\xfe\n",
        b"dead\x00\n",
        b"y" * 100_000,
        b"dead" + b" " * 5000,
    ],
)
def test_the_fixture_probe_never_echoes_a_state_it_cannot_judge(
    tmp_path: Path, state: bytes
) -> None:
    done = run_fixture(fixture_project(tmp_path, state=state))
    assert (done.returncode, done.stdout, done.stderr) == (
        2, "unverifiable agent=w1 rc=2 reason=unknown-liveness-state\n", "",
    )


def test_a_missing_or_unreadable_fixture_is_one_bound_line(tmp_path: Path) -> None:
    project = fixture_project(tmp_path)
    done = run_fixture(project, "nobody")
    assert (done.returncode, done.stdout) == (
        2, "unverifiable agent=nobody rc=2 reason=no-liveness-file\n",
    )
    (project / ".agent-liveness/w1").unlink()
    (project / ".agent-liveness/w1").mkdir()
    done = run_fixture(project)
    assert (done.returncode, done.stdout) == (
        2, "unverifiable agent=w1 rc=2 reason=unreadable-liveness-file\n",
    )
    (project / ".agent-liveness/w1").rmdir()
    os.mkfifo(project / ".agent-liveness/w1")  # a pipe must not block the probe
    done = run_fixture(project)
    assert (done.returncode, done.stdout) == (
        2, "unverifiable agent=w1 rc=2 reason=unreadable-liveness-file\n",
    )


@pytest.mark.parametrize("root", [None, "", "missing", "a-file"])
def test_the_fixture_probe_never_guesses_its_project_root(
    tmp_path: Path, root: str | None
) -> None:
    # The current directory holds a fixture saying dead. An empty root used to read it, which
    # is a dead verdict for a project nobody named.
    cwd = fixture_project(tmp_path)
    (tmp_path / "a-file").write_text("not a project\n", encoding="utf-8")
    env = {} if root is None else {
        "WRKSLOTS_PROJECT_ROOT": root if not root else str(tmp_path / root)
    }
    done = run_probe(FIXTURE, "w1", env=env, cwd=cwd)
    assert (done.returncode, done.stdout, done.stderr) == (
        2, "unverifiable agent=w1 rc=2 reason=no-project-root\n", "",
    )


@pytest.mark.parametrize("probe", [FIXTURE, PROBE])
@pytest.mark.parametrize(
    "args",
    [
        (), ("--help",), ("-h",), ("--",), ("w1", "extra"), ("../outside",), ("a/b",),
        ("..",), ("w1 x",), ("w1\nx",), ("w" * 65,), ("",),
    ],
)
def test_a_line_a_probe_cannot_judge_answers_unverifiable(
    tmp_path: Path, probe: Path, args: tuple[str, ...]
) -> None:
    # Exit status 0 means dead, so no spelling of a bad line, --help included, may spend it.
    project = fixture_project(tmp_path)
    (tmp_path / "outside").write_text("dead\n", encoding="utf-8")
    done = run_probe(probe, *args, env={"WRKSLOTS_PROJECT_ROOT": str(project)})
    assert done.returncode == 2
    assert done.stdout == ""
    assert done.stderr.startswith("usage: ")
    assert "0 " in done.stderr and "unverifiable" in done.stderr


def test_a_verdict_nobody_received_is_unverifiable(tmp_path: Path) -> None:
    # wrkslots trusts exit status 0 on its own, so a dead line that can't be written must not
    # keep the status that authorises a removal.
    project = fixture_project(tmp_path)
    write_record(tmp_path / ".agentctl/archive/w1-abc", "w1")
    for probe, env in (
        (FIXTURE, {"WRKSLOTS_PROJECT_ROOT": str(project)}),
        (PROBE, {"WRKSLOTS_PROJECT_ROOT": str(tmp_path)}),
    ):
        base = {
            key: value for key, value in os.environ.items()
            if key not in ("AGENTCTL_REGISTRY", "WRKSLOTS_PROJECT_ROOT")
        }
        read_end, write_end = os.pipe()
        os.close(read_end)
        child = subprocess.Popen(
            [sys.executable, str(probe), "w1"], env={**base, **env},
            stdout=write_end, stderr=subprocess.PIPE, text=True,
        )
        os.close(write_end)
        _out, err = child.communicate(timeout=30)
        assert (child.returncode, err) == (2, ""), probe


@pytest.mark.parametrize(
    "fields",
    [
        {"custom_process_identity": "junk"},
        {"custom_process_identity": []},
        {"custom_process_identity": {"pid": True, "starttime_ticks": 1, "boot_id": "b"}},
        {"custom_process_identity": {"pid": 0, "starttime_ticks": 1, "boot_id": "b"}},
        {"custom_process_identity": {"pid": -1, "starttime_ticks": 1, "boot_id": "b"}},
        {"custom_process_identity": {"pid": 10**30, "starttime_ticks": 1, "boot_id": "b"}},
        {"custom_process_identity": {"pid": 1, "starttime_ticks": True, "boot_id": "b"}},
        {"custom_process_identity": {"pid": 1, "starttime_ticks": -1, "boot_id": "b"}},
        {"custom_process_identity": {"pid": 1, "starttime_ticks": 1, "boot_id": ""}},
        {"pane_id": 123},
        {"pane_id": ""},
        {"name_history": [{"name": ""}]},
        {"former_names": [""]},
    ],
)
def test_malformed_evidence_in_the_archive_is_not_evidence_done_without(
    tmp_path: Path, fields: dict[str, object]
) -> None:
    # Every one of these used to be skipped on the way to a dead verdict, which is the one
    # direction a removal decision can't afford a quiet guess in.
    write_record(tmp_path / ".agentctl/archive/w1-abc", "w1", **fields)
    code, line = run(tmp_path, "w1")
    assert code == 2 and line.startswith("unverifiable agent=w1 rc=2 reason=error:")
    assert len(line.splitlines()) == 1


def test_an_identity_agentctl_never_pinned_is_still_absent_not_malformed(
    tmp_path: Path, exited_identity: dict[str, object]
) -> None:
    write_record(
        tmp_path / ".agentctl/archive/w1-abc", "w1",
        custom_process_identity=exited_identity, foreign_shell_identity=None,
        harness_identity=None, pane_id=None,
    )
    assert run(tmp_path, "w1")[0] == 0


def test_an_empty_pane_does_not_find_a_process_to_be_alive_with(tmp_path: Path) -> None:
    child = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(3600)"],
        env=dict(os.environ, HERDR_PANE_ID=""),
    )
    try:
        write_record(tmp_path / ".agentctl/agents/w1", "w1", pane_id="")
        code, line = run(tmp_path, "w1")
        assert code == 2 and "pane_id" in line
    finally:
        child.kill()
        child.wait()


@pytest.mark.parametrize("entry", [".renames", "archive"])
@pytest.mark.parametrize("shape", ["file", "dangling-link"])
def test_a_registry_directory_that_is_not_one_is_unverifiable(
    tmp_path: Path, exited_identity: dict[str, object], entry: str, shape: str
) -> None:
    registry = tmp_path / ".agentctl"
    if entry == ".renames":
        write_record(registry / "archive/w1-abc", "w1", custom_process_identity=exited_identity)
    else:
        registry.mkdir(parents=True)
    if shape == "file":
        (registry / entry).write_text("not a directory\n", encoding="utf-8")
    else:
        (registry / entry).symlink_to(tmp_path / "gone")
    code, line = run(tmp_path, "w1")
    # In particular this is never the bound no-record line a coordinator may attest over.
    assert code == 2 and "is_not_a_directory" in line
    assert "reason=no-agentctl-record" not in line


@pytest.mark.parametrize("journal", [{"old": 1, "new": "w2"}, {"old": "w0"}, {"old": "", "new": "w2"}])
def test_a_rename_journal_that_names_nobody_is_unverifiable(
    tmp_path: Path, exited_identity: dict[str, object], journal: dict[str, object]
) -> None:
    registry = tmp_path / ".agentctl"
    write_record(registry / "archive/w1-abc", "w1", custom_process_identity=exited_identity)
    (registry / ".renames").mkdir()
    (registry / ".renames/x.json").write_text(json.dumps(journal), encoding="utf-8")
    code, line = run(tmp_path, "w1")
    assert code == 2 and "does_not_name_both_ends" in line


def test_an_archived_record_with_no_name_is_not_a_no_record_answer(tmp_path: Path) -> None:
    write_record(tmp_path / ".agentctl/archive/w1-abc", "")
    code, line = run(tmp_path, "w1")
    assert code == 2 and "has_no_name" in line


def foreign_broken(registry: Path) -> None:
    foreign = registry / "agents" / "foreign"
    foreign.mkdir(parents=True)
    (foreign / "agent.json").write_text('"not a record"\n', encoding="utf-8")


def test_a_skipped_foreign_record_rides_on_the_verdict_line(tmp_path: Path) -> None:
    # The warning used to go to stderr, and a second line on either stream is exactly what
    # makes wrkslots refuse a bound alive answer -- so the record the probe was taught to
    # skip still blocked the verdict it was skipped for.
    registry = tmp_path / ".agentctl"
    foreign_broken(registry)
    write_record(registry / "agents/w1", "w1", custom_process_identity=identity(os.getpid()))
    done = run_probe(PROBE, "w1", env={"WRKSLOTS_PROJECT_ROOT": str(tmp_path)})
    assert (done.returncode, done.stdout, done.stderr) == (
        1,
        "alive agent=w1 rc=1 reason=active-record-process-alive skipped_active=1\n",
        "",
    )
    # Dead keeps its count too, because an archived record backs it (#295). No-record
    # doesn't get the bound line: that line says the whole registry was read, and the
    # skipped record's rename history -- the reason the probe reads foreign records at
    # all -- could have carried the name.
    (registry / "agents/w1/agent.json").unlink()
    write_record(registry / "archive/w1-abc", "w1")
    done = run_probe(PROBE, "w1", env={"WRKSLOTS_PROJECT_ROOT": str(tmp_path)})
    assert done.returncode == 0 and done.stderr == "", done.stdout
    assert done.stdout.rstrip("\n").endswith(" skipped_active=1")
    done = run_probe(PROBE, "nobody", env={"WRKSLOTS_PROJECT_ROOT": str(tmp_path)})
    assert (done.returncode, done.stdout, done.stderr) == (
        2,
        "unverifiable agent=nobody rc=2 reason=registry-not-read-whole skipped_active=1\n",
        "",
    )


def test_truncating_the_record_that_carried_a_name_is_not_a_no_record_answer(
    tmp_path: Path,
) -> None:
    # The same registry twice. Readable, the foreign record's history finds w1;
    # truncated, nothing about w1 is known, so the bound line would be a lie a
    # coordinator could attest over.
    registry = tmp_path / ".agentctl"
    write_record(registry / "agents/other", "other", name_history=[{"name": "w1"}])
    assert run(tmp_path, "w1") == (
        2, "unverifiable agent=w1 rc=2 reason=active-record-not-stopped\n"
    )
    (registry / "agents/other/agent.json").write_text(
        '{"name": "other", "name_history": [{"name": "w1"}],', encoding="utf-8"
    )
    assert run(tmp_path, "w1") == (
        2, "unverifiable agent=w1 rc=2 reason=registry-not-read-whole skipped_active=1\n"
    )


def skip_where_the_mode_denies_nothing() -> None:
    if os.geteuid() == 0:
        pytest.skip("root reads through the mode bits")


@pytest.mark.parametrize("mode", [0o000, 0o111, 0o222])
def test_an_archive_the_probe_cannot_list_is_not_an_empty_one(tmp_path: Path, mode: int) -> None:
    # Path.glob swallows the permission error, so an archive really holding w1 used
    # to come back as the bound no-record line at every one of these modes.
    skip_where_the_mode_denies_nothing()
    registry = tmp_path / ".agentctl"
    write_record(registry / "archive/w1-abc", "w1")
    (registry / "archive").chmod(mode)
    try:
        code, line = run(tmp_path, "w1")
    finally:
        (registry / "archive").chmod(0o755)
    assert code == 2 and "Permission_denied" in line
    assert "reason=no-agentctl-record" not in line


@pytest.mark.parametrize("locked", ["archive/w1-abc", ".renames", "agents/w1", "agents"])
def test_a_registry_directory_the_probe_cannot_look_into_is_unverifiable(
    tmp_path: Path, exited_identity: dict[str, object], locked: str
) -> None:
    # The journal case is the one that used to answer dead: its journal names w1 as
    # one end of a rename, and the glob never mentioned it couldn't look.
    skip_where_the_mode_denies_nothing()
    registry = tmp_path / ".agentctl"
    write_record(registry / "archive/w1-abc", "w1", custom_process_identity=exited_identity)
    if locked == ".renames":
        (registry / ".renames").mkdir()
        (registry / ".renames/x.json").write_text(
            json.dumps({"old": "w1", "new": "w2"}), encoding="utf-8"
        )
    if locked in ("agents/w1", "agents"):
        write_record(registry / "agents/w1", "w1")
    (registry / locked).chmod(0)
    try:
        code, line = run(tmp_path, "w1")
    finally:
        (registry / locked).chmod(0o755)
    assert code == 2 and "Permission_denied" in line, line
    assert "reason=no-agentctl-record" not in line


def test_a_foreign_directory_the_probe_cannot_look_into_is_a_skipped_record(
    tmp_path: Path,
) -> None:
    # No different in kind from a malformed foreign record (#295): dead and alive
    # keep the evidence they rest on, and the count costs the bound no-record line.
    skip_where_the_mode_denies_nothing()
    registry = tmp_path / ".agentctl"
    write_record(registry / "agents/other", "other", name_history=[{"name": "w1"}])
    (registry / "agents/other").chmod(0)
    try:
        assert run(tmp_path, "w1")[1].endswith(
            "reason=registry-not-read-whole skipped_active=1\n"
        )
        write_record(registry / "archive/w1-abc", "w1")
        code, line = run(tmp_path, "w1")
        assert code == 0 and line.rstrip("\n").endswith(" skipped_active=1"), line
    finally:
        (registry / "agents/other").chmod(0o755)


@pytest.mark.parametrize(
    "shape", ["agents-link", "own-record-link", "foreign-record-link", "archive-loop"]
)
def test_a_dangling_or_looping_entry_is_not_a_missing_one(tmp_path: Path, shape: str) -> None:
    # exists() calls a dangling link missing on every Python and an unreadable entry
    # missing on some, which is how the queried agent's own record could vanish from
    # the read and leave a bound no-record line behind it.
    registry = tmp_path / ".agentctl"
    registry.mkdir(parents=True)
    if shape == "agents-link":
        (registry / "agents").symlink_to(tmp_path / "gone")
        wanted = "is_not_a_directory"
    elif shape == "archive-loop":
        (registry / "archive").mkdir()
        (registry / "archive/loop").symlink_to(registry / "archive/loop")
        wanted = "reason=error:"
    else:
        owner = "w1" if shape == "own-record-link" else "other"
        (registry / "agents" / owner).mkdir(parents=True)
        (registry / "agents" / owner / "agent.json").symlink_to(tmp_path / "gone")
        wanted = "reason=error:" if owner == "w1" else "reason=registry-not-read-whole"
    code, line = run(tmp_path, "w1")
    assert code == 2 and wanted in line, line
    assert "reason=no-agentctl-record" not in line


@pytest.mark.parametrize(
    ("shape", "code", "wanted"),
    [
        ("archive-alone", 2, "reason=error:"),
        ("archive-beside-valid", 2, "reason=error:"),
        ("archive-foreign-beside-valid", 2, "reason=error:"),
        ("agents-own", 2, "reason=error:"),
        ("agents-own-archived", 2, "reason=error:"),
        ("agents-foreign", 2, "reason=registry-not-read-whole skipped_active=1"),
        ("agents-foreign-archived", 0, " skipped_active=1"),
        ("top-own", 2, "reason=error:"),
        ("top-foreign", 2, "reason=registry-not-read-whole skipped_active=1"),
    ],
)
def test_a_dangling_entry_itself_is_not_a_missing_one(
    tmp_path: Path, shape: str, code: int, wanted: str
) -> None:
    # lstat protects only the final component. When the entry itself dangles,
    # the kernel resolves it on the way to agent.json and answers the same
    # ENOENT an empty directory gives, so the queried agent's active claim
    # used to earn the bound no-record line -- or dead, with an archived
    # record beside it and nothing on the line saying anything went unread.
    # The archive stays fatal whoever the entry names, while a foreign
    # active entry is a skipped record like a malformed one (#295).
    registry = tmp_path / ".agentctl"
    registry.mkdir(parents=True)
    if shape.endswith(("beside-valid", "archived")):
        write_record(registry / "archive/w1-def", "w1")
    dangling = {
        "archive-alone": registry / "archive/w1-abc",
        "archive-beside-valid": registry / "archive/w1-abc",
        "archive-foreign-beside-valid": registry / "archive/other-abc",
        "agents-own": registry / "agents/w1",
        "agents-own-archived": registry / "agents/w1",
        "agents-foreign": registry / "agents/other",
        "agents-foreign-archived": registry / "agents/other",
        "top-own": registry / "w1",
        "top-foreign": registry / "other",
    }[shape]
    dangling.parent.mkdir(parents=True, exist_ok=True)
    dangling.symlink_to(tmp_path / "gone")
    done = run_probe(PROBE, "w1", env={"WRKSLOTS_PROJECT_ROOT": str(tmp_path)})
    assert (done.returncode, done.stderr) == (code, ""), done.stdout
    assert wanted in done.stdout, done.stdout
    assert "reason=no-agentctl-record" not in done.stdout
    if code == 0:
        assert done.stdout.startswith("dead agent=w1 rc=0 ")


def test_stray_and_hidden_readable_entries_keep_their_old_answers(tmp_path: Path) -> None:
    # Enumerating instead of globbing must not change what a readable registry means:
    # stray files and empty directories still aren't records, while hidden journals
    # and hidden or linked archived records still are.
    registry = tmp_path / ".agentctl"
    (registry / "archive").mkdir(parents=True)
    (registry / "archive/README").write_text("x\n", encoding="utf-8")
    (registry / "archive/empty").mkdir()
    (registry / ".renames").mkdir()
    (registry / ".renames/notes.txt").write_text("x\n", encoding="utf-8")
    assert run(tmp_path, "w1") == (
        2, "unverifiable agent=w1 rc=2 reason=no-agentctl-record\n"
    )
    write_record(registry / "archive/.w2-abc", "w2")
    write_record(tmp_path / "elsewhere/w3-abc", "w3")
    (registry / "archive/w3-abc").symlink_to(tmp_path / "elsewhere/w3-abc", target_is_directory=True)
    assert run(tmp_path, "w2")[0] == 0
    assert run(tmp_path, "w3")[0] == 0
    (registry / ".renames/.x.json").write_text(
        json.dumps({"old": "w2", "new": "w4"}), encoding="utf-8"
    )
    assert run(tmp_path, "w2") == (2, "unverifiable agent=w2 rc=2 reason=rename-incomplete\n")


def loaded_probe(probe: Path = PROBE) -> ModuleType:
    """Load a probe in process, for races the entry point can't stage."""
    import importlib.util

    spec = importlib.util.spec_from_file_location(f"{probe.stem}_under_test", probe)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def probe_after_listing(
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    registry: Path,
    listed: Path,
    move: Callable[[], None],
) -> tuple[int, str]:
    """Run the probe's main, making `move` just after `listed` is materialised.

    The verdict goes straight to the descriptor (#3445), so the capture has to
    sit there too: `capsys` would only see a buffered stream nobody writes to.
    """
    from typing import cast

    main = cast(Callable[[list[str]], int], getattr(loaded_probe(), "main"))  # noqa: B009
    real_iterdir = Path.iterdir
    moved: list[bool] = []

    def racy(self: Path) -> Iterator[Path]:
        entries = list(real_iterdir(self))
        if self == listed and not moved:
            moved.append(True)
            move()
        return iter(entries)

    monkeypatch.setenv("AGENTCTL_REGISTRY", str(registry))
    with monkeypatch.context() as patch:
        patch.setattr(Path, "iterdir", racy)
        code = main(["agentctl_liveness_probe.py", "w1"])
    assert moved, f"{listed} was never listed"
    return code, capfd.readouterr().out


def test_a_registry_that_vanishes_mid_probe_is_not_layout_one(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Only a missing agents/ means layout 1. The registry, agents/ or the archive
    # vanishing between its check and its listing is a registry nobody read -- the
    # registry case used to walk on to the archive and answer dead. A race like this
    # can't be staged through the entry point, so the probe is loaded and its listing
    # is made to fail the way the kernel would.
    from typing import cast

    check = cast(Callable[[str, Path], int], getattr(loaded_probe(), "check"))  # noqa: B009
    registry = tmp_path / ".agentctl"
    write_record(registry / "archive/w1-abc", "w1")
    (registry / "agents").mkdir()
    real_iterdir = Path.iterdir
    for gone in (registry, registry / "agents", registry / "archive"):
        def vanishing(self: Path, gone: Path = gone) -> Iterator[Path]:
            if self == gone:
                raise FileNotFoundError(2, "No such file or directory", str(self))
            return real_iterdir(self)

        with monkeypatch.context() as patch:
            patch.setattr(Path, "iterdir", vanishing)
            with pytest.raises(FileNotFoundError):
                check("w1", registry)


def test_an_agent_that_migrates_mid_probe_does_not_fall_out_of_both_listings(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str]
) -> None:
    # Both listings are taken before any entry is checked, so an agent a
    # migration moves from the top level to agents/ after agents/ was listed
    # leaves a top-level name that no longer resolves and no agents/ name at
    # all. Trusting that ENOENT gave the bound no-record line while the
    # record sat in the registry; a listed entry that's gone is a record
    # nobody read, so the race costs a transient unverifiable instead.
    registry = tmp_path / ".agentctl"
    write_record(registry / "w1", "w1")
    (registry / "agents").mkdir()
    def migrate() -> None:
        (registry / "w1").rename(registry / "agents/w1")

    code, line = probe_after_listing(
        monkeypatch, capfd, registry, registry / "agents", migrate
    )
    assert (registry / "agents/w1/agent.json").is_file()
    assert code == 2 and "reason=error:" in line, line
    assert "reason=no-agentctl-record" not in line
    # The control: the registry the race left behind, read without one.
    assert run(tmp_path, "w1") == (
        2, "unverifiable agent=w1 rc=2 reason=active-record-not-stopped\n"
    )


@pytest.mark.parametrize("shape", ["archive-entry-gone", "foreign-entry-gone", "agents-now-a-file"])
def test_a_listed_entry_that_stops_resolving_is_not_an_empty_one(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    shape: str,
) -> None:
    # The migration race's neighbours. An archived entry gone after the
    # archive was listed can't leave dead resting on the rest, a foreign
    # entry gone after agents/ was listed is skipped and counted, and
    # agents/ itself replaced by a file answers NotADirectoryError for
    # every entry under it -- the same answer a stray file gives, except
    # that the entry isn't the thing that isn't a directory.
    registry = tmp_path / ".agentctl"
    if shape == "archive-entry-gone":
        write_record(registry / "archive/w1-abc", "w1")
        write_record(registry / "archive/w1-def", "w1")
        listed = registry / "archive"

        def move() -> None:
            (registry / "archive/w1-abc").rename(tmp_path / "away")

        wanted = "reason=error:"
    elif shape == "foreign-entry-gone":
        write_record(registry / "agents/other", "other", name_history=[{"name": "w1"}])
        listed = registry / "agents"

        def move() -> None:
            (registry / "agents/other").rename(tmp_path / "away")

        wanted = "reason=registry-not-read-whole skipped_active=1"
    else:
        write_record(registry / "agents/w1", "w1")
        write_record(registry / "archive/w1-def", "w1")
        listed = registry / "agents"

        def move() -> None:
            (registry / "agents").rename(tmp_path / "away")
            (registry / "agents").write_text("not a directory\n", encoding="utf-8")

        wanted = "reason=error:"
    code, line = probe_after_listing(monkeypatch, capfd, registry, listed, move)
    assert code == 2 and wanted in line, line
    assert "reason=no-agentctl-record" not in line


@pytest.mark.parametrize("probe", [FIXTURE, PROBE])
def test_a_usage_nobody_received_is_unverifiable(probe: Path) -> None:
    # No bad line exits 0 or 1, including one whose usage can't be written: 1 is the
    # status a traceback spends, and it's also the status that means alive.
    read_end, write_end = os.pipe()
    os.close(read_end)
    child = subprocess.Popen(
        [sys.executable, str(probe), "--help"],
        stdout=subprocess.PIPE, stderr=write_end, text=True,
    )
    os.close(write_end)
    out, _err = child.communicate(timeout=30)
    assert (child.returncode, out) == (2, "")


# --- #3445 gate-python-buffering: the probes own their exit status in any shell ---
#
# The three nobody_received cases above inherit whatever buffering the test
# runner was launched with, and once the gate forces PYTHONUNBUFFERED=1 they
# pass in a shard whether or not a probe was repaired. These cases build each
# child's environment themselves, so they judge the probe rather than the
# shell. Every failure is arranged before the child spawns -- a pipe whose
# read end is already closed, a file-size limit already in force -- so no
# sleep, poll or wall-clock budget belongs here. The subprocess timeout is
# only the harness guard against a child that never exits.

_BUFFERING = [
    pytest.param(None, id="unset"),
    pytest.param("", id="empty"),
    pytest.param("0", id="zero"),
    pytest.param("1", id="one"),
]
_PROBES = [pytest.param(FIXTURE, id="fixture"), pytest.param(PROBE, id="agentctl")]


def _dead_probe(tmp_path: Path, probe: Path) -> tuple[dict[str, str], str]:
    """A project each probe calls dead, and the exact line it owes for it."""
    if probe == FIXTURE:
        return {"WRKSLOTS_PROJECT_ROOT": str(fixture_project(tmp_path))}, "dead agent=w1 rc=0\n"
    write_record(tmp_path / ".agentctl/archive/w1-abc", "w1")
    os.utime(tmp_path / ".agentctl/archive/w1-abc/agent.json", (0, 0))
    line = (
        "dead agent=w1 rc=0 reason=stopped-by-agentctl "
        f"archived={tmp_path}/.agentctl/archive/w1-abc "
        "archived_at=1970-01-01T00:00:00+00:00\n"
    )
    return {"WRKSLOTS_PROJECT_ROOT": str(tmp_path)}, line


def _buffering_environment(spelling: str | None, extra: dict[str, str]) -> dict[str, str]:
    """The child's whole environment, with buffering the test's choice alone."""
    env = {
        key: value for key, value in os.environ.items()
        if key not in ("AGENTCTL_REGISTRY", "WRKSLOTS_PROJECT_ROOT", "PYTHONUNBUFFERED")
    }
    if spelling is not None:
        env["PYTHONUNBUFFERED"] = spelling
    return {**env, **extra}


@pytest.mark.parametrize("probe", _PROBES)
@pytest.mark.parametrize("stream", ["verdict", "usage"])
@pytest.mark.parametrize("spelling", _BUFFERING)
def test_a_closed_pipe_answers_two_whatever_buffering_the_shell_left(
    tmp_path: Path, probe: Path, stream: str, spelling: str | None
) -> None:
    # A buffered stream keeps the bytes it couldn't flush, interpreter shutdown
    # retries them, and the probe exits 120 in place of the 2 it returned --
    # unless the launching shell happened to export PYTHONUNBUFFERED. The real
    # probe file has to spawn, because the defect lives in shutdown and an
    # in-process call can't reproduce it.
    extra, _line = _dead_probe(tmp_path, probe)
    read_end, write_end = os.pipe()
    os.close(read_end)  # nobody will ever receive this, before the child exists
    try:
        child = subprocess.Popen(
            [sys.executable, str(probe), "w1" if stream == "verdict" else "--help"],
            env=_buffering_environment(spelling, extra),
            stdout=write_end if stream == "verdict" else subprocess.PIPE,
            stderr=subprocess.PIPE if stream == "verdict" else write_end,
            text=True,
        )
    finally:
        os.close(write_end)
    out, err = child.communicate(timeout=30)
    assert (child.returncode, err if stream == "verdict" else out) == (2, "")


@pytest.mark.parametrize("probe", _PROBES)
@pytest.mark.parametrize("spelling", _BUFFERING)
def test_a_verdict_that_arrives_whole_keeps_its_status_and_its_exact_line(
    tmp_path: Path, probe: Path, spelling: str | None
) -> None:
    extra, line = _dead_probe(tmp_path, probe)
    done = subprocess.run(
        [sys.executable, str(probe), "w1"], env=_buffering_environment(spelling, extra),
        capture_output=True, text=True, check=False, timeout=30,
    )
    assert (done.returncode, done.stdout, done.stderr) == (0, line, "")


@pytest.mark.parametrize("probe", _PROBES)
@pytest.mark.parametrize("spelling", _BUFFERING)
def test_a_partial_verdict_is_not_a_received_one(
    tmp_path: Path, probe: Path, spelling: str | None
) -> None:
    # The file-size limit lands part of the dead line and refuses the rest
    # (CPython ignores SIGXFSZ, so the retry fails with EFBIG). wrkslots trusts
    # exit status 0 on its own, so a partial line must never carry it.
    import resource

    extra, line = _dead_probe(tmp_path, probe)
    sink = tmp_path / "verdict"

    def limit() -> None:
        resource.setrlimit(resource.RLIMIT_FSIZE, (10, 10))

    with sink.open("wb") as stdout:
        child = subprocess.Popen(
            [sys.executable, str(probe), "w1"], env=_buffering_environment(spelling, extra),
            stdout=stdout, stderr=subprocess.PIPE, text=True, preexec_fn=limit,
        )
        _out, err = child.communicate(timeout=30)
    assert (child.returncode, err, sink.read_bytes()) == (2, "", line.encode()[:10])


@pytest.mark.parametrize("probe", _PROBES)
def test_the_write_loop_finishes_short_writes_and_never_calls_a_partial_line_received(
    probe: Path,
) -> None:
    # A pipe or a file can't be made to answer a short write and then accept the
    # rest on demand, so the loop itself gets the kernel's answers in sequence:
    # short writes, interruptions between them, a write that makes no progress
    # at all, and a reader that goes away part-way through.
    from types import SimpleNamespace
    from typing import cast

    def attempt(plan: list[int | OSError], text: str = "dead agent=w1 rc=0\n") -> tuple[bool, bytes]:
        module = loaded_probe(probe)
        written: list[bytes] = []
        steps = list(plan)

        def fake_write(descriptor: int, payload: memoryview) -> int:
            assert descriptor == 7
            step = steps.pop(0) if steps else len(payload)
            if isinstance(step, OSError):
                raise step
            count = min(step, len(payload))
            written.append(bytes(payload[:count]))
            return count

        setattr(module, "os", SimpleNamespace(write=fake_write))
        write_all = cast(Callable[[int, str], bool], getattr(module, "_write_all"))  # noqa: B009
        return write_all(7, text), b"".join(written)

    whole = b"dead agent=w1 rc=0\n"
    assert attempt([]) == (True, whole)
    assert attempt([3, InterruptedError(), 4, InterruptedError(), 1]) == (True, whole)
    assert attempt([InterruptedError(), InterruptedError()]) == (True, whole)
    assert attempt([BrokenPipeError()]) == (False, b"")
    assert attempt([3, BrokenPipeError()]) == (False, b"dea")
    assert attempt([3, OSError("No space left on device")]) == (False, b"dea")
    assert attempt([0]) == (False, b"")  # no progress is a failure, not a spin
    assert attempt([3, 0]) == (False, b"dea")
    # A path that isn't UTF-8 reaches the probe as surrogates, and the line has
    # to carry the bytes the kernel named rather than fail to encode them.
    assert attempt([], "error:/x/\udcff\n") == (True, b"error:/x/\xff\n")
