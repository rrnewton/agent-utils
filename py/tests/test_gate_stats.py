"""Daily gate success-rate report (#1246): fixture-record unit tests."""
from __future__ import annotations

import importlib.util
import json

import pytest
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

ET = ZoneInfo("America/New_York")
SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "gate_stats.py"
_spec = importlib.util.spec_from_file_location("gate_stats_under_test", SCRIPT)
assert _spec and _spec.loader
gate_stats = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(gate_stats)


def _ts(day: str, hour: int) -> float:
    return datetime.fromisoformat(f"{day}T{hour:02d}:00:00").replace(tzinfo=ET).timestamp()


def _utc(day: str, hour: int) -> str:
    dt = datetime.fromisoformat(f"{day}T{hour:02d}:00:00").replace(tzinfo=ET)
    return dt.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _hist(day: str = "2026-11-09") -> list[dict[str, object]]:
    return [
        {"class": "shared", "priority": "owner", "queued_at": _ts(day, 9), "wait_s": 100.0, "run_s": 600.0, "exit_code": 0},
        {"class": "shared", "queued_at": _ts(day, 10), "wait_s": 300.0, "run_s": 900.0, "exit_code": 1},
        {"class": "exclusive", "queued_at": _ts(day, 11), "wait_s": 1800.0, "run_s": 3600.0, "exit_code": 0},
        {"class": "exclusive", "priority": "owner", "queued_at": _ts(day, 12), "wait_s": 60.0, "run_s": 1800.0, "exit_code": 0},
        # Previous ET day: excluded.
        {"class": "shared", "queued_at": _ts("2026-11-08", 23), "wait_s": 5.0, "run_s": 5.0, "exit_code": 0},
    ]


def _ledger(day: str = "2026-11-09") -> list[dict[str, object]]:
    return [
        # Head A: first gate fails on two steps, solo rerun later passes -> flaky.
        {"kind": "gate", "head_sha": "aaa", "verdict": "fail", "failed_steps": ["s.one", "s.two"],
         "queued_utc": _utc(day, 9), "started_utc": _utc(day, 9), "finished_utc": _utc(day, 10)},
        {"kind": "exclusive-rerun", "head_sha": "aaa", "verdict": "pass", "rerun_passed": True, "failed_steps": [],
         "queued_utc": _utc(day, 11), "started_utc": _utc(day, 11), "finished_utc": _utc(day, 12)},
        # Head B: owner, green first try.
        {"kind": "gate", "head_sha": "bbb", "verdict": "pass", "priority": "owner", "failed_steps": [],
         "queued_utc": _utc(day, 10), "started_utc": _utc(day, 10), "finished_utc": _utc(day, 11)},
        # Head C: fails first, passes on a second full gate (not first-try, not flake).
        {"kind": "gate", "head_sha": "ccc", "verdict": "fail", "failed_steps": ["s.one"],
         "queued_utc": _utc(day, 12), "started_utc": _utc(day, 12), "finished_utc": _utc(day, 13)},
        {"kind": "gate", "head_sha": "ccc", "verdict": "pass", "failed_steps": [],
         "queued_utc": _utc(day, 14), "started_utc": _utc(day, 14), "finished_utc": _utc(day, 15)},
        # Aborted gate: excluded everywhere.
        {"kind": "gate", "head_sha": "ddd", "verdict": "aborted", "failed_steps": [],
         "queued_utc": _utc(day, 15), "started_utc": _utc(day, 15), "finished_utc": _utc(day, 16)},
    ]


