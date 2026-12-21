#!/usr/bin/env python3
"""The nightly super run's inventory, cold receipt and report (#3244).

Report-only on purpose. The scheduled workflow isn't everything and isn't
green, and a super run built straight on top of it would inherit the red.
This tool is the part that can land first: it says what "everything" means
tonight, proves whether a run was cold from checks made before the first
step, and reports what structured records can prove. Records carry failures and no-result steps, so a mixed lane
stays unmeasured rather than hiding what never ran.
Routing them to owners, with timing and classification, is later work. Nothing here runs a test.

    python3 scripts/nightly_report.py inventory
    python3 scripts/nightly_report.py cold-receipt --cache rs/target --cache ~/.cargo
    python3 scripts/nightly_report.py report NAME=DIR... [--previous REPORT.json]

Every command prints JSON with `--json`, and a short human form otherwise.
"""

from __future__ import annotations

import argparse
import hashlib
import re
import json
import platform
import shutil
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCHEMA = "agent-utils-nightly/v1"

#: What a super run covers, and where each lane can honestly run. A lane
#: outside the scheduled workflow names its reason, because "everything"
#: that quietly means less is how the current nightly got its name.
LANES: tuple[dict[str, object], ...] = (
    {"name": "portable-contract", "venue": "hosted", "scheduled": True,
     "note": "exact-step partition shards; hosted validate sharding is tracked separately"},
    {"name": "rust-msrv", "venue": "hosted", "scheduled": False,
     "note": "runs on push and pull requests only, so a toolchain floor can rot"},
    {"name": "python-minimum", "venue": "hosted", "scheduled": False,
     "note": "same as MSRV"},
    {"name": "farmd-windows", "venue": "hosted", "scheduled": False,
     "note": "path-filtered, so an untouched target isn't proved nightly"},
    {"name": "farmd-static", "venue": "hosted", "scheduled": False,
     "note": "same as Windows"},
    {"name": "vibe-talk-container", "venue": "hosted", "scheduled": False,
     "note": "its own workflow, never scheduled"},
    {"name": "boxed-and-namespace", "venue": "real-host", "scheduled": False,
     "note": "hosted runners declare boxing, eight-CPU and pid-namespace skipped"},
    {"name": "disabled-optin", "venue": "real-host", "scheduled": False,
     "note": "report-only: how many pass today is data, not a gate"},
    {"name": "vibe-talk-msrv", "venue": "hosted", "scheduled": False,
     "note": "vibe-talk's own toolchain floor, on pushes and pull requests"},
    {"name": "name-drift", "venue": "hosted", "scheduled": True,
     "note": "weekly rather than nightly, which suits what it checks"},
    {"name": "pages", "venue": "hosted", "scheduled": False,
     "note": "a deploy, not a validation lane; listed so the inventory is whole"},
    {"name": "soak", "venue": "real-host", "scheduled": False,
     "note": "long-running suites no ordinary gate can carry"},
)


def _graph() -> list[dict[str, object]]:
    done = subprocess.run(
        (str(REPO_ROOT / "common" / "bin" / "dagrun"), "json",
         "--dag", str(REPO_ROOT / "validation.dag.yaml")),
        cwd=REPO_ROOT, capture_output=True, text=True, check=False,
    )
    if done.returncode != 0:
        raise SystemExit(f"nightly_report: cannot load the graph:\n{done.stderr.strip()}")
    raw: object = json.loads(done.stdout)
    steps = raw.get("steps") if isinstance(raw, dict) else None
    if not isinstance(steps, list):
        raise SystemExit("nightly_report: the graph has no steps list")
    return [step for step in steps if isinstance(step, dict)]


def _tag(step: dict[str, object]) -> str:
    return f"{step.get('group')}.{step.get('job')}"


def _labels(step: dict[str, object]) -> set[str]:
    raw = step.get("labels")
    return {x for x in raw if isinstance(x, str)} if isinstance(raw, list) else set()


