"""The terminal step record must carry what the step actually consumed.

``step_end`` exists so the journal alone can answer "what was this run doing" without the
end-of-run profile rows, which a hard kill destroys.  It said how long the step took and whether
it passed, but not what it consumed nor what it was allowed to consume — so the one record
guaranteed to survive a kill could not be used to judge a budget.

The cgroup CPU counters are already read before ``cleanup()`` removes the step's cgroup, so
journalling them costs nothing.  A counter the kernel does not publish stays ABSENT rather than
becoming a measured zero. The memory peak needs the same treatment for its ceiling: alone it
cannot tell a comfortable fit from reclaim at the cap, so the read-back cap and the kernel's
memory counters ride beside it, absent when nobody measured them.
"""

from __future__ import annotations

import json
import os
import shlex
import time
from pathlib import Path

from dagrun import DagConfig, ResourceHint, Runner, Step
from dagrun.attribution import LOG_DIR_ENV
from dagrun.cgroup import NoopCgroups
from dagrun.model import (
    ABORTED_BY_PEER_FAILURE_REASON,
    ABORTED_BY_RUN_BUDGET_REASON,
    DEFAULT_SMALL_CPU_TIMEOUT,
)
from dagrun.scheduler import _cpu_journal_fields, _memory_journal_fields

JournalValue = str | bool


class _FullCounters(NoopCgroups):
    enabled = True

    def peak_bytes(self, tag: str) -> int:
        return 1_234_567_890

    def applied_memory_max(self, tag: str) -> str:
        # Tighter than the 4 GiB the step's hint asks for, the way an outer scope's ceiling
        # is: the journal has to carry this readback, not the request.
        return "2147483648"

    def memory_events(self, tag: str) -> dict[str, int]:
        return {"low": 2, "high": 0, "max": 0, "oom": 0, "oom_kill": 0, "oom_group_kill": 0}

    def cpu_stats(self, tag: str) -> dict[str, int]:
        # Under the step's 30 s CPU budget: the runner's 1 Hz CPU monitor reads these
        # same counters, so on a hot host where `true` takes over a second to exit a
        # figure above the budget would kill the step and fail this test on timing.
        return {
            "usage_usec": 25_926_893,
            "user_usec": 20_000_000,
            "system_usec": 5_926_893,
            "nr_throttled": 994,
            "throttled_usec": 431_942_000,
        }


class _PartialCounters(NoopCgroups):
    enabled = True

    def cpu_stats(self, tag: str) -> dict[str, int]:
        return {"usage_usec": 7}


class _PlantedMemory(NoopCgroups):
    """A boxed step whose cap, peak and event counters the test plants."""

    enabled = True

    def __init__(self, cap: str, peak: int, events: dict[str, int]) -> None:
        self.cap = cap
        self.peak = peak
        self.events = events

    def applied_memory_max(self, tag: str) -> str:
        return self.cap

    def peak_bytes(self, tag: str) -> int:
        return self.peak

    def memory_events(self, tag: str) -> dict[str, int]:
        return self.events


def _step_end(
    log_dir: Path,
    cgroups: NoopCgroups,
    cpu_timeout: int,
    default_cpu_timeout: int = DEFAULT_SMALL_CPU_TIMEOUT,
    hint: ResourceHint | None = None,
) -> dict[str, JournalValue]:
    cfg = DagConfig(
        steps=(
            Step(
                "g", "quick", "does a little", "true",
                timeout=45, cpu_timeout=cpu_timeout, hint=hint or ResourceHint(),
            ),
        ),
        default_step_cpu_timeout=default_cpu_timeout,
    )
    previous = os.environ.get(LOG_DIR_ENV)
    os.environ[LOG_DIR_ENV] = str(log_dir)
    try:
        Runner(cfg, max_steps=1, max_cpus=1, cgroups=cgroups).run()
    finally:
        if previous is None:
            os.environ.pop(LOG_DIR_ENV, None)
        else:
            os.environ[LOG_DIR_ENV] = previous

    records = [
        json.loads(line)
        for line in (log_dir / "journal.jsonl").read_text().splitlines()
        if line.strip()
    ]
    ends = [r for r in records if r.get("event") == "step_end"]
    assert len(ends) == 1, f"expected exactly one step_end record, got {ends}"
    record: dict[str, JournalValue] = ends[0]
    return record