def test_first_try_flake_and_red_rates() -> None:
    r = gate_stats.compute(_hist(), _ledger(), "2026-11-09")
    assert r["first_try"]["heads"] == 3
    assert r["first_try"]["first_try_pass"] == 1
    assert r["first_try"]["first_try_pass_rate"] == round(1 / 3, 4)
    by_tier = {row["tier"]: row for row in r["first_try"]["by_tier"]}
    assert by_tier["owner"]["first_try_pass_rate"] == 1.0
    assert by_tier["normal"]["heads"] == 2
    assert r["gates"]["full_gates"] == 4 and r["gates"]["fail"] == 2
    assert r["gates"]["red_gate_rate"] == 0.5
    # s.one failed twice, flaky once (head A only); s.two failed once, flaky once.
    assert r["flakes"]["failed_step_instances"] == 3
    assert r["flakes"]["flaky_step_instances"] == 2
    top = {row["step"]: row for row in r["flakes"]["top_flaky"]}
    assert top["s.two"]["flake_rate"] == 1.0 and top["s.one"]["flaky"] == 1


def test_splits_percentiles_and_host_hours() -> None:
    r = gate_stats.compute(_hist(), _ledger(), "2026-11-09")
    assert r["overall"]["tickets"] == 4
    assert r["overall"]["gates_per_hour"] == round(4 / 24, 3)
    assert r["overall"]["exclusive_host_hours"] == 1.5  # (3600+1800)/3600
    splits = {(s["tier"], s["class"]): s for s in r["splits"]}
    assert splits[("owner", "shared")]["tickets"] == 1
    assert splits[("normal", "shared")]["red_rate"] == 1.0
    assert splits[("normal", "exclusive")]["wait"]["p50_s"] == 1800.0
    assert splits[("owner", "exclusive")]["run"]["p90_s"] == 1800.0


def test_batch_column_ready_and_empty_day() -> None:
    r = gate_stats.compute(_hist(), _ledger(), "2026-11-09")
    assert r["gates"]["red_batch_rate"] is None and r["gates"]["batch_gates"] == 0
    empty = gate_stats.compute([], [], "2026-11-09")
    assert empty["overall"]["tickets"] == 0
    assert empty["first_try"]["first_try_pass_rate"] is None
    assert empty["flakes"]["top_flaky"] == []
    assert "—" in gate_stats.render_markdown(empty)


def test_cli_json_and_markdown(tmp_path: Path) -> None:
    hist, led = tmp_path / "h.jsonl", tmp_path / "l.jsonl"
    hist.write_text("\n".join(json.dumps(r) for r in _hist()) + "\n")
    led.write_text("\n".join(json.dumps(r) for r in _ledger()) + "\n")
    out = subprocess.run([sys.executable, str(SCRIPT), "--day", "2026-11-09", "--json",
                          "--history", str(hist), "--ledger", str(led), "--understanding", str(tmp_path / "none.json")],
                         capture_output=True, text=True)
    assert out.returncode == 0, out.stderr
    assert json.loads(out.stdout)["day"] == "2026-11-09"
    md = subprocess.run([sys.executable, str(SCRIPT), "--day", "2026-11-09", "--markdown",
                         "--history", str(hist), "--ledger", str(led), "--understanding", str(tmp_path / "none.json")],
                        capture_output=True, text=True)
    assert md.returncode == 0, md.stderr
    assert "Top flaky steps" in md.stdout and "Red-batch rate" in md.stdout


def test_timing_range_carries_denominators_and_missing_data() -> None:
    ledger = _ledger()
    for row in ledger:
        row.setdefault("steps", 409)
        row.setdefault("wait_s", 12.0)
    report = gate_stats.timing(ledger, "2026-11-09", "2026-11-09", "host-a")
    assert report["host"] == "host-a" and report["gates"] > 0
    assert sum(b["runs"] for b in report["by_size"]) == report["gates"]
    assert report["local_preflight_waivers"]["of"] == 0  # historical rows
    assert any("farm" in item for item in report["missing"])
    text = gate_stats.render_timing(report)
    assert "host-a" in text and "What this can't see" in text


def test_a_zero_page_beside_ledger_rows_refuses(tmp_path: Path) -> None:
    ledger = tmp_path / "ledger.jsonl"
    ledger.write_text("\n".join(json.dumps(r) for r in _ledger()))
    with pytest.raises(SystemExit) as caught:
        gate_stats.main(["--day", "2026-11-09", "--history", str(tmp_path / "none"),
                         "--ledger", str(ledger), "--understanding", str(tmp_path / "none.json")])
    assert caught.value.code == 1


