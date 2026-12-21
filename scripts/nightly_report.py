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
     "note": "eight group shards today; they overlap, so a partition comes first"},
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
import validate
CROSS_KINDS=set(validate.CROSS_SKIP_KINDS) if hasattr(validate,"CROSS_SKIP_KINDS") else {"boxing","eight-cpu","pid-namespace","delegated-live-scope","hard-cpuset","multi-cpu","c-compiler","system-herdr"}

def _cross(root: Path, records: dict[str, object]) -> tuple[set[tuple[str,str,str]], set[tuple[str,str]], bool]:
    owed=set(); passed=set(); ok=True
    files=records.get("files")
    inventory={str(x.get("path")):x for x in files if isinstance(x,dict)} if isinstance(files,list) else {}
    listed={k for k in inventory if k.startswith("cross-coverage/")}
    disk={p.relative_to(root).as_posix() for p in (root/"cross-coverage").glob("*.json")} if (root/"cross-coverage").is_dir() else set()
    if listed != disk: ok=False
    for rel in sorted(listed & disk):
        path=root/rel
        item=inventory.get(rel)
        if not isinstance(item,dict) or item.get("sha256")!=hashlib.sha256(path.read_bytes()).hexdigest(): ok=False; continue
        try: x=json.loads(path.read_text())
        except Exception: ok=False; continue
        if not isinstance(x,dict) or not isinstance(x.get("tool"),str): ok=False; continue
        tool=x["tool"]
        skipped=x.get("skipped",[])
        for s in skipped if isinstance(skipped,list) else [None]:
            if not isinstance(s,dict) or s.get("kind") not in CROSS_KINDS or not isinstance(s.get("label"),str): ok=False
            else: owed.add((tool,str(s.get("label")),str(s.get("kind"))))
        if x.get("verdict") in ("OK","PARTIAL"):
            labels=x.get("passed",[])
            for label in labels if isinstance(labels,list) else [None]:
                if not isinstance(label,str): ok=False
                else: passed.add((tool,label))
    raw=records.get("cross_coverage"); expected=raw.get("expected_nodes",[]) if isinstance(raw,dict) else []
    cov=validate.cross_coverage_report(root/"cross-coverage", expected if isinstance(expected,list) else [])
    if cov.unreadable or cov.missing: ok=False
    owed={(a,b,k) for a,b,k in owed if not (k=="delegated-live-scope" and (a,b) in passed and cov.measured)}
    if {(a,b) for a,b,_ in owed} & passed: ok=False
    return owed,passed,ok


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
        owed, cross_passed, cross_ok = _cross(root, records)
        raw_gaps=records.get("cross_coverage"); gaps: dict[str,object]=raw_gaps if isinstance(raw_gaps,dict) else {}
        raw_timings=records.get("case_timings"); timings: dict[str,object]=raw_timings if isinstance(raw_timings,dict) else {}
        structural = well and bool(tags) and type(records.get("exit_code")) is int and no_result is not None and not_launched is not None
        partial_clean = (cross_ok and bool(owed) and isinstance(records.get("cross_coverage"),dict)
            and isinstance(records.get("case_timings"),dict) and unrun_known and not failed_tags
            and not no_result and not not_launched and not gaps.get("missing_nodes")
            and not gaps.get("unreadable_records") and not timings.get("missing_gates")
            and not timings.get("problems") and not records.get("runtime_skips")
            and isinstance(commit,str) and re.fullmatch(r"[0-9a-f]{40}",commit) is not None
            and records.get("commit")==commit and records.get("dirty") is False)
        participating = bool(owed or cross_passed or records.get("files") or records.get("cross_coverage") or (root/"cross-coverage").is_dir())
        bound = (cross_ok and isinstance(records.get("cross_coverage"),dict) and isinstance(records.get("case_timings"),dict) and not gaps.get("missing_nodes") and not gaps.get("unreadable_records") and not timings.get("missing_gates") and not timings.get("problems") and not records.get("runtime_skips") and isinstance(commit,str) and re.fullmatch(r"[0-9a-f]{40}",commit) is not None
            and records.get("commit")==commit and records.get("dirty") is False) if participating and commit is not None else True
        well = structural and bound and (records.get("verdict")!="partial" or partial_clean)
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
            "unrun_known": unrun_known, "cross_owed": sorted(map(list,owed)), "cross_passed": sorted(map(list,cross_passed)), "commit": records.get("commit"),
            "well": well, "complete": (well and isinstance(failed, list) and _lane_complete(
                tags, records.get("verdict"), records.get("exit_code"),
                failed_tags, no_result, not_launched)),
        })
    before: set[str] = set()
    all_owed={(x[0],x[1]) for l in lanes for x in l["cross_owed"]}  # type: ignore[attr-defined]
    all_passed={(x[0],x[1]) for l in lanes for x in l["cross_passed"]}  # type: ignore[attr-defined]
    measured = (not all_owed or commit is not None) and all_owed <= all_passed and bool(lanes) and all(
        bool(lane["well"]) and (bool(lane["complete"]) or lane["verdict"]=="partial") and bool(lane["failed_steps_known"]) for lane in lanes)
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
                planned_old = _string_list(x.get("planned"))
                failed_old = _string_list(x.get("failed"))
                return (planned_old is not None and failed_old is not None
                        and x.get("well") is True
                        and x.get("failed_steps_known") is True
                        and x.get("unrun_known") is True
                        and (x.get("verdict")=="partial" or _lane_complete(planned_old,x.get("verdict"),x.get("exit_code"),failed_old,_string_list(x.get("no_result")),_string_list(x.get("not_launched")))))

            well_formed = (
                before == {t for x in parsed
                           for t in (x["failed"] if isinstance(x["failed"], list) else [])}
                and all(previous_complete(x) for x in parsed)
                and {(x[0],x[1]) for l in parsed for x in (l.get("cross_owed") or [])} <= {(x[0],x[1]) for l in parsed for x in (l.get("cross_passed") or [])})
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
        "unmeasured_lanes": [lane["name"] for lane in lanes
                             if not measured and not (lane["complete"] and lane["failed_steps_known"])],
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
                  f"unmeasured lanes: {result['unmeasured_lanes']}; "
                  f"not comparable: {result['comparison_reason']}")
        for tag in result["red_steps"]:  # type: ignore[attr-defined]
            print(f"  {tag}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
