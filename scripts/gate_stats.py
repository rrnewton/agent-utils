#!/usr/bin/env python3
"""Daily gate success-rate report (#1246 gate-success-rate).

Reads two read-only sources and summarises one America/New_York day:

* the admission history (default ``/tmp/dev-agent-utils-gate-admission/history.jsonl``,
  override with ``--history`` or ``$GATE_STATS_HISTORY``): one line per finished
  ticket with ``class`` (shared/exclusive), ``priority``, ``queued_at``,
  ``wait_s`` and ``run_s``;
* the durable gate ledger (default ``~/.local/state/agent-utils/gate-ledger.jsonl``,
  override with ``--ledger`` or ``$GATE_LEDGER``): one line per finished run
  with ``head_sha``, ``kind`` (gate / exclusive-rerun / preflight-refused),
  ``preflight``, ``verdict`` and ``failed_steps``.

Definitions (kept stable so days are comparable):

* Day assignment is by queued time in America/New_York (history ``queued_at``;
  ledger ``queued_utc``, falling back to ``started_utc``).
* Tier is ``owner`` when ``priority == "owner"``, else ``normal``.
* First-try pass: for each ``head_sha``, its first full gate (``kind=gate``,
  aborted gates excluded) in the whole ledger; green means that first gate's
  verdict is ``pass``. A head is counted on the day of that first gate.
* Flake: a step in a full gate's ``failed_steps`` where the same head later
  has a passing solo rerun (``kind=exclusive-rerun``, ``rerun_passed`` true).
  Since #3246 this uses rerun flags and named passed steps where the
  ledger carries them, with the old proxy counted as inferred — a
  definition change, so regenerated pages can differ from published ones.
* Red gate: a full gate whose verdict is ``fail`` (``partial`` is counted
  separately and is not green). Red-batch rate is null until batching writes
  batch records; the column is kept ready.
* Percentiles: p50 is the median; p90 is nearest-rank.

The page also carries what Daily Discuss understood (#3457
understanding-metric-report), formatted from the aggregate
``vibe-talk understanding-report --json`` exported and never
recomputed here. Write that export first, ending on the report's
own day, because a stale one reads as a visible gap rather than
lending last week's numbers to today:

    vibe-talk understanding-report --days 7 --day 2026-11-09 --json STATE_DIR \\
        > ~/.local/state/agent-utils/understanding-export.json

That default path is where this tool looks, beside ``--understanding``
and ``$GATE_STATS_UNDERSTANDING``. No export, or a day no Daily run
ended on, is no data in the section and never a zero.

Usage:
    python3 scripts/gate_stats.py --day 2026-11-09
    python3 scripts/gate_stats.py --range 2026-11-01 2026-11-09
    python3 scripts/gate_stats.py --day 2026-11-09 --json
    python3 scripts/gate_stats.py --day 2026-11-09 --markdown --output /tmp/report.md
"""

from __future__ import annotations

import argparse
import gzip
import json
import math
import os
import platform
import statistics
import sys
import zlib
from collections import Counter, defaultdict
from datetime import datetime, time, timedelta
from pathlib import Path
from typing import Callable, Optional, TypedDict
from zoneinfo import ZoneInfo

ET = ZoneInfo("America/New_York")
LEGACY_DIR = Path("/tmp/dev-agent-utils-gate-admission")
DEFAULT_DIR = Path("~/.local/state/agent-utils/gate-admission")


def default_history() -> str:
    """Where gate.py writes admission history; the reader follows it."""
    configured = os.environ.get("GATE_ADMISSION_DIR")
    if configured:
        return str(Path(configured) / "history.jsonl")
    if LEGACY_DIR.is_dir() and not LEGACY_DIR.is_symlink():
        return str(LEGACY_DIR / "history.jsonl")
    return str(DEFAULT_DIR.expanduser() / "history.jsonl")
DEFAULT_LEDGER = "~/.local/state/agent-utils/gate-ledger.jsonl"
Row = dict[str, object]
InDay = Callable[[Optional[float]], bool]


class Dist(TypedDict):
    n: int
    p50_s: float | None
    p90_s: float | None
    sum_s: float


Split = TypedDict("Split", {"tier": str, "class": str, "tickets": int, "wait": Dist,
                            "run": Dist, "red_tickets": int, "red_rate": Optional[float]})


class Overall(TypedDict):
    tickets: int
    shared_tickets: int
    exclusive_tickets: int
    wait: Dist
    run: Dist
    gates_per_hour: float
    exclusive_host_hours: float


GatesBlock = TypedDict("GatesBlock", {"full_gates": int, "pass": int, "fail": int, "partial": int,
                                      "red_gate_rate": Optional[float], "batch_gates": int,
                                      "red_batch_rate": Optional[float]})


class TierHeads(TypedDict):
    tier: str
    heads: int
    first_try_pass: int
    first_try_pass_rate: float | None


class FirstTry(TypedDict):
    heads: int
    first_try_pass: int
    first_try_pass_rate: float | None
    by_tier: list[TierHeads]


class FlakeStep(TypedDict):
    step: str
    failed: int
    flaky: int
    flake_rate: float | None
    heads: int


class Flakes(TypedDict):
    failed_step_instances: int
    flaky_step_instances: int
    inferred: int
    flake_rate: float | None
    per_step: list[FlakeStep]
    top_flaky: list[FlakeStep]


class Sources(TypedDict):
    history_records: int
    history_records_day: int
    ledger_records: int
    ledger_records_day: int


class Report(TypedDict):
    day: str
    timezone: str
    sources: Sources
    overall: Overall
    splits: list[Split]
    gates: GatesBlock
    first_try: FirstTry
    flakes: Flakes
    understanding: dict[str, object]
    notes: list[str]


class FlakeAcc(TypedDict):
    step: str
    failed: int
    flaky: int
    heads: set[str]



MALFORMED = 0


def load_jsonl(path: Path) -> list[Row]:
    """JSON-lines records, counting what it had to skip."""
    global MALFORMED
    if not path.exists():
        return []
    rows: list[Row] = []
    for line in path.read_text(errors="replace").splitlines():
        if not line.strip():
            continue
        try:
            row = json.loads(line)
        except json.JSONDecodeError:
            MALFORMED += 1
            continue
        if isinstance(row, dict):
            rows.append(row)
        else:
            MALFORMED += 1
    return rows


def tier_of(row: Row) -> str:
    return "owner" if row.get("priority") == "owner" else "normal"


def ledger_class(row: Row) -> str | None:
    kind = row.get("kind")
    if kind == "gate":
        return "shared"
    if kind == "exclusive-rerun":
        return "exclusive"
    return None


def parse_iso(value: object) -> float | None:
    if not isinstance(value, str) or not value:
        return None
    try:
        return datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()
    except ValueError:
        return None


def ledger_queued_ts(row: Row) -> float | None:
    return parse_iso(row.get("queued_utc")) or parse_iso(row.get("started_utc"))


def day_window(day: str) -> tuple[float, float]:
    start = datetime.combine(datetime.strptime(day, "%Y-%m-%d").date(), time.min, tzinfo=ET)
    return start.timestamp(), (start + timedelta(days=1)).timestamp()


