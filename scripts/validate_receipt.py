#!/usr/bin/env python3
"""Bind one validation run's evidence into a receipt, and compare a pair (#3145).

The builder folds a gate ledger row (#3142), the evidence directory
validate.py handed over (#3143), and the runner journal beside its step
logs into one manifest. The comparator then judges two receipts on
structured fields alone. Logs ride by hash as supporting material, never
as pass or fail evidence, because failure signatures and culprit tests
move with load.

Most of this module is about declining. Evidence that can't carry a
verdict shouldn't get one by implication:

* A row without identity measured nothing, and an older row without
  ``payload_started`` can't say whether its command ran. Absence isn't
  false, so the builder refuses both.
* An empty ``failed_steps`` carries no meaning by itself. A gate whose
  identity is present and whose payload proved it ran is a verdict-only
  red; a spawn that raised, a nameless refusal, and a nameless rerun stay
  unknown, and unknown never pairs.
* A tree that moved is invalid evidence rather than a verdict on either
  tree, a missing or hash-mismatched record stops the build, and a pair
  whose cohort, allowlist, normalisation, width, or known-red list
  differs isn't one experiment.

These receipts are evidence only. ``credit_class`` is always ``none``,
nothing in this module can
make a run count toward landing. A credited form, if one ever exists,
gets issued by the coordinator into its own namespace rather than
relabelled from a shadow receipt.
"""

from __future__ import annotations

import hashlib
import json
import re
from collections.abc import Mapping, Sequence
from pathlib import Path

SCHEMA = "agent-utils-validate-receipt/v1"
PLAN_SCHEMA = "agent-utils-validate-plan/v1"
RECORDS_SCHEMA = "agent-utils-validate-records/v1"
CASE_TIMING_SCHEMA = "agent-utils-case-timing/v1"
KINDS = frozenset({"gate", "exclusive-rerun", "preflight-refused"})
VENUES = frozenset({"local", "shadow"})
NONPASS = frozenset({"failed", "no_result", "aborted", "timed_out", "cpu_timed_out"})
NOT_EXECUTED = frozenset({"skipped", "not_executed"})


class ReceiptError(ValueError):
    """Evidence the builder won't bind, with every reason it found."""

    def __init__(self, reasons: Sequence[str]) -> None:
        self.reasons = tuple(reasons)
        super().__init__("; ".join(self.reasons))


def _dict(value: object) -> dict[str, object]:
    return dict(value) if isinstance(value, Mapping) else {}


def _strings(value: object) -> list[str]:
    return [x for x in value if isinstance(x, str)] if isinstance(value, list) else []


def _hash(path: Path) -> tuple[int, str]:
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
            size += len(chunk)
    return size, digest.hexdigest()


def _canonical_hash(value: Mapping[str, object]) -> str:
    raw = json.dumps(value, sort_keys=True, separators=(",", ":")).encode()
    return hashlib.sha256(raw).hexdigest()


def _read_json(path: Path, reasons: list[str]) -> dict[str, object] | None:
    try:
        value: object = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as error:
        reasons.append(f"{path.name} cannot be read: {error}")
        return None
    if not isinstance(value, dict):
        reasons.append(f"{path.name} is not a JSON object")
        return None
    return dict(value)


def _verify_evidence_files(
        root: Path, records: Mapping[str, object], reasons: list[str]) -> None:
    """The files on disk are exactly the files records.json hashed."""
    listed: dict[str, dict[str, object]] = {}
    raw_files = records.get("files")
    if not isinstance(raw_files, list):
        reasons.append("records.json has no file inventory")
        return
    for entry in raw_files:
        if isinstance(entry, Mapping) and isinstance(entry.get("path"), str):
            listed[str(entry["path"])] = dict(entry)
        else:
            reasons.append(f"records.json inventory entry has no path: {entry!r}")
    actual: set[str] = set()
    for sub in ("cross-coverage", "case-timings"):
        directory = root / sub
        if directory.is_dir():
            actual.update(
                path.relative_to(root).as_posix()
                for path in directory.rglob("*")
                if path.is_symlink() or path.is_file()
            )
    for relative in sorted(actual - set(listed)):
        reasons.append(f"evidence file {relative} is not in the inventory")
    for relative, entry in sorted(listed.items()):
        path = root / relative
        if relative not in actual:
            reasons.append(f"evidence file {relative} is missing")
        elif entry.get("symlink") is True:
            if not path.is_symlink():
                reasons.append(f"evidence file {relative} was a symlink and is not now")
        elif path.is_symlink():
            reasons.append(f"evidence file {relative} became a symlink")
        else:
            size, digest = _hash(path)
            if entry.get("bytes") != size or entry.get("sha256") != digest:
                reasons.append(f"evidence file {relative} does not match its hash")