def inventory() -> dict[str, object]:
    steps = _graph()
    disabled = sorted(_tag(s) for s in steps if "disabled-optin" in _labels(s))
    namespaces: dict[str, int] = {}
    for step in steps:
        namespace = _tag(step).split(".")[0]
        namespaces[namespace] = namespaces.get(namespace, 0) + 1
    known_red = (REPO_ROOT / "validation" / "known-red.toml").read_text(encoding="utf-8")
    return {
        "schema": SCHEMA,
        "kind": "inventory",
        "steps": len(steps),
        "enabled_steps": len(steps) - len(disabled),
        "disabled_optin": disabled,
        "namespaces": dict(sorted(namespaces.items())),
        "lanes": [dict(lane) for lane in LANES],
        "unscheduled_lanes": [lane["name"] for lane in LANES if not lane["scheduled"]],
        # Text rather than a parse: this tool shouldn't grow a second
        # known-red reader that can disagree with the gate's.
        "known_red_declares_entries": "[[" in known_red or "step =" in known_red,
    }


def _version(command: str) -> str | None:
    path = shutil.which(command)
    if path is None:
        return None
    done = subprocess.run((path, "--version"), capture_output=True, text=True, check=False)
    line = (done.stdout or done.stderr).strip().splitlines()
    return line[0] if line else None


def cold_receipt(caches: list[str]) -> dict[str, object]:
    """What the tools print, and whether the named caches really were empty.

    Coldness is a claim about a moment, so this belongs before the first
    step. A directory that doesn't exist is empty; one with anything in it
    isn't, however small, because a learned profile is a few kilobytes and
    it's exactly what hides an OOM-shaped bug.
    """

    checked: list[dict[str, object]] = []
    for raw in caches:
        path = Path(raw).expanduser()
        if not path.is_absolute():
            path = REPO_ROOT / path
        entries = (sorted(p.name for p in path.iterdir()) if path.is_dir()
                   else ["<not a directory>"] if path.exists() else [])
        checked.append({
            "path": raw, "exists": path.exists(),
            "empty": not entries, "entries": entries[:20],
        })
    head = subprocess.run(
        ("git", "rev-parse", "HEAD"), cwd=REPO_ROOT,
        capture_output=True, text=True, check=False,
    ).stdout.strip()
    pins = REPO_ROOT / ".github" / "workflows" / "nightly-all.yml"
    return {
        "schema": SCHEMA,
        "kind": "cold-receipt",
        "commit": head or None,
        "platform": platform.platform(),
        "python": platform.python_version(),
        "tools": {name: _version(name) for name in ("rustc", "cargo", "node", "mypy", "git")},
        "caches": checked,
        "cold": all(bool(c["empty"]) for c in checked) if checked else False,
        "pin_set_sha256": hashlib.sha256(pins.read_bytes()).hexdigest() if pins.exists() else None,
        "note": "cold means every named cache was empty when this ran; name them all",
    }


def _read_json(path: Path) -> dict[str, object]:
    """A truncated file is unmeasured evidence, not a crash (#3244)."""
    try:
        raw: object = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError, UnicodeDecodeError):
        return {}
    return raw if isinstance(raw, dict) else {}


def _string_list(value: object) -> list[str] | None:
    """A list of tags exactly as written, or None when it isn't one."""
    if not isinstance(value, list) or not all(isinstance(x, str) for x in value):
        return None
    return sorted(set(value))


def _lane_complete(
    planned: list[str], verdict: object, exit_code: object, failed: list[str],
    no_result: list[str] | None, not_launched: list[str] | None,
) -> bool:
    """Whether one lane measured its plan, tonight or last night (#3244).

    Both sides answer to this one standard. A previous report that merely
    claims `complete` used to pass, so a pre-fix passing lane with a
    stranded step made tonight's red read as a new regression, and a pass
    with exit 1 measured clean. A failed lane may name stranded
    dependents, since that's what a failure does; a passing one may not,
    and no step sits in two lists at once.
    """
    if not planned or no_result is None or not_launched is None or no_result:
        return False
    if type(exit_code) is not int:
        return False
    tags, red, unrun = set(planned), set(failed), set(not_launched)
    if not red <= tags or not unrun <= tags or red & unrun:
        return False
    if verdict == "pass":
        return exit_code == 0 and not red and not unrun
    return verdict == "failed" and exit_code != 0 and bool(red)


