"""Focused, host-light tests for the shared CPU-footprint guest and analyzer."""

from __future__ import annotations

import json
import os
from pathlib import Path
import random
import signal
import subprocess
import sys
import time

import pytest

from cpu_footprint_analysis import (
    Event,
    analyze,
    check_cgroup_bandwidth,
    check_limits,
    load_events,
    main,
)
from cpu_footprint_guest import main as guest_main


MS = 1_000_000


def _event(
    kind: str,
    timestamp_ns: int,
    *,
    step: str,
    pid: int,
    worker: int | None = None,
    cpu: int = 0,
    process_cpu_ns: int = 0,
) -> Event:
    event: Event = {
        "event": kind,
        "monotonic_ns": timestamp_ns,
        "step": step,
        "pid": pid,
        "cpu": cpu,
        "process_cpu_ns": process_cpu_ns,
    }
    if worker is not None:
        event["worker"] = worker
    return event


def _worker_trace(
    *, step: str, worker: int, pid: int, cpus: tuple[int, int], start_ns: int = 0
) -> list[Event]:
    return [
        _event(
            "worker_start",
            start_ns,
            step=step,
            worker=worker,
            pid=pid,
            cpu=cpus[0],
            process_cpu_ns=0,
        ),
        _event(
            "worker_sample",
            start_ns + 25 * MS,
            step=step,
            worker=worker,
            pid=pid,
            cpu=cpus[0],
            process_cpu_ns=20 * MS,
        ),
        _event(
            "worker_sample",
            start_ns + 125 * MS,
            step=step,
            worker=worker,
            pid=pid,
            cpu=cpus[1],
            process_cpu_ns=70 * MS,
        ),
        _event(
            "worker_end",
            start_ns + 200 * MS,
            step=step,
            worker=worker,
            pid=pid,
            cpu=cpus[1],
            process_cpu_ns=100 * MS,
        ),
    ]


def test_migration_across_buckets_does_not_inflate_concurrency() -> None:
    events = [
        _event("step_start", 0, step="g.work", pid=100),
        *_worker_trace(step="g.work", worker=0, pid=101, cpus=(0, 2)),
        *_worker_trace(step="g.work", worker=1, pid=102, cpus=(1, 3)),
        _event("step_end", 200 * MS, step="g.work", pid=100),
    ]

    stats = analyze(events, bucket_ns=100 * MS)
    verdict = check_limits(stats, max_steps=1, max_workers=2)

    assert verdict.ok
    assert stats.max_live_steps == 1
    assert stats.max_live_workers == 2
    # The same two workers migrate A/B -> C/D.  Four CPUs over the whole run are provenance, not
    # evidence of four simultaneous workers.
    assert stats.sampled_cpu_union == (0, 1, 2, 3)
    assert stats.buckets[0].sampled_cpus == (0, 1)
    assert stats.buckets[1].sampled_cpus == (2, 3)


def test_excess_simultaneous_workers_fails_the_requested_limit() -> None:
    events = [
        _event("step_start", 0, step="g.work", pid=100),
        *_worker_trace(step="g.work", worker=0, pid=101, cpus=(0, 0)),
        *_worker_trace(step="g.work", worker=1, pid=102, cpus=(1, 1)),
        *_worker_trace(step="g.work", worker=2, pid=103, cpus=(2, 2)),
        _event("step_end", 200 * MS, step="g.work", pid=100),
    ]
    verdict = check_limits(analyze(events), max_steps=1, max_workers=2)
    assert not verdict.ok
    assert any("live workers peaked at 3" in violation for violation in verdict.violations)


def test_excess_simultaneous_steps_fails_the_requested_limit() -> None:
    events: list[Event] = []
    for index in range(3):
        events.extend(
            [
                _event("step_start", 0, step=f"g.s{index}", pid=100 + index),
                _event("step_end", 100 * MS, step=f"g.s{index}", pid=100 + index),
            ]
        )
    verdict = check_limits(analyze(events), max_steps=2)
    assert not verdict.ok
    assert any("live steps peaked at 3" in violation for violation in verdict.violations)


def test_half_open_intervals_do_not_overlap_at_a_handoff() -> None:
    events = [
        _event("step_start", 0, step="g.first", pid=100),
        _event("step_end", 100 * MS, step="g.first", pid=100),
        _event("step_start", 100 * MS, step="g.second", pid=101),
        _event("step_end", 200 * MS, step="g.second", pid=101),
    ]
    stats = analyze(events)
    assert stats.max_live_steps == 1
    assert check_limits(stats, max_steps=1).ok


def test_incomplete_worker_evidence_fails_closed() -> None:
    events = [
        _event("step_start", 0, step="g.work", pid=100),
        _event("worker_start", 0, step="g.work", worker=0, pid=101),
        _event("step_end", 100 * MS, step="g.work", pid=100),
    ]
    stats = analyze(events)
    verdict = check_limits(stats, max_steps=1, max_workers=1)
    assert not verdict.ok
    assert any("worker_start without worker_end" in issue for issue in stats.issues)


def _cgroup_config(*, quota: int = 200_000, period: int = 100_000) -> Event:
    return {
        "event": "cgroup_config",
        "step": "g.work",
        "pid": 100,
        "monotonic_ns": 0,
        "cgroup_path": "/sys/fs/cgroup/test.scope",
        "cpu_max": f"{quota} {period}",
        "cpu_max_burst": "0",
    }


def _cpu_stat(timestamp_ns: int, usage_usec: int) -> Event:
    return {
        "event": "cgroup_cpu_stat",
        "step": "g.work",
        "pid": 100,
        "monotonic_ns": timestamp_ns,
        "read_start_ns": timestamp_ns,
        "read_end_ns": timestamp_ns,
        "cgroup_path": "/sys/fs/cgroup/test.scope",
        "usage_usec": usage_usec,
    }


def test_long_window_two_core_bandwidth_with_boundary_slack_passes() -> None:
    # A 1-second arbitrary interval can touch eleven 100ms periods.  At Q=200ms/period, 2.1 CPU
    # seconds is legal even though it is slightly over the nominal 2.0-core average.
    result = check_cgroup_bandwidth(
        [_cgroup_config(), _cpu_stat(0, 10_000), _cpu_stat(1_000 * MS, 2_110_000)],
        min_window_periods=10,
        scheduler_slack_usec=0,
    )
    assert result.checkable and result.ok
    assert result.checked_windows == 1
    assert result.quota_cores == (2.0,)
    assert result.max_observed_cores == pytest.approx(2.1)


def test_sustained_four_core_bandwidth_fails_a_two_core_quota() -> None:
    result = check_cgroup_bandwidth(
        [_cgroup_config(), _cpu_stat(0, 0), _cpu_stat(1_000 * MS, 4_000_000)],
        min_window_periods=10,
        scheduler_slack_usec=0,
    )
    assert result.checkable and not result.ok
    assert len(result.violations) == 1
    assert result.violations[0].usage_delta_usec == 4_000_000
    assert result.violations[0].allowed_usec == 2_200_000


def test_short_cgroup_trace_is_explicitly_not_checkable() -> None:
    result = check_cgroup_bandwidth(
        [_cgroup_config(), _cpu_stat(0, 0), _cpu_stat(500 * MS, 1_000_000)],
        min_window_periods=10,
        scheduler_slack_usec=0,
    )
    assert not result.checkable
    assert not result.ok
    assert any("no cpu.stat sample pair" in reason for reason in result.reasons)