def test_timing_populations_and_refusals(tmp_path: Path) -> None:
    def row(kind: str, **kw: object) -> dict[str, object]:
        base: dict[str, object] = {
            "kind": kind, "verdict": "fail", "steps": 0, "wait_s": 5.0,
            "queued_utc": "2026-11-09T15:00:00Z",
            "started_utc": "2026-11-09T15:00:00Z",
            "finished_utc": "2026-11-09T15:01:00Z",
            "failed_steps": ["a", "a"], "passed_steps": ["b"],
            "preflight": "passed", "local_preflight": "not-required"}
        base.update(kw)
        return base

    ledger = [row("gate"), row("gate", steps=409, verdict="aborted",
                                 local_preflight="skipped: --no-local-preflight x"),
              row("exclusive-rerun", rerun=False), row("exclusive-rerun", rerun=True),
              row("preflight-refused", queued_utc=None, failed_steps=["pkg"], preflight="failed")]
    report = gate_stats.timing(ledger, "2026-11-09", "2026-11-09", "h")
    assert report["populations"]["exclusive_rerun_kind"]["runs"] == 2
    assert report["reruns"] == 1 and report["exclusive_not_reruns"] == 1
    assert report["local_preflight_waivers"] == {"gates": 1, "of": 1, "rate": 1.0}
    assert report["failed_steps_executions"][0] == {"step": "a", "failed": 2, "of": 2}
    assert report["failed_steps_refusals"][0]["step"] == "pkg"
    assert report["by_size"][0]["reported_completed_steps"] == "0"
    with pytest.raises(SystemExit):
        gate_stats.main(["--range", "2026-11-09", "2026-11-09",
                         "--ledger", str(tmp_path / "none"),
                         "--understanding", str(tmp_path / "none.json")])
    # A refusals-only day publishes fine.
    only = tmp_path / "ledger.jsonl"
    only.write_text(json.dumps(ledger[-1]) + "\n")
    assert gate_stats.main(["--day", "2026-11-09", "--history", str(tmp_path / "none"),
                            "--ledger", str(only), "--output", str(tmp_path / "o.md"),
                            "--understanding", str(tmp_path / "none.json")]) == 0

    assert report["populations"]["preflight_refused"]["payload"]["n"] == 0
    assert report["populations"]["preflight_refused"]["preflight_phase"]["n"] == 1


def test_journal_steps_carry_their_denominator(tmp_path: Path) -> None:
    import gzip
    with gzip.open(tmp_path / "run-1.jsonl.gz", "wt") as handle:
        for event in ({"event": "step_end", "step": "a", "wall_elapsed_s": "10", "ts": "100"},
                      {"event": "step_end", "step": "g.j", "wall_elapsed_s": "999", "ts": "101"},
                      {"event": "step_end", "step": "z", "wall_elapsed_s": "5", "ts": "160"}):
            handle.write(json.dumps(event) + "\n")
    (tmp_path / "bad.jsonl.gz").write_bytes(b"\x1f\x8b truncated")
    live = tmp_path / "logs"
    live.mkdir()
    (live / "journal.jsonl").write_text(json.dumps(
        {"event": "step_end", "step": "a", "wall_elapsed_s": "20", "ts": "50"}) + "\n")
    gates = [{"run_id": "run-1", "passed_steps": ["a", "z"]},
             {"run_id": "bad", "passed_steps": ["a"]},
             {"run_id": "live", "log_path": str(live), "passed_steps": ["a"]},
             {"run_id": "old"}]
    result = gate_stats.journal_steps(tmp_path, gates)
    assert result["runs_with_journals"] == 2 and result["of_gates"] == 3
    assert result["damaged_journals"] == 1
    assert {x["step"] for x in result["slowest_median"]} == {"a", "z"}
    assert {x["step"]: x["solo"]["sum_s"] for x in result["solo_time"]} == {
        "a": 30.0, "z": 5.0}


