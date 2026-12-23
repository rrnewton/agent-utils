"""Tests for the #3402 reporting roster and the core eval's second half.

The roster's join is where it could lie, so the unit tests press exactly
there: a lane that lists and archives at once, several archives under
one name, an exact id that doesn't resolve, and a finished assignment
whose claim no longer names anybody. The live half runs only when
``AGENTCTL_CORE_EVAL_BIN`` and ``SUITE10_MB_BIN`` name real binaries, so
CI without them doesn't pretend it enabled reporting over anything.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
from collections.abc import Mapping
from datetime import datetime, timezone
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = REPO_ROOT / "scripts"
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))

import agentctl_core_eval as ev  # noqa: E402
import suite10_reporting as rep  # noqa: E402

NOW = datetime(2026, 12, 23, 20, 0, tzinfo=timezone.utc)
REGISTRY = "eval-registry"


def _listed(name: str, **extra: object) -> dict[str, object]:
    return {"name": name, "lifecycle": "running", "agent_status": "idle",
            "mode": "headless", "token": f"1798000000000000000-{name}",
            **extra}


def _assignment(assignment_id: str, state: str, lane: str = "",
                registry: str = REGISTRY, source: str = "claim",
                **extra: object) -> dict[str, object]:
    row: dict[str, object] = {
        "assignment_id": assignment_id, "state": state,
        "facts": {"task_ref": "human-1", "summary": "work"},
        "created_at": "2026-12-23T19:00:00Z", **extra,
    }
    actor = {"registry": registry, "lane": lane,
             "agent_generation_digest": "sha256:eval"}
    if lane and source == "claim":
        row["claim"] = {"holder": actor, "generation": 1,
                        "until": "2026-12-23T23:00:00Z"}
    elif lane:
        # A closed claim keeps its generation and drops its holder, so
        # only the finish record still names the lane.
        row["claim"] = {"generation": 1}
        row["finish"] = {"actor": actor}
    return row


def _roster(listed: list[dict[str, object]],
            archives: list[rep.Agent],
            assignments: list[dict[str, object]]) -> dict[str, object]:
    return rep.build_roster(rep.parse_listed(listed), archives,
                            rep.parse_assignments(assignments),
                            REGISTRY, NOW)


def _rows(roster: Mapping[str, object]) -> list[dict[str, object]]:
    agents = roster["agents"]
    assert isinstance(agents, list)
    return [row for row in agents if isinstance(row, dict)]


def _kinds(roster: Mapping[str, object]) -> list[str]:
    findings = roster["findings"]
    assert isinstance(findings, list)
    return [str(f["kind"]) for f in findings if isinstance(f, dict)]


def _by_name(roster: Mapping[str, object]) -> dict[tuple[object, object],
                                                  dict[str, object]]:
    return {(r["name"], r["presence"]): r for r in _rows(roster)}


def _archive(tmp_path: Path, directory: str,
             record: dict[str, object] | str) -> Path:
    target = tmp_path / "archive" / directory
    target.mkdir(parents=True)
    (target / "agent.json").write_text(
        record if isinstance(record, str) else json.dumps(record),
        encoding="utf-8")
    return tmp_path


def test_everything_core_created_arrives_unknown(tmp_path: Path) -> None:
    _archive(tmp_path, "reviewer-111-1",
             {"name": "reviewer", "lifecycle": "stopped",
              "mode": "headless", "token": "111-1"})
    roster = _roster(
        [_listed("worker", pinned=True, standing=True),
         _listed("pane", lifecycle="launch_failed", pinned=True,
                 error="Herdr executable not found")],
        rep.read_archives(tmp_path), [])
    assert roster["level"] == "reporting" and roster["acted"] is False
    assert roster["counts"] == {
        "listed": 2, "archived": 1, "known": 0, "unknown": 2,
        "archived_unknown": 1, "assignments": 0, "matched_assignments": 0,
        "unmatched_assignments": 0, "other_registry_assignments": 0,
        "findings": 3}
    assert _kinds(roster) == ["archived-not-finished", "unknown-agent",
                              "unknown-agent"]
    # Nothing is called finished, and no finding claims an action.
    findings = roster["findings"]
    assert isinstance(findings, list)
    assert all(f["acted"] is False for f in findings if isinstance(f, dict))
    assert all(r["assignments"] == [] for r in _rows(roster))
    # The pinned lane says what strict would need for it, by name.
    text = rep.render(roster)
    assert "named exemption" in text and "Nothing was acted on" in text
    # Tokens don't reach the report; digests tell generations apart.
    assert "1798000000000000000" not in json.dumps(roster)
    assert "111-1" not in json.dumps(roster)


def test_a_lane_join_prefers_the_listed_lane_over_its_archives(
        tmp_path: Path) -> None:
    _archive(tmp_path, "worker-111-1",
             {"name": "worker", "lifecycle": "stopped", "token": "111-1"})
    roster = _roster([_listed("worker")], rep.read_archives(tmp_path),
                     [_assignment("a1", "working", "worker")])
    rows = _by_name(roster)
    assert rows[("worker", "listed")]["classification"] == "known"
    # The archive is an earlier generation the claim says nothing
    # about, so a lane name doesn't finish or adopt it.
    assert rows[("worker", "archived")]["classification"] == \
        "archived-unknown"
    matched = rows[("worker", "listed")]["assignments"]
    assert isinstance(matched, list) and matched[0]["join"] == "lane"
    assert _kinds(roster) == ["archived-not-finished"]


def test_several_archives_under_one_lane_stay_ambiguous(
        tmp_path: Path) -> None:
    for token in ("111-1", "222-2"):
        _archive(tmp_path, f"worker-{token}",
                 {"name": "worker", "lifecycle": "stopped", "token": token})
    roster = _roster([], rep.read_archives(tmp_path),
                     [_assignment("a1", "working", "worker")])
    assert [r["classification"] for r in _rows(roster)] == \
        ["archived-unknown"] * 2
    assert len({r["generation"] for r in _rows(roster)}) == 2
    assert "lane-archives-are-ambiguous" in _kinds(roster)
    counts = roster["counts"]
    assert isinstance(counts, dict)
    assert counts["unmatched_assignments"] == 1


def test_a_manual_stop_is_a_disagreement_rather_than_a_violation(
        tmp_path: Path) -> None:
    _archive(tmp_path, "worker-111-1",
             {"name": "worker", "lifecycle": "stopped", "token": "111-1"})
    roster = _roster([], rep.read_archives(tmp_path),
                     [_assignment("a1", "working", "worker")])
    assert _rows(roster)[0]["classification"] == "known"
    assert _kinds(roster) == ["archived-under-live-assignment"]
    text = rep.render(roster)
    assert "succeeded on core grounds" in text
    assert "Reporting revives nothing" in text


def test_finished_work_joins_through_its_finish_record() -> None:
    roster = _roster(
        [_listed("worker"), _listed("coord", pinned=True)], [],
        [_assignment("a1", "closed", "worker", source="finish"),
         _assignment("a2", "finished", "coord", source="finish")])
    assert [r["classification"] for r in _rows(roster)] == ["known"] * 2
    # Strict would retire one and keep the pinned other, and reporting
    # does neither. Both decisions ride with their facts.
    assert _kinds(roster) == ["finished-but-pinned", "would-have-retired"]


def test_an_exact_id_wins_and_an_unresolved_one_never_falls_back() -> None:
    roster = _roster(
        [_listed("worker", assignment_id="a1"),
         _listed("other", assignment_id="gone")], [],
        [_assignment("a1", "working", "somebody-else"),
         _assignment("a2", "working", "other")])
    rows = _by_name(roster)
    assert rows[("worker", "listed")]["classification"] == "known"
    # The lane assignment that would have matched by name doesn't get to
    # overrule an exact id this store hasn't got.
    assert rows[("other", "listed")]["classification"] == "unknown"
    assert "assignment-id-not-in-store" in _kinds(roster)
    assert "assignment-lane-mismatch" in _kinds(roster)
    assert "assignment-without-agent" in _kinds(roster)


def test_unmatched_and_other_registry_work_stay_apart() -> None:
    roster = _roster([], [], [
        _assignment("queued", "queued"),
        _assignment("dropped", "abandoned"),
        _assignment("elsewhere", "working", "worker", registry="other"),
        _assignment("missing", "working", "ghost"),
    ])
    assert _kinds(roster) == ["assignment-lane-not-in-view",
                              "assignment-without-agent",
                              "queued-assignment"]
    assert roster["other_registry_assignments"] == ["elsewhere"]
    counts = roster["counts"]
    assert isinstance(counts, dict) and counts["assignments"] == 4


def test_dead_blocked_waiting_and_expired_are_receipts() -> None:
    expired = _assignment("a1", "working", "worker")
    claim = expired["claim"]
    assert isinstance(claim, dict)
    claim["until"] = "2026-12-23T19:30:00Z"
    roster = _roster(
        [_listed("worker", agent_status="dead"),
         _listed("blocked"), _listed("waiting")], [],
        [expired,
         _assignment("a2", "blocked-actor", "blocked",
                     blocked={"actor_needed": "coordinator"}),
         _assignment("a3", "waiting-event", "waiting",
                     waiting={"event_id": "gate-1"})])
    assert _kinds(roster) == ["assignment-blocked", "assignment-waiting",
                              "claim-expired", "dead-under-live-assignment"]
    assert "contestable rather than free" in rep.render(roster)


def test_a_torn_archive_doesnt_take_the_roster_down(tmp_path: Path) -> None:
    _archive(tmp_path, "worker-111-1", "{")
    _archive(tmp_path, "reviewer-222-2",
             {"name": "reviewer", "lifecycle": "stopped", "token": "222-2"})
    roster = _roster([], rep.read_archives(tmp_path), [])
    assert len(_rows(roster)) == 2
    assert "archived-record-unreadable" in _kinds(roster)
    assert rep.read_archives(tmp_path / "nothing") == []


def test_malformed_inputs_refuse_by_name() -> None:
    with pytest.raises(rep.RosterError, match="isn't a JSON list"):
        rep.parse_listed({"name": "worker"})
    with pytest.raises(rep.RosterError, match="names no agent"):
        rep.parse_listed([{"lifecycle": "running"}])
    with pytest.raises(rep.RosterError, match="no id or state"):
        rep.parse_assignments([{"assignment_id": "a1"}])
    # A core store has no assignments to list, and mb's refusal is the
    # answer rather than an empty journal this script invents.
    with pytest.raises(rep.RosterError, match="didn't run"):
        rep.collect(SCRIPTS / "nope", Path("."), REGISTRY,
                    SCRIPTS / "nope", Path("."))


def test_the_roster_cli_reads_two_tools_and_writes_nothing(
        tmp_path: Path) -> None:
    registry = _archive(tmp_path / "reg", "reviewer-111-1",
                        {"name": "reviewer", "lifecycle": "stopped",
                         "token": "111-1"})
    store = tmp_path / "store"
    store.mkdir()
    calls = tmp_path / "calls.log"

    def fake(name: str, payload: object, code: int = 0) -> Path:
        path = tmp_path / name
        path.write_text(
            "#!/usr/bin/env python3\nimport json, sys\n"
            f"open({str(calls)!r}, 'a').write({name!r} + ' ' + "
            "' '.join(sys.argv[1:]) + '\\n')\n"
            f"print(json.dumps({payload!r}))\n"
            f"raise SystemExit({code})\n", encoding="utf-8")
        path.chmod(0o755)
        return path

    agentctl = fake("agentctl", [_listed("worker")], code=1)
    mb = fake("mb", [_assignment("a1", "working", "worker")])
    before = {p.relative_to(tmp_path).as_posix(): p.read_bytes()
              for p in tmp_path.rglob("*") if p.is_file()}
    roster = rep.collect(agentctl, registry, REGISTRY, mb, store, now=NOW)
    # List exited nonzero and still named its lane, so the lane stays
    # and the failure rides as a finding.
    assert _by_name(roster)[("worker", "listed")]["classification"] == "known"
    assert "list-reported-probe-errors" in _kinds(roster)
    after = {p.relative_to(tmp_path).as_posix(): p.read_bytes()
             for p in tmp_path.rglob("*") if p.is_file()}
    assert {k: v for k, v in after.items() if k != "calls.log"} == \
        {k: v for k, v in before.items() if k != "calls.log"}
    # Only the two read verbs ran. Nothing here can stop, claim or close.
    assert calls.read_text(encoding="utf-8").splitlines() == [
        f"agentctl --registry {registry} list",
        f"mb --mb-beads-dir {store} --json assignment list"]


def test_reporting_may_add_one_store_and_nothing_else() -> None:
    core: dict[str, str] = {
        "bin": "dir", "bin/claude": "file", "dist": "dir",
        "dist/agentctl": "file", "fakes": "dir", "home": "dir",
        "home/.claude/projects/x/session.jsonl": "file",
        "sysbin": "dir", "tmp": "dir", "work": "dir",
        "work/.agentctl/archive/worker-1/agent.json": "file",
        "work/.agentctl/archive/worker-1/queue/processed/1.json": "file",
        "xdg-cache": "dir", "xdg-config": "dir", "xdg-data": "dir",
        "xdg-runtime": "dir", "xdg-state": "dir",
    }
    store = {
        "dist/mb": "file", "work/.minibeads": "dir",
        "work/.minibeads/issues/eval-1.md": "file",
        "work/.minibeads/assignments/config.json": "file",
        "work/.minibeads/assignments/records/a/events/e.json": "file",
    }
    assert ev.core_tree_problems(core) == []
    assert ev.reporting_tree_problems({**core, **store}) == []
    # Core alone still refuses the store, and reporting still refuses
    # a service or a second journal anywhere else.
    assert ev.core_tree_problems({**core, **store})
    for stray in ("home/.config/systemd/user/x.service",
                  "work/journal/events.json", "xdg-state/tracker/c.db"):
        problems = ev.reporting_tree_problems(
            {**core, **store, stray: "file"})
        assert problems, stray
    assert ev.reporting_tree_problems(core) == [
        "reporting ran without its mb binary in dist/",
        "the eval store never opted into assignments",
        "reporting left no assignment journal",
        "the human issue the store started with is gone",
    ]


def test_the_eval_names_a_missing_mb_and_refuses_one_for_a_capture(
        tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    script = SCRIPTS / "agentctl_core_eval.py"
    assert ev.main(["--agentctl", str(script), "--mb",
                    str(tmp_path / "nope"), "--root",
                    str(tmp_path / "r")]) == 1
    assert "mb-binary" in capsys.readouterr().err
    assert ev.main(["--agentctl", str(script), "--mb", str(script),
                    "--root", str(tmp_path / "r2"),
                    "--capture-old-record", str(tmp_path / "out")]) == 1
    assert "a capture runs one old binary" in capsys.readouterr().err


def test_live_reporting_eval_against_real_binaries() -> None:
    binary = os.environ.get("AGENTCTL_CORE_EVAL_BIN")
    mb = os.environ.get("SUITE10_MB_BIN")
    if not binary or not mb:
        pytest.skip("AGENTCTL_CORE_EVAL_BIN and SUITE10_MB_BIN don't both "
                    "name binaries; the live reporting eval didn't run")
    root = Path(tempfile.mkdtemp(prefix="ace-"))
    try:
        proc = subprocess.run(
            [sys.executable, str(SCRIPTS / "agentctl_core_eval.py"),
             "--agentctl", binary, "--mb", mb, "--root", str(root / "r")],
            capture_output=True, text=True, check=False, timeout=900)
        assert proc.returncode == 0, proc.stdout + proc.stderr
        for needle in (
                "filesystem diff and processes: PASS",
                "reporting in place: PASS",
                "arrives unknown and unassigned",
                "reporting old records: PASS",
                "archived-unknown, with no assignment",
                "reporting manual commands: PASS",
                "a manual revive was a finding",
                "succeeded over that live assignment on core grounds",
                "NOT-COVERED explicit-backfill:",
                "NOT-COVERED reporting-beyond-the-roster:",
                "reporting filesystem diff: PASS",
                "core+reporting map:"):
            assert needle in proc.stdout, needle
        # The reporting half replaces the old not-covered receipt
        # rather than sitting beside a claim it didn't run.
        assert "NOT-COVERED enabling-reporting-in-place:" not in proc.stdout
        assert sorted(p.name for p in (root / "r/dist").iterdir()) == [
            "agentctl", "mb"]
        assert (root / "r/work/.minibeads/assignments/config.json").is_file()
    finally:
        shutil.rmtree(root, ignore_errors=True)