def _timing_cases(root: Path, reasons: list[str]) -> list[dict[str, object]]:
    """Primary per-case outcomes, through case_timings' own loader.

    Playwright and node TAP records normalize there beside the native
    schema, so this module doesn't carry a second parser. Nested records
    stay in the evidence files: they're an alternate-environment rerun of
    cases the primary record already counts."""
    import importlib.util
    import sys

    name = "agent_utils_case_timings"
    module = sys.modules.get(name)
    if module is None:
        path = Path(__file__).with_name("case_timings.py")
        spec = importlib.util.spec_from_file_location(name, path)
        assert spec is not None and spec.loader is not None
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    problems: list[str] = []
    cases = module.primary_cases(root / "case-timings", problems)
    reasons.extend(problems)
    return [{"gate": case.gate, "case_id": case.case_id, "outcome": case.outcome}
            for case in cases]

def _int_or_none(value: object) -> int | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value
    if isinstance(value, str) and re.fullmatch(r"[0-9]+", value):
        return int(value)
    return None


def _memory_fields(event: Mapping[str, object], tag: str,
                   reasons: list[str]) -> dict[str, object]:
    def count(field: str) -> int | None:
        value = event.get(field)
        if value is None:
            return None
        got = _int_or_none(value)
        if got is None or got < 0 or str(got) != str(value).lstrip("+"):
            reasons.append(f"journal {tag} {field} isn't a non-negative integer")
            return None
        return got
    ceiling = event.get("memory_max_bytes")
    if ceiling is not None and not (
        isinstance(ceiling, str)
        and (ceiling == "max" or re.fullmatch(r"0|[1-9][0-9]*", ceiling))
    ):
        reasons.append(f"journal {tag} memory_max_bytes isn't an ASCII decimal string or max")
        ceiling = None
    flag = event.get("cap_from_baseline")
    if flag not in (None, "true", "false"):
        reasons.append(f"journal {tag} cap_from_baseline isn't true or false")
        flag = None
    return {"peak_bytes": count("memory_peak_bytes"), "memory_max_bytes": ceiling,
            "cap_from_baseline": None if flag is None else flag == "true",
            "memory_events": {c: count(f"memory_events_{c}")
                              for c in ("low", "high", "max", "oom", "oom_kill", "oom_group_kill")
                              if event.get(f"memory_events_{c}") is not None}}


