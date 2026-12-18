#!/usr/bin/env python3
"""Translate gate spool entries into typed validate requests, report only (#3148).

This is the only reader of argv in the #3146 design, and it doesn't submit
anything. It turns an entry into enumerated fields or refuses it by name,
then counts the reasons, because the first question isn't whether a shadow
agrees. It's whether lanes run shapes a typed request can carry at all.

Refusals are the product here. A command the translator can't model exactly
becomes a counted exclusion rather than an approximation, free text becomes
a class beside a hash, and credited kinds aren't representable: the schema
knows shadow gates and shadow reruns, so nobody can upgrade
a shadow by editing a label.

    python3 scripts/validate_request.py report ~/.local/state/agent-utils/gate-spool
    python3 scripts/validate_request.py report DIR --json
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from collections import Counter
from collections.abc import Mapping, Sequence
from pathlib import Path

SCHEMA = "agent-utils-validate-request/v1"
SPOOL_SCHEMA = "agent-utils-gate-spool/v1"
INELIGIBLE_STEPS = frozenset({"cross.dagrun.live-scope"})
RERUN_MAX_STEPS = 4
PLAN_MAX_BYTES = 1024 * 1024  # the spool cap, one range
_TAG = re.compile(r"^[a-z0-9][a-z0-9-]*(\.[a-z0-9][a-z0-9-]*)+$")
_SHA = re.compile(r"^[0-9a-f]{40}$")
_BOOL_OPTIONS = {
    "--keep-going": "keep_going",
    "--cross-all": "cross_all",
    "--cross-differentials": "cross_differentials",
    "--include-disabled": "include_disabled",
}
_REFUSED_OPTIONS = ("--all", "--list", "--self-test", "--allow-slot-root", "--groups")
_UNSUPPORTED_ENV = ("VALIDATE_DAGRUN_FLAGS", "GATE_PREFLIGHT_COMMAND", "GATE_KNOWN_RED")


class Refusal(ValueError):
    """One entry the typed request can't carry, with its stable reason."""

    def __init__(self, reason: str) -> None:
        self.reason = reason
        super().__init__(reason)


def _dict(value: object) -> dict[str, object]:
    return dict(value) if isinstance(value, Mapping) else {}


def _strings(value: object) -> list[str]:
    return [x for x in value if isinstance(x, str)] if isinstance(value, list) else []


def _options(command: Sequence[str], name: str) -> list[str]:
    values = []
    for index, word in enumerate(command):
        if word == name and index + 1 < len(command):
            values.append(command[index + 1])
        elif word.startswith(name + "="):
            values.append(word.split("=", 1)[1])
    return values


def _free_text(value: object, kind: str) -> dict[str, object] | None:
    if not isinstance(value, str) or not value:
        return None
    return {"class": kind,
            "sha256": hashlib.sha256(value.encode()).hexdigest()}


def _identity(entry: Mapping[str, object]) -> dict[str, object]:
    identity = _dict(entry.get("identity"))
    facts = _dict(entry.get("spool_facts"))
    # The spool identity is the single source (#3182). Old entries aren't
    # repaired from pre-queue facts, and every other half only checks it.
    if not identity.get("base_ref_sha"):
        raise Refusal("identity-unbound")
    receipt = _dict(_dict(entry.get("receipt")).get("identity"))
    ledger = _dict(entry.get("ledger_row"))
    for label, other in (("receipt", receipt), ("ledger", ledger)):
        for field in ("head_sha", "tree_at_start", "base_ref_sha", "merge_base_sha"):
            if other.get(field) and other[field] != identity.get(field):
                raise Refusal(f"identity-disagreement:{label}.{field}")
    for field, fact in (("base_ref_sha", "effective_base_ref_sha"),
                        ("merge_base_sha", "effective_merge_base_sha")):
        if facts.get(fact) and facts[fact] != identity.get(field):
            raise Refusal(f"identity-disagreement:{field}")
    result = {
        "head_sha": identity.get("head_sha"),
        "tree_sha": identity.get("tree_at_start"),
        "base_ref_sha": identity.get("base_ref_sha"),
        "merge_base_sha": identity.get("merge_base_sha"),
    }
    for field in ("head_sha", "tree_sha", "base_ref_sha"):
        if not isinstance(result[field], str) or not _SHA.match(str(result[field])):
            raise Refusal(f"missing-identity:{field}")
    if entry.get("head_tree_sha") != result["tree_sha"]:
        # A faithful dirty snapshot would have to carry the patch, the
        # untracked files, and the index state tests might inspect.
        raise Refusal("dirty-tree")
    return result