def test_absent_counters_stay_absent_and_present_ones_keep_their_units() -> None:
    assert _cpu_journal_fields(None) == []
    fields = _cpu_journal_fields(
        {
            "usage_usec": 259_926_893,
            "user_usec": 200_000_000,
            "system_usec": 59_926_893,
            "nr_throttled": 994,
            "throttled_usec": 431_942_000,
        }
    )
    assert fields == [
        ("cpu_usage_usec", "259926893"),
        ("cpu_user_usec", "200000000"),
        ("cpu_system_usec", "59926893"),
        ("cpu_nr_throttled", "994"),
        ("cpu_throttled_usec", "431942000"),
    ]
    # The split comes from the same cpu.stat read as the total, so user + system must
    # reconcile with it. In cgroup v2 nice time is a subset of user, not a third
    # remainder (kernel/cgroup/rstat.c, cputime_adjust): on retained cpu.stat
    # records user + system equals usage exactly, or within 1 usec of per-field
    # truncation (616783758 = 501080657 + 115703101; another run measured usage
    # 255539055 against a sum of 255539054). Two microseconds of slack covers
    # truncation of the two fields; it is not workload tolerance.
    by_name = dict(fields)
    usage, user, system = (
        int(by_name["cpu_usage_usec"]),
        int(by_name["cpu_user_usec"]),
        int(by_name["cpu_system_usec"]),
    )
    assert user >= 0 and system >= 0
    assert user + system <= usage
    assert usage - (user + system) <= 2
    # A kernel that publishes only some counters contributes only those. Inventing the rest as 0
    # would put a measurement in the record that was never measured.
    assert _cpu_journal_fields({"usage_usec": 7}) == [("cpu_usage_usec", "7")]


def test_a_boxed_step_journals_what_it_consumed_and_what_it_was_allowed(
    tmp_path: Path,
) -> None:
    record = _step_end(
        tmp_path / "full", _FullCounters(), cpu_timeout=30,
        hint=ResourceHint(hard_mem_max_bytes=4 * 1024**3),
    )

    assert record["ok"] is True
    assert type(record["ok"]) is bool

    assert record["cpu_usage_usec"] == "25926893"
    assert record["cpu_user_usec"] == "20000000"
    assert record["cpu_system_usec"] == "5926893"
    assert record["cpu_nr_throttled"] == "994"
    assert record["cpu_throttled_usec"] == "431942000"
    # The kernel's memory high-water mark rides beside the CPU counters, because this
    # journal is what sizing history keeps after the profile flush is gone.
    assert record["memory_peak_bytes"] == "1234567890"
    # The ceiling is the cgroupfs readback, which the outer scope held below the 4 GiB the
    # hint asked for. Recording the request here would make a censored peak look roomy.
    assert record["memory_max_bytes"] == "2147483648"
    # Every counter the kernel published, zeros included: a measured zero is evidence, and
    # it has to stay distinguishable from the absent fields the unmeasured runs below leave.
    events = {k: v for k, v in record.items() if k.startswith("memory_events_")}
    assert events == {
        "memory_events_low": "2",
        "memory_events_high": "0",
        "memory_events_max": "0",
        "memory_events_oom": "0",
        "memory_events_oom_kill": "0",
        "memory_events_oom_group_kill": "0",
    }
    # The journal-facing split reconciles with the journal-facing total to within
    # 2 usec of per-field truncation (nice time is inside user, not a remainder;
    # see the function-level test for the retained-record sums).
    usage, user, system = (
        int(record["cpu_usage_usec"]),
        int(record["cpu_user_usec"]),
        int(record["cpu_system_usec"]),
    )
    assert user >= 0 and system >= 0
    assert user + system <= usage
    assert usage - (user + system) <= 2

    # Both ceilings, each named for the quantity it bounds. Without them the consumption figures
    # above are unjudgeable: a number with no bound beside it is not evidence about a budget.
    assert record["cpu_limit_s"] == "30"
    assert record["wall_limit_s"] == "45"

    # The step's own duration keeps its unit in its name, like everything else beside a limit.
    assert float(record["wall_elapsed_s"]) >= 0.0
    assert "elapsed_s" not in record


def test_a_partially_reporting_kernel_contributes_only_what_it_reported(
    tmp_path: Path,
) -> None:
    record = _step_end(tmp_path / "partial", _PartialCounters(), cpu_timeout=30)
    assert record["cpu_usage_usec"] == "7"
    assert "cpu_user_usec" not in record
    assert "cpu_system_usec" not in record
    assert "cpu_nr_throttled" not in record
    assert "cpu_throttled_usec" not in record
    assert "memory_peak_bytes" not in record
    # Boxed, but the cap and the counters couldn't be read. That's unknown, not unbounded
    # and not zero events, so none of the memory fields appear.
    assert "memory_max_bytes" not in record
    assert not [k for k in record if k.startswith("memory_events_")]