def _journal(directory: Path, reasons: list[str]) -> dict[str, object] | None:
    """Structured journal fields, with the journal and step logs by hash.

    Test boundaries come from parsed output lines, and a serial libtest
    close records ``unknown``, so the journal supplies counts and step
    outcomes here. The timing records own the case inventory."""
    path = directory / "journal.jsonl"
    if not path.is_file() or path.is_symlink():
        reasons.append(f"journal {path} is missing or not a regular file")
        return None
    steps: dict[str, dict[str, object]] = {}
    try:
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError as error:
        reasons.append(f"journal cannot be read: {error}")
        return None
    for number, line in enumerate(lines, 1):
        if not line.strip():
            continue
        try:
            event: object = json.loads(line)
        except json.JSONDecodeError:
            reasons.append(f"journal line {number} is not JSON")
            continue
        if not isinstance(event, Mapping):
            reasons.append(f"journal line {number} is not an object")
            continue
        tag = event.get("step")
        if not isinstance(tag, str):
            continue
        if event.get("event") == "step_end":
            if event.get("aborted") == "true":
                outcome = "aborted"
            elif event.get("cpu_timed_out") == "true":
                outcome = "cpu_timed_out"
            elif event.get("timed_out") == "true":
                outcome = "timed_out"
            elif event.get("ok") is True:
                outcome = "passed"
            elif event.get("ok") is False:
                outcome = "failed"
            else:
                reasons.append(f"journal step_end for {tag} has no boolean ok")
                continue
            steps[tag] = {
                "outcome": outcome,
                "reason": event.get("reason"),
                "tests_started": _int_or_none(event.get("tests_started")),
                "tests_completed": _int_or_none(event.get("tests_completed")),
                "skipped_tests": _int_or_none(event.get("skipped_tests")),
                "diagnostic_test_failures": _int_or_none(
                    event.get("diagnostic_test_failures")),
                **_memory_fields(event, tag, reasons),
            }
        elif event.get("event") == "step_skip" and tag not in steps:
            steps[tag] = {"outcome": "skipped", "reason": event.get("reason")}
    size, digest = _hash(path)
    logs = []
    for log in sorted(directory.glob("*.log")):
        if log.is_symlink():
            logs.append({"path": log.name, "symlink": True})
        elif log.is_file():
            log_size, log_digest = _hash(log)
            logs.append({"path": log.name, "bytes": log_size, "sha256": log_digest})
    return {
        "bytes": size,
        "sha256": digest,
        "steps": steps,
        "step_logs": logs,
    }


def _step_outcomes(
    row: Mapping[str, object],
    plan: Mapping[str, object] | None,
    journal: Mapping[str, object] | None,
) -> dict[str, dict[str, object]]:
    """One outcome per planned step, journal first and ledger as the check.

    The ledger's incomplete set wins over a journal failure, because
    NO_RESULT is the runner saying it couldn't measure the step. A planned
    step nobody accounted for is ``not_executed``, never absent."""
    planned: list[str] = []
    if plan is not None:
        phases = _dict(plan.get("phases"))
        planned = _strings(phases.get("main")) + _strings(phases.get("gate_exclusive"))
    journal_steps = _dict(_dict(journal).get("steps")) if journal else {}
    passed = set(_strings(row.get("passed_steps")))
    failed = set(_strings(row.get("failed_steps")))
    incomplete = set(_strings(row.get("incomplete_steps")))
    details = _dict(row.get("incomplete_details"))
    outcomes: dict[str, dict[str, object]] = {}
    for tag in planned or sorted(passed | failed | incomplete):
        entry = dict(_dict(journal_steps.get(tag)))
        if tag in incomplete:
            entry["outcome"] = "no_result"
            entry.setdefault("reason", _dict(details.get(tag)).get("reason"))
        elif "outcome" not in entry:
            entry["outcome"] = (
                "passed" if tag in passed
                else "failed" if tag in failed
                else "not_executed"
            )
        outcomes[tag] = entry
    return outcomes