def test_concurrency_counts_overlapping_payloads() -> None:
    rows = [{"started_utc": "2026-11-09T15:00:00Z", "finished_utc": "2026-11-09T15:02:00Z"},
            {"started_utc": "2026-11-09T15:01:00Z", "finished_utc": "2026-11-09T15:03:00Z"},
            {"started_utc": None, "finished_utc": None}]
    result = gate_stats._concurrency(rows)
    assert result["intervals"] == 2 and result["peak"] == 2
    assert result["seconds_at_depth"] == {"1": 120.0, "2": 60.0}


def test_toolchains_group_by_versions() -> None:
    ledger = _ledger()
    for row in ledger:
        row["toolchain"] = {"python": "3.12.0", "mypy": "1.18.2", "cargo": None}
    report = gate_stats.timing(ledger, "2026-11-09", "2026-11-09", "h")
    assert report["gates_without_toolchain"] == 0
    assert report["toolchains"][0]["versions"] == {
        "cargo": None, "mypy": "1.18.2", "python": "3.12.0"}


def test_local_validate_runs_join_the_report() -> None:
    local = [{"started_utc": "2026-11-09T15:00:00Z", "duration_s": 60.0,
              "verdict": "failed", "planned_steps": 42, "failed_steps": ["a"]}]
    report = gate_stats.timing(_ledger(), "2026-11-09", "2026-11-09", "h",
                               local=local)
    assert report["local_validate"]["runs"] == 1
    assert report["local_validate"]["verdicts"] == {"failed": 1}


def test_solo_sweep_distinguishes_overlap(tmp_path: Path) -> None:
    live = tmp_path / "logs"
    live.mkdir()
    events = [{"event": "step_end", "step": "a", "wall_elapsed_s": "100", "ts": "100", "ok": True},
              {"event": "step_end", "step": "b", "wall_elapsed_s": "60", "ts": "110", "ok": False}]
    (live / "journal.jsonl").write_text("\n".join(json.dumps(e) for e in events))
    result = gate_stats.journal_steps(tmp_path, [
        {"run_id": "r", "log_path": str(live), "passed_steps": ["a", "b", "missing"]}])
    # Incomplete: wall kept, solo skipped.
    assert result["incomplete_journals"] == 1 and result["solo_time"] == []
    result = gate_stats.journal_steps(tmp_path, [
        {"run_id": "r", "log_path": str(live), "passed_steps": ["a", "b"]}])
    solo = {x["step"]: x["solo"]["sum_s"] for x in result["solo_time"]}
    assert solo == {"a": 50.0, "b": 10.0}


def test_target_bytes_appear_in_markdown() -> None:
    ledger = _ledger()
    for row in ledger:
        row["target_bytes_before"] = 10 * 2**30
        row["target_bytes_after"] = 7 * 2**30
    report = gate_stats.timing(ledger, "2026-11-09", "2026-11-09", "h")
    assert report["target"]["gates"]["before_prune_gib"]["p50_s"] == 10.0
    assert "before pruning" in gate_stats.render_timing(report)


def _pruned(day: str, hour: int, checkout: str | None, before: object,
            after: object, *, kind: str = "gate", hours: int = 1,
            **kw: object) -> dict[str, object]:
    return {"kind": kind, "verdict": "pass", "checkout": checkout, **kw,
            "queued_utc": _utc(day, hour), "started_utc": _utc(day, hour),
            "finished_utc": _utc(day, hour + hours),
            "target_bytes_before": before * 2**30 if type(before) is int else before,
            "target_bytes_after": after * 2**30 if type(after) is int else after}


