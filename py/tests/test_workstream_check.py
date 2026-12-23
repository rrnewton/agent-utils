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
import stat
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


def _command(trackers: list[Path], agents: list[str], *rest: str,
             now: str = NOW, as_json: bool = True) -> list[str]:
    argv = [sys.executable, str(CHECKER), "--now", now]
    for tracker in trackers:
        argv += ["--tracker", str(tracker)]
    for spec in agents:
        argv += ["--agents-json", spec]
    if as_json:
        argv.append("--json")
    return [*argv, *rest]


def _run(tmp_path: Path, trackers: list[Path], agents: list[str], *rest: str,
         now: str = NOW, as_json: bool = True,
         timeout: float | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(_command(trackers, agents, *rest, now=now, as_json=as_json),
                          capture_output=True, text=True, check=False, timeout=timeout)


def _strict_json(text: str) -> object:
    """JSON as a strict caller reads it: Python's loader alone isn't one,
    since it happily hands a lone surrogate escape back as a character."""
    document: object = json.loads(text)
    stack = [document]
    while stack:
        value = stack.pop()
        if isinstance(value, str):
            assert not any(0xD800 <= ord(char) <= 0xDFFF for char in value), value
        elif isinstance(value, dict):
            stack += [item for pair in value.items() for item in pair]
        elif isinstance(value, list):
            stack += value
    return document


def _report(done: subprocess.CompletedProcess[str]) -> Report:
    return cast(Report, _strict_json(done.stdout))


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


def _argv(*rest: str, cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run([sys.executable, str(CHECKER), *rest],
                          capture_output=True, text=True, check=False, cwd=cwd)


def _errors(done: subprocess.CompletedProcess[str]) -> list[dict[str, object]]:
    document = cast(dict[str, object], _strict_json(done.stdout))
    assert document["schema"] == "workstream-check-error/v1"
    assert document["exit_code"] == 2
    assert set(document) == {"schema", "errors", "exit_code"}
    rows = cast(list[dict[str, object]], document["errors"])
    assert rows and all(set(row) == {"path", "field", "message"} for row in rows)
    return rows


def test_json_failure_is_one_document_and_text_stays_empty(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    # A usage error argparse raises itself, with the flag behind the bad word.
    done = _run(tmp_path, [tracker], [spec], "--bogus", as_json=False)
    assert done.returncode == 2 and done.stdout == "" and "--bogus" in done.stderr
    done = _argv("--tracker", str(tracker), "--bogus", "--json")
    assert done.returncode == 2 and "unrecognized arguments: --bogus" in done.stderr
    assert _errors(done) == [{"path": "workstream_check", "field": "command-line",
                              "message": "unrecognized arguments: --bogus"}]
    # Input errors keep every problem, in the order stderr prints them.
    done = _run(tmp_path, [tmp_path / "missing"], ["primary"])
    assert done.returncode == 2
    rows = _errors(done)
    assert [(row["field"], row["message"]) for row in rows] == [
        ("tracker", "no .minibeads/issues, issues, or issue files here"),
        ("agents-json", "expected HOST=FILE"),
    ]
    assert rows[0]["path"] == str(tmp_path / "missing") and rows[1]["path"] == "primary"
    assert all(f"field {row['field']}: {row['message']}" in done.stderr for row in rows)
    done = _run(tmp_path, [tmp_path / "missing"], ["primary"], as_json=False)
    assert done.returncode == 2 and done.stdout == ""
    # The later failures answer the same way: a bad instant, an unreadable
    # baseline, and a baseline write that cannot land.
    done = _run(tmp_path, [tracker], [spec], now="nope")
    assert [(row["path"], row["field"]) for row in _errors(done)] == [("--now", "now")]
    done = _run(tmp_path, [tracker], [spec], "--write-baseline", str(tracker))
    assert done.returncode == 2
    assert [(row["path"], row["field"]) for row in _errors(done)] == [
        (str(tracker), "write-baseline")]
    # Alarms are the report, not a failure of the checker.
    _record(tracker, "a.md", last_progress="2026-12-01: old")
    done = _run(tmp_path, [tracker], [spec])
    assert done.returncode == 1 and _report(done)["schema"] == 1 and done.stderr == ""


def test_only_an_exact_json_flag_earns_an_error_document(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    for rest in (("--", "--json"), ("--json=1",), ("--jso", "--bogus")):
        done = _argv("--tracker", str(tracker), *rest)
        assert done.returncode == 2 and done.stdout == "", rest
    # An inline value that happens to spell the flag is a path, not a request.
    done = _argv("--tracker=--json", "--bogus")
    assert done.returncode == 2 and done.stdout == ""
    # Argparse won't swallow a bare --json as a value, so that refusal is
    # still one a JSON caller asked about.
    done = _argv("--tracker", "--json")
    assert done.returncode == 2
    assert [row["field"] for row in _errors(done)] == ["command-line"]
    # Argparse still accepts its abbreviation on a line that parses.
    done = _argv("--now", NOW, "--tracker", str(tracker),
                 "--agents-json", _agents(tmp_path, "primary", [_agent("lane-a")]), "--jso")
    assert done.returncode == 0 and _report(done)["schema"] == 1


@pytest.mark.parametrize(("flag", "field"), [
    ("--now=", "now"), ("--baseline=", "baseline"), ("--write-baseline=", "write-baseline"),
])
def test_an_empty_value_is_named_not_dropped(tmp_path: Path, flag: str, field: str) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    rest = ("--tracker", str(tracker), "--agents-json", spec, "--json", flag)
    done = _argv(*rest) if field == "now" else _argv("--now", NOW, *rest)
    assert done.returncode == 2
    assert [(row["path"], row["field"], row["message"]) for row in _errors(done)] == [
        (f"--{field}", field, "must not be empty")]


def test_an_empty_tracker_does_not_read_the_current_directory(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    target = tmp_path / "baseline.json"
    # Standing in a clean tracker is the case that used to read as a pass,
    # because Path("") is the current directory. No baseline may be written.
    done = _argv("--now", NOW, "--tracker=", "--agents-json", spec,
                 "--write-baseline", str(target), "--json", cwd=tracker)
    assert done.returncode == 2 and not target.exists()
    assert [row["field"] for row in _errors(done)] == ["tracker"]
    # Every empty flag is named in one answer, the append flags included.
    done = _argv("--now=", "--tracker=", "--agents-json=", "--baseline=",
                 "--write-baseline=", "--json", cwd=tracker)
    assert [row["field"] for row in _errors(done)] == [
        "tracker", "agents-json", "now", "baseline", "write-baseline"]
    assert not target.exists()
    # An empty capture spec refuses by name on its own, and beside a good one.
    for specs in (("--agents-json=",), ("--agents-json", spec, "--agents-json=")):
        done = _argv("--now", NOW, "--tracker", str(tracker), *specs, "--json")
        assert done.returncode == 2
        assert [(row["path"], row["field"], row["message"]) for row in _errors(done)] == [
            ("--agents-json", "agents-json", "must not be empty")]


def test_undecodable_and_unreadable_inputs_refuse_without_a_traceback(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    bad = tmp_path / "bad.json"
    bad.write_bytes(b'[{"name": "\xff"}]')
    done = _run(tmp_path, [tracker], [f"primary={bad}"])
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [row["field"] for row in _errors(done)] == ["agents-json"]
    target = tmp_path / "baseline.json"
    target.write_text("keep me\n", encoding="utf-8")
    done = _run(tmp_path, [tracker], [spec], "--baseline", str(bad),
                "--write-baseline", str(target))
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [row["field"] for row in _errors(done)] == ["baseline"]
    assert target.read_text(encoding="utf-8") == "keep me\n"
    # A directory wearing an issue file's name cannot be read as one.
    (tracker / ".minibeads" / "issues" / "z.md").mkdir()
    done = _run(tmp_path, [tracker], [spec])
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [row["field"] for row in _errors(done)] == ["tracker"]


def test_malformed_frontmatter_belongs_to_whoever_claims_it(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    issues = tracker / ".minibeads" / "issues"
    # A file that makes no workstream claim isn't this checker's to refuse,
    # however odd its frontmatter is.
    (issues / "z.md").write_text("---\ntitle: x\nissue_type: [epic]\nlabels:\n- \n---\n",
                                 encoding="utf-8")
    assert _run(tmp_path, [tracker], [spec]).returncode == 0
    (issues / "z.md").write_text("---\ntitle: x\nissue_type: [workstream]\n---\n",
                                 encoding="utf-8")
    done = _run(tmp_path, [tracker], [spec])
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [(row["path"], row["field"]) for row in _errors(done)] == [
        (str(issues / "z.md"), "issue_type")]


@pytest.mark.parametrize("front", [
    # A title about the checker isn't a claim to be a record, whichever
    # parsed field is malformed beside it.
    "---\ntitle: 'workstream-check-cli: the checker'\nissue_type: [feature]\n"
    "labels: [cli]\n---\n",
    "---\ntitle: 'workstream registry bug'\nissue_type: feature\nlabels:\n- \n---\n",
    "---\n# workstream\ntitle: x\nissue_type: [feature]\n---\n",
    "---\ntitle: workstream thing\ntype: [feature]\n---\n",
    # The word inside a longer name doesn't claim anything either.
    "---\ntitle: x\nissue_type: [workstreams]\nlabels: [workstream-check]\n---\n",
])
def test_a_mention_in_parsed_frontmatter_is_not_a_claim(tmp_path: Path, front: str) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    (tracker / ".minibeads" / "issues" / "z.md").write_text(front, encoding="utf-8")
    done = _run(tmp_path, [tracker], [_agents(tmp_path, "primary", [_agent("lane-a")])])
    assert done.returncode == 0, done.stdout + done.stderr
    assert [row["id"] for row in _report(done)["records"]] == ["ws-alpha"]


@pytest.mark.parametrize(("front", "field"), [
    # Claims the raw text never spells, because the parser decodes them.
    ('---\ntitle: x\nissue_type: "work\\u0073tream"\nlabels:\n- \n---\n', "labels"),
    ('---\ntitle: x\ntype: "work\\u0073tream"\nlabels:\n- \n---\n', "labels"),
    ('---\ntitle: x\nissue_type: [feature]\nlabels: ["work\\u0073tream"]\n---\n',
     "issue_type"),
    ('---\ntitle: x\nissue_type: ["work\\u0073tream"]\n---\n', "issue_type"),
    # A claim inside the very list that is malformed still owns the file.
    ("---\ntitle: x\nissue_type: [workstream]\n---\n", "issue_type"),
    ('---\ntitle: x\nissue_type: epic\nlabels: [workstream, ""]\n---\n', "labels"),
    ("---\ntitle: x\nissue_type: [feature]\nlabels: workstream\n---\n", "issue_type"),
])
def test_the_parsed_fields_decide_the_claim(tmp_path: Path, front: str, field: str) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    path = tracker / ".minibeads" / "issues" / "z.md"
    path.write_text(front, encoding="utf-8")
    done = _run(tmp_path, [tracker], [spec])
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [(row["path"], row["field"]) for row in _errors(done)] == [(str(path), field)]


def test_an_unparseable_block_still_fails_closed_on_the_mention(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    path = tracker / ".minibeads" / "issues" / "z.md"
    # Nobody can know who claimed what in a block that won't parse.
    path.write_text("---\ntitle: workstream thing\ntitle: again\nissue_type: feature\n---\n",
                    encoding="utf-8")
    done = _run(tmp_path, [tracker], [spec])
    assert done.returncode == 2
    assert [(row["path"], row["field"]) for row in _errors(done)] == [(str(path), "title")]
    path.write_text("---\ntitle: thing\ntitle: again\nissue_type: feature\n---\n",
                    encoding="utf-8")
    assert _run(tmp_path, [tracker], [spec]).returncode == 0


@pytest.mark.parametrize("now", [
    "0001-01-01", "0001-01-02", "0001-01-01T00:00:00+14:00",
    "9999-12-31T23:59:59-05:00", "9999-12-31T20:00:00-05:00",
    "9999-12-31T23:59:59-14:00",
])
def test_an_instant_at_the_end_of_the_calendar_refuses(tmp_path: Path, now: str) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    done = _run(tmp_path, [tracker], [spec], now=now)
    assert done.returncode == 2 and "Traceback" not in done.stderr, now
    assert [(row["path"], row["field"]) for row in _errors(done)] == [("--now", "now")]


@pytest.mark.parametrize(("now", "today"), [
    ("0001-01-03", "0001-01-03"), ("9999-12-31", "9999-12-31"),
    ("9999-12-31T18:00:00-05:00", "9999-12-31"),
])
def test_the_last_representable_instants_still_run(
        tmp_path: Path, now: str, today: str) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    done = _run(tmp_path, [tracker], [spec], now=now)
    # The capture is far from either instant, so the run alarms; it still ran.
    assert done.returncode == 1 and "Traceback" not in done.stderr, now
    report = _report(done)
    assert report["schema"] == 1 and report["today_eastern"] == today
    assert [row["id"] for row in report["records"]] == ["ws-alpha"]


@pytest.mark.parametrize("progress", [
    "0001-01-01T00:00:00+14:00", "9999-12-31T23:59:59-12:00",
])
def test_progress_that_leaves_the_calendar_is_refused_by_field(
        tmp_path: Path, progress: str) -> None:
    tracker = tmp_path / "own"
    path = _record(tracker, "a.md", last_progress=progress)
    done = _run(tmp_path, [tracker], [_agents(tmp_path, "primary", [_agent("lane-a")])])
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [(row["path"], row["field"]) for row in _errors(done)] == [
        (str(path), "last_progress")]


@pytest.mark.parametrize("value", ["1" * 5000, "NaN", "Infinity", "-Infinity", "1e999"],
                         ids=["bigint", "nan", "infinity", "minus-infinity", "1e999"])
def test_the_json_loaders_refuse_big_integers_and_non_finite_numbers(
        tmp_path: Path, value: str) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    bad = tmp_path / "bad.json"
    # In a capture field the checker ignores, so only the loader can catch it.
    bad.write_text('[{"name": "lane-a", "lifecycle": "running", "x": ' + value + "}]",
                   encoding="utf-8")
    done = _run(tmp_path, [tracker], [f"primary={bad}"])
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [(row["path"], row["field"]) for row in _errors(done)] == [(str(bad), "agents-json")]
    # In a baseline's changed field, where it used to reach stdout as-is.
    bad.write_text('{"schema": 1, "records": [{"key": "ws-alpha::owning::a.md", '
                   '"id": "ws-alpha", "title": ' + value + "}]}", encoding="utf-8")
    target = tmp_path / "baseline.json"
    target.write_text("keep me\n", encoding="utf-8")
    done = _run(tmp_path, [tracker], [spec], "--baseline", str(bad),
                "--write-baseline", str(target))
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [(row["path"], row["field"]) for row in _errors(done)] == [(str(bad), "baseline")]
    assert target.read_text(encoding="utf-8") == "keep me\n"


def test_deeply_nested_json_refuses_without_a_traceback(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    deep = tmp_path / "deep.json"
    deep.write_text("[" * 10000 + "]" * 10000, encoding="utf-8")
    for done in (_run(tmp_path, [tracker], [f"primary={deep}"]),
                 _run(tmp_path, [tracker], [spec], "--baseline", str(deep))):
        assert done.returncode == 2 and "Traceback" not in done.stderr
        assert _errors(done)


def test_json_in_the_encoders_nesting_window_refuses_by_path_and_field(
        tmp_path: Path) -> None:
    # 990 isn't merely large. On the gate's Python 3.12 a baseline field
    # nested that deep decodes cleanly, lands in the diff and then kills
    # json.dumps at the final print -- exit 1, the alarms exit, with the
    # write target already replaced -- while the 10,000-deep cases above
    # sit past the window on every interpreter. The pre-decode scan
    # bounds the text instead, so both modes and every interpreter give
    # the same answer.
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    deep = tmp_path / "deep.json"
    target = tmp_path / "baseline.json"
    for value in ("[" * 990 + "]" * 990, '{"a":' * 990 + "1" + "}" * 990):
        deep.write_text('{"schema": 1, "records": [{"key": "ws-alpha::owning::a.md", '
                        '"id": "ws-alpha", "title": ' + value + "}]}", encoding="utf-8")
        target.write_text("keep me\n", encoding="utf-8")
        for as_json in (True, False):
            done = _run(tmp_path, [tracker], [spec], "--baseline", str(deep),
                        "--write-baseline", str(target), as_json=as_json)
            assert done.returncode == 2 and "Traceback" not in done.stderr
            if as_json:
                rows = _errors(done)
                assert [(row["path"], row["field"]) for row in rows] == [
                    (str(deep), "baseline")]
                assert "128 or more levels deep" in str(rows[0]["message"])
            else:
                assert done.stdout == "" and "128 or more levels deep" in done.stderr
            assert target.read_text(encoding="utf-8") == "keep me\n"
    # An ignored capture field refuses too, as NaN in one already did,
    # and so does a discarded duplicate. The bound itself is exact: a
    # capture nested 127 levels in all still runs, 128 doesn't.
    def capture(value: str) -> str:
        deep.write_text('[{"name": "lane-a", "lifecycle": "running", "x": '
                        + value + "}]", encoding="utf-8")
        os.utime(deep, (1796911200.0, 1796911200.0))
        return f"primary={deep}"
    for value, wanted in (("[" * 990 + "]" * 990, 2),
                          ("[" * 125 + "]" * 125, 0),   # 127 with its wrappers
                          ("[" * 126 + "]" * 126, 2)):  # 128
        done = _run(tmp_path, [tracker], [capture(value)])
        assert done.returncode == wanted and "Traceback" not in done.stderr
    assert [(row["path"], row["field"]) for row in _errors(done)] == [
        (str(deep), "agents-json")]
    deep.write_text('[{"name": "lane-a", "lifecycle": "running", "x": '
                    + "[" * 990 + "]" * 990 + ', "x": 1}]', encoding="utf-8")
    os.utime(deep, (1796911200.0, 1796911200.0))
    assert _run(tmp_path, [tracker], [f"primary={deep}"]).returncode == 2
    # Brackets inside a string never count, an escaped quote included,
    # because the scan knows where the string ends.
    done = _run(tmp_path, [tracker],
                [capture(json.dumps('"' + "[{" * 500 + "}]" * 500))])
    assert done.returncode == 0, done.stdout + done.stderr


@pytest.mark.parametrize(("front", "field"), [
    # Either kind field decides the claim, so a nonempty issue_type must
    # not shadow type -- and a malformed type beside a claiming
    # issue_type is this checker's too.
    ("---\nissue_type: feature\ntype: [workstream]\n---\n", "type"),
    ("---\nissue_type: feature\ntype: workstream\n---\n", "yaml"),
    ("---\nissue_type: feature\ntype: workstream\nlabels:\n- \n---\n", "labels"),
    ("---\nissue_type: workstream\ntype: [feature]\n---\n", "type"),
    ("---\nissue_type: [feature]\ntype: workstream\n---\n", "issue_type"),
    ("---\nissue_type: feature\ntype: [feature]\nlabels: [workstream]\n---\n", "type"),
])
def test_a_kind_field_never_shadows_the_other(tmp_path: Path, front: str, field: str) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    path = tracker / ".minibeads" / "issues" / "z.md"
    path.write_text(front, encoding="utf-8")
    done = _run(tmp_path, [tracker], [spec])
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [(row["path"], row["field"]) for row in _errors(done)] == [(str(path), field)]


def test_a_shadowed_type_claim_with_a_valid_body_joins_the_report(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    path = tracker / ".minibeads" / "issues" / "z.md"
    # The clean file can't be nobody's while the same file with malformed
    # labels (above) is this checker's to refuse.
    path.write_text("---\nissue_type: feature\ntype: workstream\n---\n"
                    "```yaml\nid: ws-beta\nstate: done\ncoordinator: c\nclosure: x\n```\n",
                    encoding="utf-8")
    done = _run(tmp_path, [tracker], [spec])
    assert done.returncode == 0, done.stdout + done.stderr
    assert [row["id"] for row in _report(done)["records"]] == ["ws-alpha", "ws-beta"]
    # Two kind fields that both name something else still claim nothing,
    # however malformed the second one is.
    path.write_text("---\nissue_type: feature\ntype: [feature]\n---\n", encoding="utf-8")
    done = _run(tmp_path, [tracker], [spec])
    assert done.returncode == 0 and [r["id"] for r in _report(done)["records"]] == ["ws-alpha"]


@pytest.mark.parametrize("front", [
    # A claim the parser would have decoded, inside a block it can't parse.
    '---\ntitle: x\ntitle: again\nissue_type: "work\\u0073tream"\n---\n',
    '---\ntitle: x\ntitle: again\nlabels: ["work\\u0073tream"]\n---\n',
    '---\ntitle: x\ntitle: again\ntype: "\\u0077\\u006frkstream"\n---\n',
    # The fail-closed rule stays crude: an escaped mention in a title or a
    # comment counts exactly as the literal one always did.
    '---\ntitle: "work\\u0073tream thing"\ntitle: again\n---\n',
    '---\n# "work\\u0073tream"\ntitle: x\ntitle: again\n---\n',
    "---\ntitle: x\ntitle: again\nissue_type: 'work\\u0073tream'\n---\n",
])
def test_an_escaped_mention_in_an_unparseable_block_fails_closed(
        tmp_path: Path, front: str) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    path = tracker / ".minibeads" / "issues" / "z.md"
    path.write_text(front, encoding="utf-8")
    done = _run(tmp_path, [tracker], [_agents(tmp_path, "primary", [_agent("lane-a")])])
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [(row["path"], row["field"]) for row in _errors(done)] == [(str(path), "title")]


@pytest.mark.parametrize("front", [
    # A doubled backslash spells the literal escape, not the letter, and
    # the parser wouldn't have decoded a capital S or a broken escape
    # into the word either.
    '---\ntitle: x\ntitle: again\nissue_type: "work\\\\u0073tream"\n---\n',
    '---\ntitle: x\ntitle: again\nissue_type: "work\\u0053tream"\n---\n',
    '---\ntitle: x\ntitle: again\nissue_type: "work\\u00zztream"\n---\n',
])
def test_an_escape_that_never_spells_the_word_stays_unclaimed(
        tmp_path: Path, front: str) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    (tracker / ".minibeads" / "issues" / "z.md").write_text(front, encoding="utf-8")
    done = _run(tmp_path, [tracker], [_agents(tmp_path, "primary", [_agent("lane-a")])])
    assert done.returncode == 0, done.stdout + done.stderr
    assert [row["id"] for row in _report(done)["records"]] == ["ws-alpha"]


def test_the_json_loaders_refuse_a_lone_surrogate_wherever_it_sits(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    bad = tmp_path / "bad.json"
    target = tmp_path / "baseline.json"
    target.write_text("keep me\n", encoding="utf-8")
    # The NaN finding wearing a string. Scanned before decoding, so a
    # discarded duplicate and an ignored field refuse too, and text mode
    # refuses instead of tracing back at the exit that means alarms.
    captures = [
        r'[{"name": "lane-a", "lifecycle": "running", "purpose": "\ud800"}]',
        r'[{"name": "lane-a", "lifecycle": "running"},'
        r' {"name": "\udcffx", "lifecycle": "running"}]',
        r'[{"name": "lane-a", "lifecycle": "running", "x": "\ud800", "x": 1}]',
        r'[{"name": "lane-a", "lifecycle": "running", "\ud800": 1}]',
        r'[{"name": "lane-a", "lifecycle": "running", "x": "\ud800\ud800"}]',
    ]
    baselines = [
        r'{"schema": 1, "records": [{"key": "ws-alpha::owning::a.md",'
        r' "id": "ws-alpha", "title": "\ud800"}]}',
        r'{"schema": 1, "written_at": "\ud800", "records": []}',
        r'{"schema": 1, "written_at": "\udcff", "records": []}',
        r'{"schema": 1, "records": [{"key": "k", "id": "\ud800"}]}',
        r'{"schema": 1, "records": [{"key": "ws-alpha::owning::a.md",'
        r' "title": "\ud800", "title": "Alpha"}]}',
        r'{"schema": 1, "records": [], "ignored": "\ud800"}',
    ]
    for document in captures:
        bad.write_text(document, encoding="utf-8")
        for as_json in (True, False):
            done = _run(tmp_path, [tracker], [f"primary={bad}"], as_json=as_json)
            assert done.returncode == 2 and "Traceback" not in done.stderr, document
            assert _errors(done)[0]["field"] == "agents-json" if as_json else done.stdout == ""
    for document in baselines:
        bad.write_text(document, encoding="utf-8")
        for as_json in (True, False):
            done = _run(tmp_path, [tracker], [spec], "--baseline", str(bad),
                        "--write-baseline", str(target), as_json=as_json)
            assert done.returncode == 2 and "Traceback" not in done.stderr, document
            assert _errors(done)[0]["field"] == "baseline" if as_json else done.stdout == ""
            assert target.read_text(encoding="utf-8") == "keep me\n"
    # A valid pair and a literal escape aren't surrogates, in either file.
    bad.write_text(r'[{"name": "lane-a", "lifecycle": "running",'
                   r' "purpose": "\ud83d\ude00 \\ud800"}]', encoding="utf-8")
    os.utime(bad, (1796911200.0, 1796911200.0))
    assert _run(tmp_path, [tracker], [f"primary={bad}"]).returncode == 0
    for spelling, title in ((r'"\ud83d\ude00"', "\U0001f600"), (r'"\\ud800"', "\\ud800")):
        bad.write_text('{"schema": 1, "records": [{"key": "ws-alpha::owning::a.md",'
                       f' "id": "ws-alpha", "title": {spelling}}}]}}', encoding="utf-8")
        done = _run(tmp_path, [tracker], [spec], "--baseline", str(bad))
        assert done.returncode == 0, done.stdout + done.stderr
        diff = _report(done)["diff"]
        assert diff is not None
        changed = cast(list[dict[str, object]], diff["changed"])
        changes = cast(dict[str, dict[str, object]], changed[0]["changes"])
        assert changes["title"]["from"] == title
        assert _run(tmp_path, [tracker], [spec], "--baseline", str(bad),
                    as_json=False).returncode == 0


@pytest.mark.parametrize(("old", "new", "field"), [
    ("title: 'ws-alpha: fixture'", r'title: "\ud800"', "title"),
    ("next_step: 'next thing'", r'next_step: "\ud800"', "next_step"),
    ("next_step: 'next thing'", 'next_step: x\ntitle: "\\udcff"', "title"),
    ("next_step: 'next thing'", 'next_step: x\nfuture: "\\ud800"', "future"),
    ("lanes: [lane-a]", r'lanes: ["\ud800"]', "lanes"),
    ("id: ws-alpha", r'id: "\ud800"', "id"),
], ids=["front-title", "next-step", "record-title", "unknown", "lanes", "id"])
def test_a_claimed_record_refuses_a_lone_surrogate_by_field(
        tmp_path: Path, old: str, new: str, field: str) -> None:
    tracker = tmp_path / "own"
    path = _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    path.write_text(path.read_text(encoding="utf-8").replace(old, new), encoding="utf-8")
    for as_json in (True, False):
        done = _run(tmp_path, [tracker], [spec], as_json=as_json)
        assert done.returncode == 2 and "Traceback" not in done.stderr
        if as_json:
            assert [(row["path"], row["field"]) for row in _errors(done)] == [
                (str(path), field)]
        else:
            assert done.stdout == "" and f"field {field}" in done.stderr


def test_a_surrogate_nobody_claimed_is_not_this_checkers(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    path = _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    # An unclaimed file's frontmatter and body aren't the checker's, a
    # shadowed claimed title is (the claimed fields are checked whole),
    # and a valid pair beside a single-quoted literal simply runs.
    (tracker / ".minibeads" / "issues" / "z.md").write_text(
        '---\ntitle: "\\ud800 workstream"\nissue_type: feature\nlabels:\n- \n---\n'
        '```yaml\nid: x\nstate: done\nnext_step: "\\ud800"\n```\n', encoding="utf-8")
    assert _run(tmp_path, [tracker], [spec]).returncode == 0
    text = path.read_text(encoding="utf-8")
    path.write_text(text.replace("title: 'ws-alpha: fixture'", r'title: "\ud800"')
                    .replace("next_step: 'next thing'", "next_step: x\ntitle: Alpha"),
                    encoding="utf-8")
    done = _run(tmp_path, [tracker], [spec])
    assert done.returncode == 2
    assert [(row["path"], row["field"]) for row in _errors(done)] == [(str(path), "title")]
    path.write_text(text.replace("next_step: 'next thing'",
                                 r'next_step: "\ud83d\ude00"'
                                 "\nnotes: '\\ud800'"), encoding="utf-8")
    done = _run(tmp_path, [tracker], [spec], as_json=False)
    assert done.returncode == 0 and "\U0001f600" in done.stdout


def _raw_name(parent: Path, raw: bytes) -> Path:
    return Path(os.fsdecode(os.fsencode(parent) + b"/" + raw))


@pytest.mark.skipif(os.name != "posix", reason="non-UTF-8 names are a POSIX spelling")
def test_a_non_utf8_name_is_shown_escaped_and_round_trips(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    issues = tracker / ".minibeads" / "issues"
    (issues / "a.md").rename(_raw_name(issues, b"\xff.md"))
    odd = _raw_name(tmp_path, b"tr\xfe")
    tracker.rename(odd)
    baseline = tmp_path / "baseline.json"
    done = _run(tmp_path, [odd], [spec], "--write-baseline", str(baseline))
    assert done.returncode == 0, done.stdout + done.stderr
    record = _report(done)["records"][0]
    assert str(record["source"]).endswith(r"tr\udcfe/.minibeads/issues/\udcff.md")
    assert record["key"] == r"ws-alpha::owning::\udcff.md"
    assert str(record["tracker"]).endswith(r"tr\udcfe")
    stored = cast(dict[str, object], _strict_json(baseline.read_text(encoding="utf-8")))
    assert cast(list[dict[str, object]], stored["records"])[0]["key"] == record["key"]
    # The baseline the checker wrote is one it reads back as no change,
    # even when the baseline file's own name isn't UTF-8 either; without a
    # written_at, text mode shows that path, escaped.
    stored.pop("written_at")
    odd_baseline = _raw_name(tmp_path, b"\xff.json")
    odd_baseline.write_text(json.dumps(stored), encoding="utf-8")
    done = _run(tmp_path, [odd], [spec], "--baseline", str(odd_baseline))
    assert done.returncode == 0, done.stdout + done.stderr
    diff = _report(done)["diff"]
    assert diff is not None and str(diff["baseline"]).endswith(r"\udcff.json")
    assert diff["added"] == diff["removed"] == diff["changed"] == []
    done = _run(tmp_path, [odd], [spec], "--baseline", str(odd_baseline), as_json=False)
    assert done.returncode == 0 and r"\udcff.json" in done.stdout
    assert "Traceback" not in done.stderr


@pytest.mark.skipif(os.name != "posix", reason="non-UTF-8 names are a POSIX spelling")
def test_non_utf8_error_paths_and_host_labels_stay_strict(tmp_path: Path) -> None:
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    missing = _raw_name(tmp_path, b"\xff.json")
    done = _run(tmp_path, [tracker], [spec], "--baseline", str(missing))
    assert done.returncode == 2 and "Traceback" not in done.stderr
    row = _errors(done)[0]
    assert row["field"] == "baseline" and str(row["path"]).endswith(r"\udcff.json")
    assert r"\udcff.json" in str(row["message"])
    done = _run(tmp_path, [_raw_name(tmp_path, b"no\xff")], [spec])
    assert str(_errors(done)[0]["path"]).endswith(r"no\udcff")
    done = _run(tmp_path, [tracker], [f"primary={missing}"])
    assert str(_errors(done)[0]["path"]).endswith(r"\udcff.json")
    # Argparse echoes a bad word back, so its document needs the same care.
    done = _run(tmp_path, [tracker], [spec], os.fsdecode(b"\xff"))
    assert done.returncode == 2
    assert _errors(done)[0]["message"] == r"unrecognized arguments: \udcff"
    # A host label that isn't UTF-8 stays itself for matching and is shown
    # escaped, so it never becomes the literal label a record could name.
    stray = tmp_path / "stray.json"
    stray.write_text(json.dumps([_agent("stray")]), encoding="utf-8")
    os.utime(stray, (1796911200.0, 1796911200.0))
    label = os.fsdecode(b"\xffhost")
    done = _run(tmp_path, [tracker], [spec, f"{label}={stray}"])
    assert done.returncode == 1, done.stdout + done.stderr
    assert [row["host"] for row in _report(done)["orphans"]] == [r"\udcffhost"]
    assert _run(tmp_path, [tracker], [spec, f"{label}={stray}"],
                as_json=False).returncode == 1


@pytest.mark.skipif(os.name != "posix", reason="non-UTF-8 names are a POSIX spelling")
def test_a_shown_key_collision_refuses_before_any_baseline(tmp_path: Path) -> None:
    # Byte-escaping can make two file names one shown key (\xff.md beside a
    # file literally named \udcff.md). That key is the identity the report
    # publishes, so the plain report refuses too -- a caller that keys its
    # records would otherwise lose one in silence -- and the checker
    # still won't write a baseline its own loader would refuse.
    own, mirror, other = tmp_path / "own", tmp_path / "mirror", tmp_path / "other"
    _record(own, "a.md")
    _stub(mirror)
    _stub(other)
    (mirror / ".minibeads" / "issues" / "stub.md").rename(
        _raw_name(mirror / ".minibeads" / "issues", b"\xff.md"))
    colliding = other / ".minibeads" / "issues" / r"\udcff.md"
    (other / ".minibeads" / "issues" / "stub.md").rename(colliding)
    specs = [_agents(tmp_path, "primary", [_agent("lane-a")]),
             _agents(tmp_path, "secondary", [])]
    trackers = [own, mirror, other]
    for as_json in (True, False):
        done = _run(tmp_path, trackers, specs, as_json=as_json)
        assert done.returncode == 2 and "Traceback" not in done.stderr
        if as_json:
            rows = _errors(done)
            assert [(row["path"], row["field"]) for row in rows] == [
                (str(colliding), "key")]
            assert r"ws-alpha::stub::\udcff.md" in str(rows[0]["message"])
        else:
            assert done.stdout == "" and "field key" in done.stderr
    # Before any baseline is read, not merely before one is written: a
    # missing baseline isn't even the problem the answer names, and the
    # write target stays alone.
    target = tmp_path / "baseline.json"
    target.write_text("keep me\n", encoding="utf-8")
    done = _run(tmp_path, trackers, specs,
                "--baseline", str(tmp_path / "missing.json"),
                "--write-baseline", str(target))
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [(row["path"], row["field"]) for row in _errors(done)] == [
        (str(colliding), "key")]
    assert target.read_text(encoding="utf-8") == "keep me\n"
    # Two stubs that simply share an id and a file name collide the same
    # way; byte-escaping is only one way to get there.
    colliding.rename(other / ".minibeads" / "issues" / "stub.md")
    _raw_name(mirror / ".minibeads" / "issues", b"\xff.md").rename(
        mirror / ".minibeads" / "issues" / "stub.md")
    done = _run(tmp_path, trackers, specs)
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [row["field"] for row in _errors(done)] == ["key"]


def _done(root: Path, filename: str, record_id: str, *, stub: bool = False) -> Path:
    return _record(root, filename, record_id, state="done", lanes=(),
                   last_progress=None,
                   coordinator=None if stub else "coordinator",
                   extra=("mirror_of: ws-alpha",) if stub else ("closure: 'done'",))


@pytest.mark.skipif(os.name != "posix", reason=":: in a file name is a POSIX spelling")
@pytest.mark.parametrize(("first", "second", "key"), [
    # Owning against owning: no duplicate id anywhere, so the loop above
    # the key check has nothing to name.
    (("b::owning::c.md", "a", False), ("c.md", "a::owning::b", False),
     "a::owning::b::owning::c.md"),
    (("b::stub::c.md", "a", False), ("c.md", "a::owning::b", True),
     "a::owning::b::stub::c.md"),
    # The mirror-image split, with the stub first in file order.
    (("b::owning::c.md", "a", True), ("c.md", "a::stub::b", False),
     "a::stub::b::owning::c.md"),
])
def test_a_delimiter_collision_refuses_every_kind_of_record(
        tmp_path: Path, first: tuple[str, str, bool],
        second: tuple[str, str, bool], key: str) -> None:
    # Nothing keeps :: out of an id or a file name, so two records can
    # spell one shown key through different splits of it. The reviewed
    # check asked only about stubs, on the premise that owning records
    # collide only as a duplicate id, and these done records ran clean:
    # the diff against an empty baseline lost one of them, and a write
    # produced a baseline the loader itself refused for a repeated key.
    tracker = tmp_path / "own"
    kept = _done(tracker, first[0], first[1], stub=first[2])
    colliding = _done(tracker, second[0], second[1], stub=second[2])
    spec = _agents(tmp_path, "primary", [])
    for as_json in (True, False):
        done = _run(tmp_path, [tracker], [spec], as_json=as_json)
        assert done.returncode == 2 and "Traceback" not in done.stderr
        if as_json:
            rows = _errors(done)
            assert [(row["path"], row["field"]) for row in rows] == [
                (str(colliding), "key")]
            assert f"shown key {key} also in {kept}" in str(rows[0]["message"])
        else:
            assert done.stdout == "" and "field key" in done.stderr
    # The diff refuses by key rather than reporting one record as added,
    # and a missing baseline isn't read on the way to leaving the write
    # target alone.
    empty = tmp_path / "empty.json"
    empty.write_text(json.dumps({"schema": 1, "records": []}), encoding="utf-8")
    done = _run(tmp_path, [tracker], [spec], "--baseline", str(empty))
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [(row["path"], row["field"]) for row in _errors(done)] == [
        (str(colliding), "key")]
    target = tmp_path / "baseline.json"
    target.write_text("keep me\n", encoding="utf-8")
    done = _run(tmp_path, [tracker], [spec],
                "--baseline", str(tmp_path / "missing.json"),
                "--write-baseline", str(target))
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [row["field"] for row in _errors(done)] == ["key"]
    assert target.read_text(encoding="utf-8") == "keep me\n"


@pytest.mark.skipif(os.name != "posix", reason=":: in a file name is a POSIX spelling")
def test_delimiters_and_duplicate_ids_keep_their_own_answers(tmp_path: Path) -> None:
    spec = _agents(tmp_path, "primary", [])
    # Carrying the delimiter isn't itself an error, in an id or a name.
    clean = tmp_path / "clean"
    _done(clean, "b::owning::c.md", "a")
    _done(clean, "d.md", "a::owning::b")
    _done(clean, "e::stub::f.md", "x", stub=True)
    done = _run(tmp_path, [clean], [spec])
    assert done.returncode == 0, done.stdout + done.stderr
    keys = [row["key"] for row in _report(done)["records"]]
    assert len(keys) == len(set(keys)) == 3
    # A duplicate owning id in two same-named files is named once, by id:
    # that record's key repeats only because the id does. Three stubs
    # under one key still draw a key error apiece after the first.
    one, two, three = tmp_path / "one", tmp_path / "two", tmp_path / "three"
    _record(one, "a.md")
    _record(two, "a.md")
    done = _run(tmp_path, [one, two], [spec])
    assert done.returncode == 2
    assert [row["field"] for row in _errors(done)] == ["id"]
    for tracker in (one, two, three):
        _done(tracker, "s.md", "ws-alpha", stub=True)
    done = _run(tmp_path, [one, two, three], [_agents(tmp_path, "secondary", [])])
    # The duplicate owning id is still in one and two, so it leads.
    assert [row["field"] for row in _errors(done)] == ["id", "key", "key"]
    # The suppression is the exact pairing and nothing wider. Only an
    # owning record whose id already appeared under that same key is
    # left to its id error alone; every other record past the first
    # under a key draws the key error, whatever order the trackers
    # arrive in, so a key that collides is always named once at least
    # even where the duplicate itself was already represented under it.
    first, rest = tmp_path / "first", tmp_path / "rest"
    _done(first, "x.md", "a")
    _done(rest, "b::stub::c.md", "a")
    _done(rest, "c.md", "a::owning::b", stub=True)
    done = _run(tmp_path, [first, rest], [spec])
    assert [row["field"] for row in _errors(done)] == ["id", "key"]
    other, own, again = tmp_path / "other", tmp_path / "own", tmp_path / "again"
    _done(other, "c.md", "a::owning::b")
    _done(own, "b::owning::c.md", "a")
    _done(again, "b::owning::c.md", "a")
    for trackers in ([other, own, again], [own, again, other], [own, other, again]):
        done = _run(tmp_path, trackers, [spec])
        assert done.returncode == 2
        assert [row["field"] for row in _errors(done)] == ["id", "key"]


def _plant(directory: Path, filename: str, record_id: str) -> Path:
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / filename
    path.write_text(
        "---\nissue_type: workstream\n---\n\n```yaml\n"
        f"id: {record_id}\nstate: done\ncoordinator: coordinator\n"
        "closure: 'done'\n```\n", encoding="utf-8")
    return path


def _require_denied(tmp_path: Path) -> None:
    probe = tmp_path / "denial-probe"
    probe.mkdir()
    probe.chmod(0)
    try:
        list(os.scandir(probe))
    except PermissionError:
        return
    finally:
        probe.chmod(0o755)
    pytest.skip("this process can still read a chmod-000 directory (root?)")


@pytest.mark.skipif(os.name != "posix", reason="permission bits are a POSIX spelling")
@pytest.mark.parametrize(("hidden", "denied", "fallback", "mode"), [
    ("issues", "issues", "", 0),
    ("issues", "issues", "", 0o111),
    (".minibeads/issues", ".minibeads/issues", "issues", 0),
    (".minibeads/issues", ".minibeads", "", 0),
])
def test_an_unreadable_preferred_directory_is_not_an_empty_one(
        tmp_path: Path, hidden: str, denied: str, fallback: str, mode: int) -> None:
    # glob swallows the permission error, so the reviewed checker read the
    # fallback as though the preferred directory held nothing, reported
    # only that record at exit 0 and wrote a baseline from it. An empty
    # directory is what the fallback exists for; one nobody could list
    # hasn't said it's empty at all.
    _require_denied(tmp_path)
    tracker = tmp_path / "own"
    _plant(tracker / hidden, "hidden.md", "ws-hidden")
    _plant(tracker / fallback, "fallback.md", "ws-fallback")
    spec = _agents(tmp_path, "primary", [])
    target = tmp_path / "baseline.json"
    target.write_text("keep me\n", encoding="utf-8")
    (tracker / denied).chmod(mode)
    try:
        for as_json in (True, False):
            done = _run(tmp_path, [tracker], [spec],
                        "--write-baseline", str(target), as_json=as_json)
            assert done.returncode == 2 and "Traceback" not in done.stderr
            if as_json:
                rows = _errors(done)
                assert [(row["path"], row["field"]) for row in rows] == [
                    (str(tracker), "tracker")]
                assert "Errno 13" in str(rows[0]["message"])
                assert "no .minibeads" not in str(rows[0]["message"])
            else:
                assert done.stdout == "" and "field tracker" in done.stderr
    finally:
        (tracker / denied).chmod(0o755)
    assert target.read_text(encoding="utf-8") == "keep me\n"


@pytest.mark.skipif(os.name != "posix", reason="symlinks here are a POSIX spelling")
def test_an_empty_preferred_directory_still_falls_through(tmp_path: Path) -> None:
    # The controls the refusal above mustn't swallow: missing, not a
    # directory and genuinely without Markdown all keep falling through,
    # in the same order the checker always used.
    spec = _agents(tmp_path, "primary", [])
    cases: list[tuple[Path, list[str]]] = []
    empty = tmp_path / "empty"
    (empty / "issues").mkdir(parents=True)
    _plant(empty, "a.md", "ws-root")
    cases.append((empty, ["ws-root"]))
    # No Markdown in the first candidate isn't "no files", and the
    # second candidate still beats the root.
    notes = tmp_path / "notes"
    (notes / ".minibeads" / "issues").mkdir(parents=True)
    (notes / ".minibeads" / "issues" / "notes.txt").write_text("x", encoding="utf-8")
    _plant(notes / "issues", "a.md", "ws-issues")
    _plant(notes, "b.md", "ws-root")
    cases.append((notes, ["ws-issues"]))
    as_file = tmp_path / "as-file"
    as_file.mkdir()
    (as_file / "issues").write_text("x", encoding="utf-8")
    (as_file / ".minibeads").write_text("x", encoding="utf-8")
    _plant(as_file, "a.md", "ws-root")
    cases.append((as_file, ["ws-root"]))
    broken = tmp_path / "broken"
    broken.mkdir()
    os.symlink("nope", broken / "issues")
    _plant(broken, "a.md", "ws-root")
    cases.append((broken, ["ws-root"]))
    # Listing names keeps what the glob matched, a hidden file included.
    hidden = tmp_path / "hidden-name"
    _plant(hidden / "issues", ".hidden.md", "ws-hidden")
    cases.append((hidden, ["ws-hidden"]))
    for tracker, wanted in cases:
        done = _run(tmp_path, [tracker], [spec])
        assert done.returncode == 0, (tracker, done.stdout + done.stderr)
        assert [row["id"] for row in _report(done)["records"]] == wanted
    # A tracker that is a file has no issue files, as a missing one hasn't.
    done = _run(tmp_path, [as_file / "issues"], [spec])
    assert done.returncode == 2
    assert [(row["path"], row["field"], row["message"]) for row in _errors(done)] == [
        (str(as_file / "issues"), "tracker",
         "no .minibeads/issues, issues, or issue files here")]


@pytest.mark.skipif(os.name != "posix", reason="errno spellings here are POSIX")
def test_a_tracker_discovery_cannot_stat_refuses_by_its_real_error(
        tmp_path: Path) -> None:
    # is_dir doesn't give the same answer on every interpreter: on the
    # gate's Python 3.12 it raises, which tracebacked at the exit that
    # means alarms with no document, and a newer Python swallows the
    # error into "no issue files here". The too-long name pins the real
    # error without depending on permission bits at all.
    spec = _agents(tmp_path, "primary", [])
    long_name = tmp_path / ("x" * 300)
    loop = tmp_path / "loop"
    os.symlink(loop, loop)
    looped = tmp_path / "looped"
    looped.mkdir()
    os.symlink(looped / "issues", looped / "issues")
    _plant(looped, "a.md", "ws-root")
    # A looped preferred directory isn't an empty one either, so the
    # root beside it doesn't get read in its place.
    for tracker, errno in ((long_name, "Errno 36"), (loop, "Errno 40"),
                           (looped, "Errno 40")):
        for as_json in (True, False):
            done = _run(tmp_path, [tracker], [spec], as_json=as_json)
            assert done.returncode == 2 and "Traceback" not in done.stderr
            if as_json:
                rows = _errors(done)
                assert [(row["path"], row["field"]) for row in rows] == [
                    (str(tracker), "tracker")]
                assert errno in str(rows[0]["message"])
                assert "no .minibeads" not in str(rows[0]["message"])
            else:
                assert done.stdout == "" and "field tracker" in done.stderr


@pytest.mark.skipif(os.name != "posix", reason="permission bits are a POSIX spelling")
def test_an_unreadable_tracker_joins_every_other_problem(tmp_path: Path) -> None:
    _require_denied(tmp_path)
    spec = _agents(tmp_path, "primary", [])
    bad = tmp_path / "bad"
    _record(bad, "a.md", state="bogus")
    unreadable = tmp_path / "unreadable"
    _plant(unreadable, "a.md", "ws-hidden")
    # chmod 000, read without execute and execute without read: none of
    # them lets discovery list a candidate, and the traceback used to
    # drop the other tracker's error in either order.
    for mode in (0, 0o444, 0o111):
        unreadable.chmod(mode)
        try:
            for trackers, fields in (([bad, unreadable], ["state", "tracker"]),
                                     ([unreadable, bad], ["tracker", "state"])):
                done = _run(tmp_path, trackers, [spec])
                assert done.returncode == 2 and "Traceback" not in done.stderr
                assert [row["field"] for row in _errors(done)] == fields, mode
        finally:
            unreadable.chmod(0o755)
    # An execute-only tracker whose issues can be listed still runs, so
    # discovery mustn't demand a listing of the tracker itself.
    narrow = tmp_path / "narrow"
    _plant(narrow / "issues", "a.md", "ws-issues")
    narrow.chmod(0o111)
    try:
        done = _run(tmp_path, [narrow], [spec])
        assert done.returncode == 0, done.stdout + done.stderr
        assert [row["id"] for row in _report(done)["records"]] == ["ws-issues"]
    finally:
        narrow.chmod(0o755)
    # A directory that lists but won't let its files be opened refuses by
    # the file, and the root beside it still isn't a fallback.
    listed = tmp_path / "listed"
    kept = _plant(listed / "issues", "a.md", "ws-hidden")
    _plant(listed, "b.md", "ws-root")
    (listed / "issues").chmod(0o444)
    try:
        done = _run(tmp_path, [listed], [spec])
        assert done.returncode == 2 and "Traceback" not in done.stderr
        rows = _errors(done)
        assert [(row["path"], row["field"]) for row in rows] == [(str(kept), "tracker")]
        assert "Errno 13" in str(rows[0]["message"])
    finally:
        (listed / "issues").chmod(0o755)


def _not_regular(done: subprocess.CompletedProcess[str], path: Path, field: str) -> None:
    assert done.returncode == 2 and "Traceback" not in done.stderr
    rows = _errors(done)
    assert [(row["path"], row["field"]) for row in rows] == [(str(path), field)]
    assert rows[0]["message"] == f"[Errno 22] not a regular file: '{path}'"


@pytest.mark.skipif(os.name != "posix", reason="FIFOs here are a POSIX spelling")
def test_a_special_issue_file_refuses_instead_of_hanging_the_nightly(
        tmp_path: Path) -> None:
    # Discovery hands over names without statting them, rightly, since a
    # read-only directory won't allow it (pinned above) -- but the loader
    # then fed those names to an ordinary read_text. A FIFO with no writer
    # hung for ever, so the neighbours' errors never reached anybody and
    # there was no document at all; with a writer attached the same FIFO
    # read as a stream, and /dev/null wearing an issue name counted as a
    # file that said nothing. Each run here carries a timeout of its own,
    # because a regression should fail the gate rather than hang it.
    spec = _agents(tmp_path, "primary", [])
    own = tmp_path / "own"
    _plant(own / "issues", "a.md", "ws-clean")
    _plant(own, "b.md", "ws-root")  # a clean root isn't a fallback here either
    fifo = own / "issues" / "z.md"
    os.mkfifo(fifo)
    bad = tmp_path / "bad"
    bogus = _record(bad, "a.md", state="bogus")
    target = tmp_path / "baseline.json"
    target.write_text("keep me\n", encoding="utf-8")
    for as_json in (True, False):
        done = _run(tmp_path, [own, bad], [spec], "--write-baseline", str(target),
                    as_json=as_json, timeout=60)
        assert done.returncode == 2 and "Traceback" not in done.stderr
        if as_json:
            rows = _errors(done)
            assert [(row["path"], row["field"]) for row in rows] == [
                (str(fifo), "tracker"), (str(bogus), "state")]
            assert rows[0]["message"] == f"[Errno 22] not a regular file: '{fifo}'"
        else:
            assert done.stdout == "" and "not a regular file" in done.stderr
    assert target.read_text(encoding="utf-8") == "keep me\n"
    # A link follows to the same refusal, and so does a device, each named
    # by the issue path somebody has rather than by what sits behind it.
    pipe = tmp_path / "pipe"
    os.mkfifo(pipe)
    for name, behind in (("linked", pipe), ("nulled", Path("/dev/null"))):
        if not behind.exists():
            continue
        tracker = tmp_path / name
        _plant(tracker / "issues", "a.md", "ws-clean")
        os.symlink(behind, tracker / "issues" / "z.md")
        _not_regular(_run(tmp_path, [tracker], [spec], timeout=60),
                     tracker / "issues" / "z.md", "tracker")
    # Bytes a writer already put in the pipe aren't this checker's to
    # consume: they're still there for whoever the pipe belongs to.
    streamed = tmp_path / "streamed"
    _plant(streamed / "issues", "a.md", "ws-clean")
    waiting = streamed / "issues" / "z.md"
    os.mkfifo(waiting)
    reader = os.open(waiting, os.O_RDONLY | os.O_NONBLOCK)
    writer = os.open(waiting, os.O_WRONLY | os.O_NONBLOCK)
    try:
        os.write(writer, b"not yours\n")
        _not_regular(_run(tmp_path, [streamed], [spec], timeout=60), waiting, "tracker")
        assert os.read(reader, 100) == b"not yours\n"
    finally:
        os.close(reader)
        os.close(writer)


@pytest.mark.skipif(os.name != "posix", reason="FIFOs here are a POSIX spelling")
def test_a_special_capture_or_baseline_refuses_by_its_field(tmp_path: Path) -> None:
    # The tracker wasn't the only unguarded open. A FIFO capture and a
    # FIFO baseline both hung the reviewed checker, and a device in
    # either position deserves its name rather than whatever reading it
    # would have done -- /dev/zero spent memory until it tracebacked at
    # the alarms exit with no document.
    tracker = tmp_path / "own"
    _plant(tracker / "issues", "a.md", "ws-clean")
    bad = tmp_path / "bad"
    bogus = _record(bad, "a.md", state="bogus")
    spec = _agents(tmp_path, "primary", [])
    target = tmp_path / "baseline.json"
    target.write_text("keep me\n", encoding="utf-8")
    fifo = tmp_path / "capture.json"
    os.mkfifo(fifo)
    # Beside a bad tracker, in the order stderr prints them.
    done = _run(tmp_path, [bad], [f"primary={fifo}"],
                "--write-baseline", str(target), timeout=60)
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert [(row["path"], row["field"]) for row in _errors(done)] == [
        (str(bogus), "state"), (str(fifo), "agents-json")]
    done = _run(tmp_path, [tracker], [f"primary={fifo}"], as_json=False, timeout=60)
    assert done.returncode == 2 and done.stdout == ""
    assert "not a regular file" in done.stderr
    if Path("/dev/null").exists():
        _not_regular(_run(tmp_path, [tracker], ["primary=/dev/null"], timeout=60),
                     Path("/dev/null"), "agents-json")
    snapshot = tmp_path / "snapshot.json"
    os.mkfifo(snapshot)
    _not_regular(_run(tmp_path, [tracker], [spec], "--baseline", str(snapshot),
                      "--write-baseline", str(target), timeout=60),
                 snapshot, "baseline")
    if Path("/dev/null").exists():
        _not_regular(_run(tmp_path, [tracker], [spec], "--baseline", "/dev/null",
                          "--write-baseline", str(target), timeout=60),
                     Path("/dev/null"), "baseline")
    assert target.read_text(encoding="utf-8") == "keep me\n"


@pytest.mark.skipif(os.name != "posix", reason="FIFOs here are a POSIX spelling")
def test_a_special_baseline_target_is_not_a_snapshot_anybody_wrote(
        tmp_path: Path) -> None:
    # A FIFO with no reader hung before any report, and /dev/null was
    # worse in a quieter way: the write "succeeded", so the nightly
    # believed a snapshot existed when none did. Opening without
    # truncation is what keeps the reader case honest, since regularity
    # is settled before anything is cut or sent.
    tracker = tmp_path / "own"
    _plant(tracker / "issues", "a.md", "ws-clean")
    spec = _agents(tmp_path, "primary", [])
    fifo = tmp_path / "baseline.json"
    os.mkfifo(fifo)
    for as_json in (True, False):
        done = _run(tmp_path, [tracker], [spec], "--write-baseline", str(fifo),
                    as_json=as_json, timeout=60)
        assert done.returncode == 2 and "Traceback" not in done.stderr
        if as_json:
            rows = _errors(done)
            assert [(row["path"], row["field"]) for row in rows] == [
                (str(fifo), "write-baseline")]
            assert "Errno 6" in str(rows[0]["message"])  # nobody attached
        else:
            assert done.stdout == "" and "field write-baseline" in done.stderr
    # A reader standing by receives no baseline, and the pipe is still one.
    reader = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
    try:
        _not_regular(_run(tmp_path, [tracker], [spec],
                          "--write-baseline", str(fifo), timeout=60),
                     fifo, "write-baseline")
        assert os.read(reader, 4096) == b""
    finally:
        os.close(reader)
    assert stat.S_ISFIFO(fifo.stat().st_mode)
    if Path("/dev/null").exists():
        _not_regular(_run(tmp_path, [tracker], [spec],
                          "--write-baseline", "/dev/null", timeout=60),
                     Path("/dev/null"), "write-baseline")


@pytest.mark.skipif(os.name != "posix", reason="links and modes are a POSIX spelling")
def test_regular_files_behind_links_keep_working(tmp_path: Path) -> None:
    # The controls the refusal mustn't swallow. This isn't a no-follow
    # change, so a link to a regular record, capture or baseline reads as
    # before, a baseline written through a link lands in the file behind
    # it with that file's permissions kept, and a directory keeps the
    # Errno 21 an ordinary open always gave it.
    real_record = _plant(tmp_path / "real", "record.md", "ws-linked")
    tracker = tmp_path / "own"
    (tracker / "issues").mkdir(parents=True)
    os.symlink(real_record, tracker / "issues" / "a.md")
    capture = tmp_path / "agents-primary.json"
    _agents(tmp_path, "primary", [])
    capture_link = tmp_path / "capture.json"
    os.symlink(capture, capture_link)
    # The link is ancient and the capture isn't. The age comes from the
    # descriptor that's already open, so only the capture's mtime counts.
    os.utime(capture_link, (0.0, 0.0), follow_symlinks=False)
    spec = f"primary={capture_link}"
    snapshot = tmp_path / "snapshot.json"
    snapshot.write_text("x" * 10000, encoding="utf-8")
    snapshot.chmod(0o640)
    write_link = tmp_path / "baseline.json"
    os.symlink(snapshot, write_link)
    done = _run(tmp_path, [tracker], [spec],
                "--write-baseline", str(write_link), timeout=60)
    assert done.returncode == 0, done.stdout + done.stderr
    assert [row["id"] for row in _report(done)["records"]] == ["ws-linked"]
    assert _report(done)["alarms"] == []
    assert write_link.is_symlink() and snapshot.stat().st_mode & 0o777 == 0o640
    written = snapshot.read_text(encoding="utf-8")
    assert len(written) < 10000  # truncated, once it was known to be a file
    assert json.loads(written)["records"][0]["id"] == "ws-linked"
    read_link = tmp_path / "earlier.json"
    os.symlink(snapshot, read_link)
    done = _run(tmp_path, [tracker], [spec], "--baseline", str(read_link), timeout=60)
    assert done.returncode == 0, done.stdout + done.stderr
    diff = _report(done)["diff"]
    assert diff is not None
    assert diff["added"] == diff["removed"] == diff["changed"] == []
    # A dangling link still creates the file it points at, and a new
    # baseline gets the mode an ordinary create would have given it.
    dangling = tmp_path / "dangling.json"
    os.symlink(tmp_path / "created.json", dangling)
    previous = os.umask(0o022)
    try:
        done = _run(tmp_path, [tracker], [spec],
                    "--write-baseline", str(dangling), timeout=60)
    finally:
        os.umask(previous)
    assert done.returncode == 0, done.stdout + done.stderr
    assert (tmp_path / "created.json").stat().st_mode & 0o777 == 0o644
    # Text through the descriptor is still text: CRLF endings translate as
    # they did, and a genuinely empty issue file makes no claim -- which
    # is exactly what /dev/null only pretended to be.
    windows = tmp_path / "windows"
    planted = _plant(windows / "issues", "a.md", "ws-crlf")
    planted.write_bytes(planted.read_bytes().replace(b"\n", b"\r\n"))
    (windows / "issues" / "empty.md").write_bytes(b"")
    done = _run(tmp_path, [windows], [spec], timeout=60)
    assert done.returncode == 0, done.stdout + done.stderr
    assert [row["id"] for row in _report(done)["records"]] == ["ws-crlf"]
    # A directory in each position, by the error it always had.
    directory = windows / "issues" / "z.md"
    directory.mkdir()
    cases = [
        (_run(tmp_path, [windows], [spec], timeout=60), directory, "tracker"),
        (_run(tmp_path, [tracker], [f"primary={tmp_path}"], timeout=60),
         tmp_path, "agents-json"),
        (_run(tmp_path, [tracker], [spec], "--baseline", str(tmp_path), timeout=60),
         tmp_path, "baseline"),
        (_run(tmp_path, [tracker], [spec],
              "--write-baseline", str(tmp_path), timeout=60), tmp_path, "write-baseline"),
    ]
    for done, path, field in cases:
        assert done.returncode == 2 and "Traceback" not in done.stderr
        rows = _errors(done)
        assert [(row["path"], row["field"]) for row in rows] == [(str(path), field)]
        assert rows[0]["message"] == f"[Errno 21] Is a directory: '{path}'"


def _full(argv: list[str]) -> tuple[int, str]:
    """Run the script with stdout on /dev/full, where every write fails."""
    if not Path("/dev/full").exists():
        pytest.skip("this platform has no /dev/full")
    with open("/dev/full", "wb") as full:
        done = subprocess.run(argv, stdout=full, stderr=subprocess.PIPE,
                              text=True, check=False)
    return done.returncode, done.stderr


def _broken(argv: list[str]) -> tuple[int, str]:
    read_end, write_end = os.pipe()
    os.close(read_end)
    try:
        done = subprocess.run(argv, stdout=write_end, stderr=subprocess.PIPE,
                              text=True, check=False)
    finally:
        os.close(write_end)
    return done.returncode, done.stderr


def test_output_that_cannot_be_written_is_not_alarms_or_a_success(
        tmp_path: Path) -> None:
    """A report, a document or the help is the product, so a write that
    fails exits 2 with the reason where it can still be written. The
    reviewed code traced back at 1 -- the alarms exit, losing the
    refusal's ordinary stderr form with it -- while help exited 0 for
    text nobody received."""
    tracker = tmp_path / "own"
    _record(tracker, "a.md")
    spec = _agents(tmp_path, "primary", [_agent("lane-a")])
    empty_dir = tmp_path / "emptydir"
    empty_dir.mkdir()
    alarming = _agents(empty_dir, "primary", [])
    cases = (
        ("clean report", _command([tracker], [spec])),
        ("text report", _command([tracker], [spec], as_json=False)),
        ("alarming report", _command([tracker], [alarming])),
        ("alarming text", _command([tracker], [alarming], as_json=False)),
        ("error document", _command([tmp_path / "missing"], [spec])),
        ("usage document", [sys.executable, str(CHECKER), "--json", "--bogus"]),
        ("help", [sys.executable, str(CHECKER), "--help"]),
    )
    for label, argv in cases:
        for run in (_full, _broken):
            rc, err = run(argv)
            assert rc == 2, (label, err)
            assert "cannot write" in err and "Traceback" not in err, label
    # The refusal itself still reaches stderr in its ordinary form,
    # whether the document was the checker's or the parser's.
    rc, err = _full(_command([tmp_path / "missing"], [spec]))
    assert rc == 2 and "field tracker" in err
    rc, err = _full([sys.executable, str(CHECKER), "--json", "--bogus"])
    assert rc == 2 and "usage:" in err and "error: the following" in err
    # A baseline beside a full stdout still lands, but the answer didn't,
    # so the exit says so rather than claiming alarms.
    target = tmp_path / "baseline.json"
    rc, err = _full(_command([tracker], [spec], "--write-baseline", str(target)))
    assert rc == 2 and "cannot write the report" in err and target.exists()
    # Stderr failing doesn't move an exit the document already earned.
    if Path("/dev/full").exists():
        for argv in (_command([tmp_path / "missing"], [spec]),
                     [sys.executable, str(CHECKER), "--json", "--bogus"]):
            with open("/dev/full", "wb") as full:
                done = subprocess.run(argv, stdout=subprocess.PIPE, stderr=full,
                                      text=True, check=False)
            assert done.returncode == 2
            assert _errors(done)


def test_help_states_the_documents_and_the_exits(tmp_path: Path) -> None:
    done = _argv("--json", "--help")
    assert done.returncode == 0 and done.stderr == ""
    for wanted in ("workstream-check-error/v1", "schema-1 report",
                   "Exit 0 clean", "1 on any alarm", "2 on a parse or input error",
                   "must not be empty", "isn't a claim", "either kind field",
                   "lone surrogate", "shown byte-escaped",
                   "nested 128 or more levels deep", "one shown key",
                   "output that cannot be written", "nobody could list",
                   "records nobody read", "A FIFO, a device or a",
                   "hanging\nthe nightly"):
        assert wanted in done.stdout