def percentile(values: list[float], q: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    if q <= 0.5:
        return float(statistics.median(ordered))
    rank = max(1, math.ceil(q * len(ordered)))
    return float(ordered[rank - 1])


def dist(values: list[float]) -> Dist:
    clean = [float(v) for v in values if math.isfinite(float(v))]
    return {
        "n": len(clean),
        "p50_s": percentile(clean, 0.5),
        "p90_s": percentile(clean, 0.9),
        "sum_s": round(sum(clean), 1) if clean else 0.0,
    }


def rate(part: int, whole: int) -> float | None:
    return round(part / whole, 4) if whole else None


def compute(history: list[Row], ledger: list[Row], day: str) -> Report:
    start, end = day_window(day)

    def in_day(ts: float | None) -> bool:
        return ts is not None and start <= ts < end

    hist_day = [r for r in history if in_day(_as_float(r.get("queued_at")))]
    # Splits by tier x class, from history (the only source with wait/run for all).
    splits: list[Split] = []
    for tier in ("owner", "normal"):
        for cls in ("shared", "exclusive"):
            rows = [r for r in hist_day if tier_of(r) == tier and r.get("class") == cls]
            red = sum(1 for r in rows if _as_float(r.get("exit_code")) not in (None, 0.0))
            splits.append({
                "tier": tier, "class": cls, "tickets": len(rows),
                "wait": dist(_nums(rows, "wait_s")), "run": dist(_nums(rows, "run_s")),
                "red_tickets": red, "red_rate": rate(red, len(rows)),
            })

    exclusive_run_s = sum(_nums([r for r in hist_day if r.get("class") == "exclusive"], "run_s"))
    overall: Overall = {
        "tickets": len(hist_day),
        "shared_tickets": sum(1 for r in hist_day if r.get("class") == "shared"),
        "exclusive_tickets": sum(1 for r in hist_day if r.get("class") == "exclusive"),
        "wait": dist(_nums(hist_day, "wait_s")), "run": dist(_nums(hist_day, "run_s")),
        "gates_per_hour": round(len(hist_day) / 24.0, 3),
        "exclusive_host_hours": round(exclusive_run_s / 3600.0, 3),
    }

    # Ledger full gates for the day (red-gate rate) and global first-try heads.
    gates_day = [r for r in ledger if ledger_class(r) == "shared"
                 and in_day(ledger_queued_ts(r)) and r.get("verdict") != "aborted"]
    verdicts = Counter(str(r.get("verdict")) for r in gates_day)
    gates_block: GatesBlock = {
        "full_gates": len(gates_day),
        "pass": verdicts.get("pass", 0), "fail": verdicts.get("fail", 0),
        "partial": verdicts.get("partial", 0),
        "red_gate_rate": rate(verdicts.get("fail", 0), len(gates_day)),
        "batch_gates": 0, "red_batch_rate": None,
    }

    first_try = _first_try(ledger, in_day)
    flakes = _flakes(ledger, in_day)

    notes = [
        "Day is by queued time in America/New_York.",
        "Flakes use named passed steps where reruns carry them; historical rows without them stay a proxy, counted as inferred.",
        "Red-batch rate is null until batching writes batch records; the column is kept ready.",
        "Aborted full gates are excluded from first-try and red-gate rates.",
    ]
    if day == datetime.now(ET).strftime("%Y-%m-%d"):
        notes.insert(0, "This ET day is still in progress; counts are partial until the day ends.")
    return {
        "day": day, "timezone": "America/New_York",
        "sources": {"history_records": len(history), "history_records_day": len(hist_day),
                    "ledger_records": len(ledger),
                    "ledger_records_day": sum(1 for r in ledger if in_day(ledger_queued_ts(r)))},
        "overall": overall, "splits": splits, "gates": gates_block,
        "first_try": first_try, "flakes": flakes,
        "understanding": {"status": "no_data",
                          "reason": "no export was supplied"},
        "notes": notes,
    }


def _first_try(ledger: list[Row], in_day: InDay) -> FirstTry:
    gates = [r for r in ledger if ledger_class(r) == "shared"
             and r.get("verdict") != "aborted" and r.get("head_sha")]
    gates.sort(key=lambda r: parse_iso(r.get("started_utc")) or parse_iso(r.get("finished_utc")) or 0.0)
    first_by_head: dict[str, Row] = {}
    for row in gates:
        first_by_head.setdefault(str(row["head_sha"]), row)
    todays = [r for r in first_by_head.values() if in_day(ledger_queued_ts(r))]
    by_tier: list[TierHeads] = []
    for tier in ("owner", "normal"):
        rows = [r for r in todays if tier_of(r) == tier]
        passed = sum(1 for r in rows if r.get("verdict") == "pass")
        by_tier.append({"tier": tier, "heads": len(rows), "first_try_pass": passed,
                        "first_try_pass_rate": rate(passed, len(rows))})
    passed = sum(1 for r in todays if r.get("verdict") == "pass")
    return {"heads": len(todays), "first_try_pass": passed,
            "first_try_pass_rate": rate(passed, len(todays)), "by_tier": by_tier}


def _flakes(ledger: list[Row], in_day: InDay) -> Flakes:
    # Exact where the ledger allows it (#3246): rerun=False isn't a
    # rerun, and a rerun naming passed_steps credits only those. The
    # proxy remains for reruns that don't name steps, counted
    # separately in the range report. Reruns are searched after the
    # range too, since a cohort's reruns happen after its gates.
    reruns: dict[str, list[tuple[float, set[str] | None]]] = defaultdict(list)
    for row in ledger:
        if ledger_class(row) != "exclusive" or not row.get("head_sha") \
                or row.get("rerun_passed") is not True or row.get("nested_phase") is True:
            continue
        ts = parse_iso(row.get("finished_utc")) or parse_iso(row.get("started_utc"))
        if ts is None:
            continue
        named = row.get("passed_steps")
        reruns[str(row["head_sha"])].append((
            ts, {x for x in named if isinstance(x, str)}
            if isinstance(named, list) else None))
    per_step: dict[str, FlakeAcc] = {}
    failed_total = flaky_total = inferred = 0
    for row in ledger:
        if ledger_class(row) != "shared" or not in_day(ledger_queued_ts(row)):
            continue
        steps = row.get("failed_steps")
        if not isinstance(steps, list) or not steps:
            continue
        gate_ts = parse_iso(row.get("finished_utc")) or parse_iso(row.get("started_utc")) or 0.0
        head = str(row.get("head_sha") or "")
        for step in {str(x) for x in steps}:
            entry = per_step.setdefault(step, {"step": step, "failed": 0, "flaky": 0, "heads": set()})
            entry["failed"] += 1
            failed_total += 1
            exact = any(ts >= gate_ts and named is not None and step in named
                        for ts, named in reruns.get(head, []))
            proxy = not exact and any(
                ts >= gate_ts and named is None for ts, named in reruns.get(head, []))
            if exact or proxy:
                entry["flaky"] += 1
                entry["heads"].add(head)
                flaky_total += 1
                inferred += proxy
    rows: list[FlakeStep] = [
        {"step": e["step"], "failed": e["failed"], "flaky": e["flaky"],
         "flake_rate": rate(e["flaky"], e["failed"]), "heads": len(e["heads"])}
        for e in per_step.values()]
    rows.sort(key=lambda r: (-r["flaky"], -r["failed"], r["step"]))
    return {"failed_step_instances": failed_total, "flaky_step_instances": flaky_total,
            "inferred": inferred,
            "flake_rate": rate(flaky_total, failed_total),
            "per_step": sorted(rows, key=lambda r: r["step"]),
            "top_flaky": [r for r in rows if r["flaky"]][:10]}


def _as_float(value: object) -> float | None:
    try:
        return float(str(value)) if value is not None else None
    except (TypeError, ValueError):
        return None


def _is_num(value: object) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def _nums(rows: list[Row], key: str) -> list[float]:
    out: list[float] = []
    for row in rows:
        value = row.get(key)
        # float(10**400) raises, and ordinary JSON parses it fine.
        if _is_num(value) and not (type(value) is int and abs(value) >= 2**63):
            out.append(float(value))  # type: ignore[arg-type]
    return out


def _fmt(value: object, suffix: str = "") -> str:
    if value is None:
        return "—"
    if isinstance(value, float):
        text = f"{value:.1f}" if abs(value) < 100 else f"{value:.0f}"
        return ("0.0" if "." in text else "0") + suffix if float(text) == 0 else text + suffix
    return f"{value}{suffix}"


def _pct(value: float | None) -> str:
    return "—" if value is None else f"{100 * value:.1f}%"


def render_markdown(report: Report) -> str:
    day = report["day"]
    o, g, f, ft = report["overall"], report["gates"], report["flakes"], report["first_try"]
    lines = [
        f"# Gate success rates — {day} (ET)",
        "",
        f"Daily gate report for {day} in America/New_York, from the admission history and the durable gate ledger (read-only). Generated by `scripts/gate_stats.py --day {day}`.",
        "",
        "## Summary",
        "",
        "| Metric | Value |",
        "|---|---:|",
        f"| Tickets queued | {o['tickets']} ({o['shared_tickets']} shared, {o['exclusive_tickets']} exclusive) |",
        f"| Gates per hour | {o['gates_per_hour']} |",
        f"| Exclusive host-hours | {o['exclusive_host_hours']} |",
        f"| Wait p50 / p90 | {_fmt(o['wait']['p50_s'], 's')} / {_fmt(o['wait']['p90_s'], 's')} |",
        f"| Run p50 / p90 | {_fmt(o['run']['p50_s'], 's')} / {_fmt(o['run']['p90_s'], 's')} |",
        f"| Full gates (ledger) | {g['full_gates']} (pass {g['pass']}, fail {g['fail']}, partial {g['partial']}) |",
        f"| Red-gate rate | {_pct(g['red_gate_rate'])} |",
        f"| Red-batch rate | {_pct(g['red_batch_rate'])} |",
        f"| First-try pass rate per head | {_pct(ft['first_try_pass_rate'])} ({ft['first_try_pass']}/{ft['heads']} heads) |",
        f"| Flake rate (failed steps later rerun-passed) | {_pct(f['flake_rate'])} ({f['flaky_step_instances']}/{f['failed_step_instances']} step instances) |",
        "",
        "## By tier and class (admission history)",
        "",
        "| Tier | Class | Tickets | Wait p50 | Wait p90 | Run p50 | Run p90 | Red rate |",
        "|---|---|---:|---:|---:|---:|---:|---:|",
    ]
    for s in report["splits"]:
        lines.append(
            f"| {s['tier']} | {s['class']} | {s['tickets']} | {_fmt(s['wait']['p50_s'], 's')} | "
            f"{_fmt(s['wait']['p90_s'], 's')} | {_fmt(s['run']['p50_s'], 's')} | {_fmt(s['run']['p90_s'], 's')} | {_pct(s['red_rate'])} |")
    lines += [
        "",
        "## First-try pass per head (ledger)",
        "",
        "| Tier | Heads | First-try pass | Rate |",
        "|---|---:|---:|---:|",
    ]
    for ft_row in ft["by_tier"]:
        lines.append(f"| {ft_row['tier']} | {ft_row['heads']} | {ft_row['first_try_pass']} | {_pct(ft_row['first_try_pass_rate'])} |")
    lines += [
        "",
        "## Top flaky steps",
        "",
        "| Step | Failed | Later rerun-passed | Flake rate | Heads |",
        "|---|---:|---:|---:|---:|",
    ]
    if f["top_flaky"]:
        for flake_row in f["top_flaky"]:
            lines.append(f"| `{flake_row['step']}` | {flake_row['failed']} | {flake_row['flaky']} | {_pct(flake_row['flake_rate'])} | {flake_row['heads']} |")
    else:
        lines.append("| — | 0 | 0 | — | 0 |")
    lines += ["", render_understanding(report["understanding"]).rstrip(), ""]
    lines += ["## Notes", ""]
    lines += [f"- {note}" for note in report["notes"]]
    lines.append("- Batching does not write batch records yet, so the red-batch column stays empty until it does.")
    lines.append("")
    return "\n".join(lines)


def journal_steps(directory: Path, gates: list[Row]) -> dict[str, object]:
    """Per-step wall and solo time from the journals that exist (#3246).

    Recent runs keep theirs under gate-logs and only pruned ones reach
    the archive, so the reader tries the row's log_path first and falls
    through when that copy is damaged or incomplete. Nested dagrun runs
    append fixture events to the same file, which is why each journal
    is filtered to the steps its ledger row names; a historical row
    without passed_steps can't be filtered honestly and doesn't count.
    Solo time comes from sweeping step intervals, because a slow step
    nobody waits for costs cores while one running alone costs the lane
    its wall clock, wherever it sits in the run.
    """
    durations: dict[str, list[float]] = defaultdict(list)
    failed: Counter[str] = Counter()
    solo: dict[str, list[float]] = defaultdict(list)
    runs = damaged = incomplete = eligible = solo_runs = 0
    present: Counter[str] = Counter()
    seen: set[str] = set()
    for row in gates:
        if not isinstance(row.get("passed_steps"), list):
            continue
        run_id = str(row.get("run_id") or "")
        if run_id and run_id in seen:
            continue
        seen.add(run_id)
        eligible += 1
        named: set[str] = set()
        for key in ("passed_steps", "failed_steps", "incomplete_steps"):
            raw = row.get(key)
            if isinstance(raw, list):
                named |= {x for x in raw if isinstance(x, str)}
        candidates = []
        if isinstance(row.get("log_path"), str):
            candidates.append(Path(str(row["log_path"])) / "journal.jsonl")
        if run_id:
            candidates.append(directory / f"{run_id}.jsonl.gz")
        buffered: list[tuple[str, float, float | None, bool]] = []
        for path in candidates:
            if not path.is_file():
                continue
            attempt: list[tuple[str, float, float | None, bool]] = []
            try:
                opener = gzip.open if path.suffix == ".gz" else open
                with opener(path, "rt", errors="replace") as handle:
                    for line in handle:
                        try:
                            event = json.loads(line)
                        except json.JSONDecodeError:
                            continue
                        if not isinstance(event, dict) \
                                or event.get("event") != "step_end":
                            continue
                        step = event.get("step")
                        wall = _as_float(event.get("wall_elapsed_s"))
                        if isinstance(step, str) and step in named \
                                and wall is not None and math.isfinite(wall) \
                                and wall >= 0:
                            ts = _as_float(event.get("ts"))
                            attempt.append((step, wall,
                                            ts if ts is not None
                                            and math.isfinite(ts) else None,
                                            event.get("ok") is True))
            except (OSError, EOFError, zlib.error):
                damaged += 1
                continue
            if attempt and not buffered:
                buffered = attempt
            if {x[0] for x in attempt} >= named:
                buffered = attempt
                break
        if not buffered:
            continue
        complete = {x[0] for x in buffered} >= named
        if not complete:
            incomplete += 1
        runs += 1
        intervals: list[tuple[float, float, str]] = []
        for step, wall, ts, ok in buffered:
            durations[step].append(wall)
            if not ok:
                failed[step] += 1
            if ts is not None:
                intervals.append((ts - wall, ts, step))
        if not complete or any(ts is None for _s, _w, ts, _ok in buffered):
            continue
        present.update({x[0] for x in buffered})
        solo_runs += 1
        events = sorted({x for begin, finish, _s in intervals
                           for x in (begin, finish)})
        per_run: dict[str, float] = {}
        for begin, finish in zip(events, events[1:]):
            active = {s for a, b, s in intervals if a <= begin and finish <= b}
            if len(active) == 1:
                step = next(iter(active))
                per_run[step] = per_run.get(step, 0.0) + finish - begin
        for step, seconds in per_run.items():
            if seconds:
                solo[step].append(seconds)
    def table(key: Callable[[dict[str, object]], float]) -> list[dict[str, object]]:
        rows = [{"step": s, "executions": len(v), "failed": failed[s],
                 "wall": dist(v)} for s, v in durations.items()]
        return sorted(rows, key=key)[:15]
    return {"runs_with_journals": runs, "of_gates": eligible,
            "damaged_journals": damaged, "incomplete_journals": incomplete,
            "slowest_median": table(
                lambda x: -(x["wall"]["p50_s"] or 0.0)),  # type: ignore[index]
            "most_total_time": table(lambda x: -x["wall"]["sum_s"]),  # type: ignore[index]
            "by_namespace": [
                {"namespace": name, "steps": len(steps),
                 "executions": sum(len(v) for v in steps.values()),
                 "wall": dist([x for v in steps.values() for x in v])}
                for name, steps in sorted(
                    {name: {s: v for s, v in durations.items()
                            if s.split(".")[0] == name}
                     for name in {s.split(".")[0] for s in durations}}.items(),
                    key=lambda kv: -sum(sum(v) for v in kv[1].values()))],
            "solo_runs": solo_runs,
            "solo_time": [{"step": step, "runs": len(values), "of": solo_runs,
                           "present": present[step],
                           "solo": dist(values)}
                          for step, values in sorted(
                              solo.items(), key=lambda kv: -sum(kv[1]))[:15]]}


def timing(ledger: list[Row], first: str, last: str, host: str,
           journals: Path | None = None,
           local: list[Row] | None = None) -> dict[str, object]:
    """Timing over a range, from the ledger and its journals (#3246).

    Populations stay separate, because exclusive rows carry almost as
    much queue wait as gates do. Duration is payload time and wait is
    enqueue to admission; the report says what neither covers rather
    than letting a reader sum them into a gate time nobody recorded.
    """
    start, _ = day_window(first)
    _, end = day_window(last)

    def inside(row: Row) -> bool:
        ts = ledger_queued_ts(row)
        return ts is not None and start <= ts < end

    rows = [r for r in ledger if inside(r)]
    gates = [r for r in rows if r.get("kind") == "gate"]
    exclusive = [r for r in rows if r.get("kind") == "exclusive-rerun"]
    refused = [r for r in rows if r.get("kind") == "preflight-refused"]

    def duration(row: Row) -> float | None:
        begin, finish = parse_iso(row.get("started_utc")), parse_iso(row.get("finished_utc"))
        return finish - begin if begin is not None and finish is not None \
            and finish >= begin else None

    def population(chosen: list[Row], *, payload: bool = True) -> dict[str, object]:
        return {"runs": len(chosen),
                "payload": dist([d for r in chosen if (d := duration(r)) is not None])
                if payload else dist([]),
                "queue_wait": dist(_nums(chosen, "wait_s")),
                "defer_wait_mixed": dist(_nums(chosen, "defer_wait_s")),
                "memory_wait_mixed": dist(_nums(chosen, "memory_wait_s")),
                "verdicts": dict(Counter(str(r.get("verdict")) for r in chosen))}

    def steps_of(row: Row) -> int | None:
        n = row.get("steps")
        return n if isinstance(n, int) and not isinstance(n, bool) and n >= 0 else None

    buckets: list[dict[str, object]] = []
    for label, chosen in (
            ("0", [r for r in gates if steps_of(r) == 0]),
            *[(label, [r for r in gates if (n := steps_of(r)) is not None
                       and low <= n <= high])
              for label, low, high in (("1-50", 1, 50), ("51-150", 51, 150),
                                       ("151-300", 151, 300), ("301+", 301, 10**18))],
            ("unknown", [r for r in gates if steps_of(r) is None])):
        if chosen or label != "unknown":
            buckets.append({"reported_completed_steps": label, **population(chosen)})
    # Execution rates only where passed_steps proves a step ran, with
    # counts deduplicated per gate; refusals get their own table.
    executed = [r for r in gates if isinstance(r.get("passed_steps"), list)]

    def step_counts(chosen: list[Row], denominator: str) -> list[dict[str, object]]:
        failed: Counter[str] = Counter()
        ran: Counter[str] = Counter()
        for row in chosen:
            raw_bad, raw_good = row.get("failed_steps"), row.get("passed_steps")
            bad = {x for x in raw_bad if isinstance(x, str)} if isinstance(raw_bad, list) else set()
            good = {x for x in raw_good if isinstance(x, str)} if isinstance(raw_good, list) else set()
            failed.update(bad)
            raw_cut = row.get("incomplete_steps")
            cut = {x for x in raw_cut if isinstance(x, str)} \
                if isinstance(raw_cut, list) else set()
            ran.update(bad | good | cut)
        return [{"step": step, "failed": count,
                 "of": ran[step] if denominator == "executions" else len(chosen)}
                for step, count in failed.most_common(15)]

    # Missing flags are historical rows, not evidence either way.
    required = [r for r in gates if isinstance(r.get("local_preflight"), str)
                and r["local_preflight"] != "not-required"]
    waivers = [r for r in required if isinstance(r.get("local_preflight"), str)
               and str(r["local_preflight"]).startswith("skipped: --no-local-preflight")]
    loads = [x for x in _nums(gates, "load1_median") if math.isfinite(x)]
    refusal_pop = population(refused, payload=False)
    refusal_pop["queue_wait"] = dist([])
    measured = [r for r in refused if r.get("waits_measured") is True]
    refusal_pop["defer_wait_mixed"] = dist(_nums(measured, "defer_wait_s"))
    refusal_pop["memory_wait_mixed"] = dist(_nums(measured, "memory_wait_s"))
    refusal_pop["preflight_phase"] = dist(
        [d for r in refused if r.get("preflight") == "failed"
         and (d := duration(r)) is not None])
    return {
        "schema": "agent-utils-gate-timing/v2",
        "host": host, "first_day": first, "last_day": last,
        "timezone": "America/New_York",
        "basis": "admitted rows by queued time, refusals by started time; "
                 "unfinished runs can't appear; concurrency counts "
                 "intervals overlapping the range, so its intervals can "
                 "exceed records queued in it, and zero-length waits aren't intervals; "
                 "target-growth pairs count by the later run, so a predecessor "
                 "can sit long before the range and the gap says how long",
        "ledger_records": len(ledger), "records_in_range": len(rows),
        "malformed_lines": MALFORMED,
        "populations": {"gates": population(gates),
                        "exclusive_rerun_kind": population(exclusive),
                        "preflight_refused": refusal_pop},
        "gates": len(gates),
        "by_size": buckets,
        "preflight": dict(Counter(str(r.get("preflight")) for r in rows)),
        "local_preflight_waivers": {"gates": len(waivers), "of": len(required),
                                    "rate": rate(len(waivers), len(required))},
        "reruns": sum(r.get("rerun") is True for r in exclusive),
        "exclusive_not_reruns": sum(r.get("rerun") is False for r in exclusive),
        "exclusive_rerun_unknown": sum(
            not isinstance(r.get("rerun"), bool) for r in exclusive),
        "nested_phases": sum(r.get("nested_phase") is True for r in rows),
        "local_preflight_unknown": sum(
            not isinstance(r.get("local_preflight"), str) for r in gates),
        "failed_steps_executions": step_counts(executed, "executions"),
        "gates_with_passed_steps": len(executed),
        "failed_steps_refusals": step_counts(refused, "refusals"),
        "load1_median": {"n": len(loads), "p50": percentile(loads, 0.5),
                         "p90": percentile(loads, 0.9)},
        "journals": journal_steps(journals, gates)
        if journals is not None else {"runs_with_journals": 0,
                                      "slowest_median": [], "most_total_time": [],
                                      "latest_ending": [], "by_namespace": []},
        "toolchains": [
            {"versions": dict(v), "gates": n} for v, n in Counter(
                tuple(sorted((k, x if isinstance(x, str) else None) for k, x in chain.items()))
                for r in gates for chain in [r.get("toolchain")]
                if isinstance(chain, dict) and chain).most_common()],
        "gates_without_toolchain": sum(
            not isinstance(r.get("toolchain"), dict) or not r.get("toolchain")
            for r in gates),
        "concurrency": _concurrency([r for r in ledger if r.get("kind") in ("gate", "exclusive-rerun")], window=(start, end)),
        "queue_depth": _concurrency([r for r in ledger if r.get("kind") in ("gate", "exclusive-rerun")], queued=True, window=(start, end)),
        "flakes": _flakes(ledger, lambda ts: ts is not None and start <= ts < end),
        "local_validate": {
            "runs": len(local_rows := [r for r in (local or []) if inside(r)]),
            "duration": dist(_nums(local_rows, "duration_s")),
            "verdicts": dict(Counter(str(r.get("verdict")) for r in local_rows)),
            "planned_steps": dist(
                [float(r["planned_steps"]) for r in local_rows  # type: ignore[arg-type]
                 if isinstance(r.get("planned_steps"), int)]),
        },
        "target": {
            name: {
                "before_prune_gib": dist([x / 2**30 for x in _nums(chosen, "target_bytes_before")]),
                "prune_delta_gib": dist([
                    (float(r["target_bytes_after"]) - float(r["target_bytes_before"])) / 2**30  # type: ignore[arg-type]
                    for r in chosen if _byte_count(r.get("target_bytes_before"))
                    and _byte_count(r.get("target_bytes_after"))]),
            } for name, chosen in (("gates", gates), ("exclusive_rerun_kind", exclusive))},
        "target_growth": _target_growth(ledger, inside),
        "missing": [
            "other gate hosts and the farm keep their own ledgers, so this "
            "report can't name their time",
            "GitHub CI isn't in this ledger",
            "local validate before this recording isn't in its ledger",
            "target bytes measure pruning after the gate, not cache "
            "warmth; older rows haven't got toolchain versions",
            "target growth into a run includes that run's own payload, "
            "cargo work or manual deletion between the runs, and a "
            "checkout recreated at the same path; finished_utc ends the "
            "payload rather than the prune that measured the target, so "
            "a short gap doesn't prove measurement order, rows without "
            "a checkout or usable times can't spoil a named pair, rows "
            "starting at or after the later finish don't spoil one "
            "although the prune they can overlap runs past that "
            "timestamp, the marked-phase exemption trusts the flag and "
            "the checkout because the ledger records no parent, and "
            "the ledger's checkout is the working directory while the "
            "prune measures the gate script's own repository",
            "per-step duration covers only gates that kept a journal",
            "hold wait and passing preflight aren't recorded; defer and "
            "memory waits mix time before enqueue with in-queue rechecks, "
            "and the ledger can't split them, so they neither add to queue "
            "wait nor sit inside it",
            "payload time stops before evidence copying and pruning",
            "steps counts reported completions, not the planned size",
            "the exclusive-rerun kind mixes exclusive work with shared "
            "reruns, since the ledger doesn't record class, and nested "
            "phases run inside their parent's payload — don't sum "
            "populations into host time",
            "historical rows without rerun or local-preflight flags "
            "count as unknown, not as either answer",
            "aborted steps aren't in any ledger list, so a real aborted "
            "peer can inflate solo time",
        ],
    }


def _byte_count(x: object) -> bool:
    # float(10**400) raises, and ordinary JSON parses it fine.
    return (type(x) is int and 0 <= x < 2**63
            or type(x) is float and math.isfinite(x) and x >= 0)


def _gib(values: list[float]) -> dict[str, object]:
    def clean(x: float | None) -> float | None:
        return None if x is None else round(x, 3) + 0.0
    return {"n": len(values), "p50_gib": clean(percentile(values, 0.5)),
            "p90_gib": clean(percentile(values, 0.9)),
            "max_gib": clean(max(values) if values else None)}


def _span(values: list[float]) -> dict[str, object]:
    """Percentiles with both extremes, since each end carries a caveat."""
    return {"n": len(values),
            "min_s": min(values) if values else None,
            "p50_s": percentile(values, 0.5), "p90_s": percentile(values, 0.9),
            "max_s": max(values) if values else None}


def _target_growth(ledger: list[Row],
                   inside: Callable[[Row], bool]) -> dict[str, object]:
    """How much a checkout's cargo target grew into each run (#3246).

    A run records target bytes around the prune that follows its
    payload, so the only between-runs number the ledger can prove is
    this run's before-prune size minus the previous measured run's
    after-prune size in the same checkout. This run's payload sits
    inside that difference, beside any cargo work, manual deletion or
    checkout recreated at the same path between the runs. Nor does
    finished_utc order the measurements: it's the payload's end, and
    the prune runs afterwards on a released slot, so a short gap can
    still hide interleaved pruning.

    A pair is clean only when no other row in the checkout was active
    between the predecessor's finish and the later finish. That one
    guard covers what adjacency can't: a third run spanning the pair,
    an unmeasured --no-prune run the pair would otherwise bridge, and
    a checkout-bearing refusal whose preflight may have built things.
    A marked phase wholly inside the later run doesn't spoil it,
    since the parent measures it on purpose; the exemption trusts the
    flag and the checkout, because the ledger records no parent, and
    an unmarked nested run spoils conservatively. Rows that merely
    touch a boundary don't spoil either, though the prune past
    finished_utc means that's a payload judgement, not a measurement
    one. Rows without a checkout
    or usable times can't spoil a named pair, which the report admits.

    Pairs come from the whole ledger and count by the later run's
    queued time, so a predecessor can sit long before the range; the
    gap distribution says how long. The chain runs through reruns,
    because a rerun prunes the same target, but the summary splits by
    the later run's kind: pooled, reruns drag the median to zero and
    a reader learns that targets don't grow.
    """
    measured: dict[str, list[tuple[float, float, int, Row]]] = {}
    intervals: dict[str, list[tuple[float, float, int, bool]]] = {}
    eligible = unmeasured = nested = 0
    eligible_checkouts: set[str] = set()
    for index, row in enumerate(ledger):
        checkout = row.get("checkout")
        begin, finish = parse_iso(row.get("started_utc")), parse_iso(row.get("finished_utc"))
        if isinstance(checkout, str) and checkout and begin is not None and finish is not None:
            low, high = sorted((begin, finish))  # inverted still spoils
            intervals.setdefault(checkout, []).append(
                (low, high, index, row.get("nested_phase") is True))
        if row.get("kind") not in ("gate", "exclusive-rerun"):
            continue
        if row.get("nested_phase") is True:
            nested += inside(row)
            continue
        if (isinstance(checkout, str) and checkout and begin is not None
                and finish is not None and finish >= begin
                and row.get("payload_started") is not False
                and _byte_count(row.get("target_bytes_before"))
                and _byte_count(row.get("target_bytes_after"))):
            measured.setdefault(checkout, []).append((finish, begin, index, row))
            if inside(row):
                eligible += 1
                eligible_checkouts.add(checkout)
        else:
            unmeasured += inside(row)
    growth: dict[str, list[float]] = {"gates": [], "exclusive_rerun_kind": []}
    gaps: list[float] = []
    paired: Counter[str] = Counter()
    spoiled = firsts = 0
    for checkout, chosen in measured.items():
        chosen.sort(key=lambda x: x[:3])
        for pos, (finish, begin, index, row) in enumerate(chosen):
            if not inside(row):
                continue
            if pos == 0:
                firsts += 1
                continue
            prev_finish, _pb, prev_index, prev = chosen[pos - 1]
            def spoils(other: tuple[float, float, int, bool]) -> bool:
                low, high, at, is_nested = other
                if at in (index, prev_index) or low >= finish or high <= prev_finish:
                    return False
                return not (is_nested and begin <= low and high <= finish)
            if begin < prev_finish or any(spoils(x) for x in intervals.get(checkout, [])):
                spoiled += 1
                continue
            growth["gates" if row.get("kind") == "gate" else "exclusive_rerun_kind"].append(
                (float(row["target_bytes_before"])  # type: ignore[arg-type]
                 - float(prev["target_bytes_after"])) / 2**30)  # type: ignore[arg-type]
            gaps.append(begin - prev_finish)
            paired[checkout] += 1
    return {"by_later_kind": {k: _gib(v) for k, v in growth.items()},
            "pairs": sum(len(v) for v in growth.values()),
            "gap_s": _span(gaps),
            "paired_checkouts": len(paired),
            "eligible_checkouts": len(eligible_checkouts),
            "most_pairs_in_one_checkout": max(paired.values(), default=0),
            "spoiled_pairs": spoiled,
            "first_runs_in_checkout": firsts,
            "eligible_runs_in_range": eligible,
            "unmeasured_runs_in_range": unmeasured,
            "nested_runs_in_range": nested}


def _concurrency(chosen: list[Row], *, queued: bool = False,
                 window: tuple[float, float] | None = None) -> dict[str, object]:
    """How many payloads overlapped, from ledger intervals (#3246).

    Refusals never admitted, so they aren't here. Nested phases run
    inside a parent's interval by construction, which the report says
    rather than pretending this measures independent lanes. Queue depth
    uses enqueue to start instead, and rows without a queued time
    can't answer it.
    """
    events: list[tuple[float, int]] = []
    intervals = 0
    for row in chosen:
        begin = parse_iso(row.get("queued_utc")) if queued else parse_iso(row.get("started_utc"))
        finish = parse_iso(row.get("started_utc")) if queued \
            else parse_iso(row.get("finished_utc"))
        if window is not None and begin is not None and finish is not None:
            begin, finish = max(begin, window[0]), min(finish, window[1])
        if begin is None or finish is None or finish <= begin:
            continue
        intervals += 1
        events.extend([(begin, 1), (finish, -1)])
    events.sort(key=lambda x: (x[0], x[1]))
    depth = peak = 0
    seconds: dict[int, float] = {}
    for (ts, delta), (next_ts, _next) in zip(events, events[1:] + events[-1:]):
        depth += delta
        peak = max(peak, depth)
        if depth and next_ts > ts:
            seconds[depth] = seconds.get(depth, 0.0) + next_ts - ts
    total = sum(seconds.values())
    return {"intervals": intervals, "peak": peak,
            "seconds_at_depth": {str(k): round(v, 1) for k, v in sorted(seconds.items())},
            "mean_when_busy": round(sum(k * v for k, v in seconds.items()) / total, 2)
            if total else None}


def render_timing(report: dict[str, object]) -> str:
    pops = report["populations"]
    assert isinstance(pops, dict)
    lines = [f"# Gate timing — {report['first_day']} to {report['last_day']} (ET)", "",
             f"Host `{report['host']}` alone, {report['records_in_range']} ledger records "
             f"in range of {report['ledger_records']} in the file. {report['basis']}.", "",
             "| Population | Runs | Payload p50 | p90 | Queue wait p50 | p90 | Verdicts |",
             "|---|---:|---:|---:|---:|---:|---|"]
    for name, pop in pops.items():
        d, w = pop["payload"], pop["queue_wait"]
        verdicts = ", ".join(f"{k} {v}" for k, v in sorted(pop["verdicts"].items()))
        lines.append(f"| {name} | {pop['runs']} | {_fmt(d['p50_s'], 's')} (n={d['n']}) | "
                     f"{_fmt(d['p90_s'], 's')} | {_fmt(w['p50_s'], 's')} (n={w['n']}) | "
                     f"{_fmt(w['p90_s'], 's')} | {verdicts} |")
    lines += ["", "## Gates by reported completed steps", "",
              "| Steps | Gates | Payload p50 | p90 | Queue wait p50 | p90 |",
              "|---|---:|---:|---:|---:|---:|"]
    buckets = report["by_size"]
    assert isinstance(buckets, list)
    for bucket in buckets:
        d, w = bucket["payload"], bucket["queue_wait"]
        lines.append(f"| {bucket['reported_completed_steps']} | {bucket['runs']} | "
                     f"{_fmt(d['p50_s'], 's')} (n={d['n']}) | {_fmt(d['p90_s'], 's')} | "
                     f"{_fmt(w['p50_s'], 's')} (n={w['n']}) | {_fmt(w['p90_s'], 's')} |")
    waivers = report["local_preflight_waivers"]
    assert isinstance(waivers, dict)
    load = report["load1_median"]
    assert isinstance(load, dict)
    lines += ["", f"Preflight: {report['preflight']}. Local-preflight waivers: "
              f"{waivers['gates']}/{waivers['of']} gates where it applied. Reruns: "
              f"{report['reruns']}, exclusive rows that weren't reruns: "
              f"{report['exclusive_not_reruns']} (unknown {report['exclusive_rerun_unknown']}), "
              f"nested phases: {report['nested_phases']}. "
              f"Malformed ledger lines skipped: {report['malformed_lines']}. "
              f"Load1 median p50 {_fmt(load['p50'])}.", ""]
    gate_pop = pops["gates"]
    if isinstance(gate_pop, dict):
        lines += [f"Defer wait p50 {_fmt(gate_pop['defer_wait_mixed']['p50_s'], 's')} and "
                  f"memory wait p50 {_fmt(gate_pop['memory_wait_mixed']['p50_s'], 's')}; "
                  f"(defer n={gate_pop['defer_wait_mixed']['n']}, memory n={gate_pop['memory_wait_mixed']['n']}); "
                  "both mix pre-queue and in-queue time. Local-preflight unknown: "
                  f"{report['local_preflight_unknown']} gates.", ""]
    refused_pop = pops["preflight_refused"]
    if isinstance(refused_pop, dict) and isinstance(
            refused_pop.get("preflight_phase"), dict):
        fp = refused_pop["preflight_phase"]
        lines += [f"Preflight-phase duration for refusals p50 {_fmt(fp['p50_s'], 's')} "
                  f"(n={fp['n']}); refusals ran no payload.", ""]
    for title, key in (("Failed steps per execution", "failed_steps_executions"),
                       ("Failed steps in preflight refusals", "failed_steps_refusals")):
        lines += [f"## {title}", "", "| Step | Failed |", "|---|---:|"]
        failed = report[key]
        assert isinstance(failed, list)
        lines += [f"| `{x['step']}` | {x['failed']}/{x['of']} |" for x in failed] \
            or ["| — | 0 |"]
        lines.append("")
    journals = report.get("journals")
    if isinstance(journals, dict):
        lines += [f"Damaged journals: {journals.get('damaged_journals')}; incomplete "
                  f"(wall kept, solo skipped): {journals.get('incomplete_journals')}.", "",
                  f"## Slowest steps ({journals['runs_with_journals']} of "
                  f"{journals.get('of_gates')} eligible gates kept a journal; "
                  "gate kind only, failed executions counted)",
                  "", "| Step | Executions | Wall p50 | p90 | Total |",
                  "|---|---:|---:|---:|---:|"]
        for x in journals["slowest_median"]:
            w = x["wall"]
            lines.append(f"| `{x['step']}` | {x['executions']} | {_fmt(w['p50_s'], 's')} | "
                         f"{_fmt(w['p90_s'], 's')} | {_fmt(w['sum_s'], 's')} |")
        lines.append("")
    if isinstance(journals, dict) and journals.get("solo_time"):
        lines += ["## Time running alone", "",
                  "| Step | Solo runs | Present | Solo p50 | Total |",
                  "|---|---:|---:|---:|---:|"]
        solo_rows = journals["solo_time"]
        assert isinstance(solo_rows, list)
        lines += [f"| `{x['step']}` | {x['runs']}/{x['of']} | "
                  f"{x.get('present')} | {_fmt(x['solo']['p50_s'], 's')} | "
                  f"{_fmt(x['solo']['sum_s'], 's')} |"
                  for x in solo_rows]
        lines.append("")
    conc, queue = report.get("concurrency"), report.get("queue_depth")
    if isinstance(conc, dict) and isinstance(queue, dict):
        lines += [f"Payloads in flight peaked at {conc['peak']} across "
                  f"{conc['intervals']} intervals (mean {_fmt(conc['mean_when_busy'])} when busy); "
                  f"queue depth peaked at {queue['peak']}. Nested phases count "
                  "inside their parent, so this isn't independent lanes.", ""]
    chains = report.get("toolchains")
    if isinstance(chains, list) and chains:
        lines += ["## Toolchains", ""]
        lines += [f"- {x['gates']} gates: {x['versions']}" for x in chains] + [""]
    if isinstance(journals, dict) and journals.get("by_namespace"):
        lines += ["## Work by step namespace", "",
                  "Namespaces aren't components: a cross step can test two tools, "
                  "the journal doesn't carry component labels, and total wall "
                  "sums parallel steps so it exceeds elapsed time.", "",
                  "| Namespace | Steps | Executions | Total wall |",
                  "|---|---:|---:|---:|"]
        rows_ns = journals["by_namespace"]
        assert isinstance(rows_ns, list)
        lines += [f"| {x['namespace']} | {x['steps']} | {x['executions']} | "
                  f"{_fmt(x['wall']['sum_s'], 's')} |" for x in rows_ns] + [""]
    flakes = report.get("flakes")
    if isinstance(flakes, dict):
        lines += [f"Flakes: {flakes['flaky_step_instances']}/"
                  f"{flakes['failed_step_instances']} failed step instances later "
                  f"passed a same-head rerun ({flakes.get('inferred')} inferred "
                  "from historical rows; reruns after the range count).", ""]
        top = flakes.get("top_flaky")
        if isinstance(top, list) and top:
            lines += ["| Step | Failed | Later passed |", "|---|---:|---:|"]
            lines += [f"| `{x['step']}` | {x['failed']} | {x['flaky']} |" for x in top]
            lines.append("")
    local = report.get("local_validate")
    if isinstance(local, dict):
        lines += [f"Local validate: {local['runs']} runs, duration p50 "
                  f"{_fmt(local['duration']['p50_s'], 's')} "
                  f"(n={local['duration']['n']}), verdicts {local['verdicts']}.", ""]
    target = report.get("target")
    if isinstance(target, dict):
        for name, values in target.items():
            if isinstance(values, dict):
                lines += [f"Target before pruning ({name}): p50 "
                          f"{_fmt(values['before_prune_gib']['p50_s'])} GiB "
                          f"(n={values['before_prune_gib']['n']}), prune delta p50 "
                          f"{_fmt(values['prune_delta_gib']['p50_s'])} GiB.", ""]
    growth = report.get("target_growth")
    if isinstance(growth, dict):
        for name, values in growth["by_later_kind"].items():
            lines += [f"Target growth into a run ({name}, previous after-prune "
                      f"to this before-prune in one checkout, so this run's "
                      f"payload and any cargo work or deletion between the "
                      f"runs sit inside it): p50 {_fmt(values['p50_gib'])} GiB, "
                      f"p90 {_fmt(values['p90_gib'])} GiB, "
                      f"max {_fmt(values['max_gib'])} GiB over {values['n']} pairs.", ""]
        gap = growth["gap_s"]
        lines += [f"Target growth accounting: {growth['eligible_runs_in_range']} "
                  f"eligible runs in {growth['eligible_checkouts']} checkouts = "
                  f"{growth['pairs']} clean pairs in {growth['paired_checkouts']} "
                  f"checkouts ({growth['most_pairs_in_one_checkout']} in one) + "
                  f"{growth['spoiled_pairs']} spoiled by another run in the "
                  f"checkout + {growth['first_runs_in_checkout']} first runs; "
                  f"{growth['unmeasured_runs_in_range']} unmeasured and "
                  f"{growth['nested_runs_in_range']} marked phases sit outside "
                  f"that. Pair gaps span {_fmt(gap['min_s'], 's')} to "
                  f"{_fmt(gap['max_s'], 's')} (p50 {_fmt(gap['p50_s'], 's')}, "
                  f"p90 {_fmt(gap['p90_s'], 's')}), and a short gap doesn't "
                  f"prove pruning order at either end.", ""]
    lines += [f"Gates without toolchain versions: "
              f"{report.get('gates_without_toolchain')}.", ""]
    understanding = report.get("understanding")
    if isinstance(understanding, dict):
        lines += [render_understanding(understanding).rstrip(), ""]
    lines += ["## What this can't see", ""]
    missing = report["missing"]
    assert isinstance(missing, list)
    lines += [f"- {item}." for item in missing] + [""]
    return "\n".join(lines)



# --- What Discuss understood (#3457 understanding-metric-report) ---
#
# This half formats the aggregate `vibe-talk understanding-report
# --json` exported, and that's all it does. Rust's understanding.rs
# owns the denominators, the rates and the question of which runs
# may share either, because a formatter that recomputed a rate would
# become a second definition of the metric. The shared fixtures in
# cross/understanding_report/ pin that boundary in both languages,
# and one Python test hands this code a rate its counts contradict
# to prove the printed number is the exported one. Nothing below
# sums, divides or groups: even a day's run count arrives counted.

# v2 carries the drafts too large to check (#3464 daily-repair-pass).
# v3 replaces the identity's configured model with who actually
# answered (#3457) and gives a WTF? row its backend. v4 gives a
# winner its dialect, since messages_api alone can't tell Anthropic
# from Vertex, and says where pending extraction was all a quiet
# run spent. This
# formatter requires every key the way it requires every count, so an
# older export meets the regenerate message below rather than a
# missing-key complaint, a zero where a budget refused work, or the
# old claim drawn over new numbers.
UNDERSTANDING_SCHEMA = "understanding-export/v4"
# Keys that would mean private deployment state reached a daily
# page. Counts wear some of the same names (`candidates`, `terms`),
# so those refuse only in the shape that names something.
_UNDERSTANDING_PRIVATE_KEYS = {
    "channel", "channel_id", "selected", "context", "definition",
    "message_id", "cited_ids", "body", "href", "source",
}


def _u_obj(value: object, what: str) -> dict[str, object]:
    if not isinstance(value, dict):
        raise ValueError(f"understanding export: {what} isn't an object")
    return value


def _u_list(value: object, what: str) -> list[object]:
    if not isinstance(value, list):
        raise ValueError(f"understanding export: {what} isn't a list")
    return value


def _u_str(row: dict[str, object], key: str) -> str:
    value = row.get(key)
    if not isinstance(value, str):
        raise ValueError(f"understanding export: {key} isn't a string")
    return value


def _u_int(row: dict[str, object], key: str) -> int:
    value = row.get(key)
    if not isinstance(value, int) or isinstance(value, bool):
        raise ValueError(f"understanding export: {key} isn't a count")
    return value


def _u_opt_int(row: dict[str, object], key: str) -> int | None:
    if key not in row:
        raise ValueError(f"understanding export: {key} is missing")
    return None if row[key] is None else _u_int(row, key)


def _u_rate(row: dict[str, object], key: str) -> float | None:
    if key not in row:
        raise ValueError(f"understanding export: {key} is missing")
    value = row[key]
    if value is None:
        return None
    if not _is_num(value) or not math.isfinite(float(value)):  # type: ignore[arg-type]
        raise ValueError(f"understanding export: {key} isn't a rate or null")
    return float(value)  # type: ignore[arg-type]


def _u_private(value: object, path: str = "") -> None:
    if isinstance(value, dict):
        for key, held in value.items():
            if key in _UNDERSTANDING_PRIVATE_KEYS \
                    or (key == "candidates" and isinstance(held, list)) \
                    or (key in ("term", "summary", "text") and isinstance(held, str)):
                raise ValueError(
                    f"understanding export: {path}{key} is private deployment "
                    "state, which doesn't belong on a daily page")
            _u_private(held, f"{path}{key}.")
    elif isinstance(value, list):
        for held in value:
            _u_private(held, path)


def load_understanding(path: Path, day: str) -> dict[str, object]:
    """The export for `day`, or a no-data record saying why not.

    A missing or stale file is a visible gap in the section rather
    than a failed page or, worse, last week's numbers wearing
    today's date. A malformed or private one refuses outright,
    because somebody pointed the report at the wrong file and a
    quiet gap would hide that.
    """
    if not path.exists():
        return {"status": "no_data", "reason": f"no export at {path}"}
    try:
        export = json.loads(path.read_text())
    except (OSError, json.JSONDecodeError) as why:
        raise ValueError(f"understanding export at {path} doesn't read: {why}") from why
    export = _u_obj(export, "the export")
    if export.get("schema") != UNDERSTANDING_SCHEMA:
        raise ValueError(
            f"understanding export: schema {export.get('schema')!r} isn't "
            f"{UNDERSTANDING_SCHEMA}; regenerate it rather than formatting "
            "counts whose meaning moved")
    if export.get("timezone") != "America/New_York":
        raise ValueError("understanding export: its days aren't ET days")
    _u_private(export)
    if export.get("last_day") != day:
        return {"status": "no_data",
                "reason": f"the export at {path} ends {export.get('last_day')}, "
                          f"not {day}, so its numbers aren't shown here"}
    days = _u_int(export, "days")
    if len(_u_list(export.get("daily"), "daily")) != days:
        raise ValueError("understanding export: its days don't match its window")
    return export


def _u_pct(value: float | None) -> str:
    return "no rate" if value is None else _pct(value)


def _u_share(part: int, whole: int, value: float | None) -> str:
    return f"{part}/{whole} ({_u_pct(value)})"


def _u_population_label(p: dict[str, object]) -> str:
    outcome = _u_str(p, "outcome")
    if outcome == "empty":
        held = "Empty, nothing substantive held"
    elif outcome == "quiet_unproven":
        held = "Quiet, unproven"
    elif outcome == "summarised":
        held = "Summarised"
        held += ", truncated" if p.get("truncated") is True else ", whole period shown"
        held += {"reported": ", unknowns reported",
                 "capped": ", unknown list capped",
                 "unreported": ", no unknown heading"}.get(
                     _u_str(p, "measurement"), f", {_u_str(p, 'measurement')}")
        source = _u_str(p, "unknowns_source")
        if source:
            held += f" ({source})"
        return held
    else:
        held = outcome
    return held + (", truncated" if p.get("truncated") is True else "")


def _u_winner_label(held: object) -> str:
    """One winner in Rust's words (#3457): the dialect beside the
    backend where it has one, and said to be unknown where an
    older record didn't keep it. Rust folds the old hyphenated
    slug on the way out, so nothing here has to guess a spelling."""
    winner = _u_obj(held, "a call winner")
    backend = _u_str(winner, "backend")
    dialect = winner.get("dialect")
    if isinstance(dialect, str) and dialect:
        backend = f"{backend} ({dialect})"
    elif backend == "messages_api":
        backend = "messages_api (dialect unknown)"
    model = winner.get("model")
    return f"{backend}/{model}" if isinstance(model, str) and model \
        else f"{backend} (model unknown)"


def _u_attribution(identity: dict[str, object]) -> str:
    """A series' attribution in words, saying no more than it holds.

    Rust decided the grouping; this only spells it. Mixed runs pool
    by the summary's winner and the set of winners alone, whatever
    role or share a fallback held, so the label names that pair and
    no role the identity doesn't carry. Pending extraction standing
    alone is the one role it does carry, because a quiet run has no
    summary and no rates. A record that predates attribution holds
    the configured first backend's model and nothing from which
    anybody could reconstruct the winner, so it reads as
    unattributed beside that name rather than as a measured run
    under it (#3457).
    """
    if "attribution" not in identity:
        raise ValueError("understanding export: attribution is missing")
    held = identity["attribution"]
    if held is None:
        configured = _u_str(identity, "configured_model")
        return (f"unattributed (configured {configured})" if configured
                else "unattributed (no model named)")
    attribution = _u_obj(held, "attribution")
    winners = [_u_winner_label(one)
               for one in _u_list(attribution.get("winners", []), "winners")]
    if not winners:
        return "no model answered"
    everyone = ", ".join(winners)
    if attribution.get("pending_only") is True:
        return f"pending {everyone}" if len(winners) == 1 \
            else f"pending mixed ({everyone})"
    summary = attribution.get("summary")
    if summary is None:
        return f"no summary · {everyone}" if len(winners) == 1 \
            else f"no summary · mixed ({everyone})"
    return everyone if len(winners) == 1 \
        else f"summary {_u_winner_label(summary)} · mixed ({everyone})"


def _u_identity_label(identity: dict[str, object]) -> str:
    return (f"{_u_str(identity, 'extractor')} · "
            f"{_u_attribution(identity)} · prompt {_u_int(identity, 'prompt_fingerprint')}")


def _u_day_of_ms(value: int) -> str:
    return datetime.fromtimestamp(value / 1000, tz=ET).strftime("%Y-%m-%d")


def _u_population_lines(a: dict[str, object], identity: dict[str, object]) -> list[str]:
    p = _u_obj(a.get("population"), "population")
    d = _u_obj(a.get("denominators"), "denominators")
    v = _u_obj(a.get("views"), "views")
    r = _u_obj(a.get("rates"), "rates")
    recurring = _u_obj(v.get("recurring"), "recurring")
    repair = _u_obj(a.get("repair"), "repair")
    lines = [
        f"**{_u_population_label(p)}** — {_u_int(a, 'records')} runs in "
        f"{_u_int(a, 'channels')} channels, period ends "
        f"{_u_day_of_ms(_u_int(a, 'first_period_end_ms'))} to "
        f"{_u_day_of_ms(_u_int(a, 'last_period_end_ms'))} ET.",
        f"- Denominators: {_u_int(d, 'period_messages_held')} period messages held "
        f"({_u_int(d, 'period_words_held')} words), {_u_int(d, 'shown_messages')} shown "
        f"({_u_int(d, 'shown_unread')} unread, {_u_int(d, 'shown_settled')} settled, "
        f"{_u_int(d, 'shown_configured_owner')} owner, {_u_int(d, 'shown_bodies_cut')} "
        f"bodies cut) carrying {_u_int(d, 'shown_words')} shown words; "
        f"{_u_int(d, 'noise_hidden')} noise and {_u_int(d, 'system_hidden')} system "
        f"messages hidden, {_u_int(d, 'candidates')} candidates in "
        f"{_u_int(d, 'candidate_occurrences')} occurrences, "
        f"{_u_int(d, 'defined_candidates_seen')} of them defined and seen.",
    ]
    if _u_str(p, "measurement") == "reported":
        dangling = _u_obj(v.get("dangling"), "dangling")
        reasons = ", ".join(f"{key} {_u_int(dangling, key)}" for key in sorted(dangling))
        per100 = _u_rate(r, "unknown_per_100_shown_messages")
        per10k = _u_rate(r, "unknown_per_10000_shown_words")
        lines.append(
            f"- Language: {_u_int(v, 'unknown_terms')} unknown terms "
            f"({'no rate' if per100 is None else _fmt(per100)} per 100 shown messages, "
            f"{'no rate' if per10k is None else _fmt(per10k)} per 10,000 shown words); "
            f"grounded {_u_share(_u_int(v, 'grounded'), _u_int(d, 'candidates'), _u_rate(r, 'grounded_of_candidates'))}, "
            f"dangling {_u_pct(_u_rate(r, 'dangling_of_candidates'))} of candidates "
            f"({reasons or 'none'}), {_u_int(v, 'reported_unknown_defined')} defined but "
            f"reported unknown, {_u_int(v, 'capped')} capped, {_u_int(v, 'ineligible')} "
            f"ineligible, {_u_int(v, 'unmeasured_candidates')} unmeasured.")
        lines.append(
            f"- Recurring: {_u_share(_u_int(recurring, 'terms'), _u_int(d, 'defined_candidates_seen'), _u_rate(r, 'recurring_of_defined_seen'))} "
            f"defined terms seen came back unknown in {_u_int(recurring, 'occurrences')} "
            f"occurrences; {_u_int(recurring, 'not_in_warmup')} missed the warm-up and "
            f"{_u_int(recurring, 'in_warmup_still_unknown')} reached it and still failed.")
    elif _u_str(p, "outcome") == "summarised":
        lines.append(
            "- Language: no rate. The unknown list didn't arrive whole, so these "
            f"runs' {_u_int(v, 'unknown_terms')} kept unknown terms and "
            f"{_u_int(d, 'candidates')} candidates stand as counts beside the "
            "counter-measures and never as a share.")
    else:
        # Pending extraction may well have answered; what this run
        # has none of is a summary to rate (#3457).
        lines.append("- Language: no rate, because no summary stood.")
    if _u_str(p, "outcome") != "summarised":
        missing = [str(held) for held in _u_list(a.get("not_measured"), "not_measured")]
        if missing:
            lines.append(f"- Not measured: {', '.join(missing)}.")
        lines.append("")
        return lines
    attempted = _u_opt_int(v, "citations_attempted")
    cited_unread = _u_opt_int(v, "cited_shown_unread_messages")
    citations = ("citations unmeasured in these records" if attempted is None else
                 f"citations {_u_share(_u_int(v, 'cited_messages'), attempted, _u_rate(r, 'citations_standing_of_attempted'))} standing")
    unread = ("cited shown unread unmeasured" if cited_unread is None else
              f"cited shown unread {_u_share(cited_unread, _u_int(d, 'shown_unread'), _u_rate(r, 'cited_shown_unread_of_shown_unread'))}")
    unscanned = _u_int(a, "summary_terms_unmeasured_records")
    lines.append(
        f"- Counter-measures: {unread}; {citations}; "
        f"{_u_int(d, 'summary_terms')} summary terms in {_u_int(d, 'summary_words')} "
        f"summary words, sourced {_u_share(_u_int(v, 'summary_terms_with_sourced_definition'), _u_int(d, 'summary_terms'), _u_rate(r, 'sourced_of_summary_terms'))}"
        + (f" ({unscanned} summaries past the repair bound went unscanned, so the "
           "share is absent)" if unscanned else "")
        + f"; reviewed share {_u_share(_u_int(v, 'grounded_reviewed'), _u_int(v, 'grounded'), _u_rate(r, 'reviewed_of_grounded'))} "
        f"of grounded ({_u_int(v, 'grounded_learned')} learned), "
        f"{_u_int(v, 'newly_learned')} newly learned and "
        f"{_u_int(v, 'learned_from_pending')} learned from pending replies.")
    # Record shape 7 is where an oversized draft started counting
    # itself. The key is still required, but an older series' zero is
    # its silence and doesn't print as a measured quiet day.
    too_large = _u_int(repair, "drafts_too_large_to_check")
    too_large_text = (f"{too_large} drafts too large to check"
                      if _u_int(identity, "record_version") >= 7
                      else "drafts too large to check unmeasured")
    lines.append(
        f"- Draft check: {_u_int(repair, 'checked')} terms, "
        f"{_u_int(repair, 'repaired')} repaired in {_u_int(a, 'repaired_records')} runs, "
        f"{_u_int(repair, 'unglossed')} unglossed, {_u_int(repair, 'dangling')} dangling, "
        f"{_u_int(repair, 'unattempted')} unattempted, {_u_int(repair, 'ineligible')} "
        f"ineligible, {_u_int(repair, 'unknown_terms_cut_by_parser')} parser-cut, "
        f"{too_large_text}, "
        f"{_u_int(repair, 'logical_model_calls')} logical repair calls.")
    if _u_str(identity, "reference_extractor"):
        x = _u_obj(a.get("references"), "references")
        lines.append(
            f"- Reference shapes in the shown bodies: {_u_int(x, 'labels')} labels "
            f"({_u_int(x, 'label_occurrences')} occurrences), "
            f"{_u_int(x, 'linked_references')} linked ({_u_int(x, 'linked_occurrences')}), "
            f"{_u_int(x, 'bare_references')} bare ({_u_int(x, 'bare_occurrences')}), "
            f"{_u_int(x, 'deictic_phrases')} deictic phrases "
            f"({_u_int(x, 'deictic_occurrences')}). Shapes, never meanings.")
    else:
        lines.append("- Reference shapes: unmeasured in these records.")
    missing = [str(held) for held in _u_list(a.get("not_measured"), "not_measured")]
    if missing:
        lines.append(f"- Not measured: {', '.join(missing)}.")
    lines.append("")
    return lines


def render_understanding(export: dict[str, object]) -> str:
    """The understanding section, formatted from Rust's export alone."""
    lines = ["## What Discuss understood", ""]
    if export.get("schema") != UNDERSTANDING_SCHEMA:
        lines += [f"**No data.** {export.get('reason', 'No export was supplied.')}. "
                  "A missing export isn't a quiet week, and nothing here is a zero.", ""]
        return "\n".join(lines)
    lines += [
        f"Daily Discuss over {_u_int(export, 'days')} ET days, "
        f"{_u_str(export, 'first_day')} to {_u_str(export, 'last_day')}, by period "
        f"end. Torn record lines: {_u_int(export, 'torn_lines')}. Counts, rates, "
        "denominators, reasons and versions alone leave the deployment; term names "
        "stay in the authenticated glossary panel and the local text report.", "",
        "### Days", "",
    ]
    for held in _u_list(export.get("daily"), "daily"):
        day = _u_obj(held, "a day")
        if _u_str(day, "status") == "no_data":
            lines.append(f"- {_u_str(day, 'day')} — **no data**, no Daily run ended that day")
            continue
        lines.append(f"- {_u_str(day, 'day')} — {_u_int(day, 'records')} runs")
        for held_series in _u_list(day.get("series"), "series"):
            series = _u_obj(held_series, "a series")
            identity = _u_obj(series.get("identity"), "identity")
            for held_population in _u_list(series.get("populations"), "populations"):
                a = _u_obj(held_population, "a population")
                d = _u_obj(a.get("denominators"), "denominators")
                v = _u_obj(a.get("views"), "views")
                r = _u_obj(a.get("rates"), "rates")
                population = _u_obj(a.get("population"), "population")
                language = (
                    f"{_u_int(v, 'unknown_terms')} unknown terms, grounded "
                    f"{_u_share(_u_int(v, 'grounded'), _u_int(d, 'candidates'), _u_rate(r, 'grounded_of_candidates'))}"
                    if _u_str(population, "measurement") == "reported"
                    else "no language rate")
                lines.append(
                    f"  - {_u_population_label(population)} "
                    f"[{_u_identity_label(identity)}]: {_u_int(a, 'records')} runs, "
                    f"{_u_int(d, 'shown_messages')} shown messages, {language}")
    lines += ["", f"### {_u_int(export, 'days')} days, series kept apart", ""]
    if _u_str(export, "status") == "no_data":
        lines += ["**No data.** No Daily run ended in this window, which isn't a "
                  "good week and isn't a zero.", ""]
    summarised_seen = False
    for index, held_series in enumerate(_u_list(export.get("series"), "series"), start=1):
        series = _u_obj(held_series, "a series")
        identity = _u_obj(series.get("identity"), "identity")
        attribution = _u_attribution(identity)
        lines.append(f"#### Series {index} — {attribution}")
        lines.append("")
        # A break stands where the ruler changed, and only a series
        # with a summary has rates for one to stand over (#3457).
        # Keying this on somebody answering drew a break over a
        # quiet run that only extracted a pending reply, above a
        # prompt fingerprint of 0; an unattributed old series that
        # did summarise keeps its break either way.
        summarised = any(
            _u_str(_u_obj(_u_obj(one, "a population").get("population"),
                         "population"), "outcome") == "summarised"
            for one in _u_list(series.get("populations"), "populations"))
        if summarised and summarised_seen:
            lines += ["> **Series break.** The extractor, the summary winner or "
                      "winner set, the prompt or the caps differ from the "
                      "summarised series above, so these rates aren't pooled "
                      "with it and no headline spans the break.", ""]
        if summarised:
            summarised_seen = True
        bound = _u_opt_int(identity, "daily_max_messages")
        lines += [
            f"Extractor `{_u_str(identity, 'extractor')}`, record shape "
            f"{_u_int(identity, 'record_version')}, prompt fingerprint "
            f"{_u_int(identity, 'prompt_fingerprint')}, reference extractor "
            f"`{_u_str(identity, 'reference_extractor') or 'unmeasured'}`, learning cap "
            f"{_u_int(identity, 'glossary_cap')}, fetch bound "
            f"{'unmeasured' if bound is None else bound}. Period ends "
            f"{_u_day_of_ms(_u_int(series, 'first_period_end_ms'))} to "
            f"{_u_day_of_ms(_u_int(series, 'last_period_end_ms'))} ET.", "",
        ]
        for held_population in _u_list(series.get("populations"), "populations"):
            lines += _u_population_lines(_u_obj(held_population, "a population"), identity)
    standing = _u_obj(export.get("unanswered_definition_requests"),
                      "unanswered_definition_requests")
    lines += ["### Standing work and reader presses", ""]
    if _u_str(standing, "status") == "no_data":
        lines.append("Unanswered definition requests: **no data**.")
    else:
        lines.append(
            f"Unanswered definition requests: {_u_int(standing, 'terms')} terms in "
            f"{_u_int(standing, 'batches')} batches across "
            f"{_u_int(standing, 'channels_measured')} measured channels "
            f"({_u_int(standing, 'channels_unmeasured')} unmeasured, "
            f"{_u_int(standing, 'terms_not_posted')} terms not posted yet), each "
            "channel's latest snapshot in the window and never a sum across days.")
    wtf = _u_obj(export.get("wtf"), "wtf")
    lines.append("")
    if _u_str(wtf, "status") == "no_data":
        lines.append(
            f"WTF? presses: **no data** ({_u_int(wtf, 'unclassified_records')} log "
            f"lines that don't say who asked, {_u_int(wtf, 'daily_lookup_records')} "
            f"Daily lookups, {_u_int(wtf, 'probe_records')} probes, "
            f"{_u_int(wtf, 'torn_lines')} torn). Logging can be off or capped, so "
            "absence isn't nobody pressing.")
    else:
        lines += ["| WTF? engine | Who answered | Presses | Hits | Misses | Errors | Unattempted |",
                  "|---|---|---:|---:|---:|---:|---:|"]
        for held in _u_list(wtf.get("series"), "wtf series"):
            row = _u_obj(held, "a WTF series")
            backend, wtf_model = row.get("backend"), row.get("model")
            who = (_u_winner_label({"backend": backend, "dialect": row.get("dialect"),
                                    "model": wtf_model})
                   if isinstance(backend, str) and backend
                   else f"unattributed (configured {wtf_model})"
                   if isinstance(wtf_model, str) and wtf_model
                   else "no model answered")
            lines.append(
                f"| `{_u_str(row, 'engine')}` | {who} | "
                f"{_u_int(row, 'presses')} | {_u_int(row, 'hits')} | "
                f"{_u_int(row, 'misses')} ({_u_pct(_u_rate(row, 'misses_of_presses'))}) | "
                f"{_u_int(row, 'errors')} | {_u_int(row, 'unattempted')} |")
        lines += ["", f"Logged reader presses alone. {_u_int(wtf, 'daily_lookup_records')} "
                      f"Daily lookups, {_u_int(wtf, 'probe_records')} probes and "
                      f"{_u_int(wtf, 'unclassified_records')} lines that don't say who "
                      f"asked stand outside the table, beside {_u_int(wtf, 'torn_lines')} "
                      "torn lines. From wtf-engine-7, a model row holds only "
                      "the presses that reached a model and got an answer from "
                      "it, so its miss share conditions on reaching the model. "
                      "Hits settled before a model call, no-evidence misses, "
                      "unattempted presses and calls every backend failed, a "
                      "scope retry included, stand where no model answered; a "
                      "reviewed or learned hit the model discovered keeps its "
                      "winner. Engine-6 lines keep the winner that build filed, "
                      "and no pooled hit rate spans these rows."]
    lines += ["", "### What these numbers can't claim", ""]
    lines += [f"- {held}" for held in _u_list(export.get("caveats"), "caveats")]
    lines.append("")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Daily gate success-rate report for one ET day.")
    when = parser.add_mutually_exclusive_group(required=True)
    when.add_argument("--day", help="ET day to report, YYYY-MM-DD (by queued time)")
    when.add_argument("--range", nargs=2, metavar=("FIRST", "LAST"),
                      help="timing report over ET days FIRST through LAST, inclusive")
    parser.add_argument("--host", default=platform.node(),
                        help="host the ledger describes (default this host)")
    fmt = parser.add_mutually_exclusive_group()
    fmt.add_argument("--json", action="store_true", help="emit JSON instead of Markdown")
    fmt.add_argument("--markdown", action="store_true", help="emit Markdown (the default)")
    parser.add_argument("--history", default=os.environ.get("GATE_STATS_HISTORY") or default_history(),
                        help="admission history JSONL path (default where gate.py writes it)")
    parser.add_argument("--ledger", default=os.environ.get("GATE_LEDGER", DEFAULT_LEDGER),
                        help=f"gate ledger JSONL path (default {DEFAULT_LEDGER}, or $GATE_LEDGER)")
    parser.add_argument("--output", default=None, help="write to this file instead of stdout")
    parser.add_argument("--local", default=os.environ.get(
        "AGENT_UTILS_LOCAL_VALIDATE_LEDGER",
        "~/.local/state/agent-utils/local-validate.jsonl"),
        help="local validate ledger path")
    parser.add_argument("--journals", default=os.environ.get("GATE_JOURNAL_ROOT") or str(
        Path(os.environ.get("GATE_LOG_ROOT") or "~/.local/state/agent-utils/gate-logs")
        .expanduser().parent / "gate-journals"),
                        help="gate journal directory for per-step timing")
    parser.add_argument(
        "--understanding",
        default=os.environ.get(
            "GATE_STATS_UNDERSTANDING",
            "~/.local/state/agent-utils/understanding-export.json"),
        help="aggregate from `vibe-talk understanding-report --json`, ending "
             "on the report's day; a missing or stale file reads as no data "
             "(default ~/.local/state/agent-utils/understanding-export.json, "
             "or $GATE_STATS_UNDERSTANDING)")
    args = parser.parse_args(argv)
    days = args.range or [args.day]
    try:
        parsed = [datetime.strptime(day, "%Y-%m-%d") for day in days]
    except ValueError:
        parser.error("days must be YYYY-MM-DD")
    if len(parsed) == 2 and parsed[1] < parsed[0]:
        parser.error("--range LAST must not precede FIRST")
    ledger = load_jsonl(Path(args.ledger).expanduser())
    try:
        understanding = load_understanding(
            Path(args.understanding).expanduser(), days[-1])
    except ValueError as why:
        parser.exit(1, f"gate_stats: {why}\n")
    if args.range:
        if not ledger:
            parser.exit(1, f"gate_stats: no ledger records at {args.ledger}; "
                           "refusing to publish zeros\n")
        report_t = timing(ledger, days[0], days[1], args.host, Path(args.journals).expanduser(), load_jsonl(Path(args.local).expanduser()))
        report_t["understanding"] = understanding
        pops = report_t["populations"]
        if not isinstance(pops, dict) or not sum(
                p["runs"] for p in pops.values() if isinstance(p, dict)):
            parser.exit(1, "gate_stats: nothing in that range; "
                           "refusing to publish zeros\n")
        text = json.dumps(report_t, indent=1, sort_keys=True) + "\n" \
            if args.json else render_timing(report_t)
    else:
        report = compute(load_jsonl(Path(args.history).expanduser()), ledger, args.day)
        report["understanding"] = understanding
        # A zero page beside a ledger with rows that day is a delivery
        # failure, not a quiet day (#3246): a host move once published
        # zeros for weeks because nothing compared the two sources.
        admitted = sum(1 for r in ledger
                       if r.get("kind") in ("gate", "exclusive-rerun")
                       and (ts := ledger_queued_ts(r)) is not None
                       and day_window(args.day)[0] <= ts < day_window(args.day)[1])
        if report["overall"]["tickets"] == 0 and admitted:
            parser.exit(1, "gate_stats: no admission tickets but the ledger has "
                           f"{admitted} admitted records that day; "
                           "the history path or host is wrong\n")
        text = json.dumps(report, indent=1, sort_keys=True) + "\n" if args.json else render_markdown(report)
    if args.output:
        Path(args.output).expanduser().write_text(text)
    else:
        sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