def test_an_unboxed_step_journals_no_cpu_counters_at_all(tmp_path: Path) -> None:
    # Unboxed there are no cgroup counters to read. Absent is the honest record; zeroes would be
    # a claim that the step consumed nothing.
    record = _step_end(tmp_path / "unboxed", NoopCgroups(), cpu_timeout=0)
    assert "cpu_usage_usec" not in record
    assert "memory_peak_bytes" not in record
    assert "memory_max_bytes" not in record
    assert not [k for k in record if k.startswith("memory_events_")]
    # The budget recorded is the one actually IN FORCE, so a step that declares none still shows
    # the DAG's small default rather than looking unbounded.
    assert record["cpu_limit_s"] == str(DEFAULT_SMALL_CPU_TIMEOUT)
    assert record["wall_limit_s"] == "45"


def test_memory_journal_fields_keep_measured_zeros_and_drop_the_unmeasured() -> None:
    assert _memory_journal_fields(None, None) == []
    # An unreadable events file and a file with nothing parseable in it both contribute no
    # counters; neither becomes six measured zeros.
    assert _memory_journal_fields("max", {}) == [("memory_max_bytes", "max")]
    fields = _memory_journal_fields(
        "2147483648",
        {
            "low": 2, "high": 0, "max": 17, "oom": 0, "oom_kill": 0, "oom_group_kill": 0,
            # A counter the journal doesn't keep: it contributes nothing.
            "sock_throttled": 3,
        },
    )
    assert fields == [
        ("memory_max_bytes", "2147483648"),
        ("memory_events_low", "2"),
        ("memory_events_high", "0"),
        ("memory_events_max", "17"),
        ("memory_events_oom", "0"),
        ("memory_events_oom_kill", "0"),
        ("memory_events_oom_group_kill", "0"),
    ]
    # A kernel too old to publish some counters contributes only the ones it did, and a cap
    # that couldn't be read doesn't block the counters that could.
    assert _memory_journal_fields(None, {"max": 7}) == [("memory_events_max", "7")]


def test_an_oom_killed_step_journals_the_cap_and_the_counters_that_killed_it(
    tmp_path: Path,
) -> None:
    # The command itself exits cleanly — a surviving shell does that when the kernel kills
    # its child — so the counters are the only thing that can explain the failure.
    cap = 2 * 1024**3
    record = _step_end(
        tmp_path / "oom",
        _PlantedMemory(
            str(cap), cap,
            {"low": 0, "high": 1, "max": 3, "oom": 2, "oom_kill": 2, "oom_group_kill": 1},
        ),
        cpu_timeout=30,
    )
    assert record["ok"] is False
    assert "OOM" in str(record["reason"])
    assert record["memory_peak_bytes"] == str(cap)
    assert record["memory_max_bytes"] == str(cap)
    assert record["memory_events_max"] == "3"
    assert record["memory_events_oom"] == "2"
    assert record["memory_events_oom_kill"] == "2"
    assert record["memory_events_oom_group_kill"] == "1"


def test_a_known_unbounded_step_says_max_rather_than_staying_silent(tmp_path: Path) -> None:
    # "max" rules censoring out for every level the runner can see, while an absent field
    # can't rule anything out. The two runs must not read the same.
    record = _step_end(
        tmp_path / "unbounded", _PlantedMemory("max", 1_234_567_890, {"max": 0}), cpu_timeout=30
    )
    assert record["ok"] is True
    assert record["memory_max_bytes"] == "max"
    assert record["memory_events_max"] == "0"
    assert "memory_events_oom_kill" not in record


def test_a_genuinely_disabled_cpu_budget_is_absent_not_zero(tmp_path: Path) -> None:
    record = _step_end(
        tmp_path / "nobudget", NoopCgroups(), cpu_timeout=0, default_cpu_timeout=0
    )
    # No budget was in force at all. A `cpu_limit_s` of 0 would read as "bounded at zero seconds",
    # which is the opposite of unbounded.
    assert "cpu_limit_s" not in record