def test_unbounded_cpu_max_is_never_reported_as_a_passing_check() -> None:
    config = _cgroup_config()
    config["cpu_max"] = "max 100000"
    result = check_cgroup_bandwidth(
        [config, _cpu_stat(0, 0), _cpu_stat(1_000 * MS, 4_000_000)],
        min_window_periods=10,
        scheduler_slack_usec=0,
    )
    assert not result.checkable and not result.ok
    assert any("unbounded" in reason for reason in result.reasons)


@pytest.mark.skipif(sys.platform != "linux", reason="the guest intentionally targets Linux")
def test_guest_forks_workers_and_writes_parseable_atomic_jsonl(tmp_path: Path) -> None:
    log = tmp_path / "footprint.jsonl"
    assert (
        guest_main(
            [
                "--output",
                str(log),
                "--step",
                "guest.smoke",
                "--workers=2",
                "--duration-s",
                "0.06",
                "--sample-ms",
                "5",
                "--start-delay-ms",
                "10",
            ]
        )
        == 0
    )
    events = load_events([log])
    stats = analyze(events, bucket_ns=10 * MS)
    assert len(stats.step_intervals) == 1
    assert len(stats.worker_intervals) == 2
    assert not stats.issues
    assert all(_event_record.get("schema") == 1 for _event_record in events)
    assert all(
        isinstance(_event_record.get("cpu"), int)
        for _event_record in events
        if str(_event_record.get("event", "")).startswith("worker_")
    )


@pytest.mark.skipif(sys.platform != "linux", reason="the guest intentionally targets Linux")
def test_guest_barrier_releases_two_steps_on_one_future_epoch(tmp_path: Path) -> None:
    log = tmp_path / "barrier.jsonl"
    barrier = tmp_path / "ready"
    guest = Path(__file__).with_name("cpu_footprint_guest.py")

    def command(step: str) -> list[str]:
        return [
            sys.executable,
            str(guest),
            "--output",
            str(log),
            "--step",
            step,
            "--workers=1",
            "--duration-s",
            "0.08",
            "--sample-ms",
            "5",
            "--start-delay-ms",
            "30",
            "--barrier-file",
            str(barrier),
            "--barrier-participants",
            "2",
        ]

    processes = [subprocess.Popen(command(step)) for step in ("barrier.a", "barrier.b")]
    assert [process.wait(timeout=5) for process in processes] == [0, 0]
    stats = analyze(load_events([log]), bucket_ns=10 * MS)
    assert stats.max_live_steps == 2
    assert stats.max_live_workers == 2


def test_loader_rejects_a_torn_or_non_json_line(tmp_path: Path) -> None:
    log = tmp_path / "bad.jsonl"
    log.write_text(json.dumps(_record("step_start", 0, workers=1)) + "\n{", encoding="utf-8")
    with pytest.raises(ValueError, match="invalid JSON"):
        load_events([log])


# --- failed evidence, strict logs, and the command line -----------------
#
# Everything below is fixture JSONL or in-memory records: no real load,
# no live cgroups, and no wall-clock budget a hot machine could break.
# The signal cases wait on a marker written just before the blocked
# write, the pipe already full, so scheduling changes when a signal
# lands and not what it proves.

ANALYSIS = Path(__file__).with_name("cpu_footprint_analysis.py")


def _record(kind: str, timestamp_ns: int, *, step: str = "g.s", pid: int = 100,
            **extra: object) -> Event:
    """One record in the guest's exact spelling."""

    record: Event = {
        "schema": 1,
        "event": kind,
        "step": step,
        "monotonic_ns": timestamp_ns,
        "process_cpu_ns": 0,
        "pid": pid,
        "tid": pid,
        "cpu": 0,
    }
    record.update(extra)
    return record


def _clean_rows(workers: int = 1, end_ns: int = 200 * MS) -> list[Event]:
    rows = [_record("step_start", 0, workers=workers)]
    for worker in range(workers):
        rows.append(_record("worker_start", 0, pid=101 + worker, worker=worker))
        rows.append(_record("worker_end", end_ns, pid=101 + worker, worker=worker,
                            process_cpu_ns=100 * MS))
    rows.append(_record("step_end", end_ns, workers=workers, ok=True,
                        worker_statuses={str(101 + w): 0 for w in range(workers)}))
    return rows


def _write(tmp_path: Path, name: str, rows: list[Event] | str | bytes) -> Path:
    path = tmp_path / name
    if isinstance(rows, bytes):
        path.write_bytes(rows)
    elif isinstance(rows, str):
        path.write_text(rows, encoding="utf-8")
    else:
        path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
    return path


def test_the_barrier_failure_shape_fails_instead_of_certifying_eight_workers() -> None:
    # Exactly what the guest writes when a barrier times out: eight
    # declared, none observed.  This exited 0 with ok=true.
    events = [
        _record("step_start", 0, workers=8),
        _record("step_error", 10 * MS, error="barrier failed: timeout"),
        _record("step_end", 20 * MS, workers=8, ok=False, worker_statuses={}),
    ]
    stats = analyze(events)
    assert not check_limits(stats, max_steps=1, max_workers=8).ok
    assert any("step_error" in issue for issue in stats.issues)
    assert any("ok=false" in issue for issue in stats.issues)
    assert any("declared 8 workers, observed 0" in issue for issue in stats.issues)

    rows = _clean_rows()
    rows[-1]["ok"] = False
    rows[-1]["worker_statuses"] = {"101": 70}
    rows.insert(-1, _record("worker_error", 100 * MS, pid=101, worker=0,
                            error="OSError: short append"))
    stats = analyze(rows)
    assert not check_limits(stats).ok
    assert any("worker_error" in issue for issue in stats.issues)
    assert any("101=70" in issue for issue in stats.issues)
    # A hand-written clean-looking end doesn't hide a bad status.
    rows[-1]["ok"] = True
    assert not check_limits(analyze(rows)).ok


def test_declared_width_is_reconciled_by_lifetime_and_absent_counts_stay_loose() -> None:
    rows = _clean_rows()
    rows[0]["workers"] = 8
    rows[-1]["workers"] = 8
    assert any("declared 8 workers, observed 1" in i for i in analyze(rows).issues)

    # The count can match while the indices don't.
    rows = _clean_rows(2)
    rows[3]["worker"] = 5
    rows[4]["worker"] = 5
    assert any("worker indices [0, 5]" in i for i in analyze(rows).issues)

    # Only a step survived the copy; its workers didn't.
    rows = [_record("step_start", 0, workers=4),
            _record("step_end", 10 * MS, workers=4, ok=True, worker_statuses={})]
    assert any("declared 4 workers, observed 0" in i for i in analyze(rows).issues)

    # A step name reused later keeps its own workers, and counts that
    # disagree between the ends are named rather than averaged.
    first = _clean_rows()
    second = [
        _record("step_start", 300 * MS, pid=200, workers=1),
        _record("worker_start", 300 * MS, pid=201, worker=0),
        _record("worker_end", 400 * MS, pid=201, worker=0),
        _record("step_end", 400 * MS, pid=200, workers=1, ok=True,
                worker_statuses={"201": 0}),
    ]
    assert analyze(first + second).issues == ()
    second[0]["workers"] = 2
    assert any("declares 2 workers at its start and 1" in i
               for i in analyze(first + second).issues)