def build_receipt(
    row: Mapping[str, object],
    *,
    venue: str = "local",
    evidence_dir: Path | None = None,
    journal_dir: Path | None = None,
    cohort: str | None = None,
    allowlist_id: str | None = None,
    normalisation_id: str | None = None,
    granted_cpus: int | None = None,
    known_red_date: str | None = None,
    rescues_run_id: str | None = None,
    environment: Mapping[str, object] | None = None,
    recorded: Mapping[str, object] | None = None,
) -> dict[str, object]:
    """Bind one ledger row to its evidence, or refuse with every reason.

    ``environment`` carries names and hashes rather than values, and
    ``recorded`` carries what may honestly differ between venues: worker,
    profile fingerprint, image and snapshot digests, and the rest of the
    plan's recorded list as the spool learns to supply it. Neither is
    invented here when the caller hasn't got it.

    A gate whose payload started needs the evidence directory, and a
    finished one needs its records too. An aborted run may have a plan
    and partial records with no ``records.json``, because that's exactly
    what a killed run leaves."""
    reasons: list[str] = []
    kind = row.get("kind")
    if venue not in VENUES:
        reasons.append(f"venue {venue!r} is not local or shadow")
    if kind not in KINDS:
        reasons.append(f"ledger kind {kind!r} is not a gate, rerun, or preflight refusal")
    if rescues_run_id is not None and not re.fullmatch(
            r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", rescues_run_id):
        reasons.append("rescues_run_id is not a bounded run id")
    if kind == "exclusive-rerun" and not rescues_run_id:
        reasons.append("a rerun receipt must name the gate run it rescues")
    if kind == "preflight-refused" and row.get("preflight") != "failed":
        reasons.append(
            "only a content-preflight refusal can pair; a missing local-pass "
            "marker measured nothing")
    payload = row.get("payload_started")
    if not isinstance(payload, bool):
        reasons.append("the row has no payload_started marker, and absence isn't false")
    identity = {
        "run_id": row.get("run_id"),
        "head_sha": row.get("head_sha"),
        "tree_at_start": row.get("tree_at_start") or row.get("tree_sha"),
        "tree_at_end": row.get("tree_at_end"),
        "head_sha_at_end": row.get("head_sha_at_end"),
        "base": row.get("base"),
        "base_ref_sha": row.get("base_ref_sha"),
        "merge_base_sha": row.get("merge_base_sha"),
    }
    for field in ("run_id", "head_sha", "tree_at_start"):
        if not isinstance(identity[field], str) or not identity[field]:
            reasons.append(f"the row has no {field}, so it can't bind to a tree")

    plan: dict[str, object] | None = None
    records: dict[str, object] | None = None
    cases: list[dict[str, object]] = []
    if evidence_dir is not None:
        plan = _read_json(evidence_dir / "plan.json", reasons)
        if plan is not None and plan.get("schema") != PLAN_SCHEMA:
            reasons.append(f"plan.json schema is {plan.get('schema')!r}")
        if (evidence_dir / "records.json").exists():
            records = _read_json(evidence_dir / "records.json", reasons)
            if records is not None:
                if records.get("schema") != RECORDS_SCHEMA:
                    reasons.append(f"records.json schema is {records.get('schema')!r}")
                _verify_evidence_files(evidence_dir, records, reasons)
        cases = _timing_cases(evidence_dir, reasons)
    elif payload is True and kind != "exclusive-rerun":
        reasons.append("the payload started but no evidence directory was supplied")
    if (payload is True and kind != "exclusive-rerun"
            and row.get("verdict") != "aborted" and records is None):
        reasons.append("a finished run needs records.json, not just its plan")

    journal: dict[str, object] | None = None
    log_dir = journal_dir
    if log_dir is None and isinstance(row.get("log_path"), str):
        log_dir = Path(str(row["log_path"]))
    if log_dir is not None:
        journal = _journal(log_dir, reasons)
    elif payload is True:
        reasons.append("the payload started but no journal was supplied or named")
    if reasons:
        raise ReceiptError(reasons)

    receipt: dict[str, object] = {
        "schema": SCHEMA,
        "venue": venue,
        "kind": kind,
        "credit_class": "none",
        "rescues_run_id": rescues_run_id,
        "identity": identity,
        "payload_started": payload,
        "verdict": row.get("verdict"),
        "exit_code": row.get("exit_code"),
        "invalid_reason": row.get("invalid_reason"),
        "preflight": row.get("preflight"),
        "preflight_steps": row.get("preflight_steps"),
        "local_preflight": row.get("local_preflight"),
        "aborted": row.get("aborted"),
        "started_utc": row.get("started_utc"),
        "finished_utc": row.get("finished_utc"),
        "failed_steps": _strings(row.get("failed_steps")),
        "incomplete_steps": _strings(row.get("incomplete_steps")),
        "known_red_match": _dict(row.get("known_red_match")),
        "known_red_list_blob": row.get("known_red_list_blob"),
        "known_red_date": known_red_date,
        "context": {
            "cohort": cohort,
            "allowlist_id": allowlist_id,
            "normalisation_id": normalisation_id,
            "granted_cpus": granted_cpus,
        },
        "environment": dict(environment or {}),
        "recorded": dict(recorded or {}),
        "plan": plan,
        "records": records,
        "journal": journal,
        "steps": _step_outcomes(row, plan, journal),
        "cases": cases,
        "distributional": {
            "wait_s": row.get("wait_s"),
            "memory_peak_gib": row.get("memory_peak_gib"),
            "memory_peak_source": row.get("memory_peak_source"),
            "load1_min": row.get("load1_min"),
            "load1_median": row.get("load1_median"),
            "load1_max": row.get("load1_max"),
        },
    }
    receipt["receipt_sha256"] = _canonical_hash(receipt)
    return receipt


def _answer(outcome: str, pair_kind: str, reasons: list[str],
            **extra: object) -> dict[str, object]:
    answer: dict[str, object] = {
        "outcome": outcome,
        "pair_kind": pair_kind,
        "reasons": reasons,
        "blockers": [],
        "loose_steps": [],
        "discordant_steps": [],
        "measured_more": [],
        "ineligible_steps": [],
    }
    answer.update(extra)
    return answer


def _nameless(receipt: Mapping[str, object]) -> str | None:
    """The plan's narrow split: a verdict-only red, unknown, or neither."""
    if receipt.get("verdict") != "fail":
        return None
    if receipt.get("failed_steps") != [] or receipt.get("incomplete_steps") != []:
        return None if _strings(receipt.get("failed_steps")) or _strings(
            receipt.get("incomplete_steps")) else "unknown"
    identity = _dict(receipt.get("identity"))
    exit_code = receipt.get("exit_code")
    if (receipt.get("kind") == "gate" and isinstance(exit_code, int) and exit_code != 0
            and receipt.get("payload_started") is True
            and all(isinstance(identity.get(field), str) and identity.get(field)
                    for field in ("run_id", "head_sha", "tree_at_start"))):
        return "red"
    return "unknown"


def _cases(receipt: Mapping[str, object]) -> dict[tuple[str, str], str]:
    raw = receipt.get("cases")
    cases: dict[tuple[str, str], str] = {}
    for case in raw if isinstance(raw, list) else []:
        if isinstance(case, Mapping):
            cases[(str(case.get("gate")), str(case.get("case_id")))] = str(
                case.get("outcome"))
    return cases


def compare_receipts(
    local: Mapping[str, object],
    shadow: Mapping[str, object],
    *,
    ineligible_steps: Sequence[str] = (),
    plan_allowlist: Sequence[str] = (),
    cohort: str | None = None,
    allowlist_id: str | None = None,
    normalisation_id: str | None = None,
) -> dict[str, object]:
    """Judge one local/shadow pair, declining before it disagrees.

    ``plan_allowlist`` names top-level plan fields a frozen cohort allows
    to differ, such as the spelling of a pinned base. It can't grow
    during counting, which is why the cohort, allowlist and
    normalisation ids have to be present and equal before anything else
    is judged. Direction is part of the answer: missing work is a
    deterministic blocker, extra work is measured-more and owes an
    explanation, and only adjudication can turn a loose candidate into
    a confirmed loose verdict."""
    for receipt, venue in ((local, "local"), (shadow, "shadow")):
        if receipt.get("schema") != SCHEMA or receipt.get("venue") != venue:
            return _answer("declined", "none",
                           [f"the {venue} receipt isn't a {venue} receipt"])
        if receipt.get("credit_class") != "none":
            return _answer("declined", "none",
                           [f"the {venue} receipt claims a credit class"])
        body = {k: v for k, v in receipt.items() if k != "receipt_sha256"}
        if receipt.get("receipt_sha256") != _canonical_hash(body):
            return _answer("declined", "none",
                           [f"the {venue} receipt does not match its hash"])
    contexts = [dict(_dict(local.get("context"))), dict(_dict(shadow.get("context")))]
    # A local receipt built beside its spool entry predates any cohort, so
    # the sampler's frozen ids fill what the run couldn't know. A value the
    # receipt already carries is never overwritten.
    for context in contexts:
        for field, supplied in (("cohort", cohort), ("allowlist_id", allowlist_id),
                                ("normalisation_id", normalisation_id)):
            if context.get(field) is None and supplied is not None:
                context[field] = supplied
    for field in ("cohort", "allowlist_id", "normalisation_id", "granted_cpus"):
        if contexts[0].get(field) is None or contexts[0].get(field) != contexts[1].get(field):
            return _answer("declined", "none",
                           [f"{field} is missing or differs, so this isn't one experiment"])
    for field in ("known_red_list_blob", "known_red_date"):
        if local.get(field) is None or local.get(field) != shadow.get(field):
            return _answer("declined", "none",
                           [f"{field} is missing or differs; dates are inputs"])
    identities = [_dict(local.get("identity")), _dict(shadow.get("identity"))]
    for identity in identities:
        if not all(isinstance(identity.get(f), str) and identity.get(f)
                   for f in ("run_id", "head_sha", "tree_at_start")):
            return _answer("declined", "none",
                           ["identity is missing, and two receipts can agree on null"])
    for field in ("head_sha", "tree_at_start", "base_ref_sha", "merge_base_sha"):
        if identities[0].get(field) != identities[1].get(field):
            return _answer("declined", "none", [f"identity {field} differs"])
    if local.get("invalid_reason") or shadow.get("invalid_reason"):
        side = "local" if local.get("invalid_reason") else "shadow"
        return _answer("invalid", "none",
                       [f"the {side} tree moved, so the pair counts in no rate"])
    nameless = [_nameless(local), _nameless(shadow)]
    for receipt, venue, state in ((local, "local", nameless[0]),
                                  (shadow, "shadow", nameless[1])):
        if state == "unknown":
            return _answer(
                "unknown", "none",
                [f"the {venue} row failed naming no step and nothing proved "
                 "its payload ran; unknown never pairs"],
                unknown_side=venue)
        if receipt.get("verdict") == "aborted":
            return _answer("unknown", "none",
                           [f"the {venue} run was aborted and has no verdict to loosen"])

    local_refused = local.get("kind") == "preflight-refused"
    shadow_refused = shadow.get("kind") == "preflight-refused"
    if local_refused or shadow_refused:
        if local_refused and shadow.get("payload_started") is True:
            return _answer("loose_candidate", "preflight",
                           ["the shadow ran validate over a local content refusal"],
                           loose_steps=_strings(local.get("failed_steps")))
        if shadow_refused and not local_refused:
            return _answer("discordant_safe", "preflight",
                           ["the shadow refused a tree the local gate ran"])
        if set(_strings(local.get("failed_steps"))) == set(
                _strings(shadow.get("failed_steps"))):
            return _answer("agree", "preflight", [])
        return _answer("discordant", "preflight",
                       ["deterministic checks refused different named steps"])

    if local.get("kind") == "exclusive-rerun" or shadow.get("kind") == "exclusive-rerun":
        if local.get("kind") != shadow.get("kind"):
            return _answer("declined", "none", ["a rerun pairs only with a rerun"])
        if not local.get("rescues_run_id") or local.get("rescues_run_id") != shadow.get("rescues_run_id"):
            return _answer("declined", "none",
                           ["a rerun receipt must name the gate it rescues, on both sides"])
        local_steps, shadow_steps = _dict(local.get("steps")), _dict(shadow.get("steps"))
        if set(local_steps) != set(shadow_steps):
            return _answer("deterministic_blocker", "rerun",
                           ["the reruns selected different steps"], blockers=["selected steps"])
        rerun_loose = sorted(tag for tag in local_steps
                       if _dict(local_steps.get(tag)).get("outcome") in NONPASS
                       and _dict(shadow_steps.get(tag)).get("outcome") == "passed")
        rerun_discordant = sorted(tag for tag in local_steps if tag not in rerun_loose
                            and _dict(local_steps.get(tag)).get("outcome")
                            != _dict(shadow_steps.get(tag)).get("outcome"))
        outcome = "loose_candidate" if rerun_loose else "discordant" if rerun_discordant else "agree"
        return _answer(outcome, "rerun", [], loose_steps=rerun_loose,
                       discordant_steps=rerun_discordant)
    if local.get("preflight_steps") != shadow.get("preflight_steps"):
        return _answer("deterministic_blocker", "none",
                       ["the content preflight ran different steps"],
                       blockers=["preflight steps"])
    plans = [_dict(local.get("plan")), _dict(shadow.get("plan"))]
    if not all(plans):
        return _answer("unknown", "none", ["a started run has no structured plan"])
    planned = [
        _strings(_dict(plan.get("phases")).get("main"))
        + _strings(_dict(plan.get("phases")).get("gate_exclusive"))
        for plan in plans
    ]
    ineligible = sorted(set(ineligible_steps) & (set(planned[0]) | set(planned[1])))
    if ineligible:
        return _answer("ineligible", "none",
                       ["ineligible steps never count toward agreement"],
                       ineligible_steps=ineligible)
    allowed = set(plan_allowlist)
    if ({k: v for k, v in plans[0].items() if k not in allowed}
            != {k: v for k, v in plans[1].items() if k not in allowed}):
        return _answer("deterministic_blocker", "none",
                       ["the structured plans differ beyond the frozen allowlist"],
                       blockers=["structured plan"])
    exact = (not any(nameless)
             and all(_dict(plan.get("options")).get("keep_going") is True for plan in plans))
    pair_kind = "exact" if exact else "verdict_only"
    blockers: list[str] = []
    loose: list[str] = []
    discordant: list[str] = []
    more: list[str] = []

    local_steps, shadow_steps = _dict(local.get("steps")), _dict(shadow.get("steps"))
    executed = [
        {tag for tag in planned[0]
         if str(_dict(steps.get(tag)).get("outcome")) not in NOT_EXECUTED}
        for steps in (local_steps, shadow_steps)
    ]
    # A verdict-only pair stopped at different failures honestly, so only
    # work both sides executed can carry an inventory judgement. An exact
    # pair owes every planned record.
    judged = set(planned[0]) if exact else executed[0] & executed[1]
    records = [_dict(local.get("records")), _dict(shadow.get("records"))]
    for records_side, venue in zip(records, ("local", "shadow"), strict=True):
        cross = _dict(records_side.get("cross_coverage"))
        timings = _dict(records_side.get("case_timings"))
        for node in _strings(cross.get("missing_nodes")):
            if exact or node in judged:
                blockers.append(f"{venue} cross record missing: {node}")
        for gate in _strings(timings.get("missing_gates")):
            if exact or gate in judged:
                blockers.append(f"{venue} timing record missing: {gate}")
        if cross.get("unreadable_records"):
            blockers.append(f"{venue} cross records unreadable")
        if timings.get("problems"):
            blockers.append(f"{venue} timing inventory problems")
    cross_skips = [
        _dict(record.get("cross_coverage")).get("skipped_checks") for record in records]
    if exact and all(isinstance(x, int) for x in cross_skips):
        if int(str(cross_skips[1])) > int(str(cross_skips[0])):
            blockers.append("the shadow skipped more cross checks")
        elif int(str(cross_skips[1])) < int(str(cross_skips[0])):
            more.append("the shadow measured cross checks the local run skipped")

    local_cases = {k: v for k, v in _cases(local).items() if exact or k[0] in judged}
    shadow_cases = {k: v for k, v in _cases(shadow).items() if exact or k[0] in judged}
    for key in sorted(set(local_cases) - set(shadow_cases)):
        blockers.append(f"case missing on the shadow: {key[0]} {key[1]}")
    for key in sorted(set(shadow_cases) - set(local_cases)):
        more.append(f"extra case on the shadow: {key[0]} {key[1]}")
    for key in sorted(set(local_cases) & set(shadow_cases)):
        here, there = local_cases[key], shadow_cases[key]
        if there == "skip" and here != "skip":
            blockers.append(f"case skipped on the shadow: {key[0]} {key[1]}")
        elif here == "skip" and there != "skip":
            more.append(f"case measured on the shadow: {key[0]} {key[1]}")
        elif here in ("fail", "error") and there == "pass":
            loose.append(key[0])

    known = [_dict(local.get("known_red_match")), _dict(shadow.get("known_red_match"))]
    for tag in planned[0]:
        local_step = _dict(local_steps.get(tag))
        shadow_step = _dict(shadow_steps.get(tag))
        local_outcome = str(local_step.get("outcome"))
        shadow_outcome = str(shadow_step.get("outcome"))
        if exact:
            if local_outcome not in NOT_EXECUTED and shadow_outcome in NOT_EXECUTED:
                blockers.append(f"step not executed on the shadow: {tag}")
                continue
            for field in ("tests_started", "tests_completed"):
                a, b = local_step.get(field), shadow_step.get(field)
                if isinstance(a, int) and isinstance(b, int) and b < a:
                    blockers.append(f"{tag} {field} shrank {a} to {b}")
                elif isinstance(a, int) and isinstance(b, int) and b > a:
                    more.append(f"{tag} {field} grew {a} to {b}")
            # More skips is missing work. Diagnostic failures are failures
            # a runner reported without failing its step, so more of them
            # can mean the shadow measured more; either direction is
            # discordant triage, not a blocker by itself.
            a, b = local_step.get("skipped_tests"), shadow_step.get("skipped_tests")
            if isinstance(a, int) and isinstance(b, int) and b > a:
                blockers.append(f"{tag} skipped_tests grew {a} to {b}")
            elif isinstance(a, int) and isinstance(b, int) and b < a:
                more.append(f"{tag} skipped_tests shrank {a} to {b}")
            a, b = (local_step.get("diagnostic_test_failures"),
                    shadow_step.get("diagnostic_test_failures"))
            if isinstance(a, int) and isinstance(b, int) and a != b:
                discordant.append(tag)
        if local_outcome in NOT_EXECUTED or shadow_outcome in NOT_EXECUTED:
            continue
        if local_outcome in NONPASS and shadow_outcome == "passed":
            loose.append(tag)
        elif local_outcome == "failed" and shadow_outcome == "no_result":
            discordant.append(tag)
        elif local_outcome != shadow_outcome:
            discordant.append(tag)
        if (_dict(known[1].get(tag)).get("verdict") == "matched"
                and _dict(known[0].get(tag)).get("verdict") != "matched"):
            loose.append(tag)

    reasons: list[str] = []
    local_green = local.get("exit_code") == 0
    shadow_green = shadow.get("exit_code") == 0
    if not exact and not local_green and shadow_green:
        loose.append("overall verdict")
    if nameless[0] == "red" and not shadow_green:
        reasons.append("the shadow said no another way, with no step to wave through")
    if nameless[1] == "red" and not local_green:
        # The mirror, and the reason it's a guard rather than an outcome
        # the step loop reaches: a verdict-only pair judges only steps both
        # sides executed, so a shadow that executed nothing and failed
        # naming no step would otherwise agree with a named local failure.
        reasons.append("the shadow failed naming no step, so the named local "
                       "failure has nothing to agree with")
    if local.get("verdict") != shadow.get("verdict") or local.get(
            "exit_code") != shadow.get("exit_code"):
        reasons.append(
            f"verdicts differ: local {local.get('verdict')}/{local.get('exit_code')}, "
            f"shadow {shadow.get('verdict')}/{shadow.get('exit_code')}")
    loose = sorted(set(loose))
    discordant = sorted(set(discordant) - set(loose))
    if blockers:
        outcome = "deterministic_blocker"
    elif loose:
        outcome = "loose_candidate"
    elif discordant or reasons:
        outcome = "discordant_safe" if local_green and not shadow_green else "discordant"
    elif more:
        outcome = "measured_more"
    else:
        outcome = "agree"
    return _answer(outcome, pair_kind, reasons, blockers=sorted(set(blockers)),
                   loose_steps=loose, discordant_steps=discordant,
                   measured_more=sorted(set(more)),
                   stratum="failure-naming-no-step" if nameless[0] else None)