import sys
sys.path.insert(0,str(Path(__file__).parent))
import case_timings  # noqa: E402
import validate  # noqa: E402

_SHA = re.compile(r"[0-9a-f]{40}")


def _typed_summary(value: object, lists: tuple[str, ...]) -> dict[str, object] | None:
    if not isinstance(value, dict):
        return None
    for key in lists:
        if _string_list(value.get(key)) is None:
            return None
    return value


def _cross(root: Path, plan: dict[str, object], records: dict[str, object], tags: list[str],
           failed_tags: list[str], no_result: list[str] | None,
           not_launched: list[str] | None, unrun_known: bool,
           failed_known: bool) -> tuple[set[tuple[str, str, str]], set[tuple[str, str]], bool, list[dict[str, object]], dict[str, str]]:
    """Reconcile one lane's claims with its raw records (#3244).

    Claims bind a lane whether or not a commit was named: current schemas,
    summaries, an inventory or record directories all count, while
    legacy evidence with none of them keeps its own standard. Expected
    nodes come from plan.json, summaries must agree with the raw records
    validate's shared accounting just read, and the inventory covers
    timing files beside cross ones. Honest red summaries measure, because
    missing nodes are judged against failed and stranded context rather
    than confessed gaps.
    """
    files = records.get("files")
    participating = (
        plan.get("schema") == validate.EVIDENCE_PLAN_SCHEMA
        or records.get("schema") == validate.EVIDENCE_RECORDS_SCHEMA
        or "expected_cross_nodes" in plan or "cross_coverage" in records
        or "case_timings" in records or "runtime_skips" in records
        or (root / "cross-coverage").exists() or (root / "case-timings").exists()
        or (isinstance(files, list) and bool(files)))
    if not participating:
        return set(), set(), True, [], {}
    ok = (plan.get("schema") == validate.EVIDENCE_PLAN_SCHEMA
          and records.get("schema") == validate.EVIDENCE_RECORDS_SCHEMA
          and all(key in plan for key in ("expected_cross_nodes", "expected_cross_tools",
                                          "cross_only_kind_nodes", "expected_timing_gates"))
          and all(key in records for key in ("cross_coverage", "case_timings",
                                             "runtime_skips", "files", "failed",
                                             "failed_steps", "dag_exit_code"))
          and type(records.get("dag_exit_code")) is int
          and (records.get("dag_exit_code") == 0) == (not failed_tags)
          and unrun_known
          and failed_known and isinstance(records.get("commit"), str)
          and _SHA.fullmatch(str(records.get("commit"))) is not None
          and records.get("dirty") is False
          and not (root / "cross-coverage").is_symlink()
          and not (root / "case-timings").is_symlink()
          and (not (root / "cross-coverage").exists() or (root / "cross-coverage").is_dir())
          and (not (root / "case-timings").exists() or (root / "case-timings").is_dir()))
    gaps = _typed_summary(records.get("cross_coverage"),
                          ("expected_nodes", "missing_nodes", "lines", "measured_lines", "problems"))
    timings = _typed_summary(records.get("case_timings"),
                             ("expected_gates", "missing_gates", "problems", "lines"))
    runtime_raw = records.get("runtime_skips")
    runtime: list[dict[str, object]] = []
    if isinstance(runtime_raw, list) and all(
            isinstance(x, dict) and isinstance(x.get("tag"), str)
            and isinstance(x.get("reason"), str) and x["tag"] in (not_launched or []) for x in runtime_raw):
        runtime = [{"tag": x["tag"], "reason": x["reason"]} for x in runtime_raw if isinstance(x, dict)]
    else:
        ok = False
    if gaps is None or timings is None:
        return set(), set(), False, runtime, {}
    by_kind = gaps.get("skipped_by_kind")
    ok = ok and isinstance(by_kind, dict) and all(
        isinstance(k, str) and k in validate.CROSS_SKIP_KINDS and type(v) is int
        for k, v in by_kind.items())
    expected = _string_list(plan.get("expected_cross_nodes", gaps.get("expected_nodes")))
    if expected is None or not set(expected) <= set(tags) \
            or _string_list(gaps.get("expected_nodes")) != expected:
        ok, expected = False, expected or []
    if "expected_timing_gates" in plan and \
            _string_list(timings.get("expected_gates")) != _string_list(plan.get("expected_timing_gates")):
        ok = False
    tools_raw = plan.get("expected_cross_tools")
    tools: dict[str, list[str]] | None = None
    if True:
        if isinstance(tools_raw, dict) and set(tools_raw) == set(expected) and all(
                _string_list(v) for v in tools_raw.values()) and all(
                isinstance(k, str) and _string_list(v) is not None
                and set(_string_list(v) or []) <= set(validate.CROSS_TOOLS)
                for k, v in tools_raw.items()):
            tools = {k: _string_list(v) or [] for k, v in tools_raw.items()}
        else:
            ok = False
    # Inventory: every listed file on disk with its hash, nothing unlisted.
    inventory: dict[str, dict[str, object]] = {}
    if isinstance(files, list) and all(isinstance(x, dict) and isinstance(x.get("path"), str) for x in files):
        inventory = {str(x["path"]): x for x in files if isinstance(x, dict)}
        ok = ok and len(inventory) == len(files)
    else:
        ok = False
    disk = {p.relative_to(root).as_posix() for sub in ("cross-coverage", "case-timings")
            if (root / sub).is_dir() for p in (root / sub).rglob("*") if p.is_file() or p.is_symlink()}
    if set(inventory) != disk or any(
            rel.count("/") != 1
            or (rel.startswith("cross-coverage/") and not rel.endswith(".json"))
            or (rel.startswith("case-timings/")
                and not (rel.endswith(".json") or re.fullmatch(r"case-timings/node-.+\.tap", rel)))
            for rel in disk):
        ok = False
    failed_raw = records.get("failed")
    ok = ok and isinstance(failed_raw, list) and all(
        isinstance(x, dict) and isinstance(x.get("tag"), str) for x in failed_raw) \
        and sorted(str(x["tag"]) for x in failed_raw if isinstance(x, dict) and x.get("tag")) == failed_tags
    for rel in sorted(set(inventory) & disk):
        path, item = root / rel, inventory[rel]
        try:
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            size = path.stat().st_size
        except OSError:
            ok = False
            continue
        if path.is_symlink() or item.get("symlink") or item.get("sha256") != digest \
                or ("bytes" in item and item["bytes"] != size):
            ok = False
    only_kind = _string_list(plan.get("cross_only_kind_nodes"))
    ok = ok and only_kind is not None and set(only_kind or []) <= set(expected)
    stranded = frozenset((not_launched or []) + (no_result or []))
    cov = validate.cross_coverage_report(
        root / "cross-coverage", expected, bound=True, planned=frozenset(tags),
        failed_nodes=frozenset(failed_tags), stranded_nodes=stranded, expected_tools=tools,
        only_kind_nodes=frozenset(only_kind or []))
    owed, passed = set(cov.obligations), set(cov.passed)
    ok = ok and not cov.unreadable and not cov.problems \
        and not set(cov.missing) - set(failed_tags) - stranded \
        and not {(a, b) for a, b, _ in owed} & passed \
        and _string_list(gaps.get("missing_nodes")) == sorted(set(cov.missing)) \
        and gaps.get("skipped_checks") == cov.skipped \
        and gaps.get("unreadable_records") == cov.unreadable \
        and by_kind == dict(cov.by_kind) \
        and gaps.get("lines") == cov.lines \
        and gaps.get("measured_lines") == list(cov.measured) \
        and gaps.get("problems") == list(cov.problems) \
        and not timings.get("problems")
    verified = case_timings.verify_directory(
        root / "case-timings", expected_gates=_string_list(timings.get("expected_gates")) or [],
        failed_gates=frozenset(failed_tags))
    ok = ok and not verified.problems \
        and _string_list(timings.get("missing_gates")) == sorted(verified.missing_gates) \
        and timings.get("problems") == verified.problems + validate.timing_contradictions(verified, frozenset(failed_tags)) \
        and not validate.timing_contradictions(verified, frozenset(failed_tags)) \
        and timings.get("lines") == case_timings.render_report(verified) \
        and not set(verified.missing_gates) - set(failed_tags) - stranded \
        and set(verified.gates) <= set(tags)
    if records.get("verdict") in ("pass", "partial"):
        ok = ok and not cov.missing and not timings.get("missing_gates") and not runtime
    reasons = {str(x["tag"]): str(x["reason"]) for x in runtime}
    absent = {node: reasons.get(node, "red" if node in failed_tags else "never launched")
              for node in cov.missing}
    return owed, passed, ok, runtime, absent