def _common(entry: Mapping[str, object]) -> dict[str, object]:
    row = _dict(entry.get("ledger_row"))
    options = _dict(entry.get("gate_options"))
    environment = _dict(entry.get("environment"))
    present = _strings(environment.get("present"))
    for name in _UNSUPPORTED_ENV:
        if name in present:
            raise Refusal(f"unsupported-environment:{name}")
    if environment.get("invalid"):
        raise Refusal(f"invalid-environment:{_strings(environment.get('invalid'))[0]}")
    return {
        "schema": SCHEMA,
        "run_id": entry.get("run_id"),
        "identity": _identity(entry),
        "admission": {
            "class": options.get("class"),
            "priority": options.get("priority") or "normal",
            "priority_reason": _free_text(options.get("priority_reason"), "owner"),
            "wait_timeout": options.get("wait_timeout"),
            "memory_class": options.get("memory_class"),
            "memory_need_gib": options.get("memory_need_gib"),
            "granted_cpus": entry.get("granted_cpus"),
        },
        "pinned": {
            "gate_date": entry.get("gate_date"),
            "known_red_list_blob": row.get("known_red_list_blob"),
            "local_preflight": ("skipped" if str(row.get("local_preflight") or "").startswith("skipped:") else row.get("local_preflight")),
            "local_preflight_skip": _free_text(
                options.get("no_local_preflight"), "lane-reason"),
            "content_preflight": row.get("preflight"),
            "environment": _dict(environment.get("modelled")),
            "validate_env": _dict(environment.get("validate_env")),
        },
        "pin_set_sha256": None,
    }


def _validate_request(entry: Mapping[str, object], command: list[str]) -> dict[str, object]:
    facts = _dict(entry.get("spool_facts"))
    if facts.get("duplicate_options"):
        raise Refusal(f"duplicate-option:{_strings(facts.get('duplicate_options'))[0]}")
    for name in _REFUSED_OPTIONS:
        if name in command or any(word.startswith(name + "=") for word in command):
            raise Refusal(f"unsupported-option:{name}")
    known = set(_BOOL_OPTIONS) | {"--base", "--evidence-dir"}
    for word in command:
        if word.startswith("--") and word.split("=", 1)[0] not in known:
            raise Refusal(f"unsupported-option:{word.split('=', 1)[0]}")
    request = _common(entry)
    row = _dict(entry.get("ledger_row"))
    refused = entry.get("kind") == "preflight-refused"
    plan = entry.get("plan")
    if not refused:
        if not isinstance(plan, Mapping):
            raise Refusal(f"plan-unavailable:{entry.get('plan_unavailable') or 'missing'}")
        if len(json.dumps(plan, sort_keys=True).encode()) > PLAN_MAX_BYTES:
            raise Refusal("plan-oversized")
        phases = _dict(plan.get("phases"))
        planned = _strings(phases.get("main")) + _strings(phases.get("gate_exclusive"))
        if _strings(phases.get("gate_exclusive")):
            raise Refusal("gate-exclusive-phase")
        ineligible = sorted(INELIGIBLE_STEPS & set(planned))
        if ineligible:
            raise Refusal(f"ineligible-step:{ineligible[0]}")
        if plan.get("mode") != "path":
            raise Refusal(f"selection-not-landing-shaped:{plan.get('mode')}")
    request.update({
        "kind": "shadow-gate",
        "selection": "path",
        "options": {field: name in command for name, field in _BOOL_OPTIONS.items()},
        "plan": plan if isinstance(plan, Mapping) else None,
        "stop_after_preflight": refused,
        "preflight_failed_steps": _strings(row.get("failed_steps")) if refused else [],
    })
    modelled = _dict(_dict(request.get("pinned")).get("environment"))
    options = _dict(request.get("options"))
    if (options.get("cross_differentials") or options.get("include_disabled")
            or modelled.get("AGENT_UTILS_INCLUDE_DISABLED") == "1"
            or modelled.get("AGENT_UTILS_CROSS_DIFFERENTIALS") == "1"):
        raise Refusal("timing-opt-in")
    return request