def _records(
    log_dir: Path,
    steps: tuple[Step, ...],
    *,
    jobs: int,
    run_timeout_s: int | None = None,
) -> list[dict[str, JournalValue]]:
    """Run a real DAG with its journal in ``log_dir`` and return the ``step_end`` records."""
    cfg = DagConfig(steps=steps)
    previous = os.environ.get(LOG_DIR_ENV)
    os.environ[LOG_DIR_ENV] = str(log_dir)
    try:
        Runner(
            cfg,
            max_steps=jobs,
            max_cpus=jobs,
            cgroups=NoopCgroups(),
            run_timeout_s=run_timeout_s,
        ).run()
    finally:
        if previous is None:
            os.environ.pop(LOG_DIR_ENV, None)
        else:
            os.environ[LOG_DIR_ENV] = previous
    records: list[dict[str, JournalValue]] = [
        json.loads(line)
        for line in (log_dir / "journal.jsonl").read_text().splitlines()
        if line.strip()
    ]
    return [r for r in records if r.get("event") == "step_end"]


def _by_step(
    records: list[dict[str, JournalValue]], tag: str
) -> dict[str, JournalValue]:
    match = [r for r in records if r.get("step") == tag]
    assert len(match) == 1, f"expected exactly one step_end for {tag}, got {records}"
    return match[0]


def test_a_step_that_fails_records_the_cause_it_already_computed(tmp_path: Path) -> None:
    # Without this the record says a step was not ok and never what happened, so a failure could
    # be COUNTED and never NAMED -- and an unknown nobody can name is one nobody can drive down.
    records = _records(
        tmp_path / "fail",
        (Step("a", "boom", "fails", "exit 3", timeout=45, cpu_timeout=30),),
        jobs=1,
    )
    record = _by_step(records, "a.boom")
    assert record["ok"] is False, record
    assert record["reason"] == "exit 3", record


def test_a_passing_step_carries_no_reason_key_at_all(tmp_path: Path) -> None:
    record = _step_end(tmp_path / "control", NoopCgroups(), cpu_timeout=30)
    assert record["ok"] is True, record
    # Absent rather than empty, for the same reason an unset budget is absent above: a
    # ``"reason": ""`` would read as a cause that was looked for and not found.
    assert "reason" not in record


def test_a_peer_failure_cancellation_names_the_peer_and_not_the_run_budget(
    tmp_path: Path,
) -> None:
    records = _records(
        tmp_path / "peer",
        (
            Step("a", "slow", "outlives its peer", "sleep 20", timeout=45, cpu_timeout=30),
            Step("a", "boom", "fails first", "exit 1", timeout=45, cpu_timeout=30),
        ),
        jobs=2,
    )
    record = _by_step(records, "a.slow")
    assert record["aborted"] == "true", record
    reason = record["reason"]
    assert isinstance(reason, str), record
    assert "eager-exit after another step failed" in reason, record
    assert "OUTER run budget" not in reason, record


def test_an_outer_budget_cut_names_the_budget_and_never_a_peer(tmp_path: Path) -> None:
    # No step here fails, so any mention of a failing peer would describe something that never
    # happened. The predecessor spends most of the budget so the run bound fires while the
    # successor is still inside its own step budget.
    records = _records(
        tmp_path / "outer",
        (
            Step("a", "first", "spends the budget", "sleep 4", timeout=7, cpu_timeout=30),
            Step(
                "a",
                "long",
                "is cut by the run bound",
                "sleep 30",
                deps=["a.first"],
                timeout=7,
                cpu_timeout=30,
            ),
        ),
        jobs=1,
        run_timeout_s=8,
    )
    record = _by_step(records, "a.long")
    assert record["aborted"] == "true", record
    reason = record["reason"]
    assert isinstance(reason, str), record
    assert "cut short by the OUTER run budget" in reason, record
    # The control that makes the assertion above mean something: before the reason distinguished
    # the two cancellations this record claimed a peer had failed, and a reader who only has the
    # record -- the reader it exists for -- would have gone looking for one.
    assert "eager-exit" not in reason, record


class _CleanupAfterDeadline(NoopCgroups):
    """Delay only result collection; children, fail-fast, clock and signals stay real.

    This is not a containment test. The no-op manager still returns false from kill,
    so the scheduler reaps actual process groups. Its cleanup callback makes the
    otherwise timing-dependent completion/deadline overlap reproducible.
    """

    enabled = True

    def __init__(self, journal: Path) -> None:
        self.journal = journal
        self.observed_deadline = False

    def cleanup(self, tag: str) -> None:
        if tag != "a.peer":
            return
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            for line in self.journal.read_text().splitlines():
                try:
                    record = json.loads(line)
                except json.JSONDecodeError:
                    continue  # A concurrent journal append may not have finished.
                if record.get("event") == "run_timeout":
                    self.observed_deadline = True
                    return
            time.sleep(0.01)
        raise AssertionError("the real run deadline never fired during peer cleanup")