def _cross_pairs(value: object, width: int) -> set[tuple[str, ...]] | None:
    if value is None:
        return set()
    if not isinstance(value, list):
        return None
    out: set[tuple[str, ...]] = set()
    for item in value:
        if not isinstance(item, list) or len(item) != width \
                or any(not isinstance(x, str) or not x for x in item) \
                or item[0] not in validate.CROSS_TOOLS \
                or (width == 3 and item[2] not in validate.CROSS_SKIP_KINDS):
            return None
        out.add(tuple(str(x) for x in item))
    return out


def report(evidence: list[str], previous: str | None, commit: str | None = None) -> dict[str, object]:
    """Route one night's evidence, beside last night's reds.

    A lane is `NAME=DIR`, because validate refuses a non-empty evidence
    directory, so tonight's path can't repeat last night's. Comparing
    paths would make every night incomparable.
    """

    lanes: list[dict[str, object]] = []
    red: set[str] = set()
    planned: set[str] = set()
    names: set[str] = set()
    for raw in evidence:
        name, sep, directory = raw.partition("=")
        if not sep or not name or not directory or "/" in name:
            raise SystemExit(f"nightly_report: {raw!r} isn't NAME=DIR")
        if name in names:
            raise SystemExit(f"nightly_report: lane {name!r} appears twice")
        names.add(name)
        if Path(directory).resolve() in {Path(str(x["evidence"])).resolve() for x in lanes}:
            raise SystemExit(f"nightly_report: {directory!r} appears under two names")
        root = Path(directory)
        plan = _read_json(root / "plan.json") if (root / "plan.json").exists() else {}
        records = _read_json(root / "records.json") if (root / "records.json").exists() else {}
        phases = plan.get("phases") if isinstance(plan.get("phases"), dict) else {}
        raw_tags = [phases.get(key) for key in ("main", "gate_exclusive")] if isinstance(phases, dict) else []
        well = (all(isinstance(x, list) and all(isinstance(t, str) for t in x)
                    for x in raw_tags if x is not None)
                and isinstance(records.get("verdict"), str))
        tags = sorted({x for part in raw_tags if isinstance(part, list) for x in part
                       if isinstance(x, str)}) if well else []
        planned.update(tags)
        failed = records.get("failed_steps")
        if ("failed_steps" not in records and records.get("verdict") == "pass"
                and type(records.get("exit_code")) is int and records.get("exit_code") == 0):
            # A clean pass already proves no step failed. A failed lane
            # without the field stays unmeasured until records carry it.
            failed = []
        well = well and (not isinstance(failed, list)
                         or (all(isinstance(x, str) for x in failed)
                             and set(failed) <= set(tags)))
        failed_tags = sorted(failed) if well and isinstance(failed, list) else []
        # Older evidence hasn't got these fields; a present one that's
        # malformed isn't evidence at all. Absence travels as its own
        # flag, or this report would emit empty lists as if they were
        # evidence and tomorrow could invent a regression from them.
        unrun_known = "no_result_steps" in records and "not_launched" in records
        no_result = _string_list(records.get("no_result_steps", []))
        not_launched = _string_list(records.get("not_launched", []))
        owed, cross_passed, cross_ok, runtime, absent = _cross(
            root, plan, records, tags, failed_tags, no_result, not_launched,
            unrun_known, isinstance(failed, list))
        structural = (well and bool(tags) and type(records.get("exit_code")) is int
                      and no_result is not None and not_launched is not None
                      and records.get("verdict") in ("pass", "failed", "partial"))
        # A cross-only partial exits 0 and owes a named obligation; any
        # other partial cause is a gap this report can't compose away.
        partial_clean = (cross_ok and bool(owed) and records.get("exit_code") == 0
                         and not failed_tags and not no_result and not not_launched
                         and not runtime)
        # Claims bind in _cross; a named commit binds every lane, legacy
        # included, and a malformed commit binds nobody successfully.
        commit_ok = commit is None or (
            _SHA.fullmatch(commit) is not None and records.get("commit") == commit
            and records.get("dirty") is False)
        well = structural and cross_ok and commit_ok and (
            records.get("verdict") != "partial" or partial_clean)
        red.update(failed_tags)
        lanes.append({
            "name": name,
            "evidence": directory,
            "mode": plan.get("mode"),
            "steps": len(tags),
            "planned": tags,
            "verdict": records.get("verdict"),
            "exit_code": records.get("exit_code"),
            "failed": failed_tags,
            "failed_steps_known": isinstance(failed, list),
            # A plan and a verdict, not merely a non-empty records file.
            # Partial means some planned step never ran, and nothing yet
            # says which, so that lane can't prove a fix (#3244).
            "no_result": no_result or [],
            "not_launched": not_launched or [],
            "unrun_known": unrun_known, "runtime_skips": runtime, "absent_cross": absent, "cross_owed": sorted(map(list,owed)), "cross_passed": sorted(map(list,cross_passed)), "commit": records.get("commit"),
            "well": well, "complete": (well and isinstance(failed, list) and _lane_complete(
                tags, records.get("verdict"), records.get("exit_code"),
                failed_tags, no_result, not_launched)),
        })
    before: set[str] = set()
    def owed_of(lane: dict[str, object]) -> set[tuple[str, str]]:
        raw = lane["cross_owed"]
        return {(x[0], x[1]) for x in raw} if isinstance(raw, list) else set()
    all_owed = set().union(*(owed_of(l) for l in lanes)) if lanes else set()
    # Labels travel only from well lanes, so a truncated or stranded lane
    # can't discharge somebody else's obligation on its way down.
    all_passed = {(x[0], x[1]) for l in lanes if l["well"]
                  for x in (l["cross_passed"] if isinstance(l["cross_passed"], list) else [])}
    commit_named = commit is not None and _SHA.fullmatch(commit) is not None
    shas = {l["commit"] for l in lanes if isinstance(l["commit"], str)
            and _SHA.fullmatch(str(l["commit"]))}
    if shas and (len(shas) > 1 or any(not isinstance(l["commit"], str) or l["commit"] not in shas for l in lanes)):
        for lane in lanes:
            lane["well"] = False
    measured = (not all_owed or commit_named) and all_owed <= all_passed and bool(lanes) and all(
        bool(lane["well"]) and (bool(lane["complete"]) or lane["verdict"] == "partial")
        and bool(lane["failed_steps_known"]) for lane in lanes)
    unmeasured = [lane["name"] for lane in lanes
                  if not lane["well"] or not lane["failed_steps_known"]
                  or (lane["verdict"] != "partial" and not lane["complete"])
                  or owed_of(lane) - all_passed]
    unmeasured_reason = (None if measured else
                         "cross obligations need --commit to compose"
                         if all_owed and not commit_named and not unmeasured else
                         "unmeasured lanes" if unmeasured else "no lanes")
    comparable = False
    reason = "no previous report"
    qualified_before: set[str] = set()
    qualified_before_planned: set[str] = set()
    passed_before: set[str] = set()
    if previous:
        old = _read_json(Path(previous))
        raw_red = old.get("red_steps")
        old_lanes = old.get("lanes")
        well_formed = (
            isinstance(raw_red, list) and all(isinstance(x, str) for x in raw_red)
            and isinstance(old_lanes, list) and bool(old_lanes)
            and all(isinstance(x, dict) and isinstance(x.get("name"), str)
                    and isinstance(x.get("failed"), list)
                    and all(isinstance(t, str) for t in x["failed"]) for x in old_lanes)
            and len({str(x["name"]) for x in old_lanes if isinstance(x, dict)}) == len(old_lanes))
        parsed = ([x for x in old_lanes if isinstance(x, dict)]
                  if well_formed and isinstance(old_lanes, list) else [])
        old_names = {str(x["name"]) for x in parsed}
        if well_formed and isinstance(raw_red, list):
            qualified_before = {
                f"{x['name']}/{t}" for x in parsed
                for t in (x["failed"] if isinstance(x["failed"], list) else [])}
            before = {x for x in raw_red if isinstance(x, str)}
            qualified_before_planned = {
                f"{x['name']}/{t}" for x in parsed
                for t in (x["planned"] if isinstance(x.get("planned"), list) else [])
                if isinstance(t, str)}
            # The previous report has to agree with itself, and with the
            # standard tonight answers to. Its own `complete` claim isn't
            # evidence, and a report written before the unrun fields
            # existed can't prove its passing lanes ran everything.
            def previous_complete(x: dict[str, object]) -> bool:
                planned_old, failed_old = _string_list(x.get("planned")), _string_list(x.get("failed"))
                no_old, nl_old = _string_list(x.get("no_result")), _string_list(x.get("not_launched"))
                owed_old, passed_old = _cross_pairs(x.get("cross_owed"), 3), _cross_pairs(x.get("cross_passed"), 2)
                if None in (planned_old, failed_old, no_old, nl_old, owed_old, passed_old):
                    return False
                assert planned_old is not None and failed_old is not None
                assert owed_old is not None and passed_old is not None
                if {(a, b) for a, b, _ in owed_old} & passed_old:
                    return False
                runtime_old = x.get("runtime_skips", [])
                base = (isinstance(runtime_old, list) and all(
                            isinstance(y, dict) and isinstance(y.get("tag"), str)
                            and isinstance(y.get("reason"), str) for y in runtime_old)
                        and bool(planned_old) and x.get("well") is True
                        and x.get("failed_steps_known") is True and x.get("unrun_known") is True
                        and set(failed_old) <= set(planned_old))
                if x.get("verdict") == "partial":
                    return (base and x.get("exit_code") == 0 and not failed_old
                            and not no_old and not nl_old and bool(owed_old)
                            and not x.get("runtime_skips"))
                return base and _lane_complete(planned_old, x.get("verdict"),
                                               x.get("exit_code"), failed_old, no_old, nl_old)

            old_owed = {(a, b) for l in parsed for a, b, _ in (_cross_pairs(l.get("cross_owed"), 3) or set())}
            old_passed = set().union(*(_cross_pairs(l.get("cross_passed"), 2) or set() for l in parsed)) if parsed else set()
            # A composed previous names its commit and every lane answers
            # to it; beyond that its raw records aren't here to re-check,
            # so composition trusts the report that measured them.
            well_formed = (
                before == {t for x in parsed
                           for t in (x["failed"] if isinstance(x["failed"], list) else [])}
                and all(previous_complete(x) for x in parsed)
                and old_owed <= old_passed
                and all(isinstance(x.get("commit"), str)
                        and _SHA.fullmatch(str(x.get("commit"))) is not None for x in parsed)
                and len({str(x.get("commit")) for x in parsed}) == 1
                and ("commit" not in old or old.get("commit") is None
                     or old.get("commit") == parsed[0].get("commit"))
                and (not old_owed or (isinstance(old.get("commit"), str)
                     and _SHA.fullmatch(str(old.get("commit"))) is not None
                     and all(x.get("commit") == old.get("commit") for x in parsed))))
        passed_before = {str(x["name"]) for x in parsed if x.get("verdict") == "pass"}
        if not measured:
            reason = "tonight has an unmeasured lane"
        elif not well_formed or old.get("measured") is not True:
            reason = "the previous report wasn't measured, or isn't well formed"
        elif old_names != names:
            reason = f"the lane set changed: {sorted(old_names)} then {sorted(names)}"
        else:
            comparable, reason = True, "both nights measured the same lanes"
    qualified_red = {f"{lane['name']}/{t}" for lane in lanes for t in lane["failed"]}  # type: ignore[attr-defined]
    qualified_planned = {f"{lane['name']}/{t}" for lane in lanes for t in lane["planned"]}  # type: ignore[attr-defined]
    by_namespace: dict[str, list[str]] = {}
    for tag in sorted(red):
        by_namespace.setdefault(tag.split(".")[0], []).append(tag)
    return {
        "schema": SCHEMA,
        "kind": "report",
        "commit": commit,
        "lanes": lanes,
        "red_steps": sorted(red),
        "red_by_namespace": by_namespace,
        "measured": measured,
        "unmeasured_lanes": unmeasured,
        "unmeasured_reason": unmeasured_reason,
        "comparable": comparable,
        "comparison_reason": reason,
        # Intersected per step: a step that wasn't planned tonight didn't
        # get fixed, it stopped being asked about.
        # A dependent that never launched last night didn't regress.
        "new_red": sorted(x for x in (qualified_red & qualified_before_planned) - qualified_before
                          if x.split("/")[0] in passed_before) if comparable else None,
        "red_after_failed_lane": sorted(
            x for x in (qualified_red & qualified_before_planned) - qualified_before
            if x.split("/")[0] not in passed_before) if comparable else None,
        "not_planned_last_night": sorted(qualified_red - qualified_before_planned) if comparable else None,
        "still_red": sorted(qualified_red & qualified_before) if comparable else None,
        # A failed lane skips dependents, so only a passing lane can show
        # a step isn't red any more.
        "no_longer_red": sorted(
            x for x in (qualified_before & qualified_planned) - qualified_red
            if x.split("/")[0] in {str(l["name"]) for l in lanes
                                   if l["verdict"] == "pass"}) if comparable else None,
        "not_planned_tonight": sorted(qualified_before - qualified_planned) if comparable else None,
        "unclassified": sorted(red),
    }