def test_a_worker_starting_at_a_half_open_handoff_belongs_to_one_step() -> None:
    # A clean same-name rerun whose second step and worker start exactly
    # where the first ended used to fail with an invented ambiguity,
    # because attribution alone treated lifetimes as closed.
    rows = [
        _record("step_start", 0, workers=1),
        _record("worker_start", 0, pid=101, worker=0),
        _record("worker_end", 100, pid=101, worker=0),
        _record("step_end", 100, workers=1, ok=True, worker_statuses={"101": 0}),
        _record("step_start", 100, pid=200, workers=1),
        _record("worker_start", 100, pid=201, worker=0),
        _record("worker_end", 200, pid=201, worker=0),
        _record("step_end", 200, pid=200, workers=1, ok=True,
                worker_statuses={"201": 0}),
    ]
    assert analyze(rows).issues == ()
    # The step pid reused at the handoff pairs and attributes the same way.
    rows[4]["pid"] = rows[4]["tid"] = 100
    rows[7]["pid"] = rows[7]["tid"] = 100
    assert analyze(rows).issues == ()

    # A zero-length step at the instant a positive one ends is the one
    # step live there, so its worker is its own.
    rows[4]["pid"] = rows[4]["tid"] = 200
    rows[7]["pid"] = rows[7]["tid"] = 200
    rows[6]["monotonic_ns"] = rows[7]["monotonic_ns"] = 100
    assert analyze(rows).issues == ()

    # A zero-length step and a positive one starting at its instant are
    # both live, so that ambiguity is real and stays named.
    rows += [
        _record("step_start", 100, pid=300, workers=1),
        _record("step_end", 200, pid=300, workers=1, ok=True, worker_statuses={}),
    ]
    assert any("falls in 2 overlapping steps" in i for i in analyze(rows).issues)

    # A worker starting where its only step ended starts after it.
    late = [
        _record("step_start", 0, workers=1),
        _record("step_end", 100, workers=1, ok=True, worker_statuses={}),
        _record("worker_start", 100, pid=101, worker=0),
        _record("worker_end", 200, pid=101, worker=0),
    ]
    assert any("declared 1 workers, observed 0" in i for i in analyze(late).issues)


@pytest.mark.parametrize("statuses", [
    {}, {"999": 0}, {"101": 0, "999": 0}, {"0101": 0}, {"1" * 5000: 0},
])
def test_present_worker_statuses_name_exactly_the_observed_workers(
        statuses: dict[str, int]) -> None:
    rows = _clean_rows()
    rows[-1]["worker_statuses"] = statuses
    # The intervals carry the measurement, so this was never a false
    # green for limits -- but present statuses are a promise about who
    # was reaped, and pids compared as spellings can't crash on a
    # five-thousand-digit key either.
    assert any("worker_statuses name pids" in i for i in analyze(rows).issues)
    assert not check_limits(analyze(rows)).ok


def test_absent_statuses_stay_loose_and_a_barrier_failure_isnt_named_twice() -> None:
    rows = _clean_rows()
    del rows[-1]["worker_statuses"]
    assert analyze(rows).issues == ()
    # Statuses reconcile even where no count was declared, because
    # writing them down is the same kind of promise.
    rows = _clean_rows()
    del rows[0]["workers"], rows[-1]["workers"]
    rows[-1]["worker_statuses"] = {}
    assert any("worker_statuses name pids" in i for i in analyze(rows).issues)
    # Nobody observed and nobody reaped agree; the barrier failure
    # already fails for its error, its flag and its declared width.
    failed = [
        _record("step_start", 0, workers=8),
        _record("step_error", 10 * MS, error="barrier failed: timeout"),
        _record("step_end", 20 * MS, workers=8, ok=False, worker_statuses={}),
    ]
    assert not any("worker_statuses name" in i for i in analyze(failed).issues)


def test_ghost_and_out_of_lifetime_samples_measure_nothing() -> None:
    rows = _clean_rows()
    rows.append(_record("worker_sample", 50 * MS, step="ghost", pid=999, worker=3,
                        cpu=77, state=1))
    rows.append(_record("worker_sample", 150 * MS, step="ghost", pid=999, worker=3,
                        cpu=77, process_cpu_ns=90 * MS, state=2))
    stats = analyze(rows)
    assert stats.sampled_cpu_union == (0,)
    assert any("never started" in issue for issue in stats.issues)

    rows = [
        _record("step_start", 1000 * MS, workers=1),
        _record("worker_sample", 0, pid=101, worker=0, cpu=99, state=1),
        _record("worker_start", 1000 * MS, pid=101, worker=0),
        _record("worker_end", 1100 * MS, pid=101, worker=0, cpu=4),
        _record("step_end", 1100 * MS, workers=1, ok=True, worker_statuses={"101": 0}),
    ]
    stats = analyze(rows)
    # The early sample isn't clamped into bucket 0, and the closing
    # sample on the final boundary still counts.
    assert stats.sampled_cpu_union == (0, 4)
    assert any("outside the lifetime" in issue for issue in stats.issues)

    rows = _clean_rows()
    rows.insert(2, {"event": "worker_sample", "monotonic_ns": 50 * MS})
    assert any("malformed worker_sample" in i for i in analyze(rows).issues)


def test_backwards_process_cpu_is_named_and_the_rebound_isnt_fresh_work() -> None:
    rows = _clean_rows()
    rows[1]["process_cpu_ns"] = 100 * MS
    rows.insert(2, _record("worker_sample", 100 * MS, pid=101, worker=0,
                           process_cpu_ns=10 * MS, state=1))
    rows[3]["process_cpu_ns"] = 100 * MS
    stats = analyze(rows)
    assert any("went backwards" in issue for issue in stats.issues)
    assert sum(bucket.process_cpu_ns for bucket in stats.buckets) == 0
    assert not check_limits(stats).ok


def test_zero_length_lifetimes_are_live_at_their_instant_everywhere() -> None:
    rows = [
        _record("step_start", 5, workers=1),
        _record("worker_start", 5, pid=101, worker=0),
        _record("worker_end", 5, pid=101, worker=0),
        _record("step_end", 5, workers=1, ok=True, worker_statuses={"101": 0}),
    ]
    stats = analyze(rows)
    assert stats.max_live_steps == 1 and stats.max_live_workers == 1
    assert stats.buckets[0].live_steps and stats.buckets[0].live_workers
    assert not check_limits(stats, max_steps=0).ok
    # File order at one instant doesn't invent issues, in either order.
    assert analyze(list(reversed(rows))).issues == ()

    # An instant at a handoff is live beside the lifetime starting
    # there and not beside the one ending there.
    events = [
        _event("step_start", 0, step="g.a", pid=100),
        _event("step_end", 100 * MS, step="g.a", pid=100),
        _event("step_start", 100 * MS, step="g.b", pid=101),
        _event("step_end", 100 * MS, step="g.b", pid=101),
        _event("step_start", 100 * MS, step="g.c", pid=102),
        _event("step_end", 200 * MS, step="g.c", pid=102),
    ]
    assert analyze(events).max_live_steps == 2
    # A pid reused at the instant its predecessor ended pairs cleanly,
    # even with the starts listed first.
    reused = [
        _event("step_start", 100 * MS, step="g.a", pid=100),
        _event("step_start", 0, step="g.a", pid=100),
        _event("step_end", 200 * MS, step="g.a", pid=100),
        _event("step_end", 100 * MS, step="g.a", pid=100),
    ]
    stats = analyze(reused)
    assert len(stats.step_intervals) == 2 and stats.issues == ()


