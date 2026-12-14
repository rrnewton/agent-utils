"""Workstream stall checker (#2954 workstream-registry, Slice 0).

The seed fixture is the seven records of #2955-#2961 trimmed to the fields the
checker reads (id, state, coordinator, hosts, lanes, progress date). The agent
rows keep the shape captured from a real ``agentctl list`` at implementation
time -- JSON by default, no ``--json`` flag, a top-level list whose rows carry
``name``, ``lifecycle``, ``agent_status``, ``paused``, ``probe_error``,
``schema``, ``adapter``, ``mode``, ``backend`` and ``slot`` -- with every name
and value replaced by a generic one.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from typing import TypedDict, cast

import pytest


class Report(TypedDict):
    schema: int
    today_eastern: str
    records: list[dict[str, object]]
    active: list[dict[str, object]]
    paused: list[dict[str, object]]
    alarms: list[dict[str, object]]
    warnings: list[dict[str, object]]
    orphans: list[dict[str, object]]
    diff: dict[str, object] | None

REPO_ROOT = Path(__file__).resolve().parents[2]
CHECKER = REPO_ROOT / "scripts" / "workstream_check.py"
NOW = "2026-12-11T09:00:00-05:00"  # a Friday morning, Eastern


def _agent(name: str, lifecycle: str = "running", status: str = "idle") -> dict[str, object]:
    return {"name": name, "lifecycle": lifecycle, "agent_status": status,
            "agent": "example", "harness": "example", "paused": False, "probe_error": None,
            "schema": 1, "adapter": "herdr-pane", "mode": "interactive", "backend": "herdr",
            "slot": None, "created_at": 1700000000.0, "capabilities": [], "turn": {},
            "purpose": "generic", "cwd": "/work/example"}


def _record(root: Path, filename: str, record_id: str = "ws-alpha", *,
            state: str = "active", hosts: tuple[str, ...] = ("primary",),
            lanes: tuple[str, ...] = ("lane-a",),
            last_progress: str | None = "2026-12-10: moved", next_step: str = "next thing",
            extra: tuple[str, ...] = (), kind: str = "epic",
            coordinator: str | None = "coordinator") -> Path:
    issues = root / ".minibeads" / "issues"
    issues.mkdir(parents=True, exist_ok=True)
    lines = [f"id: {record_id}", f"state: {state}"]
    if coordinator is not None:
        lines.append(f"coordinator: {coordinator}")
    lines.append(f"hosts: [{', '.join(hosts)}]")
    lines.append(f"lanes: [{', '.join(lanes)}]")
    if last_progress is not None:
        lines.append(f"last_progress: '{last_progress}'")
    lines += [f"next_step: '{next_step}'", *extra]
    labels = "labels:\n- workstream\n" if kind == "epic" else ""
    path = issues / filename
    path.write_text(
        f"---\ntitle: '{record_id}: fixture'\nstatus: open\nissue_type: {kind}\n{labels}---\n\n"
        "# Description\n\n```yaml\n" + "\n".join(lines) + "\n```\n", encoding="utf-8")
    return path


def _agents(tmp_path: Path, host: str, rows: list[dict[str, object]]) -> str:
    path = tmp_path / f"agents-{host.replace(' ', '-')}.json"
    path.write_text(json.dumps(rows), encoding="utf-8")
    # Exactly 24 hours before NOW (and not future for any injected now):
    # fixtures must not age with the wall clock that runs them.
    os.utime(path, (1796911200.0, 1796911200.0))
    return f"{host}={path}"


def _run(tmp_path: Path, trackers: list[Path], agents: list[str], *rest: str,
         now: str = NOW, as_json: bool = True) -> subprocess.CompletedProcess[str]:
    argv = [sys.executable, str(CHECKER), "--now", now]
    for tracker in trackers:
        argv += ["--tracker", str(tracker)]
    for spec in agents:
        argv += ["--agents-json", spec]
    if as_json:
        argv.append("--json")
    return subprocess.run([*argv, *rest], capture_output=True, text=True, check=False)


def _report(done: subprocess.CompletedProcess[str]) -> Report:
    return cast(Report, json.loads(done.stdout))


def _kinds(report: Report, section: str = "alarms") -> list[tuple[str, str]]:
    rows = report["warnings"] if section == "warnings" else report["alarms"]
    return [(str(row["id"]), str(row["kind"])) for row in rows]


# #2955-#2961, trimmed: (id, hosts, lanes) as seeded, progress 2026-12-09.
SEEDS = (
    ("ws-vibe-talk-page", ("primary host", "secondary host"), ("vt-page",)),
    ("ws-vibe-talk-server-sync", ("primary host",), ("vt-server",)),
    ("ws-agentctl-daemons-tabs", ("primary host",), ("daemons",)),
    ("ws-wrkslots-containment", ("primary host",), ("wrkbox",)),
    ("ws-tooling-misc", ("primary host",), ("misc",)),
    ("ws-remote-leaf-experiment", ("primary host", "remote leaf host"), ("leaf",)),
    ("ws-machine-triage-cleanup", ("primary host", "secondary hosts", "remote leaf host"),
     ("operations", "coordinator")),
)


def test_trimmed_seeds_are_clean_sorted_and_warn_about_missing_stubs(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    for index, (record_id, hosts, lanes) in enumerate(SEEDS):
        _record(tracker, f"issue-{2955 + index}.md", record_id, hosts=hosts, lanes=lanes,
                last_progress="2026-12-09: seeded")
    primary = [_agent(name, status="idle" if name == "vt-server" else "working")
               for name in ("vt-page", "vt-server", "daemons", "wrkbox", "misc",
                            "operations", "coordinator")]
    done = _run(tmp_path, [tracker], [
        _agents(tmp_path, "primary host", primary),
        _agents(tmp_path, "secondary host", []),
        _agents(tmp_path, "secondary hosts", []),
        _agents(tmp_path, "remote leaf host", [_agent("leaf")]),
    ], now="2026-12-10T09:00:00-05:00")
    assert done.returncode == 0, done.stdout + done.stderr
    report = _report(done)
    assert report["schema"] == 1 and report["alarms"] == [] and report["orphans"] == []
    records = report["records"]
    assert [row["id"] for row in records] == sorted(seed[0] for seed in SEEDS)
    assert {row["id"] for row in records if row["live_lanes"]} == {seed[0] for seed in SEEDS}
    assert _kinds(report, "warnings") == [
        ("ws-machine-triage-cleanup", "active_without_mirror_stub"),
        ("ws-remote-leaf-experiment", "active_without_mirror_stub"),
        ("ws-vibe-talk-page", "active_without_mirror_stub"),
    ]


def test_progress_boundary_is_a_calendar_one_in_eastern(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    for record_id, progress in (("ws-today", "2026-12-11: moved"),
                                ("ws-yesterday", "2026-12-10: moved"),
                                ("ws-two-days", "2026-12-09: moved")):
        _record(tracker, f"{record_id}.md", record_id, lanes=(record_id,),
                last_progress=progress)
    agents = [_agents(tmp_path, "primary",
                      [_agent(name) for name in ("ws-today", "ws-yesterday", "ws-two-days")])]
    done = _run(tmp_path, [tracker], agents)
    assert done.returncode == 1
    assert _kinds(_report(done)) == [("ws-two-days", "stale_progress")]
    # 02:00Z on the 11th is still the 10th in Eastern, so the 9th is yesterday.
    done = _run(tmp_path, [tracker], agents, now="2026-12-11T02:00:00Z")
    assert _report(done)["today_eastern"] == "2026-12-10"
    assert _kinds(_report(done)) == []


def test_full_timestamp_keeps_its_instant_and_eastern_date(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md", "ws-stamped", lanes=("lane-a",),
            last_progress="2026-12-10T20:00:00-05:00: deployed")
    _record(tracker, "b.md", "ws-utc", lanes=("lane-b",),
            last_progress="2026-12-09T04:30:00Z: late night work")
    _record(tracker, "c.md", "ws-naive", lanes=("lane-c",),
            last_progress="2026-12-11T08:00:00")
    agents = [_agents(tmp_path, "primary", [_agent(n) for n in ("lane-a", "lane-b", "lane-c")])]
    done = _run(tmp_path, [tracker], agents, now="2026-12-10T09:00:00-05:00")
    report = _report(done)
    records = {row["id"]: row for row in report["records"]}
    assert records["ws-stamped"]["progress_age_seconds"] == -11 * 3600  # ahead of injected now
    assert records["ws-stamped"]["progress_date"] == "2026-12-10"
    # 04:30Z on the 9th is the evening of the 8th Eastern: today minus two, so stale.
    assert records["ws-utc"]["progress_date"] == "2026-12-08"
    assert ("ws-utc", "stale_progress") in _kinds(report)
    assert str(records["ws-naive"]["progress_at"]).endswith("-05:00")
    # At the real now the stamped record's age is the instant difference, not whole days.
    done = _run(tmp_path, [tracker], agents)
    records = {row["id"]: row for row in _report(done)["records"]}
    assert records["ws-stamped"]["progress_age_seconds"] == 13 * 3600
    assert records["ws-stamped"]["progress_age_days"] == 1


def test_live_means_a_record_neither_stopped_nor_archived_on_a_named_host(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md", "ws-idle", lanes=("lane-idle", "lane-gone"))
    agents = [_agents(tmp_path, "primary", [
        _agent("lane-idle", status="idle"), _agent("lane-gone", lifecycle="stopped"),
        _agent("lane-old", lifecycle="archived"), _agent("lane-stray"),
    ])]
    done = _run(tmp_path, [tracker], agents)
    assert done.returncode == 1
    report = _report(done)
    assert sorted(_kinds(report)) == [("", "orphan_lane"), ("ws-idle", "missing_lane")]
    assert [row["lane"] for row in report["orphans"]] == ["lane-stray"]
    assert report["records"][0]["live_lanes"] == ["lane-idle"]
    # The same lane live only on a host the record does not name helps nobody.
    done = _run(tmp_path, [tracker], [_agents(tmp_path, "primary", []),
                                      _agents(tmp_path, "elsewhere", [_agent("lane-idle")])])
    assert ("ws-idle", "no_live_lane") in _kinds(_report(done))
    assert [row["lane"] for row in _report(done)["orphans"]] == ["lane-idle"]
    # No capture for a named host is an alarm about the input, not a parse error.
    done = _run(tmp_path, [tracker], [])
    assert done.returncode == 1
    assert ("ws-idle", "missing_lane_input") in _kinds(_report(done))


def test_paused_frozen_done_and_unknown_fields(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md", "ws-paused", state="paused", lanes=(), last_progress=None,
            extra=("resume_trigger: 'the owner says go'", "future_field: [1, two]",
                   "notes:", "  a longer note"))
    _record(tracker, "b.md", "ws-frozen", state="frozen", lanes=(), last_progress=None,
            extra=("closure: 'closed as a duplicate'",), kind="workstream")
    _record(tracker, "c.md", "ws-done", state="done", lanes=(), last_progress=None,
            extra=("closure: '#1'",))
    _record(tracker, "d.md", "ws-other", kind="task")  # not a workstream: ignored whole
    (tracker / ".minibeads" / "issues" / "d.md").write_text(
        "---\ntitle: plain\nissue_type: task\n---\n\nno record here\n", encoding="utf-8")
    done = _run(tmp_path, [tracker], [_agents(tmp_path, "primary", [])])
    assert done.returncode == 0, done.stdout + done.stderr
    report = _report(done)
    assert [row["id"] for row in report["records"]] == ["ws-done", "ws-frozen", "ws-paused"]
    assert [row["id"] for row in report["paused"]] == ["ws-paused"]


@pytest.mark.parametrize(("changes", "field"), [
    ({"state": "parked"}, "state"),
    ({"state": "paused"}, "resume_trigger"),
    ({"state": "frozen", "extra": ()}, "closure"),
    ({"state": "done"}, "closure"),
    ({"last_progress": None}, "last_progress"),
    ({"last_progress": "last week, probably"}, "last_progress"),
    ({"last_progress": "2026-02-30: impossible"}, "last_progress"),
    ({"coordinator": None}, "coordinator"),
])
def test_malformed_record_is_refused_by_file_and_field(
        tmp_path: Path, changes: dict[str, object], field: str) -> None:
    tracker = tmp_path / "own"
    path = _record(tracker, "bad.md", **changes)  # type: ignore[arg-type]
    done = _run(tmp_path, [tracker], [])
    assert done.returncode == 2
    assert str(path) in done.stderr and f"field {field}" in done.stderr


def test_missing_block_duplicate_owner_and_bad_capture(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    path = _record(tracker, "a.md")
    path.write_text("---\ntitle: x\nissue_type: epic\nlabels:\n- workstream\n---\n\nprose\n",
                    encoding="utf-8")
    done = _run(tmp_path, [tracker], [])
    assert done.returncode == 2 and "field yaml" in done.stderr
    _record(tracker, "a.md")
    other = tmp_path / "other"
    _record(other, "b.md")
    done = _run(tmp_path, [tracker, other], [])
    assert done.returncode == 2 and "field id" in done.stderr
    bad = tmp_path / "bad.json"
    bad.write_text(json.dumps([{"name": "lane-a", "status": "idle"}]), encoding="utf-8")
    done = _run(tmp_path, [tracker], [f"primary={bad}"])
    assert done.returncode == 2 and "lifecycle" in done.stderr
    done = _run(tmp_path, [tracker], ["primary"])
    assert done.returncode == 2 and "HOST=FILE" in done.stderr


def _stub(root: Path, lanes: tuple[str, ...] = ()) -> Path:
    return _record(root, "stub.md", "ws-alpha", hosts=("secondary",), lanes=lanes,
                   last_progress=None, coordinator=None, extra=("mirror_of: ws-alpha",))


def test_mirror_stub_same_id_covers_a_multi_host_record(tmp_path: Path) -> None:
    own, mirror = tmp_path / "own", tmp_path / "mirror"
    _record(own, "a.md", hosts=("primary", "secondary"))
    _stub(mirror)
    done = _run(tmp_path, [own, mirror],
                [_agents(tmp_path, "primary", [_agent("lane-a")]),
                 _agents(tmp_path, "secondary", [])])
    assert done.returncode == 0, done.stdout + done.stderr
    report = _report(done)
    assert report["warnings"] == []
    assert [(row["id"], row["mirror_of"]) for row in report["records"]] == [
        ("ws-alpha", None), ("ws-alpha", "ws-alpha")]


def test_stub_lanes_and_absent_owner_alarm(tmp_path: Path) -> None:
    mirror = tmp_path / "mirror"
    _stub(mirror, lanes=("lane-a",))
    done = _run(tmp_path, [mirror], [_agents(tmp_path, "secondary", [_agent("lane-a")])])
    assert sorted(kind for _id, kind in _kinds(_report(done))) == [
        "orphan_lane", "stub_has_lanes", "stub_owning_absent"]


@pytest.mark.parametrize(("state", "extra"), [
    ("paused", ("resume_trigger: 'later'",)),
    ("frozen", ("closure: 'closed'",)),
    ("done", ("closure: 'closed'",)),
])
def test_active_stub_of_an_inactive_owner_alarms(
        tmp_path: Path, state: str, extra: tuple[str, ...]) -> None:
    own, mirror = tmp_path / "own", tmp_path / "mirror"
    _record(own, "a.md", state=state, lanes=(), last_progress=None, extra=extra)
    _stub(mirror)
    done = _run(tmp_path, [own, mirror], [_agents(tmp_path, "primary", []),
                                          _agents(tmp_path, "secondary", [])])
    assert done.returncode == 1
    assert _kinds(_report(done)) == [("ws-alpha", "stub_owning_not_active")]


def test_baseline_diff_added_removed_changed_then_rewritten(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    _record(tracker, "b.md", "ws-beta", lanes=("lane-b",))
    agents = [_agents(tmp_path, "primary", [_agent("lane-a"), _agent("lane-b")])]
    baseline = tmp_path / "state" / "workstreams.json"
    done = _run(tmp_path, [tracker], agents, "--write-baseline", str(baseline))
    assert done.returncode == 0 and _report(done)["diff"] is None
    stored = json.loads(baseline.read_text(encoding="utf-8"))
    assert stored["schema"] == 1 and stored["kind"] == "workstream-baseline"

    _record(tracker, "a.md", last_progress="2026-12-11: more", next_step="other thing")
    (tracker / ".minibeads" / "issues" / "b.md").unlink()
    _record(tracker, "g.md", "ws-gamma", lanes=("lane-g",))
    agents = [_agents(tmp_path, "primary", [_agent("lane-a"), _agent("lane-g")])]
    done = _run(tmp_path, [tracker], agents,
                "--baseline", str(baseline), "--write-baseline", str(baseline))
    assert done.returncode == 0, done.stdout + done.stderr
    diff = _report(done)["diff"]
    assert diff is not None
    assert [row["id"] for row in cast(list[dict[str, object]], diff["added"])] == ["ws-gamma"]
    assert [row["id"] for row in cast(list[dict[str, object]], diff["removed"])] == ["ws-beta"]
    changed = cast(list[dict[str, object]], diff["changed"])
    assert [row["id"] for row in changed] == ["ws-alpha"]
    changes = cast(dict[str, dict[str, object]], changed[0]["changes"])
    assert changes["next_step"] == {"from": "next thing", "to": "other thing"}
    assert changes["last_progress"]["to"] == "2026-12-11: more"
    # The same run rewrote the baseline after diffing, so a rerun is quiet.
    done = _run(tmp_path, [tracker], agents, "--baseline", str(baseline))
    diff = _report(done)["diff"]
    assert diff is not None and diff["added"] == diff["removed"] == diff["changed"] == []
    baseline.write_text('{"schema": 2, "records": []}', encoding="utf-8")
    done = _run(tmp_path, [tracker], agents, "--baseline", str(baseline))
    assert done.returncode == 2 and "field schema" in done.stderr


def test_text_report_has_the_nightly_sections(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md", last_progress="2026-12-01: old")
    _record(tracker, "b.md", "ws-paused", state="paused", lanes=(), last_progress=None,
            extra=("resume_trigger: 'the owner says go'",))
    done = _run(tmp_path, [tracker], [_agents(tmp_path, "primary", [_agent("stray")])],
                as_json=False)
    assert done.returncode == 1
    for section in ("Active:", "Paused waiting trigger:", "Alarms:", "Warnings:",
                    "Orphans:", "Diff: no baseline given", "stale_progress", "orphan_lane"):
        assert section in done.stdout


def test_single_tracker_mirror_is_quiet(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md", hosts=("primary", "secondary"),
            extra=("mirror: single-tracker",))
    done = _run(tmp_path, [tracker], [_agents(tmp_path, "primary", [_agent("lane-a")]),
                                      _agents(tmp_path, "secondary", [_agent("lane-a")])])
    assert done.returncode == 0, done.stdout + done.stderr
    assert _report(done)["warnings"] == []


def test_launch_failed_is_not_live(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    done = _run(tmp_path, [tracker], [_agents(tmp_path, "primary", [
        _agent("lane-a"), _agent("dead", lifecycle="launch_failed", status="unknown")])])
    assert done.returncode == 0, done.stdout + done.stderr
    assert _report(done)["orphans"] == []

def test_a_stale_capture_alarms_instead_of_reading_clean(tmp_path: Path) -> None:
    _record(tmp_path, "agent-utils-1.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    path = Path(spec.partition("=")[2])
    old = 1796800000.0  # days before NOW
    os.utime(path, (old, old))
    done = _run(tmp_path, [tmp_path], [spec])
    assert done.returncode == 1, done.stdout + done.stderr
    assert [a["kind"] for a in _report(done)["alarms"]] == ["stale_capture"]
    fresh = _run(tmp_path, [tmp_path], [spec], "--capture-max-age-hours", "0")
    assert fresh.returncode == 0, fresh.stdout + fresh.stderr

def test_capture_age_bounds_and_future_captures(tmp_path: Path) -> None:
    _record(tmp_path, "agent-utils-1.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    path = Path(spec.partition("=")[2])
    for bad in ("-1", "nan", "inf"):
        done = _run(tmp_path, [tmp_path], [spec], "--capture-max-age-hours", bad)
        assert done.returncode == 2, (bad, done.stdout + done.stderr)
    future = 1796997600.0 + 3600  # an hour after NOW
    os.utime(path, (future, future))
    done = _run(tmp_path, [tmp_path], [spec])
    assert done.returncode == 1, done.stdout + done.stderr
    assert [a["kind"] for a in _report(done)["alarms"]] == ["future_capture"]
    skewed = 1796997600.0 + 60  # ordinary clock skew stays clean
    os.utime(path, (skewed, skewed))
    assert _run(tmp_path, [tmp_path], [spec]).returncode == 0