def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    for name in ("inventory", "cold-receipt", "report"):
        child = sub.add_parser(name)
        child.add_argument("--json", action="store_true", help="print JSON and nothing else")
        if name == "cold-receipt":
            child.add_argument("--cache", action="append", default=[],
                               help="a cache or target directory that must be empty; repeatable")
        if name == "report":
            child.add_argument("evidence", nargs="+", help="lanes as NAME=DIR, since evidence directories can't repeat")
            child.add_argument("--commit"); child.add_argument("--previous", help="last night's report JSON")
    args = parser.parse_args(argv)
    if args.command == "inventory":
        result = inventory()
    elif args.command == "cold-receipt":
        result = cold_receipt(args.cache)
    else:
        result = report(args.evidence, args.previous, args.commit)
    if args.json:
        print(json.dumps(result, indent=2, sort_keys=True))
    elif result["kind"] == "inventory":
        print(f"{result['enabled_steps']} enabled steps of {result['steps']}, "
              f"{len(result['disabled_optin'])} disabled")  # type: ignore[arg-type]
        for lane in result["lanes"]:  # type: ignore[attr-defined]
            state = "scheduled" if lane["scheduled"] else "NOT scheduled"
            print(f"  {lane['name']:<22} {lane['venue']:<10} {state}: {lane['note']}")
    elif result["kind"] == "cold-receipt":
        print(f"cold: {result['cold']} at {result['commit']}")
        for cache in result["caches"]:  # type: ignore[attr-defined]
            print(f"  {cache['path']}: {'empty' if cache['empty'] else cache['entries']}")
    else:
        if result["comparable"]:
            print(f"{len(result['red_steps'])} red step(s), {len(result['new_red'])} new, "  # type: ignore[arg-type]
                  f"{len(result['still_red'])} lane still red, {len(result['no_longer_red'])} lane no longer red, "  # type: ignore[arg-type]
                  f"{len(result['red_after_failed_lane'])} red after a failed lane, "  # type: ignore[arg-type]
                  f"{len(result['not_planned_tonight'])} not planned tonight")  # type: ignore[arg-type]
        else:
            print(f"{len(result['red_steps'])} red step(s) recorded; "  # type: ignore[arg-type]
                  f"unmeasured lanes: {result['unmeasured_lanes'] or result.get('unmeasured_reason')}; "
                  f"not comparable: {result['comparison_reason']}")
        for tag in result["red_steps"]:  # type: ignore[attr-defined]
            print(f"  {tag}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