def test_peer_cancellation_survives_a_later_deadline_in_the_same_run(tmp_path: Path) -> None:
    logs = tmp_path / "mixed"
    ready = shlex.quote(str(tmp_path / "ready"))
    cfg = DagConfig(
        steps=(
            Step("a", "first", "spends the budget", "sleep 3", timeout=6, cpu_timeout=30),
            Step(
                "a", "peer", "cancelled by its failing peer", f"touch {ready}; sleep 30",
                deps=["a.first"], timeout=6, cpu_timeout=30, fail_fast_family="failed",
            ),
            Step(
                "a", "boom", "fails after its peer starts",
                f"while [ ! -f {ready} ]; do sleep 0.01; done; exit 7",
                deps=["a.first"], timeout=6, cpu_timeout=30, fail_fast_family="failed",
            ),
            Step(
                "a", "independent", "cancelled only by the later run deadline", "sleep 30",
                deps=["a.first"], timeout=6, cpu_timeout=30, fail_fast_family="independent",
            ),
        )
    )
    manager = _CleanupAfterDeadline(logs / "journal.jsonl")
    previous = os.environ.get(LOG_DIR_ENV)
    os.environ[LOG_DIR_ENV] = str(logs)
    try:
        runner = Runner(
            cfg, max_steps=3, max_cpus=3, cgroups=manager, run_timeout_s=7,
        )
        runner.run()
        result = runner.result()
    finally:
        if previous is None:
            os.environ.pop(LOG_DIR_ENV, None)
        else:
            os.environ[LOG_DIR_ENV] = previous
    assert not result.ok and result.run_timed_out
    assert manager.observed_deadline
    outcomes = {outcome.tag: outcome for outcome in result.outcomes}
    assert set(outcomes) == {"a.first", "a.peer", "a.boom", "a.independent"}
    assert outcomes["a.first"].ok
    assert outcomes["a.boom"].returncode == 7 and not outcomes["a.boom"].aborted
    records = [json.loads(line) for line in manager.journal.read_text().splitlines()]
    ends = [record for record in records if record.get("event") == "step_end"]
    for tag, reason in [
        ("a.peer", ABORTED_BY_PEER_FAILURE_REASON),
        ("a.independent", ABORTED_BY_RUN_BUDGET_REASON),
    ]:
        assert outcomes[tag].aborted and outcomes[tag].reason == reason
        code = outcomes[tag].returncode
        assert code is not None and code < 0, "the real child must have been signalled"
        assert not outcomes[tag].timed_out and not outcomes[tag].cpu_timed_out
        assert _by_step(ends, tag)["reason"] == reason
    timeout_index = next(
        i for i, record in enumerate(records) if record.get("event") == "run_timeout"
    )
    peer_failure_index = next(
        i for i, record in enumerate(records)
        if record.get("event") == "step_end" and record.get("step") == "a.boom"
    )
    peer_end_index = next(
        i for i, record in enumerate(records)
        if record.get("event") == "step_end" and record.get("step") == "a.peer"
    )
    assert peer_failure_index < timeout_index < peer_end_index, (
        "peer failure, real deadline, delayed peer completion must occur in that order"
    )

def test_baseline_flag_does_not_claim_the_ancestor_cap(tmp_path: Path) -> None:
    record = _step_end(tmp_path / "ancestor", _FullCounters(), cpu_timeout=30,
                       hint=ResourceHint(rss_baseline_bytes=4 * 1024**3))
    assert record["cap_from_baseline"] == "true"
    assert record["memory_max_bytes"] == "2147483648"  # tighter ancestor readback
    hard = _step_end(tmp_path / "hard", _FullCounters(), cpu_timeout=30,
                     hint=ResourceHint(hard_mem_max_bytes=4 * 1024**3,
                                       rss_baseline_bytes=4 * 1024**3))
    assert hard["cap_from_baseline"] == "false"
    unboxed = _step_end(tmp_path / "unboxed2", NoopCgroups(), cpu_timeout=0)
    assert unboxed["cap_from_baseline"] == "false"
    # The flag describes the hint, not an installed cap: unboxed still says true.
    baseline = _step_end(tmp_path / "unboxed3", NoopCgroups(), cpu_timeout=0,
                         hint=ResourceHint(rss_baseline_bytes=4 * 1024**3))
    assert baseline["cap_from_baseline"] == "true"
    assert "memory_max_bytes" not in baseline