def _rerun_request(entry: Mapping[str, object], command: list[str]) -> dict[str, object]:
    """Gate.py's exact dagrun grammar, and nothing beside it."""
    if len(command) < 4 or Path(command[0]).name != "dagrun" or command[1] != "run":
        raise Refusal("unsupported-rerun-shape")
    rest = command[2:]
    tags: list[str] = []
    keep_going = False
    graph = False
    index = 0
    while index < len(rest):
        word = rest[index]
        if word == "--keep-going":
            keep_going = True
            index += 1
        elif word == "--dag" and index + 1 < len(rest):
            graph = Path(rest[index + 1]).name == "validation.dag.yaml"
            index += 2
        elif word.startswith("--dag="):
            graph = Path(word.split("=", 1)[1]).name == "validation.dag.yaml"
            index += 1
        elif word == "--selected" and index + 1 < len(rest):
            tags.extend(rest[index + 1].split(","))
            index += 2
        elif word.startswith("--selected="):
            tags.extend(word.split("=", 1)[1].split(","))
            index += 1
        else:
            raise Refusal(f"unsupported-rerun-option:{word.split('=', 1)[0]}")
    tags = [tag for tag in tags if tag]
    if not graph:
        raise Refusal("rerun-graph-not-validation")
    if not tags or len(tags) > RERUN_MAX_STEPS:
        raise Refusal("rerun-step-count")
    if any(not _TAG.match(tag) for tag in tags):
        raise Refusal("rerun-step-tag")
    if INELIGIBLE_STEPS & set(tags):
        raise Refusal(f"ineligible-step:{sorted(INELIGIBLE_STEPS & set(tags))[0]}")
    if not isinstance(entry.get("rescues_run_id"), str) or not re.fullmatch(
            r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", str(entry.get("rescues_run_id"))):
        raise Refusal("rerun-rescues-nothing")
    request = _common(entry)
    modelled = _dict(_dict(request.get("pinned")).get("environment"))
    if modelled.get("AGENT_UTILS_INCLUDE_DISABLED") == "1" or modelled.get("AGENT_UTILS_CROSS_DIFFERENTIALS") == "1":
        raise Refusal("timing-opt-in")
    request.update({
        "kind": "shadow-rerun",
        "rescues_run_id": entry.get("rescues_run_id"),
        "selected_steps": tags,
        "keep_going": keep_going,
        "plan": None,
    })
    return request


def translate(entry: Mapping[str, object]) -> dict[str, object]:
    """One spool entry as a typed request, or a named refusal."""
    if entry.get("schema") != SPOOL_SCHEMA:
        raise Refusal("unknown-spool-schema")
    command = _strings(entry.get("argv"))
    if not command or len(command) != len(_strings(entry.get("argv"))) or not isinstance(entry.get("argv"), list):
        raise Refusal("argv-not-strings")
    if _dict(entry.get("ledger_row")).get("nested_phase"):
        raise Refusal("nested-gate")
    if entry.get("kind") == "preflight-refused":
        row = _dict(entry.get("ledger_row"))
        if row.get("preflight") != "failed":
            raise Refusal("missing-local-pass-marker")
    if _dict(entry.get("gate_options")).get("rerun") is True:
        return _rerun_request(entry, command)
    if _dict(entry.get("spool_facts")).get("recognised_validate") is True:
        return _validate_request(entry, command)
    # Recognition happened in gate.py, by resolved script identity. An
    # entry without that fact names a shape nobody proved was validate.
    raise Refusal("unsupported-command")


def report(root: Path) -> dict[str, object]:
    """Counts over a spool, with the requests it could carry."""
    requests: list[dict[str, object]] = []
    refusals: Counter[str] = Counter()
    entries = 0
    for path in sorted(root.glob("*.json")):
        if path.name == "counters.json":
            continue
        entries += 1
        try:
            entry: object = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, UnicodeError, json.JSONDecodeError):
            refusals["unreadable-entry"] += 1
            continue
        if not isinstance(entry, Mapping):
            refusals["unreadable-entry"] += 1
            continue
        try:
            requests.append(translate(entry))
        except Refusal as refusal:
            refusals[refusal.reason] += 1
    counters: object = {}
    try:
        counters = json.loads((root / "counters.json").read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError):
        pass
    return {
        "entries": entries,
        "translated": len(requests),
        "refusals": dict(sorted(refusals.items())),
        "spool_counters": counters,
        "requests": requests,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["report"])
    parser.add_argument("spool", type=Path)
    parser.add_argument("--json", action="store_true",
                        help="print the typed requests beside the counts")
    args = parser.parse_args(argv)
    if not args.spool.is_dir():
        print(f"validate-request: {args.spool} is not a spool directory", file=sys.stderr)
        return 2
    result = report(args.spool)
    if args.json:
        print(json.dumps(result, indent=2, sort_keys=True))
        return 0
    print(f"spool: {result['entries']} entries, {result['translated']} translated")
    for reason, count in _dict(result.get("refusals")).items():
        print(f"  refused {count}: {reason}")
    if result.get("spool_counters"):
        print(f"  counters: {json.dumps(result['spool_counters'], sort_keys=True)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