def test_target_growth_pairs_consecutive_runs_in_one_checkout() -> None:
    ledger = [
        # Yesterday's prune is the first in-range run's predecessor, and
        # the rerun between two gates is a link, not something to skip.
        # The nested phase sits wholly inside the later gate.
        _pruned("2026-11-08", 20, "/a", 10, 7),
        _pruned("2026-11-09", 8, "/a", 9, 9),                       # gate +2
        _pruned("2026-11-09", 10, "/a", 10, 6, kind="exclusive-rerun"),  # rerun +1
        _pruned("2026-11-09", 12, "/a", 5, 5, hours=3),             # gate -1
        _pruned("2026-11-09", 13, "/a", None, None,
                kind="exclusive-rerun", nested_phase=True),
        _pruned("2026-11-09", 8, "/b", 30, 30),       # alone: a first run
        _pruned("2026-11-09", 14, None, 10, 10),      # older rows name no checkout
        _pruned("2026-11-09", 16, "/d", True, 10),    # a bool isn't a byte count
        _pruned("2026-08-01", 8, "/e", 10**400, 10),  # nor is this, out of range
    ]
    report = gate_stats.timing(ledger, "2026-11-09", "2026-11-09", "h")
    growth = report["target_growth"]
    # The chain runs through the rerun, but populations stay separate:
    # pooling them lets reruns hide what gates grow.
    assert growth["by_later_kind"]["gates"] == {
        "n": 2, "p50_gib": 0.5, "p90_gib": 2.0, "max_gib": 2.0}
    assert growth["by_later_kind"]["exclusive_rerun_kind"]["n"] == 1
    assert growth["pairs"] == 3 and growth["spoiled_pairs"] == 0
    assert growth["first_runs_in_checkout"] == 1
    assert growth["eligible_runs_in_range"] == (
        growth["pairs"] + growth["spoiled_pairs"] + growth["first_runs_in_checkout"])
    assert growth["unmeasured_runs_in_range"] == 2
    assert growth["nested_runs_in_range"] == 1
    assert growth["eligible_checkouts"] == 2 and growth["paired_checkouts"] == 1
    assert json.loads(json.dumps(report))["target_growth"] == growth
    lines = [x for x in gate_stats.render_timing(report).splitlines()
             if x.startswith("Target growth")]
    assert len(lines) == 3 and "(gates," in lines[0] and "payload" in lines[0]
    assert "-0.0" not in " ".join(lines)


def test_target_growth_spoils_pairs_another_run_touches() -> None:
    # Adjacency isn't the guard. A third run can span a pair, an
    # unmeasured run can sit where the pair would bridge, and a
    # refusal's preflight can build things between two measured runs.
    cases = {
        "spanning": [_pruned("2026-11-09", 8, "/a", 30, 30, hours=4),
                     _pruned("2026-11-09", 9, "/a", 10, 10),
                     _pruned("2026-11-09", 11, "/a", 14, 14)],
        "unmeasured bridge": [_pruned("2026-11-09", 6, "/a", 10, 10),
                              _pruned("2026-11-09", 8, "/a", None, None),
                              _pruned("2026-11-09", 10, "/a", 25, 25)],
        "refusal between": [_pruned("2026-11-09", 6, "/a", 10, 10),
                            _pruned("2026-11-09", 8, "/a", None, None,
                                    kind="preflight-refused"),
                            _pruned("2026-11-09", 10, "/a", 25, 25)],
        "inverted between": [_pruned("2026-11-09", 6, "/a", 10, 10),
                             _pruned("2026-11-09", 9, "/a", 99, 99, hours=-1),
                             _pruned("2026-11-09", 10, "/a", 25, 25)],
    }
    for name, ledger in cases.items():
        growth = gate_stats.timing(ledger, "2026-11-09", "2026-11-09", "h")["target_growth"]
        assert growth["pairs"] == 0, name
        assert growth["spoiled_pairs"] >= 1, name
        assert growth["eligible_runs_in_range"] == (
            growth["pairs"] + growth["spoiled_pairs"]
            + growth["first_runs_in_checkout"]), name