def test_no_step_unknown_events_and_lost_workers_dont_pass() -> None:
    assert analyze([]).issues
    assert analyze([{"event": "mystery", "monotonic_ns": 0}]).issues
    sample_only = [_record("worker_sample", 0, pid=101, worker=0, cpu=7, state=1)]
    assert not check_limits(analyze(sample_only)).ok
    workers_only = _clean_rows()[1:-1]
    assert any("no completed step" in i for i in analyze(workers_only).issues)
    # In-memory records a file would refuse are still named here.
    bad = [_event("step_start", 0, step="", pid=-1), _event("step_end", 10, step="", pid=-1)]
    assert analyze(bad).issues


def _config(*, path: str = "/cg/a", pid: int = 100, cpu_max: object = "200000 100000",
            burst: object = "0", timestamp_ns: int = 0) -> Event:
    return {"event": "cgroup_config", "step": "g.s", "pid": pid,
            "monotonic_ns": timestamp_ns, "cgroup_path": path,
            "cpu_max": cpu_max, "cpu_max_burst": burst}


def _stat(timestamp_ns: int, usage: int, *, path: str = "/cg/a", pid: int = 100,
          read_start: int | None = None, read_end: int | None = None) -> Event:
    end = timestamp_ns if read_end is None else read_end
    return {"event": "cgroup_cpu_stat", "step": "g.s", "pid": pid, "monotonic_ns": end,
            "read_start_ns": end if read_start is None else read_start,
            "read_end_ns": end, "cgroup_path": path, "usage_usec": usage}


def test_any_bandwidth_reason_means_not_ok() -> None:
    passing = [_config(), _stat(0, 0), _stat(1000 * MS, 2_000_000)]
    clean = check_cgroup_bandwidth(passing, scheduler_slack_usec=0)
    assert clean.ok and clean.checkable and clean.reasons == ()
    # Each of these sat beside a passing series and still read ok,
    # which is the only field the differential judges.
    beside: list[tuple[str, list[Event]]] = [
        ("could not be resolved",
         [{"event": "cgroup_unavailable", "step": "g.t", "pid": 200,
           "monotonic_ns": 0, "reason": "cgroup-v2 path could not be resolved"}]),
        ("unbounded",
         [_config(path="/cg/b", pid=200, cpu_max="max 100000"),
          _stat(0, 0, path="/cg/b", pid=200),
          _stat(1000 * MS, 99_000_000, path="/cg/b", pid=200)]),
        ("no bounded cpu.max",
         [_stat(0, 0, path="/cg/b", pid=200),
          _stat(1000 * MS, 99_000_000, path="/cg/b", pid=200)]),
        ("malformed cgroup_cpu_stat",
         [{"event": "cgroup_cpu_stat", "monotonic_ns": 500 * MS, "cgroup_path": "/cg/a"}]),
        ("malformed cgroup_config", [{"event": "cgroup_config", "monotonic_ns": 0}]),
    ]
    for words, extra in beside:
        result = check_cgroup_bandwidth(passing + extra, scheduler_slack_usec=0)
        assert not result.ok, words
        assert any(words in reason for reason in result.reasons), (words, result)


@pytest.mark.parametrize("extra,words", [
    # A distinct bounded cgroup too short to judge, however hot it was.
    ([_config(path="/cg/b", pid=200), _stat(0, 0, path="/cg/b", pid=200),
      _stat(500 * MS, 99_000_000, path="/cg/b", pid=200)],
     "/cg/b/pid 200: no cpu.stat sample pair spans 10"),
    ([_config(path="/cg/b", pid=200), _stat(0, 0, path="/cg/b", pid=200)],
     "/cg/b/pid 200: no cpu.stat sample pair spans 10"),
    ([_config(path="/cg/b", pid=200)],
     "/cg/b: bounded cpu.max config has no usable cpu.stat samples"),
    # A second sampler on the shared path doesn't borrow the first
    # sampler's windows.
    ([_stat(0, 0, pid=200)], "/cg/a/pid 200: no cpu.stat sample pair spans 10"),
    ([_stat(0, 0, pid=200), _stat(500 * MS, 99_000_000, pid=200)],
     "/cg/a/pid 200: no cpu.stat sample pair spans 10"),
    # A malformed sample is no usable sample for its bounded path.
    ([_config(path="/cg/b", pid=200),
      {"event": "cgroup_cpu_stat", "monotonic_ns": 0, "cgroup_path": "/cg/b"}],
     "/cg/b: bounded cpu.max config has no usable cpu.stat samples"),
])
def test_an_uncheckable_series_cant_pass_beside_a_passing_one(
        extra: list[Event], words: str) -> None:
    passing = [_config(), _stat(0, 0), _stat(1000 * MS, 2_000_000)]
    result = check_cgroup_bandwidth(passing + extra, scheduler_slack_usec=0)
    # The passing series still shows its window, but the whole check
    # wasn't checkable and isn't ok -- ok is what the differential judges.
    assert result.checked_windows == 1
    assert not result.checkable and not result.ok
    assert any(words in reason for reason in result.reasons), result


def test_every_uncheckable_series_is_named_and_a_violation_stays_checkable() -> None:
    events = [
        _config(path="/cg/b", pid=200), _stat(0, 0, path="/cg/b", pid=200),
        _config(path="/cg/c", pid=300), _stat(0, 0, path="/cg/c", pid=300),
        _stat(0, 0, path="/cg/c", pid=301),
        _config(path="/cg/d", pid=400),
    ]
    result = check_cgroup_bandwidth(events, scheduler_slack_usec=0)
    assert not result.checkable and not result.ok and result.checked_windows == 0
    for words in ("/cg/b/pid 200:", "/cg/c/pid 300:", "/cg/c/pid 301:",
                  "/cg/d: bounded cpu.max config"):
        assert any(words in reason for reason in result.reasons), (words, result)
    # A config alone is named without a redundant global reason, and
    # its quota is still the quota that was presented.
    alone = check_cgroup_bandwidth([_config()], scheduler_slack_usec=0)
    assert alone.reasons == (
        "/cg/a: bounded cpu.max config has no usable cpu.stat samples",)
    assert alone.quota_cores == (2.0,) and not alone.checkable
    # Nothing presented keeps the global name.
    assert check_cgroup_bandwidth([], scheduler_slack_usec=0).reasons == (
        "no cgroup_cpu_stat samples",)
    # A measured violation was checkable; a reason beside a passing
    # series means the evidence as a whole wasn't.
    hot = [_config(), _stat(0, 0), _stat(1000 * MS, 4_000_000)]
    assert check_cgroup_bandwidth(hot, scheduler_slack_usec=0).checkable
    passing = [_config(), _stat(0, 0), _stat(1000 * MS, 2_000_000)]
    unavailable = {"event": "cgroup_unavailable", "step": "g.t", "pid": 200,
                   "monotonic_ns": 0, "reason": "cgroup could not be resolved"}
    assert not check_cgroup_bandwidth(
        passing + [unavailable], scheduler_slack_usec=0).checkable
    overlapping = passing + [
        _config(path="/cg/b", pid=200),
        _stat(100 * MS, 0, path="/cg/b", pid=200, read_start=0),
        _stat(1000 * MS, 0, path="/cg/b", pid=200, read_start=50 * MS),
    ]
    result = check_cgroup_bandwidth(overlapping, scheduler_slack_usec=0)
    assert not result.checkable and any("overlap" in r for r in result.reasons)


