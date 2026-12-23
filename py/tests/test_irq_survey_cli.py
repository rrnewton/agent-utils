"""The interrupt survey's command line (#3411 irq-survey-cli).

Synthetic snapshots drive every measurement, because the cases that
matter aren't ones a live host offers on demand: an affinity set far
smaller than the machine, a counter that resets, a CPU that leaves
mid-window, and a window in which every allowed core is hot.  No case
here samples the real ``/proc``, and none sleeps for a window it names.
The live host is what the tool itself is for; these cases pin what it
may claim about the windows it gets.
"""

from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys
from pathlib import Path
from types import ModuleType
from typing import cast

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT = REPO_ROOT / "scripts" / "irq_survey.py"


def _load() -> ModuleType:
    spec = importlib.util.spec_from_file_location("_irq_survey_test", SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


m = _load()


def _strict(text: str) -> dict[str, object]:
    def refuse(value: str) -> object:
        raise AssertionError(f"not strict JSON: {value}")

    document = json.loads(text, parse_constant=refuse)
    assert isinstance(document, dict)
    return document


def _dict(value: object) -> dict[str, object]:
    assert isinstance(value, dict)
    return value


def _list(value: object) -> list[object]:
    assert isinstance(value, list)
    return value


def _sample(
    *,
    allowed: tuple[int, ...] = (0, 1),
    device: dict[int, float] | None = None,
    arch: dict[int, float] | None = None,
    idle: dict[int, float] | None = None,
    elapsed: float = 0.31,
    device_rows: int = 2,
    arch_rows: int = 1,
) -> object:
    return m._Sample(
        elapsed_seconds=elapsed,
        allowed=allowed,
        device={0: 0.0, 1: 0.0} if device is None else device,
        architectural={0: 10.0, 1: 20.0} if arch is None else arch,
        idle={cpu: 1.0 for cpu in allowed} if idle is None else idle,
        device_rows=device_rows,
        architectural_rows=arch_rows,
    )


def _serve(
    monkeypatch: pytest.MonkeyPatch, samples: list[object],
) -> list[tuple[float, bool]]:
    """Hand the command synthetic windows, recording what it asked for."""
    queue = list(samples)
    asked: list[tuple[float, bool]] = []

    def fake(window: float, *, need_idle: bool) -> object:
        asked.append((window, need_idle))
        assert queue, "the command sampled more windows than the case holds"
        return queue.pop(0)

    monkeypatch.setattr(m, "_sample", fake)
    return asked


def _irq(
    cpus: list[int], device: dict[int, int], arch: dict[int, int] | None = None,
    *, extra: str = "",
) -> str:
    lines = [" ".join(f"CPU{cpu}" for cpu in cpus)]
    lines.append("1: " + " ".join(str(device[cpu]) for cpu in cpus) + " IO-APIC timer")
    if arch is not None:
        lines.append("LOC: " + " ".join(str(arch[cpu]) for cpu in cpus) + " Local timer")
    return "\n".join(lines) + "\n" + extra


def _stat(rows: dict[int, tuple[int, int]]) -> str:
    return "".join(
        f"cpu{cpu} {busy} 0 0 {idle} 0 0 0 0 0 0\n"
        for cpu, (busy, idle) in rows.items())


def test_distribution_json_and_text_describe_the_same_window(
    monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    device = {cpu: float(cpu * 10) for cpu in range(10)}
    device[0] = 0.0
    # A median of zero has no 4x line, and ties break by CPU id.
    device = {0: 0.0, 1: 0.0, 2: 0.0, 3: 0.0, 4: 0.0, 5: 0.0,
              6: 10.0, 7: 90.0, 8: 90.0, 9: 100.0}
    window = _sample(
        allowed=(2, 3), device=device,
        arch={cpu: 100.0 + cpu for cpu in range(10)}, elapsed=5.25)
    asked = _serve(monkeypatch, [window, window])
    assert m.main(["distribution", "--window", "5", "--json"]) == 0
    document = _strict(capfd.readouterr().out)
    assert document["schema"] == "irq-survey/v1"
    assert document["command"] == "distribution"
    assert document["window_seconds"] == 5.0
    assert document["elapsed_seconds"] == 5.25
    assert document["allowed_cpus"] == [2, 3]
    assert document["cpu_count"] == 10
    dev = _dict(document["device"])
    assert dev["rows"] == 2
    assert _dict(dev["rates_per_second"])["9"] == 100.0
    assert _dict(dev["summary"])["median"] == 0.0
    assert _dict(dev["summary"])["above_4x_median"] is None
    # Nearest rank: the 90th percentile of ten values is the ninth.
    assert _dict(dev["summary"])["p90"] == 90.0
    assert _dict(dev["summary"])["p99"] == 100.0
    assert _list(document["hottest"])[:3] == [
        {"cpu": 9, "device_irq_per_second": 100.0},
        {"cpu": 7, "device_irq_per_second": 90.0},
        {"cpu": 8, "device_irq_per_second": 90.0},
    ]
    assert asked == [(5.0, False)]

    assert m.main(["--json", "distribution", "--window", "5"]) == 0
    assert _strict(capfd.readouterr().out)["command"] == "distribution"
    _serve(monkeypatch, [window])
    assert m.main(["distribution", "--window", "5"]) == 0
    text = capfd.readouterr().out
    assert "cpus=10 allowed=2" in text and "elapsed=5.25s" in text
    assert ">4x-median=n/a" in text
    assert "cpu9=100.0/s, cpu7=90.0/s, cpu8=90.0/s" in text


def test_missing_architectural_rows_are_missing_not_zero(
    monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    _serve(monkeypatch, [_sample(arch={}, arch_rows=0)] * 2)
    assert m.main(["distribution", "--json"]) == 0
    document = _strict(capfd.readouterr().out)
    assert document["architectural"] == {
        "rows": 0, "summary": None, "rates_per_second": {}}
    assert m.main(["distribution"]) == 0
    assert "no architectural rows" in capfd.readouterr().out


def test_placement_ranks_only_the_allowed_set_and_names_the_floor(
    monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    # Two allowed cores, both hot, beside a quiet machine the allocator
    # can't pick from.  The old survey ranked all ten and called a
    # nonzero hot column a defect.
    device = {cpu: 0.0 for cpu in range(10)}
    device.update({2: 100.0, 3: 50.0})
    window = _sample(allowed=(2, 3), device=device, idle={2: 1.0, 3: 0.5})
    _serve(monkeypatch, [window] * 2)
    assert m.main(["placement", "--trials", "1", "--json"]) == 0
    document = _strict(capfd.readouterr().out)
    assert document["allowed_cpus"] == [2, 3]
    results = {_dict(row)["requested_k"]: _dict(row)
               for row in _list(document["results"])}
    assert results[32]["effective_k"] == 2
    assert results[32]["hot_selected"] == {"irq_aware": 2, "idle_only": 2}
    assert results[32]["hot_unavoidable"] == 2
    assert results[1]["hot_unavoidable"] == 1
    assert _dict(_list(document["windows"])[0])["hot_cpus"] == [2, 3]
    selections = _dict(_dict(_list(document["windows"])[0])["selections"])
    assert selections["32"] == {"irq_aware": [3, 2], "idle_only": [2, 3]}
    assert m.main(["placement", "--trials", "1"]) == 0
    text = capfd.readouterr().out
    assert "allowed=2" in text and "k=2 (requested 32)" in text
    assert "unavoidable=2" in text
    assert "not working" not in text


def test_drift_clamps_k_and_counts_only_eligible_hot_cores(
    monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    first = _sample(allowed=(0, 1), device={0: 0.0, 1: 0.0, 2: 0.0, 3: 0.0})
    # The hot cores in the second window sit outside the allowed set,
    # where the old uniform expectation still counted them.
    second = _sample(
        allowed=(0, 1), device={0: 0.0, 1: 0.0, 2: 100.0, 3: 100.0},
        elapsed=0.32)
    _serve(monkeypatch, [first, second] * 2)
    assert m.main(["drift", "--trials", "1", "--k", "16", "--json"]) == 0
    document = _strict(capfd.readouterr().out)
    assert document["requested_k"] == 16 and document["effective_k"] == 2
    assert document["uniform_draw_expectation"] == 0.0
    assert document["hot_cpus_per_trial"] == [[]]
    assert _dict(_list(document["windows"])[0])["elapsed_seconds"] == [0.31, 0.32]
    assert m.main(["drift", "--trials", "1", "--k", "16"]) == 0
    text = capfd.readouterr().out
    assert "k=2 (requested 16)" in text and "allowed=2" in text


def test_a_changed_allowed_set_refuses_the_aggregate(
    monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    _serve(monkeypatch, [
        _sample(allowed=(0, 1)),
        _sample(allowed=(0, 1, 2), device={0: 0.0, 1: 0.0, 2: 0.0},
                arch={0: 0.0, 1: 0.0, 2: 0.0}),
    ])
    assert m.main(["placement", "--trials", "2", "--json"]) == 1
    captured = capfd.readouterr()
    document = _strict(captured.out)
    assert document["schema"] == "irq-survey-error/v1"
    message = document["message"]
    assert isinstance(message, str)
    assert "allowed CPU set changed" in message and message in captured.err


def test_bad_numbers_refuse_before_any_sampling(
    monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    def never(window: float, *, need_idle: bool) -> object:
        raise AssertionError("a bad line sampled the host")

    monkeypatch.setattr(m, "_sample", never)
    bad = [
        ["distribution", "--window", "0"], ["distribution", "--window", "-1"],
        ["distribution", "--window", "nan"], ["distribution", "--window", "inf"],
        ["distribution", "--window", "soon"],
        ["placement", "--trials", "0"], ["placement", "--trials", "-2"],
        ["placement", "--trials", "1.5"], ["placement", "--hot", "nan"],
        ["placement", "--hot", "-1"], ["drift", "--k", "0"],
        ["drift", "--k", "-1"], ["drift", "--trials", "0"],
        ["distribution", "--trials", "2"], ["placement", "--k", "2"],
        ["distribution", "extra"], [], ["survey"],
    ]
    for words in bad:
        with pytest.raises(SystemExit) as caught:
            m.main(words)
        assert caught.value.code == 2, words
        captured = capfd.readouterr()
        assert captured.out == "" and "Traceback" not in captured.err
    with pytest.raises(SystemExit) as caught:
        m.main(["drift", "--k", "-1", "--json"])
    assert caught.value.code == 2
    captured = capfd.readouterr()
    document = _strict(captured.out)
    assert document["exit_code"] == 2 and "--k" in captured.err
    # An abbreviation the parser refuses on doesn't earn the document;
    # only the exact flag before -- does.
    with pytest.raises(SystemExit):
        m.main(["distribution", "--jso", "--bogus"])
    assert capfd.readouterr().out == ""


def test_help_names_defaults_units_exits_and_examples(
    capfd: pytest.CaptureFixture[str],
) -> None:
    for words in (["--help"], ["distribution", "--help"],
                  ["placement", "--help"], ["drift", "--help"]):
        with pytest.raises(SystemExit) as caught:
            m.main(words)
        assert caught.value.code == 0
        text = capfd.readouterr().out
        assert "Exit 0" in text and "130" in text and "Examples:" in text
        assert "--json" in text
    with pytest.raises(SystemExit):
        m.main(["drift", "--help"])
    text = capfd.readouterr().out
    assert "seconds" in text and "default" in text and "allowed" in text


def test_interrupts_parser_refuses_what_it_cant_judge(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    good = m._parse_interrupts(
        _irq([0, 1], {0: 3, 1: 4}, {0: 10, 1: 20}, extra="ERR: 7\nMIS: 0\n"))
    # ERR and MIS are host totals, so they never join a per-CPU row --
    # not even on a one-CPU header, where their width happens to fit.
    assert good.device == {0: 3, 1: 4} and good.architectural == {0: 10, 1: 20}
    one = m._parse_interrupts(_irq([0], {0: 3}, extra="ERR: 7\n"))
    assert one.architectural_rows == frozenset()
    bad = [
        "", "CPU0 CPU0\n1: 1 2\n", "CPU0 X\n1: 1 2\n",
        "CPU0 CPU1\n1: 1 bad\n", "CPU0 CPU1\n1: 1\n",
        "CPU0 CPU1\n1: 1 2\n1: 3 4\n", "CPU0 CPU1\nLOC: 1 2\n",
        "CPU0 CPU1\nnonsense\n", "CPU0 CPU1\n1: -1 2\n",
        "CPU0 CPU1\n1: 1_0 2\n", "CPU0 CPU1\nERR: soon\n1: 1 2\n",
        "CPU0 CPU1\n1: 18446744073709551616 2\n",
        # The allocator's isdigit() accepts both of these, while the
        # survey called them architectural -- one row in both totals.
        "CPU0 CPU1\n1: 3 4 a\n\u0661: 100 200 b\n",
        "CPU0 CPU1\n1: 3 4 a\n\u00b2: 100 200 b\n",
        "CPU0 CPU1\n1: 3 4 a\ncaf\u00e9: 100 200 b\n",
    ]
    for text in bad:
        with pytest.raises(m._SurveyFailure):
            m._parse_interrupts(text)
    # A quoted name, so an escape in one doesn't reach the terminal raw.
    with pytest.raises(m._SurveyFailure) as caught:
        m._parse_interrupts("CPU0 CPU1\n\x1b[31mX: bad 2\n")
    assert "\x1b" not in str(caught.value)
    assert r"\x1b" in str(caught.value)
    # The no-drift claim is structural: totals that don't match the
    # numeric rows the survey itself read refuse, whoever moved.
    monkeypatch.setattr(
        m, "parse_device_irq_counts", lambda text: {0: 999, 1: 4})
    with pytest.raises(m._SurveyFailure, match="don't match"):
        m._parse_interrupts("CPU0 CPU1\n1: 3 4 a\n")


def test_stat_parser_refuses_what_it_cant_judge() -> None:
    # The full counter tuple, since collapsing it here is what let a
    # field reset hide behind a rising neighbour.
    assert m._parse_stat("cpu 9 9 9 9 9\nintr 1\n" + _stat({0: (10, 30)})) == {
        0: (10, 0, 0, 30, 0, 0, 0, 0, 0, 0)}
    for text in ("cpu0 1 2\n", "cpu0 1 0 0 x 0\n", "cpu0 1 0 0 -1 0\n",
                 "cpu0 1 0 0 1 0\ncpu1 1 0 0 1 0 0\n",
                 _stat({0: (0, 0)}) + _stat({0: (1, 1)})):
        with pytest.raises(m._SurveyFailure):
            m._parse_stat(text)


def _rates(
    before_irq: str, after_irq: str,
    before_stat: str | None = None, after_stat: str | None = None,
    *, allowed: tuple[int, ...] = (0, 1), elapsed: float = 2.0,
) -> ModuleType:
    return cast(ModuleType, m._rates(
        allowed, before_irq, after_irq, before_stat, after_stat, elapsed))


def test_rates_refuse_a_window_whose_population_moved() -> None:
    base = _irq([0, 1], {0: 100, 1: 100}, {0: 0, 1: 0})
    stat = _stat({0: (0, 0), 1: (0, 0)})
    later = _stat({0: (10, 10), 1: (10, 10)})
    cases = [
        # A reset and a disappearance both read as exactly zero -- the
        # quietest core on the machine -- in the old survey.
        (_irq([0, 1], {0: 0, 1: 100}, {0: 0, 1: 0}), stat, later),
        (_irq([0, 2], {0: 100, 2: 0}, {0: 0, 2: 0}), stat, later),
        (_irq([0, 1], {0: 100, 1: 100}, {0: 0, 1: 0},
              extra="2: 0 0 IO-APIC new\n"), stat, later),
        (base, stat, _stat({0: (10, 10)})),                 # allowed CPU leaves /proc/stat
        (base, _stat({0: (100, 100), 1: (0, 0)}), later),  # stat counters reset
        (base, _stat({0: (10, 0), 1: (0, 0)}),
         _stat({0: (0, 15), 1: (10, 10)})),                 # idle grows past total
    ]
    for after_irq, before_stat, after_stat in cases:
        with pytest.raises(m._SurveyFailure):
            _rates(base, after_irq, before_stat, after_stat)
    with pytest.raises(m._SurveyFailure):
        _rates(base, base, stat, later, allowed=(0, 9))
    with pytest.raises(m._SurveyFailure):
        _rates(base, base, stat, later, elapsed=0.0)


def test_a_resetting_row_cant_hide_behind_another_row() -> None:
    header = "CPU0 CPU1\n"
    # Totals can't judge these.  A driver reloading a low-count IRQ
    # during a five-second window resets one row while busy rows gain
    # thousands, so the per-CPU total rises either way.
    cases = [
        # A device row and an architectural row, each covered.
        (header + "1: 100 0 IO-APIC a\n2: 0 0 IO-APIC b\nLOC: 0 0 x\n",
         header + "1: 0 0 IO-APIC a\n2: 200 0 IO-APIC b\nLOC: 0 0 x\n"),
        (header + "1: 0 0 a\nLOC: 100 0 x\nRES: 0 0 y\n",
         header + "1: 0 0 a\nLOC: 0 0 x\nRES: 200 0 y\n"),
        # The same on the second CPU, where the first looks clean.
        (header + "1: 0 100 a\n2: 0 0 b\n",
         header + "1: 0 0 a\n2: 0 200 b\n"),
        # An IRQ number freed and reallocated, and a shared IRQ
        # gaining an action: driver churn by any reading.
        (header + "42: 100 0 IO-APIC 42-edge olddev\n",
         header + "42: 150 0 PCI-MSI 524288-edge newdev\n"),
        (header + "1: 100 0 IO-APIC a\n",
         header + "1: 150 0 IO-APIC a, b\n"),
        (header + "1: 100 0 IO-APIC a, b\n",
         header + "1: 150 0 IO-APIC a\n"),
        (header + "1: 0 0 a\nLOC: 100 0 Local timer interrupts\n",
         header + "1: 0 0 a\nLOC: 150 0 Something else\n"),
        # A row that's only its number can't tell these apart either.
        (header + "01: 0 0 a\n", header + "1: 10 0 a\n"),
        # Host totals leaving, arriving and going backwards.
        (header + "1: 0 0 a\nERR: 50\nMIS: 5\n", header + "1: 10 0 a\n"),
        (header + "1: 0 0 a\n", header + "1: 10 0 a\nMIS: 5\n"),
        (header + "1: 0 0 a\nERR: 50\n", header + "1: 10 0 a\nERR: 0\n"),
        (header + "1: 0 0 a\nMIS: 50\n", header + "1: 10 0 a\nMIS: 49\n"),
    ]
    for before, after in cases:
        with pytest.raises(m._SurveyFailure):
            _rates(before, after)
    # Order isn't identity, though.  Rows and CPUs in another order,
    # with a host total rising, still measure by CPU rather than by
    # position, which is what keeping the counts by CPU buys.
    sample = _rates(
        header + "1: 0 0 a\n2: 100 100 b\nERR: 50\n",
        "CPU1 CPU0\n2: 130 120 b\n1: 10 40 a\nERR: 60\n")
    assert sample.device == {0: 30.0, 1: 20.0}


def test_stat_fields_cant_hide_behind_their_sums() -> None:
    irq = _irq([0, 1], {0: 0, 1: 0})
    still = "cpu1 10 0 0 10 0 0 0 0 0 0\n"
    cases = [
        # User resetting behind a rising system, idle behind iowait,
        # and the last field behind everything else.
        ("cpu0 100 0 0 0 0 0 0 0 0 0\n" + still,
         "cpu0 0 0 200 10 0 0 0 0 0 0\n" + still),
        ("cpu0 0 0 0 100 0 0 0 0 0 0\n" + still,
         "cpu0 10 0 0 0 110 0 0 0 0 0\n" + still),
        ("cpu0 0 0 0 0 0 0 0 0 0 100\n" + still,
         "cpu0 10 0 0 200 0 0 0 0 0 0\n" + still),
        # A row growing five fields to ten, and shrinking back.
        ("cpu0 0 0 0 0 0\ncpu1 0 0 0 0 0\n",
         "cpu0 0 0 0 10 0 1000 0 0 0 0\n" + still),
        ("cpu0 0 0 0 0 0 0 0 0 0 0\n" + still,
         "cpu0 10 0 0 10 0\ncpu1 10 0 0 10 0\n"),
    ]
    for before, after in cases:
        with pytest.raises(m._SurveyFailure):
            _rates(irq, irq, before, after)
    # Five fields at both ends is still a kernel this can read.
    sample = _rates(irq, irq, "cpu0 0 0 0 0 0\ncpu1 0 0 0 0 0\n",
                    "cpu0 10 0 0 30 0\ncpu1 30 0 0 10 0\n")
    assert sample.idle == {0: 0.75, 1: 0.25}


def test_rates_and_ranking_match_the_allocator() -> None:
    sample = _rates(
        _irq([0, 1, 2], {0: 0, 1: 0, 2: 0}, {0: 0, 1: 0, 2: 0}),
        _irq([0, 1, 2], {0: 20, 1: 0, 2: 999}, {0: 10, 1: 10, 2: 10}),
        _stat({0: (0, 0), 1: (0, 0), 2: (0, 0)}),
        _stat({0: (0, 20), 1: (20, 0), 2: (20, 0)}))
    assert sample.device[0] == 10.0 and sample.elapsed_seconds == 2.0
    assert sample.idle == {0: 1.0, 1: 0.0}
    # Interrupt rate first, idle breaks its ties, the id breaks those,
    # and a core with no interrupt rate stands last rather than first.
    assert m._rank_aware([0, 1, 2], {0: 5.0, 1: 5.0},
                         {0: 0.5, 1: 1.0, 2: 1.0}) == [1, 0, 2]
    assert m._rank_idle_only([0, 1], {0: 0.5, 1: 0.5}) == [0, 1]
    # A window too short for a jiffy tick keeps the allocator's idle.
    still = _rates(_irq([0, 1], {0: 0, 1: 0}), _irq([0, 1], {0: 0, 1: 0}),
                   _stat({0: (5, 5), 1: (5, 5)}), _stat({0: (5, 5), 1: (5, 5)}))
    assert still.idle == {0: 1.0, 1: 1.0}
    assert still.architectural == {}


def test_sample_snapshots_in_the_allocators_order(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    reads: list[str] = []
    texts = {
        ("/proc/stat", 1): _stat({0: (0, 0), 1: (0, 0)}),
        ("/proc/stat", 2): _stat({0: (10, 10), 1: (10, 10)}),
        ("/proc/interrupts", 1): _irq([0, 1], {0: 0, 1: 0}),
        ("/proc/interrupts", 2): _irq([0, 1], {0: 31, 1: 0}),
    }
    counts: dict[str, int] = {}

    def read(path: Path) -> str:
        reads.append(str(path))
        counts[str(path)] = counts.get(str(path), 0) + 1
        return texts[(str(path), counts[str(path)])]

    moments = iter([100.0, 100.0, 100.31, 100.31])
    monkeypatch.setattr(m, "_read_proc", read)
    monkeypatch.setattr(m, "_allowed_cpus", lambda: (0, 1))
    monkeypatch.setattr(m.time, "sleep", lambda seconds: None)
    monkeypatch.setattr(m.time, "monotonic", lambda: next(moments))
    sample = m._sample(0.3, need_idle=True)
    assert reads == ["/proc/stat", "/proc/interrupts",
                     "/proc/stat", "/proc/interrupts"]
    assert sample.elapsed_seconds == pytest.approx(0.31)
    assert sample.device[0] == pytest.approx(100.0)
    # A finite window Python won't sleep in one go goes in pieces.
    naps: list[float] = []
    moments = iter([0.0, 3600.0, 7200.0, 1e9])
    monkeypatch.setattr(m.time, "sleep", naps.append)
    monkeypatch.setattr(m.time, "monotonic", lambda: next(moments))
    m._wait_until(1e9)
    assert naps and max(naps) <= 3600.0


def test_measurement_failure_and_interrupt_keep_their_exits(
    monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    def broken(window: float, *, need_idle: bool) -> object:
        raise m._SurveyFailure("/proc/interrupts names no device interrupt rows")

    monkeypatch.setattr(m, "_sample", broken)
    assert m.main(["distribution", "--json"]) == 1
    captured = capfd.readouterr()
    assert _strict(captured.out)["exit_code"] == 1
    assert "Traceback" not in captured.err
    assert m.main(["distribution"]) == 1
    assert capfd.readouterr().out == ""

    def interrupted(window: float, *, need_idle: bool) -> object:
        raise KeyboardInterrupt

    monkeypatch.setattr(m, "_sample", interrupted)
    assert m.main(["placement", "--json"]) == 130
    assert _strict(capfd.readouterr().out)["exit_code"] == 130


def test_proc_reads_refuse_a_fifo_and_bad_utf8(tmp_path: Path) -> None:
    fifo = tmp_path / "interrupts"
    os.mkfifo(fifo)
    with pytest.raises(m._SurveyFailure, match="not a regular file"):
        m._read_proc(fifo)
    bad = tmp_path / "stat"
    bad.write_bytes(b"cpu0 \xff\n")
    with pytest.raises(m._SurveyFailure, match="UTF-8"):
        m._read_proc(bad)
    with pytest.raises(m._SurveyFailure, match="cannot read"):
        m._read_proc(tmp_path / "missing")


def test_closed_stdout_isnt_a_successful_help() -> None:
    done = subprocess.run(
        ["/bin/sh", "-c", 'exec 1>&-; exec "$0" "$1" --help',
         sys.executable, str(SCRIPT)],
        capture_output=True, text=True, timeout=30,
        env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
    assert done.returncode == 2
    assert "cannot write the help" in done.stderr


def test_an_abbreviation_the_parser_finished_still_runs(
    monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    asked = _serve(monkeypatch, [_sample()])
    assert m.main(["distribution", "--win", "0.001", "--jso"]) == 0
    assert _strict(capfd.readouterr().out)["window_seconds"] == 0.001
    assert asked == [(0.001, False)]
    # A very long bad word doesn't size the refusal.
    with pytest.raises(SystemExit) as caught:
        m.main(["distribution", "--" + "x" * 5000])
    assert caught.value.code == 2
    assert len(capfd.readouterr().err) < 3000


def test_the_error_document_carries_the_words_stderr_got(
    monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    # The document against stderr itself, for the three spellings the
    # escape helper exists to keep apart.  Asserting each side on its
    # own is how a second showing pass slipped through: stderr got
    # '\udcff' and the document got '\\u005cudcff'.
    messages: list[str] = []
    for word in (b"\xff", rb"\udcff", rb"\u005c"):
        done = subprocess.run(
            [sys.executable.encode(), str(SCRIPT).encode(),
             b"distribution", b"--window", word, b"--json"],
            capture_output=True, timeout=30,
            env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
        assert done.returncode == 2
        message = _strict(done.stdout.decode("utf-8"))["message"]
        assert isinstance(message, str)
        assert message in done.stderr.decode("utf-8")
        messages.append(message)
    assert len(set(messages)) == 3
    # A measurement failure takes the same one pass.
    def broken(window: float, *, need_idle: bool) -> object:
        raise m._SurveyFailure(r"the literal \udcff and a raw " + "\udcff")

    monkeypatch.setattr(m, "_sample", broken)
    assert m.main(["distribution", "--json"]) == 1
    captured = capfd.readouterr()
    message = _strict(captured.out)["message"]
    assert isinstance(message, str)
    assert message + "\n" == captured.err