def test_target_growth_gap_span_and_boundary_touchers() -> None:
    tiny = int(9.96 * 2**30)
    ledger = [
        # A direct touch, plus a run starting exactly at the later
        # finish: clean for payloads, and the caveat names the prune.
        _pruned("2026-11-09", 6, "/t", 10, 10),
        {**_pruned("2026-11-09", 7, "/t", 10, 10), "target_bytes_before": tiny},  # gap 0
        _pruned("2026-11-09", 8, "/t", None, None),
        _pruned("2026-11-09", 6, "/u", 10, 10),
        _pruned("2026-11-09", 8, "/u", 12, 12),            # gap 1h
        _pruned("2026-08-01", 8, "/v", 10, 10),
        _pruned("2026-11-09", 8, "/v", 12, 12),            # gap ~100 days
    ]
    report = gate_stats.timing(ledger, "2026-11-09", "2026-11-09", "h")
    growth = report["target_growth"]
    assert growth["pairs"] == 3 and growth["spoiled_pairs"] == 0
    gap = growth["gap_s"]
    assert gap["min_s"] == 0 and gap["p50_s"] == 3600 and gap["max_s"] > 90 * 86400
    assert "sum_s" not in gap
    # A lone tiny negative would render -0.0 without the formatter fix.
    lone = gate_stats.timing(ledger[:2], "2026-11-09", "2026-11-09", "h")
    assert "-0.0" not in gate_stats.render_timing(lone)


FIXTURES = Path(__file__).resolve().parents[2] / "cross" / "understanding_report"


def test_the_understanding_section_matches_the_shared_fixture() -> None:
    """Rust writes cross/understanding_report/export.json from a
    deterministic week (#3457) and this side draws exactly the
    checked-in section. The week holds a missing day, a
    quiet-unproven day that only extracted a pending reply and an
    empty one, a busy truncated merge, a capped and an unreported
    day, a recurring term that missed the warm-up beside one that
    reached it and still failed, citations that don't all stand, an
    unattributed old series, and a mixed run beside a provider
    change."""
    export = gate_stats.load_understanding(FIXTURES / "export.json", "2026-12-29")
    text = gate_stats.render_understanding(export)
    assert text == (FIXTURES / "section.md").read_text()
    assert "2026-12-23 — **no data**" in text
    assert text.count("**Series break.**") == 3
    assert "1 missed the warm-up and 1 reached it and still failed" in text
    assert "cited shown unread 1/3 (33.3%)" in text
    assert "citations 2/4 (50.0%) standing" in text
    assert "1 drafts too large to check" in text  # the truncated merge's (#3464)
    # Who answered, never who was configured (#3457): the fallback
    # provider breaks the series under its own name, the old records
    # say nobody can name their winner, and a no-evidence miss stands
    # where no model answered rather than under a model row.
    assert "messages_api (anthropic)/model-a" in text
    assert "pending gemini_api/model-b" in text
    assert ("summary messages_api (anthropic)/model-a · mixed "
            "(gemini_api/model-b, messages_api (anthropic)/model-a)") in text
    assert "whatever role or share a fallback held" in text
    assert "who answered each model call" not in text
    assert "unattributed (configured model-a)" in text
    assert "| no model answered | 3 |" in text
    assert "conditional on reaching the model" in text
    assert "learned hit the model discovered keeps its winner" in text
    # The break keys on a summarised population (#3457): the quiet
    # pending series sits between two summarised ones and carries no
    # break of its own, while the provider change after it still does.
    series = text.split("#### Series ")[1:]
    pending = next(one for one in series if one.startswith("3 — pending"))
    assert "**Series break.**" not in pending
    assert "no rate, because no summary stood" in pending
    after = next(one for one in series if one.startswith("4 — gemini_api"))
    assert "**Series break.**" in after
    # A messages_api winner an older record kept no dialect for reads
    # as unknown here too, never as Anthropic.
    assert gate_stats._u_winner_label(
        {"backend": "messages_api", "model": "model-a"}) == \
        "messages_api (dialect unknown)/model-a"
    assert gate_stats._u_winner_label(
        {"backend": "messages_api", "dialect": "vertex",
         "model": "model-a"}) == "messages_api (vertex)/model-a"
    # A capped or missing unknown list keeps its counts and loses
    # the sourced share, which used to print a perfect score there.
    assert "sourced 3/3 (100.0%)" not in text
    for private in ("channel-secret", "splice", "quiesce", "example.com"):
        assert private not in text
    empty = gate_stats.load_understanding(FIXTURES / "no-data.json", "2026-12-29")
    empty_text = gate_stats.render_understanding(empty)
    assert empty_text.count("**no data**") >= 7
    assert "0.0%" not in empty_text