def test_a_second_quota_cant_turn_a_violation_green() -> None:
    hot = [_config(), _stat(0, 0), _stat(1000 * MS, 4_000_000)]
    assert not check_cgroup_bandwidth(hot, scheduler_slack_usec=0).ok
    appended = hot + [_config(cpu_max="800000 100000", timestamp_ns=1000 * MS)]
    result = check_cgroup_bandwidth(appended, scheduler_slack_usec=0)
    assert not result.ok and any("conflicting cpu.max" in r for r in result.reasons)
    # The live shape stays clean: two steps sample one shared cgroup
    # and record the same quota for it, and a series may use the
    # config another sampler read for that path.
    shared = [
        _config(pid=100), _config(pid=200),
        _stat(0, 0, pid=100), _stat(1000 * MS, 2_000_000, pid=100),
        _stat(0, 0, pid=200), _stat(1000 * MS, 2_000_000, pid=200),
    ]
    assert check_cgroup_bandwidth(shared, scheduler_slack_usec=0).ok
    borrowed = [_config(pid=111), _stat(0, 0, pid=222), _stat(1000 * MS, 2_000_000, pid=222)]
    assert check_cgroup_bandwidth(borrowed, scheduler_slack_usec=0).ok


@pytest.mark.parametrize("cpu_max,burst", [
    ("+200_000 100000", "0"), ("200000  100000", "0"), ("0200000 100000", "0"),
    ("200000 100000 ", "0"), ("200000", "0"), ("0 100000", "0"),
    ("200000 100000", "garbage"), ("200000 100000", "-1"), ("200000 100000", 0),
    (None, "0"), ("max 100000", "0"),
])
def test_cpu_max_is_judged_in_the_kernels_spelling(cpu_max: object, burst: object) -> None:
    events = [_config(cpu_max=cpu_max, burst=burst), _stat(0, 0),
              _stat(1000 * MS, 2_000_000)]
    result = check_cgroup_bandwidth(events, scheduler_slack_usec=0)
    assert not result.ok and result.reasons


def test_absent_burst_is_zero_and_bad_reads_are_named() -> None:
    events = [_config(burst=None), _stat(0, 0), _stat(1000 * MS, 2_000_000)]
    assert check_cgroup_bandwidth(events, scheduler_slack_usec=0).ok
    # A first read claiming to have started ten seconds earlier used
    # to inflate the allowance until four cores passed two.
    for stat in (
        _stat(0, 0, read_start=-10_000 * MS, read_end=0),
        _stat(0, 0, read_start=10 * MS, read_end=0),
        _stat(0, -1),
    ):
        result = check_cgroup_bandwidth(
            [_config(), stat, _stat(1000 * MS, 4_000_000)], scheduler_slack_usec=0)
        assert not result.ok and any("malformed" in r for r in result.reasons)
    mismatched = _stat(0, 0)
    mismatched["monotonic_ns"] = 5
    result = check_cgroup_bandwidth(
        [_config(), mismatched, _stat(1000 * MS, 2_000_000)], scheduler_slack_usec=0)
    assert not result.ok
    overlapping = [_config(), _stat(100 * MS, 0, read_start=0),
                   _stat(1000 * MS, 2_000_000, read_start=50 * MS)]
    result = check_cgroup_bandwidth(overlapping, scheduler_slack_usec=0)
    assert not result.ok and any("overlap" in r for r in result.reasons)
    backwards = check_cgroup_bandwidth(
        [_config(), _stat(0, 5_000_000), _stat(1000 * MS, 0)], scheduler_slack_usec=0)
    assert backwards.checkable and not backwards.ok
    assert backwards.violations[0].usage_delta_usec == -5_000_000
    assert backwards.violating_windows == 1