def test_the_formatter_prints_rusts_rate_and_never_its_own() -> None:
    """A rate the counts contradict still prints as exported, which
    is the proof this code doesn't divide anything."""
    export = json.loads((FIXTURES / "export.json").read_text())
    population = export["series"][1]["populations"][0]
    assert population["rates"]["grounded_of_candidates"] == 0.2
    population["rates"]["grounded_of_candidates"] = 0.987
    population["rates"]["unknown_per_100_shown_messages"] = 3.5
    text = gate_stats.render_understanding(export)
    assert "grounded 1/5 (98.7%)" in text
    assert "(3.5 per 100 shown messages" in text


def test_a_missing_stale_or_private_export_never_becomes_numbers(tmp_path: Path) -> None:
    missing = gate_stats.load_understanding(tmp_path / "none.json", "2026-12-29")
    assert "**No data.**" in gate_stats.render_understanding(missing)
    stale = gate_stats.load_understanding(FIXTURES / "export.json", "2026-12-30")
    stale_text = gate_stats.render_understanding(stale)
    assert "**No data.**" in stale_text and "model-b" not in stale_text
    export = json.loads((FIXTURES / "export.json").read_text())
    for name, broken in (
            ("schema", {**export, "schema": "understanding-export/v9"}),
            ("private", {**export, "channel": "secret"}),
            ("terms", {**export, "series": [{**export["series"][0],
                                             "candidates": [{"term": "x"}]}]}),
            ("window", {**export, "days": 3})):
        path = tmp_path / f"{name}.json"
        path.write_text(json.dumps(broken))
        with pytest.raises(ValueError):
            gate_stats.load_understanding(path, "2026-12-29")


def test_the_daily_and_range_pages_carry_the_section(tmp_path: Path) -> None:
    hist, led = tmp_path / "h.jsonl", tmp_path / "l.jsonl"
    hist.write_text("\n".join(json.dumps(r) for r in _hist("2026-12-29")) + "\n")
    ledger = _ledger("2026-12-29")
    for row in ledger:
        row.setdefault("steps", 409)
        row.setdefault("wait_s", 12.0)
    led.write_text("\n".join(json.dumps(r) for r in ledger) + "\n")
    common = ["--history", str(hist), "--ledger", str(led),
              "--understanding", str(FIXTURES / "export.json")]
    day = subprocess.run([sys.executable, str(SCRIPT), "--day", "2026-12-29", *common],
                         capture_output=True, text=True)
    assert day.returncode == 0, day.stderr
    assert "## What Discuss understood" in day.stdout
    assert day.stdout.index("Gate success rates") < day.stdout.index("What Discuss understood")
    structured = subprocess.run(
        [sys.executable, str(SCRIPT), "--day", "2026-12-29", "--json", *common],
        capture_output=True, text=True)
    assert structured.returncode == 0, structured.stderr
    assert json.loads(structured.stdout)["understanding"]["schema"] == \
        "understanding-export/v4"
    ranged = subprocess.run(
        [sys.executable, str(SCRIPT), "--range", "2026-12-29", "2026-12-29",
         "--ledger", str(led), "--journals", str(tmp_path / "journals"),
         "--local", str(tmp_path / "local.jsonl"),
         "--understanding", str(FIXTURES / "export.json")],
        capture_output=True, text=True)
    assert ranged.returncode == 0, ranged.stderr
    assert "Gate timing" in ranged.stdout and "What Discuss understood" in ranged.stdout