def _pair_scan(samples: list[tuple[int, int, int]], quota: int, period: int, burst: int,
               min_periods: int, slack: int) -> tuple[int, list[tuple[int, int, int, int]],
                                                      float | None]:
    """The quadratic scan this checker used to run, kept as the reference."""

    period_ns = period * 1000
    checked = 0
    violations: list[tuple[int, int, int, int]] = []
    observed: float | None = None
    ordered = sorted(samples)
    for index, (first_start, first_end, first_usage) in enumerate(ordered):
        for last_start, last_end, last_usage in ordered[index + 1:]:
            if last_start - first_end < min_periods * period_ns:
                continue
            checked += 1
            if last_usage < first_usage:
                violations.append((first_start, last_end, last_usage - first_usage, 0))
                continue
            elapsed = max(1, last_end - first_start)
            allowed = quota * (-(-elapsed // period_ns) + 1) + burst + slack
            used = last_usage - first_usage
            rate = used * 1000.0 / elapsed
            observed = rate if observed is None else max(observed, rate)
            if used > allowed:
                violations.append((first_start, last_end, used, allowed))
    return checked, violations, observed


def test_the_fast_scan_agrees_with_the_pair_scan_on_every_series() -> None:
    """Counts, worst windows and peak rate, against the old algorithm.

    The series are seeded and awkward on purpose: reads that take
    time, idle stretches, bursts, usage that runs backwards, quota
    periods of three widths, burst and slack allowances, and starts
    landing on either side of a period remainder.  A scan that only
    checked the longest or the shortest window would part company
    with the reference somewhere in here.
    """

    source = random.Random(42)
    for trial in range(300):
        quota = source.choice([50_000, 100_000, 200_000, 333_333])
        period = source.choice([50_000, 100_000, 1000])
        burst = source.choice([0, 0, 25_000, 200_000])
        min_periods = source.choice([1, 3, 10])
        slack = source.choice([0, 50_000])
        samples: list[tuple[int, int, int]] = []
        at = source.randrange(0, 200 * MS)
        usage = source.randrange(0, 100_000)
        for _ in range(source.randrange(0, 45)):
            duration = source.choice([0, 0, source.randrange(0, 5 * MS)])
            samples.append((at, at + duration, usage))
            at += duration + source.choice(
                [0, 10 * MS, 25 * MS, 100 * MS, source.randrange(0, 300 * MS)])
            usage = max(0, usage + source.choice(
                [0, source.randrange(0, 400_000), source.randrange(0, 80_000),
                 -source.randrange(0, 200_000)]))
        events = [_config(cpu_max=f"{quota} {period}", burst=str(burst))]
        events += [_stat(end, used, read_start=start, read_end=end)
                   for start, end, used in samples]
        source.shuffle(events)
        result = check_cgroup_bandwidth(
            events, min_window_periods=min_periods, scheduler_slack_usec=slack)
        checked, violations, observed = _pair_scan(
            samples, quota, period, burst, min_periods, slack)
        assert result.checked_windows == checked, trial
        assert result.violating_windows == len(violations), trial
        assert result.checkable == (checked > 0), trial
        assert result.ok == (checked > 0 and not violations), trial
        assert (result.max_observed_cores is None) == (observed is None), trial
        if observed is not None and result.max_observed_cores is not None:
            assert result.max_observed_cores == pytest.approx(observed), trial
        found = [(v.start_ns, v.end_ns, v.usage_delta_usec, v.allowed_usec)
                 for v in result.violations]
        hot = [v for v in violations if v[3] > 0]
        backwards = [v for v in violations if v[3] == 0]
        assert len(found) == bool(hot) + bool(backwards), trial
        if hot:
            assert any(v in violations and v[2] - v[3] == max(h[2] - h[3] for h in hot)
                       for v in found if v[3] > 0), trial
        if backwards:
            assert any(v in violations and v[2] == min(b[2] for b in backwards)
                       for v in found if v[3] == 0), trial


def test_long_series_keep_exact_counts_and_one_worst_window() -> None:
    # The probe's quadratic cases: 2,400 samples judged 2,646,150
    # windows in a second, and sixty hot samples printed 1,275
    # violations.  The counts are the same; the output isn't.
    samples = [_stat(i * 10 * MS, i * 20_000) for i in range(2400)]
    result = check_cgroup_bandwidth([_config(), *samples], scheduler_slack_usec=0)
    assert result.ok and result.checked_windows == 2_646_150
    hot = [_stat(i * 100 * MS, i * 400_000) for i in range(60)]
    result = check_cgroup_bandwidth([_config(), *hot], scheduler_slack_usec=0)
    assert result.checked_windows == 1275 and result.violating_windows == 1275
    assert len(result.violations) == 1
    # A window spanning exactly the minimum counts; one nanosecond
    # short of it doesn't, whatever the usage did.
    exact = [_config(), _stat(0, 0), _stat(1000 * MS, 2_000_000)]
    assert check_cgroup_bandwidth(exact, scheduler_slack_usec=0).checked_windows == 1
    short = [_config(), _stat(0, 0), _stat(1000 * MS - 1, 99_000_000)]
    result = check_cgroup_bandwidth(short, scheduler_slack_usec=0)
    assert not result.checkable and not result.ok


def test_a_live_logs_spellings_still_load_as_the_original_records(tmp_path: Path) -> None:
    # Every kind the guest writes, including the awkward ones: barrier
    # records, cpu -1 where neither probe worked, and nulls where a
    # kernel file wasn't there.  Strictness that refused any of these
    # would break the differential rather than protect it.
    rows = [
        _record("step_start", 0, workers=1, cpu=-1),
        _record("cgroup_config", 0, cgroup_path="/sys/fs/cgroup/run.scope",
                cpu_max="800000 100000", cpu_max_burst=None, cpuset_cpus_effective=None),
        _record("cgroup_cpu_stat", 5 * MS, cgroup_path="/sys/fs/cgroup/run.scope",
                read_start_ns=4 * MS, read_end_ns=5 * MS, usage_usec=123,
                nr_periods=None, nr_throttled=None, throttled_usec=None),
        _record("barrier_ready", 6 * MS, barrier="/scratch/ready", participants=2),
        _record("barrier_release", 7 * MS, barrier="/scratch/ready", release_ns=500 * MS),
        _record("worker_start", 500 * MS, pid=101, worker=0, cpu=-1),
        _record("worker_sample", 510 * MS, pid=101, worker=0, state=2**32 - 1),
        _record("worker_end", 600 * MS, pid=101, worker=0),
        _record("step_end", 600 * MS, workers=1, ok=True, worker_statuses={"101": 0}),
        _record("cgroup_unavailable", 0, step="g.t", pid=200,
                requested_parent_levels=2, reason="cgroup-v2 path could not be resolved"),
    ]
    log = _write(tmp_path, "live.jsonl", rows)
    assert load_events([log]) == rows
    # CRLF and a missing final newline are still the same records.
    crlf = _write(tmp_path, "crlf.jsonl",
                  "\r\n".join(json.dumps(row) for row in _clean_rows()))
    assert load_events([crlf]) == _clean_rows()
    second = _write(tmp_path, "second.jsonl", _clean_rows())
    assert len(load_events([log, second])) == len(rows) + len(_clean_rows())


def _mutated(change: str) -> str:
    rows = _clean_rows()
    if change == "empty":
        return ""
    if change == "blank":
        return "\n  \n"
    if change == "unknown":
        return json.dumps(_record("mystery", 0)) + "\n"
    if change == "duplicate-key":
        return ('{"event":"step_start","event":"step_end","monotonic_ns":0}\n')
    if change == "nan":
        return json.dumps(rows[0])[:-1] + ',"v":NaN}\n'
    if change == "float":
        return json.dumps(rows[0]).replace('"monotonic_ns": 0', '"monotonic_ns": 0.0') + "\n"
    if change == "deep":
        return '{"event":"step_start","a":' + "[" * 200 + "]" * 200 + "}\n"
    if change == "big-int":
        return json.dumps(rows[0]).replace('"monotonic_ns": 0',
                                           '"monotonic_ns": ' + "1" * 400) + "\n"
    if change == "surrogate":
        return json.dumps(rows[0]).replace('"g.s"', '"\\ud800"') + "\n"
    if change == "non-object":
        return "[1,2]\n"
    if change == "torn":
        return json.dumps(rows[0]) + '\n{"event":'
    row = dict(rows[0])
    if change == "schema-999":
        row["schema"] = 999
    elif change == "schema-absent":
        del row["schema"]
    elif change == "extra":
        row["surprise"] = 1
    elif change == "negative-pid":
        row["pid"] = -1
    elif change == "empty-step":
        row["step"] = ""
    elif change == "bool-time":
        row["monotonic_ns"] = True
    elif change == "negative-time":
        row["monotonic_ns"] = -5
    elif change == "cpu-floor":
        row["cpu"] = -2
    elif change == "workers-zero":
        row["workers"] = 0
    elif change == "bad-status":
        row = dict(rows[-1])
        row["worker_statuses"] = {"101": 999}
    elif change == "big-status-pid":
        row = dict(rows[-1])
        row["worker_statuses"] = {"1" * 5000: 0}
    elif change == "status-pid-past-the-maximum":
        row = dict(rows[-1])
        row["worker_statuses"] = {"2147483648": 0}
    elif change == "ok-not-bool":
        row = dict(rows[-1])
        row["ok"] = "yes"
    elif change == "read-inverted":
        row = _record("cgroup_cpu_stat", 0, cgroup_path="/cg/a", read_start_ns=10,
                      read_end_ns=0, usage_usec=0, nr_periods=None, nr_throttled=None,
                      throttled_usec=None)
    return json.dumps(row) + "\n"


@pytest.mark.parametrize("change", [
    "empty", "blank", "unknown", "duplicate-key", "nan", "float", "deep", "big-int",
    "surrogate", "non-object", "torn", "schema-999", "schema-absent", "extra",
    "negative-pid", "empty-step", "bool-time", "negative-time", "cpu-floor",
    "workers-zero", "bad-status", "big-status-pid",
    "status-pid-past-the-maximum", "ok-not-bool", "read-inverted",
])
def test_a_log_no_writer_produced_refuses(tmp_path: Path, change: str) -> None:
    log = _write(tmp_path, "bad.jsonl", _mutated(change))
    with pytest.raises(ValueError, match="bad.jsonl"):
        load_events([log])


@pytest.mark.skipif(sys.platform != "linux", reason="FIFOs and /dev/null are Linux-shaped here")
def test_logs_are_distinct_regular_files_with_bounded_lines(tmp_path: Path) -> None:
    log = _write(tmp_path, "good.jsonl", _clean_rows())
    link = tmp_path / "link.jsonl"
    link.symlink_to(log)
    for paths, words in (
        ([log, log], "given twice"),
        ([log, link], "given twice"),
        ([tmp_path], "regular file"),
        ([Path("/dev/null")], "regular file"),
        ([], "no log files"),
    ):
        with pytest.raises(ValueError, match=words):
            load_events(paths)
    fifo = tmp_path / "fifo.jsonl"
    os.mkfifo(fifo)
    with pytest.raises(ValueError, match="regular file"):
        load_events([fifo])
    with pytest.raises(OSError):
        load_events([tmp_path / "missing.jsonl"])
    huge = _write(tmp_path, "huge.jsonl", _clean_rows())
    with huge.open("ab") as handle:
        handle.write(b" " * (17 * 1024) + b"\n")
    with pytest.raises(ValueError, match="record bound"):
        load_events([huge])
    broken = _write(tmp_path, "broken.jsonl",
                    json.dumps(_clean_rows()[0]).encode() + b"\n\xff\xfe\n")
    with pytest.raises(ValueError, match="broken.jsonl:2: not valid UTF-8"):
        load_events([broken])
    bom = _write(tmp_path, "bom.jsonl",
                 b"\xef\xbb\xbf" + json.dumps(_clean_rows()[0]).encode() + b"\n")
    with pytest.raises(ValueError, match="bom.jsonl"):
        load_events([bom])


@pytest.mark.parametrize("argv", [
    [],
    ["--help", "--bogus"],
    ["--bogus", "--help"],
    ["--help", "--bucket-ms", "nope"],
    ["x.jsonl", "--buck", "10"],
    ["x.jsonl", "--c"],
    ["x.jsonl", "--max-steps", "0", "--max-steps", "9"],
    ["x.jsonl", "--bucket-ms", "1", "--bucket-ms=1000"],
    ["x.jsonl", "--check-bandwidth", "--check-bandwidth"],
    ["x.jsonl", "--json", "--json"],
    ["-h", "--help"],
    ["x.jsonl", "--check-bandwidth=true"],
    ["x.jsonl", "--json=1"],
    ["x.jsonl", "--bogus"],
    ["x.jsonl", "-j2"],
    ["x.jsonl", "--max-steps"],
    ["x.jsonl", "--max-steps", "--json"],
    ["x.jsonl", "--max-steps", "-1"],
    ["x.jsonl", "--max-workers", "-1"],
    ["x.jsonl", "--max-steps", "+1"],
    ["x.jsonl", "--max-steps", "1_0"],
    ["x.jsonl", "--max-steps", "٥"],
    ["x.jsonl", "--max-steps", "1" + "0" * 60],
    # Leading zeros count toward the bound: Python's integer-string
    # limit used to turn each of these into a traceback at exit 1.
    ["x.jsonl", "--max-steps", "0" * 5000],
    ["x.jsonl", "--max-steps", "0" * 5000 + "1"],
    ["x.jsonl", "--max-steps", "0" * 18 + "1"],
    ["x.jsonl", "--max-workers", "0" * 5000],
    ["x.jsonl", "--min-window-periods", "0" * 5000 + "1"],
    ["x.jsonl", "--scheduler-slack-usec", "0" * 5000],
    ["x.jsonl", "--bucket-ms", "0" * 5000],
    ["x.jsonl", "--bucket-ms", "0" * 5000 + ".5"],
    ["x.jsonl", "--bucket-ms", "1." + "0" * 5000],
    ["x.jsonl", "--bucket-ms", "0" * 18 + "1"],
    ["x.jsonl", "--max-steps", "1000001"],
    ["x.jsonl", "--max-steps", "1.0"],
    ["x.jsonl", "--bucket-ms", "0"],
    ["x.jsonl", "--bucket-ms", "-5"],
    ["x.jsonl", "--bucket-ms", "nan"],
    ["x.jsonl", "--bucket-ms", "inf"],
    ["x.jsonl", "--bucket-ms", "1e308"],
    ["x.jsonl", "--bucket-ms", "5e1"],
    ["x.jsonl", "--bucket-ms", "0.0000001"],
    ["x.jsonl", "--bucket-ms", "+5_0"],
    ["x.jsonl", "--bucket-ms", "٥٠"],
    ["x.jsonl", "--bucket-ms", "86400001"],
    ["x.jsonl", "--bucket-ms", ".5"],
    # Judged whether or not the check runs, and before the log opens:
    # x.jsonl doesn't exist, and none of these may say so first.
    ["x.jsonl", "--min-window-periods", "0"],
    ["x.jsonl", "--scheduler-slack-usec", "-1"],
    ["x.jsonl", "--scheduler-slack-usec", "999999999999999"],
    ["x.jsonl", "--min-window-periods", "10001"],
    [""],
])
def test_a_bad_line_is_one_error_document_before_any_file(
        argv: list[str], capfd: pytest.CaptureFixture[str]) -> None:
    assert main(argv) == 2, argv
    captured = capfd.readouterr()
    document = json.loads(captured.out)
    assert document["schema"] == "cpu-footprint-error/v1"
    assert document["exit_code"] == 2
    assert document["errors"] and document["errors"][0] in captured.err
    assert "No such file" not in captured.err


def test_help_json_and_the_ordinary_document(
        tmp_path: Path, capfd: pytest.CaptureFixture[str],
        monkeypatch: pytest.MonkeyPatch) -> None:
    assert main(["--help"]) == 0
    help_text = capfd.readouterr().out
    for words in ("LOG [LOG ...]", "default 50", "0.000001 to\n      86400000",
                  "default 10", "default 50000", "exit codes:", "130", "143",
                  "deliberately one code", "examples:", "16 KiB", "migration",
                  "at most 18 digits", "every series", "no usable samples"):
        assert words in help_text, words

    log = _write(tmp_path, "good.jsonl", _clean_rows())
    assert main([str(log), "--max-steps", "1", "--max-workers=1"]) == 0
    first = capfd.readouterr()
    assert not first.err
    document = json.loads(first.out)
    assert document["limits"] == {"ok": True, "violations": []}
    assert "bandwidth" not in document
    assert main(["--json", str(log), "--max-steps", "1", "--max-workers=1"]) == 0
    assert capfd.readouterr().out == first.out
    assert main(["--", str(log)]) == 0
    capfd.readouterr()
    # A log whose name starts with a dash, and exact bucket widths.
    _write(tmp_path, "-odd.jsonl", _clean_rows())
    monkeypatch.chdir(tmp_path)
    assert main(["--bucket-ms", "12.5", "--", "-odd.jsonl"]) == 0
    buckets = json.loads(capfd.readouterr().out)["footprint"]["buckets"]
    assert buckets[0]["end_ns"] - buckets[0]["start_ns"] == 12_500_000
    assert main(["--bucket-ms", "1.0000000", str(log)]) == 0
    capfd.readouterr()
    # Eighteen digits is the bound, not one past it: leading zeros
    # inside it keep the spellings that already worked.
    assert main([str(log), "--max-steps", "0" * 17 + "1"]) == 0
    capfd.readouterr()
    assert main(["--bucket-ms", "0" * 17 + "1", str(log)]) == 0
    capfd.readouterr()
    assert main(["--bucket-ms", "1." + "0" * 17, str(log)]) == 0
    capfd.readouterr()


def test_violations_uncheckable_and_unreadable_keep_their_codes(
        tmp_path: Path, capfd: pytest.CaptureFixture[str]) -> None:
    failed = _write(tmp_path, "failed.jsonl", [
        _record("step_start", 0, workers=8),
        _record("step_error", 10 * MS, error="barrier failed: timeout"),
        _record("step_end", 20 * MS, workers=8, ok=False, worker_statuses={}),
    ])
    assert main([str(failed), "--max-steps", "1", "--max-workers", "8"]) == 1
    assert not json.loads(capfd.readouterr().out)["limits"]["ok"]

    good = _write(tmp_path, "good.jsonl", _clean_rows(3))
    assert main([str(good), "--max-workers", "2"]) == 1
    capfd.readouterr()
    # Uncheckable bandwidth is a measured answer rather than a refusal.
    assert main([str(good), "--check-bandwidth"]) == 1
    bandwidth = json.loads(capfd.readouterr().out)["bandwidth"]
    assert bandwidth["checkable"] is False and bandwidth["ok"] is False
    assert bandwidth["violating_windows"] == 0

    empty = _write(tmp_path, "empty.jsonl", "")
    assert main([str(empty), "--max-steps", "1"]) == 2
    assert "no records" in json.loads(capfd.readouterr().out)["errors"][0]
    assert main([str(tmp_path / "missing.jsonl")]) == 2
    captured = capfd.readouterr()
    assert json.loads(captured.out)["errors"][0] in captured.err
    assert main([str(good), str(good)]) == 2
    assert "given twice" in capfd.readouterr().err
    # Bucket counts stay bounded by refusal, not by memory.
    assert main([str(good), "--bucket-ms", "0.000001"]) == 2
    capfd.readouterr()


@pytest.mark.skipif(sys.platform != "linux", reason="pipes and /dev/full are Linux-shaped here")
def test_an_unwritable_answer_is_exit_one_without_a_traceback(tmp_path: Path) -> None:
    log = _write(tmp_path, "good.jsonl", _clean_rows())
    for argv in ([str(log)], ["--bogus"], ["--help"]):
        with open("/dev/full", "wb") as full:
            run = subprocess.run([sys.executable, str(ANALYSIS), *argv], stdout=full,
                                 stderr=subprocess.PIPE, text=True, timeout=60)
        assert run.returncode == 1, argv
        assert "Traceback" not in run.stderr
    # The reader is gone before the process starts, so the write meets
    # a broken pipe however the machine schedules it.
    read_end, write_end = os.pipe()
    os.close(read_end)
    process = subprocess.Popen([sys.executable, str(ANALYSIS), str(log)],
                               stdout=write_end, stderr=subprocess.PIPE, text=True)
    os.close(write_end)
    _out, errors = process.communicate(timeout=60)
    assert process.returncode == 1 and "Traceback" not in errors


_WRAPPER = """
import importlib.util, pathlib, sys
spec = importlib.util.spec_from_file_location("c", sys.argv[1])
check = importlib.util.module_from_spec(spec); sys.modules["c"] = check
spec.loader.exec_module(check)
marker = pathlib.Path(sys.argv[2])
real_emit = check._emit
def emit(text, what):
    marker.write_text(what)
    return real_emit(text, what)
check._emit = emit
raise SystemExit(check.main(sys.argv[3:]))
"""


@pytest.mark.skipif(sys.platform != "linux", reason="blocked pipes are Linux-shaped here")
@pytest.mark.parametrize("signum,expected", [(signal.SIGINT, 130), (signal.SIGTERM, 143)])
@pytest.mark.parametrize("kind", ["report", "refusal", "help"])
def test_a_signal_blocked_on_a_final_document_keeps_its_exit(
        tmp_path: Path, signum: int, expected: int, kind: str) -> None:
    """The pipe starts exactly full and nobody drains it.

    The marker is written from inside main just before the write, so
    the signal can't land during imports however hot the machine is.
    A refusal earns the same ending as a report, because its document
    sits inside the same protected region.
    """

    log = _write(tmp_path, "good.jsonl", _clean_rows())
    argv = {"report": [str(log)], "refusal": ["--bogus"], "help": ["--help"]}[kind]
    wrapper = tmp_path / "wrapper.py"
    wrapper.write_text(_WRAPPER, encoding="utf-8")
    marker = tmp_path / "emitting"
    read_end, write_end = os.pipe()
    os.set_blocking(write_end, False)
    try:
        while True:
            os.write(write_end, b"x" * 4096)
    except BlockingIOError:
        pass
    os.set_blocking(write_end, True)
    errors = (tmp_path / "stderr.txt").open("wb")
    process = subprocess.Popen(
        [sys.executable, str(wrapper), str(ANALYSIS), str(marker), *argv],
        stdout=write_end, stderr=errors)
    os.close(write_end)
    try:
        deadline = time.monotonic() + 60
        while not marker.exists():
            assert time.monotonic() < deadline, "the checker never reached its document"
            assert process.poll() is None
            time.sleep(0.01)
        process.send_signal(signum)
        assert process.wait(timeout=60) == expected
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        errors.close()
        os.close(read_end)
    assert "Traceback" not in (tmp_path / "stderr.txt").read_text(encoding="utf-8")


def test_bandwidth_through_a_file_and_a_fifo_behind_a_bad_line(
        tmp_path: Path, capfd: pytest.CaptureFixture[str]) -> None:
    def stat(timestamp_ns: int, usage: int) -> Event:
        return _record("cgroup_cpu_stat", timestamp_ns, cgroup_path="/cg/a",
                       read_start_ns=timestamp_ns, read_end_ns=timestamp_ns,
                       usage_usec=usage, nr_periods=None, nr_throttled=None,
                       throttled_usec=None)

    config = _record("cgroup_config", 0, cgroup_path="/cg/a", cpu_max="200000 100000",
                     cpu_max_burst="0", cpuset_cpus_effective="0-3")
    clean = _write(tmp_path, "boxed.jsonl",
                   [*_clean_rows(), config, stat(0, 0), stat(1000 * MS, 2_000_000)])
    assert main([str(clean), "--check-bandwidth", "--scheduler-slack-usec", "0"]) == 0
    bandwidth = json.loads(capfd.readouterr().out)["bandwidth"]
    assert bandwidth["ok"] and bandwidth["checked_windows"] == 1
    unavailable = _record("cgroup_unavailable", 0, step="g.t", pid=200,
                          requested_parent_levels=1,
                          reason="cgroup-v2 path could not be resolved")
    partial = _write(tmp_path, "partial.jsonl",
                     [*_clean_rows(), config, stat(0, 0), stat(1000 * MS, 2_000_000),
                      unavailable])
    assert main([str(partial), "--check-bandwidth", "--scheduler-slack-usec", "0"]) == 1
    assert not json.loads(capfd.readouterr().out)["bandwidth"]["ok"]
    if sys.platform == "linux":
        fifo = tmp_path / "fifo.jsonl"
        os.mkfifo(fifo)
        # The line is judged first, so this refuses instead of hanging.
        assert main([str(fifo), "--check-bandwidth", "--scheduler-slack-usec", "-1"]) == 2
        assert "scheduler-slack" in capfd.readouterr().err
        assert main([str(fifo)]) == 2
        assert "regular file" in capfd.readouterr().err
